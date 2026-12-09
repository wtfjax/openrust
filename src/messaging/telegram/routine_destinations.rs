use super::link::valid_id;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

pub(in crate::messaging) const CONNECTION_PREFIX: &str = "telegram:";
const ACTIVE_CHATS: &str = "SELECT workspace_id, bot_user_id, name FROM messaging_telegram_chats
     WHERE enabled = 1 AND disconnected = 0 AND bot_user_id IS NOT NULL
     AND NOT EXISTS (SELECT 1 FROM messaging_telegram_relay_chats WHERE chat_id = workspace_id)";

struct Chat {
    id: String,
    bot: String,
    name: String,
}

impl Chat {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let id: String = row.get(0)?;
        let name: String = row.get(2)?;
        let name = if crate::js::trim(&name).is_empty() {
            id.clone()
        } else {
            crate::js::slice(&name, 256)
        };
        Ok(Self {
            id,
            bot: row.get(1)?,
            name,
        })
    }

    fn connection_id(&self) -> String {
        // The renderer treats connection IDs as opaque. Include the bot so a choice made
        // before relinking cannot be silently saved for the replacement bot.
        format!("{CONNECTION_PREFIX}{}:{}", self.id, self.bot)
    }

    fn destination(&self) -> Value {
        json!({
            "connectionId": self.connection_id(), "platform": super::KIND,
            "connectionName": self.name, "placeId": self.id, "placeName": self.name,
        })
    }
}

fn valid_chat_id(chat: &str) -> bool {
    valid_id(chat.strip_prefix('-').unwrap_or(chat))
}

pub(in crate::messaging) fn enabled(
    db: &Connection,
    chat: &str,
    bot: &str,
) -> rusqlite::Result<Option<bool>> {
    if !valid_chat_id(chat) || !valid_id(bot) {
        return Ok(None);
    }
    db.query_row(
        "SELECT enabled FROM messaging_telegram_chats c
         WHERE c.workspace_id = ?1 AND c.bot_user_id = ?2 AND c.disconnected = 0
           AND NOT EXISTS (SELECT 1 FROM messaging_telegram_relay_chats r WHERE r.chat_id = c.workspace_id)",
        params![chat, bot],
        |row| row.get(0),
    ).optional()
}

pub(in crate::messaging) fn options(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(&format!("{ACTIVE_CHATS} ORDER BY created_at, workspace_id"))?;
    let mut rows = stmt.query([])?;
    let mut options = Vec::new();
    while let Some(row) = rows.next()? {
        let chat = Chat::read(row)?;
        if valid_chat_id(&chat.id) && valid_id(&chat.bot) {
            options.push(json!({
                "connectionId": chat.connection_id(), "platform": super::KIND,
                "connectionName": chat.name, "places": [{"id": chat.id, "name": chat.name}],
                "placesFailed": false,
            }));
        }
    }
    Ok(options)
}

pub(in crate::messaging) fn chosen(
    db: &Connection,
    routine: &str,
) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT chat_id, bot_id, chat_name FROM messaging_telegram_routine_destinations WHERE routine_id = ?",
        [routine],
        Chat::read,
    )
    .optional()
    .map(|chat| chat.map(|chat| chat.destination()))
}

pub(in crate::messaging) fn save(
    db: &Connection,
    routine: &str,
    connection: &str,
    place: &str,
) -> rusqlite::Result<Option<Value>> {
    let Some((chat, bot)) = connection
        .strip_prefix(CONNECTION_PREFIX)
        .and_then(|id| id.split_once(':'))
    else {
        return Ok(None);
    };
    if chat != place || !valid_chat_id(chat) || !valid_id(bot) {
        return Ok(None);
    }
    let Some(chat) = db
        .query_row(
            &format!("{ACTIVE_CHATS} AND workspace_id = ?1 AND bot_user_id = ?2"),
            params![chat, bot],
            Chat::read,
        )
        .optional()?
    else {
        return Ok(None);
    };
    db.execute(
        "INSERT INTO messaging_telegram_routine_destinations (routine_id, chat_id, bot_id, chat_name)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(routine_id) DO UPDATE SET
            chat_id = excluded.chat_id, bot_id = excluded.bot_id, chat_name = excluded.chat_name",
        params![routine, chat.id, chat.bot, chat.name],
    )?;
    Ok(Some(chat.destination()))
}

pub(in crate::messaging) fn clear(db: &Connection, routine: &str) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM messaging_telegram_routine_destinations WHERE routine_id = ?",
        [routine],
    )?;
    Ok(())
}
