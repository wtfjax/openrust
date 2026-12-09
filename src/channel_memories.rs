//! Manual memories attached to a local shared channel.

use crate::channels::{db_error, require_exists, required};
use crate::ipc::Backend;
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_MEMORIES: i64 = 32;
const MEMORY_GONE: &str = "This memory no longer exists.";
const FIELDS: &str = "id, text, origin, source_turn_id, created_at, updated_at";

struct Entry {
    id: String,
    text: String,
    origin: String,
    source_turn_id: Option<String>,
    created_at: i64,
    updated_at: i64,
}

impl Entry {
    fn value(&self, channel_id: &str) -> Value {
        json!({
            "id": self.id,
            "channelId": channel_id,
            "text": self.text,
            "origin": self.origin,
            "sourceTurnId": self.source_turn_id,
            "createdAt": crate::ob::iso(self.created_at),
            "updatedAt": crate::ob::iso(self.updated_at),
        })
    }
}

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: row.get(0)?,
        text: row.get(1)?,
        origin: row.get(2)?,
        source_turn_id: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

fn list(store: &Store, id: &str) -> Result<Value, String> {
    let db = store.db();
    require_exists(&db, id)?;
    let mut statement = db
        .prepare(&format!(
            "SELECT {FIELDS} FROM channel_memories WHERE channel_id = ?1
             ORDER BY updated_at DESC, id"
        ))
        .map_err(db_error)?;
    let entries = statement.query_map([id], row).map_err(db_error)?;
    entries
        .map(|entry| entry.map(|entry| entry.value(id)).map_err(db_error))
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

fn by_id(db: &Connection, id: &str, memory: &str) -> Result<Option<Entry>, String> {
    db.query_row(
        &format!("SELECT {FIELDS} FROM channel_memories WHERE channel_id = ?1 AND id = ?2"),
        params![id, memory],
        row,
    )
    .optional()
    .map_err(db_error)
}

fn save(store: &Store, id: &str, memory: Option<&str>, text: &str) -> Result<Value, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let result = save_in(&tx, id, memory, text)?;
    tx.commit().map_err(db_error)?;
    Ok(result)
}

pub(crate) fn save_in(
    db: &Connection,
    id: &str,
    memory: Option<&str>,
    text: &str,
) -> Result<Value, String> {
    let text = crate::js::trim(text);
    require_exists(db, id)?;
    let duplicate = db
        .query_row(
            &format!("SELECT {FIELDS} FROM channel_memories WHERE channel_id = ?1 AND text = ?2"),
            params![id, text],
            row,
        )
        .optional()
        .map_err(db_error)?;
    if let Some(duplicate) = duplicate.filter(|entry| Some(entry.id.as_str()) != memory) {
        if let Some(memory) = memory {
            db.execute(
                "DELETE FROM channel_memories WHERE channel_id = ?1 AND id = ?2",
                params![id, memory],
            )
            .map_err(db_error)?;
        }
        return Ok(duplicate.value(id));
    }

    let now = now_ms();
    let entry = if let Some(memory) = memory {
        let previous = by_id(db, id, memory)?.ok_or(MEMORY_GONE)?;
        Entry {
            text: text.into(),
            origin: "manual".into(),
            source_turn_id: None,
            updated_at: now.max(previous.updated_at + 1),
            ..previous
        }
    } else {
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM channel_memories WHERE channel_id = ?1",
                [id],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        if count >= MAX_MEMORIES {
            return Err(format!("A channel can have up to {MAX_MEMORIES} memories."));
        }
        Entry {
            id: Uuid::new_v4().to_string(),
            text: text.into(),
            origin: "manual".into(),
            source_turn_id: None,
            created_at: now,
            updated_at: now,
        }
    };
    db.execute(
        "INSERT INTO channel_memories(id, channel_id, text, origin, source_turn_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET text = excluded.text, origin = excluded.origin,
         source_turn_id = excluded.source_turn_id, updated_at = excluded.updated_at",
        params![
            entry.id,
            id,
            entry.text,
            entry.origin,
            entry.source_turn_id,
            entry.created_at,
            entry.updated_at
        ],
    )
    .map_err(db_error)?;
    Ok(entry.value(id))
}

fn remove(store: &Store, id: &str, memory: Option<&str>) -> Result<usize, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    require_exists(&tx, id)?;
    let removed = if let Some(memory) = memory {
        let removed = tx
            .execute(
                "DELETE FROM channel_memories WHERE channel_id = ?1 AND id = ?2",
                params![id, memory],
            )
            .map_err(db_error)?;
        if removed == 0 {
            return Err(MEMORY_GONE.into());
        }
        removed
    } else {
        tx.execute("DELETE FROM channel_memories WHERE channel_id = ?1", [id])
            .map_err(db_error)?
    };
    tx.commit().map_err(db_error)?;
    Ok(removed)
}

fn changed(b: &Backend, id: &str) {
    b.ob.event(json!({ "type": "channel-memories-changed", "channelId": id }));
}

fn parse_id(payload: &Value) -> Result<&str, String> {
    required(payload, "channelId", 128)
}

fn input<'a>(payload: &'a Value, verb: &str) -> Result<&'a str, String> {
    if !payload.is_object() {
        return Err(format!("Invalid memory {verb} request."));
    }
    parse_id(&payload["channelId"])
}

pub fn handle(b: &Backend, name: &str, payload: &Value) -> Option<Result<Value, String>> {
    Some(match name {
        "agent:channel-memories:list" => parse_id(payload).and_then(|id| list(&b.store, id)),
        "agent:channel-memories:create" | "agent:channel-memories:update" => (|| {
            let update = name.ends_with(":update");
            let id = input(payload, if update { "update" } else { "creation" })?;
            let memory = if update {
                Some(required(&payload["memoryId"], "memoryId", 128)?)
            } else {
                None
            };
            let text = required(&payload["text"], "text", 500)?;
            let entry = save(&b.store, id, memory, text)?;
            changed(b, id);
            Ok(entry)
        })(),
        "agent:channel-memories:delete" => (|| {
            let id = input(payload, "deletion")?;
            let memory = required(&payload["memoryId"], "memoryId", 128)?;
            remove(&b.store, id, Some(memory))?;
            changed(b, id);
            Ok(Value::Null)
        })(),
        "agent:channel-memories:clear" => parse_id(payload).and_then(|id| {
            if remove(&b.store, id, None)? > 0 {
                changed(b, id);
            }
            Ok(Value::Null)
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Store {
        let store = Store::memory();
        store
            .db()
            .execute_batch(
                "INSERT INTO channels VALUES ('one', '{}');
                 INSERT INTO channels VALUES ('two', '{}');",
            )
            .unwrap();
        store
    }

    #[test]
    fn trims_and_merges_exact_duplicates_inside_each_channel() {
        let store = fixture();
        let first = save(&store, "one", None, " Keep logs ").unwrap();
        let second = save(&store, "one", None, "Keep docs").unwrap();
        let first_id = first["id"].as_str().unwrap();
        let second_id = second["id"].as_str().unwrap();
        assert_eq!(save(&store, "one", None, "Keep logs").unwrap(), first);
        assert_eq!(
            save(&store, "one", Some(second_id), " Keep logs ").unwrap(),
            first
        );
        assert_eq!(list(&store, "one").unwrap(), json!([first]));
        assert_ne!(
            save(&store, "two", None, "Keep logs").unwrap()["id"],
            first_id
        );
        assert!(remove(&store, "two", Some(first_id)).is_err());
    }

    #[test]
    fn enforces_channel_limit_and_preserves_created_time_on_update() {
        let store = fixture();
        let entry = save(&store, "one", None, "Memory 0").unwrap();
        for index in 1..MAX_MEMORIES {
            save(&store, "one", None, &format!("Memory {index}")).unwrap();
        }
        assert_eq!(
            save(&store, "one", None, "Limit reached").unwrap_err(),
            "A channel can have up to 32 memories."
        );
        let updated = save(&store, "one", entry["id"].as_str(), "Changed").unwrap();
        assert_eq!(updated["id"], entry["id"]);
        assert_eq!(updated["createdAt"], entry["createdAt"]);
        assert!(updated["updatedAt"].as_str() > entry["updatedAt"].as_str());
        assert_eq!(remove(&store, "one", None).unwrap(), MAX_MEMORIES as usize);
        assert_eq!(list(&store, "one").unwrap(), json!([]));
    }
}
