//! The desktop can manage Windows child processes left by its own provider turns.
// coverage-partial: background-processes:list — processos deixados pelo Claude e ACP neste OpenRust; faltam retomada após reinício, outros runtimes e servidores remotos.
// coverage-partial: background-processes:stop — encerra um grupo local identificado de Claude ou ACP; faltam outros runtimes e servidores remotos.

use serde_json::Value;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use self::windows::{Job, Tracking, spawn};

pub(crate) fn handle(
    channel: &str,
    scope: &Value,
    agent_exists: impl Fn(&str) -> bool,
) -> Option<Result<Value, String>> {
    let stop = match channel {
        "background-processes:list" => false,
        "background-processes:stop" => true,
        _ => return None,
    };
    Some(dispatch(scope, stop, agent_exists))
}

fn dispatch(
    scope: &Value,
    stop: bool,
    agent_exists: impl Fn(&str) -> bool,
) -> Result<Value, String> {
    if scope["serverId"].as_str() != Some(crate::ob::LOCAL_SERVER) {
        return Err("Background processes are only available on the local server.".into());
    }
    if stop {
        let id = scope["payload"]
            .as_str()
            .filter(|id| !crate::js::trim(id).is_empty() && crate::js::len(id) <= 128)
            .ok_or("Invalid background process ID.")?;
        #[cfg(windows)]
        windows::stop(id)?;
        #[cfg(not(windows))]
        let _ = id;
        return Ok(Value::Null);
    }
    #[cfg(windows)]
    return Ok(windows::list(agent_exists));
    #[cfg(not(windows))]
    {
        let _ = agent_exists;
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requires_local_scope_and_valid_stop_payload() {
        for channel in ["background-processes:list", "background-processes:stop"] {
            for invalid in [
                Value::Null,
                json!("local"),
                json!({ "serverId": "other", "payload": "1:2" }),
                json!({ "serverId": false, "payload": "1:2" }),
            ] {
                assert!(handle(channel, &invalid, |_| false).unwrap().is_err());
            }
        }
        for payload in [Value::Null, json!(" "), json!("x".repeat(129)), json!(1)] {
            assert!(
                handle(
                    "background-processes:stop",
                    &json!({ "serverId": crate::ob::LOCAL_SERVER, "payload": payload }),
                    |_| false,
                )
                .unwrap()
                .is_err()
            );
        }
        assert_eq!(
            handle(
                "background-processes:stop",
                &json!({ "serverId": crate::ob::LOCAL_SERVER, "payload": "stale-id" }),
                |_| false,
            ),
            Some(Ok(Value::Null))
        );
    }
}
