use super::{database_error, discord_get, snowflake};
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const ADMINISTRATOR: u128 = 1 << 3;
const VIEW_AND_SEND: u128 = (1 << 10) | (1 << 11);

pub(super) fn options(store: &Store, api: &str) -> Result<Value, String> {
    let configured = {
        let db = store.db();
        let mut query = db.prepare(
            "SELECT w.workspace_id, w.name, w.bot_user_id, w.credential
             FROM messaging_discord_workspaces w LEFT JOIN messaging_discord_controls c USING(workspace_id)
             WHERE w.credential IS NOT NULL AND COALESCE(c.enabled, 1) = 1
             ORDER BY w.created_at, w.workspace_id LIMIT 32",
        ).map_err(database_error)?;
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(database_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database_error)?
    };
    let choices = configured
        .into_iter()
        .filter_map(|(guild, name, bot, credential)| {
            if !snowflake(&guild) || !snowflake(&bot) {
                return None;
            }
            let token = crate::secret::unprotect(&credential)?;
            let places = fetch(api, &guild, &bot, &token);
            let places_failed = places.is_none();
            Some(json!({
                "connectionId": guild, "platform": "discord", "connectionName": name,
                "places": places.unwrap_or_default(), "placesFailed": places_failed,
            }))
        })
        .collect::<Vec<_>>();
    Ok(Value::Array(choices))
}

fn bits(value: &Value) -> Option<u128> {
    value.as_str()?.parse().ok()
}

pub(super) fn fetch(api: &str, guild: &str, bot: &str, token: &str) -> Option<Vec<Value>> {
    let root = format!("/guilds/{guild}");
    let roles = discord_get(api, &format!("{root}/roles"), token)?;
    let member = discord_get(api, &format!("{root}/members/{bot}"), token)?;
    let channels = discord_get(api, &format!("{root}/channels"), token)?;
    let roles: HashMap<_, _> = roles
        .as_array()?
        .iter()
        .map(|role| Some((role["id"].as_str()?, bits(&role["permissions"])?)))
        .collect::<Option<_>>()?;
    let member_roles: HashSet<_> = member["roles"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let mut base = *roles.get(guild)?;
    for role in &member_roles {
        base |= roles.get(role).copied().unwrap_or(0);
    }
    let mut places = Vec::new();
    for channel in channels.as_array()? {
        if !matches!(channel["type"].as_u64(), Some(0 | 5))
            || channel["guild_id"].as_str().is_some_and(|id| id != guild)
        {
            continue;
        }
        let (Some(id), Some(name)) = (channel["id"].as_str(), channel["name"].as_str()) else {
            continue;
        };
        if snowflake(id)
            && can_post(
                base,
                &channel["permission_overwrites"],
                guild,
                bot,
                &member_roles,
            )?
        {
            places.push(json!({"id": id, "name": format!("#{}", crate::js::slice(name, 255))}));
        }
        if places.len() == 250 {
            break;
        }
    }
    Some(places)
}

fn can_post(
    base: u128,
    overwrites: &Value,
    guild: &str,
    bot: &str,
    roles: &HashSet<&str>,
) -> Option<bool> {
    if base & ADMINISTRATOR != 0 {
        return Some(true);
    }
    // Discord applies @everyone, aggregate roles, then the member overwrite in that order.
    let overwrites = if overwrites.is_null() {
        &[][..]
    } else {
        overwrites.as_array()?.as_slice()
    };
    let mut patches = [(0, 0); 3];
    for row in overwrites {
        let id = row["id"].as_str()?;
        let index = match row["type"].as_u64() {
            Some(0) if id == guild => 0,
            Some(0) if roles.contains(id) => 1,
            Some(1) if id == bot => 2,
            _ => continue,
        };
        patches[index].0 |= bits(&row["deny"])?;
        patches[index].1 |= bits(&row["allow"])?;
    }
    let effective = patches
        .into_iter()
        .fold(base, |current, (deny, allow)| (current & !deny) | allow);
    Some(effective & VIEW_AND_SEND == VIEW_AND_SEND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_permissions_apply_everyone_role_then_member() {
        let roles = HashSet::from(["71", "72"]);
        let role_overwrites = json!([
            {"id": "42", "type": 0, "deny": "1024", "allow": "0"},
            {"id": "71", "type": 0, "deny": "2048", "allow": "1024"},
            {"id": "72", "type": 0, "deny": "0", "allow": "2048"}
        ]);
        assert_eq!(
            can_post(VIEW_AND_SEND, &role_overwrites, "42", "31", &roles),
            Some(true)
        );
        let mut blocked = role_overwrites;
        blocked
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "31", "type": 1, "deny": "1024", "allow": "0"}));
        assert_eq!(
            can_post(VIEW_AND_SEND, &blocked, "42", "31", &roles),
            Some(false)
        );
        assert_eq!(
            can_post(ADMINISTRATOR, &blocked, "42", "31", &roles),
            Some(true)
        );
    }
}
