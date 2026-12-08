//! Local workflow routes, with a DPAPI-protected signing secret per trigger.

use crate::{ipc::Backend, ob::Ob, store::Store, workflow_graph, workflow_webhook_http as http};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const PORT_SETTING: &str = "workflow-webhook-loopback-port";
const ROUTES_LIMIT: i64 = 64;
const MISSING: &str = "This step is not a webhook trigger. Save the workflow, then try again.";
const UNAVAILABLE: &str = "OpenRust could not start the local workflow webhook receiver.";
const ROTATION_FAILED: &str = "OpenRust could not save the workflow signing secret.";

#[derive(Default)]
pub(crate) struct LocalWebhooks {
    listener: Mutex<Option<http::Listener>>,
    routes: Arc<Mutex<()>>,
}

pub(crate) struct Event {
    pub id: String,
    pub kind: String,
    pub occurred_at: String,
    pub received_at: String,
    pub data: Value,
}

impl LocalWebhooks {
    pub(crate) fn restore(ob: &Arc<Ob>) -> Self {
        let service = Self::default();
        if cfg!(windows)
            && ob.store.setting(PORT_SETTING).is_some()
            && ob
                .store
                .db()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_trigger_webhooks)",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(false)
        {
            let _ = service.ensure_receiver(ob);
        }
        service
    }

    fn ensure_receiver(&self, ob: &Arc<Ob>) -> Result<u16, String> {
        let weak = Arc::downgrade(ob);
        self.listen(&ob.store, move |workflow_id, node_id, event| {
            weak.upgrade().map_or(503, |ob| {
                crate::workflow_runs::receive_local_webhook(&ob, workflow_id, node_id, event)
            })
        })
    }

    fn listen(
        &self,
        store: &Arc<Store>,
        receive: impl Fn(&str, &str, Event) -> u16 + Send + Sync + 'static,
    ) -> Result<u16, String> {
        let mut existing = self
            .listener
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(listener) = existing.as_ref() {
            return Ok(listener.port);
        }
        let port = store
            .setting(PORT_SETTING)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let receive = Arc::new(receive);
        let start = |port| {
            let routes = self.routes.clone();
            let db = store.clone();
            let receive = receive.clone();
            http::listen(port, move |input| {
                let _gate = routes.lock().unwrap_or_else(|error| error.into_inner());
                validate(&db, input, &*receive)
            })
        };
        let listener = match start(port) {
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && port != 0 => start(0),
            result => result,
        }
        .map_err(|_| UNAVAILABLE)?;
        let port = listener.port;
        {
            let mut db = store.db();
            let tx = db.transaction().map_err(|_| UNAVAILABLE)?;
            Store::set_setting_in(&tx, PORT_SETTING, &port.to_string()).map_err(|_| UNAVAILABLE)?;
            tx.execute(
                "UPDATE workflow_trigger_webhooks SET url = ?1 || route_id",
                [url_prefix(port)],
            )
            .map_err(|_| UNAVAILABLE)?;
            tx.commit().map_err(|_| UNAVAILABLE)?;
        }
        *existing = Some(listener);
        Ok(port)
    }

    fn rotate(
        &self,
        store: &Store,
        workflow: &str,
        node: &str,
        port: u16,
    ) -> Result<String, String> {
        if !cfg!(windows) {
            return Err(
                "Protected storage for workflow webhook secrets is unavailable on this platform."
                    .into(),
            );
        }
        let _gate = self
            .routes
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| ROTATION_FAILED)?;
        let (known, count): (bool, i64) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_trigger_webhooks WHERE workflow_id = ?1 AND node_id = ?2),
                    (SELECT COUNT(*) FROM workflow_trigger_webhooks)",
            [workflow, node], |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(|_| ROTATION_FAILED)?;
        if !known && count >= ROUTES_LIMIT {
            return Err(format!(
                "A host can have at most {ROUTES_LIMIT} webhook routines."
            ));
        }
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| ROTATION_FAILED)?;
        let secret = format!("whsec_{}", STANDARD.encode(bytes));
        let cipher = crate::secret::protect(&secret).ok_or(ROTATION_FAILED)?;
        let route = uuid::Uuid::new_v4().to_string();
        let url = format!("{}{route}", url_prefix(port));
        let now = crate::ob::iso(crate::store::now_ms());
        let changed = tx.execute(
            "INSERT INTO workflow_trigger_webhooks(workflow_id, node_id, route_id, secret_ciphertext, url, created_at, updated_at)
             SELECT workflow_id, node_id, ?3, ?4, ?5, ?6, ?6 FROM workflow_triggers
             WHERE workflow_id = ?1 AND node_id = ?2 AND kind = 'webhook'
             ON CONFLICT(workflow_id, node_id) DO UPDATE SET secret_ciphertext = excluded.secret_ciphertext,
                 updated_at = excluded.updated_at",
            params![workflow, node, route, cipher, url, now],
        ).map_err(|_| ROTATION_FAILED)?;
        if changed == 0 {
            return Err(MISSING.into());
        }
        tx.commit().map_err(|_| ROTATION_FAILED)?;
        Ok(secret)
    }
}

fn url_prefix(port: u16) -> String {
    format!("http://127.0.0.1:{port}{}", http::ROUTE_PATH)
}

fn is_trigger(store: &Store, workflow: &str, node: &str) -> Result<bool, String> {
    store.db().query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_triggers WHERE workflow_id = ?1 AND node_id = ?2 AND kind = 'webhook')",
        [workflow, node], |row| row.get(0),
    ).map_err(|_| ROTATION_FAILED.into())
}

fn validate(
    store: &Store,
    input: http::Delivery,
    receive: &impl Fn(&str, &str, Event) -> u16,
) -> u16 {
    let route = store
        .db()
        .query_row(
            "SELECT h.workflow_id, h.node_id, h.secret_ciphertext FROM workflow_trigger_webhooks h
         JOIN workflow_triggers t ON t.workflow_id = h.workflow_id AND t.node_id = h.node_id
         WHERE h.route_id = ?1 AND t.kind = 'webhook'",
            [&input.route],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional();
    let (workflow, node, cipher) = match route {
        Ok(Some(route)) => route,
        Ok(None) => return 404,
        Err(_) => return 503,
    };
    let Some(secret) = crate::secret::unprotect(&cipher)
        .filter(|value| value.starts_with("whsec_") && value.len() == 50)
    else {
        return 503;
    };
    let now = crate::store::now_ms();
    if !http::authentic(&secret, &input, now.div_euclid(1000).max(0) as u64) {
        return 401;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&input.body) else {
        return 400;
    };
    let Some(kind) = body["type"]
        .as_str()
        .filter(|kind| !kind.is_empty() && crate::js::len(kind) <= 256)
    else {
        return 400;
    };
    if body.to_string().contains(secret.as_str()) {
        return 400;
    }
    let received_at = crate::ob::iso(now);
    let occurred_at = match body.get("occurredAt") {
        None => received_at.clone(),
        Some(value) => {
            let Some(at) = value
                .as_str()
                .filter(|at| crate::schedule::parse_instant(at).is_some())
            else {
                return 400;
            };
            at.to_owned()
        }
    };
    receive(
        &workflow,
        &node,
        Event {
            id: input.id,
            kind: kind.to_owned(),
            occurred_at,
            received_at,
            data: body["data"].clone(),
        },
    )
}

pub(crate) fn handle(
    backend: &Backend,
    channel: &str,
    input: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    // coverage-partial: workflows:rotate-webhook-secret — receptor local em loopback no Windows; faltam relay e assinaturas Standard Webhooks
    if channel != "workflows:rotate-webhook-secret" {
        return None;
    }
    Some((|| {
        if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
            return Err("This workflow is only available on the local server.".into());
        }
        if !cfg!(windows) {
            return Err(
                "Protected storage for workflow webhook secrets is unavailable on this platform."
                    .into(),
            );
        }
        let (Some(workflow), Some(node)) = (input["workflowId"].as_str(), input["nodeId"].as_str())
        else {
            return Err("Invalid workflow trigger.".into());
        };
        if !workflow_graph::is_identifier(input.get("workflowId"))
            || !workflow_graph::is_identifier(input.get("nodeId"))
        {
            return Err("Invalid workflow trigger.".into());
        }
        if !is_trigger(&backend.store, workflow, node)? {
            return Err(MISSING.into());
        }
        let port = backend.webhooks.ensure_receiver(&backend.ob)?;
        let secret = backend
            .webhooks
            .rotate(&backend.store, workflow, node, port)?;
        backend
            .ob
            .event(json!({"type": "workflows-changed", "workflowId": workflow}));
        Ok(json!({"secret": secret}))
    })())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn send(port: u16, route: &str, key: &str, body: Vec<u8>, offset: i64) -> u16 {
        let input = http::Delivery {
            route: route.to_owned(),
            id: "fixture-1".into(),
            timestamp: (crate::store::now_ms().div_euclid(1000) + offset).to_string(),
            signature: String::new(),
            body,
        };
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream,
            "POST {}{} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nx-openbot-delivery-id: {}\r\nx-openbot-timestamp: {}\r\nx-openbot-signature: {}\r\n\r\n",
            http::ROUTE_PATH, route, input.body.len(), input.id, input.timestamp, http::sign(key, &input),
        ).unwrap();
        stream.write_all(&input.body).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn workflow_webhook_rotation_rejects_old_signatures_over_loopback() {
        let store = Arc::new(Store::memory());
        let now = crate::ob::iso(crate::store::now_ms());
        store.db().execute(
            "INSERT INTO workflows(workflow_id,title,created_at,updated_at) VALUES('workflow-fixture','Fixture',?1,?1)",
            [&now],
        ).unwrap();
        store.db().execute(
            "INSERT INTO workflow_nodes(workflow_id,node_id,position,kind,x,y,fields_json)
             VALUES('workflow-fixture','trigger-fixture',0,'trigger',0,0,'{\"trigger\":\"webhook\"}')",
            [],
        ).unwrap();
        store.db().execute(
            "INSERT INTO workflow_triggers(workflow_id,node_id,kind,updated_at) VALUES('workflow-fixture','trigger-fixture','webhook',?1)",
            [&now],
        ).unwrap();
        let local = LocalWebhooks::default();
        let accepted = Arc::new(AtomicUsize::new(0));
        let received = accepted.clone();
        let port = local
            .listen(&store, move |workflow, node, event| {
                if workflow == "workflow-fixture"
                    && node == "trigger-fixture"
                    && event.kind == "fixture.created"
                {
                    received.fetch_add(1, Ordering::SeqCst);
                    202
                } else {
                    400
                }
            })
            .unwrap();
        let snapshot = || {
            store.db().query_row(
                "SELECT route_id, secret_ciphertext, url FROM workflow_trigger_webhooks WHERE workflow_id='workflow-fixture' AND node_id='trigger-fixture'",
                [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
            ).unwrap()
        };
        let first = local
            .rotate(&store, "workflow-fixture", "trigger-fixture", port)
            .unwrap();
        let (route, cipher, url) = snapshot();
        let body = || br#"{"type":"fixture.created","data":{"value":7}}"#.to_vec();
        assert!(cipher != first && cipher != STANDARD.encode(&first));
        assert!(crate::secret::unprotect(&cipher).is_some_and(|key| key == first));
        assert_eq!(send(port, &route, &first, body(), 0), 202);

        let next = local
            .rotate(&store, "workflow-fixture", "trigger-fixture", port)
            .unwrap();
        let (same_route, next_cipher, same_url) = snapshot();
        assert!(first != next && cipher != next_cipher);
        assert_eq!((same_route, same_url), (route.clone(), url));
        assert_eq!(send(port, &route, &first, body(), 0), 401);
        assert_eq!(send(port, &route, &next, body(), -600), 401);
        let reflected = json!({"type": "fixture.created", "data": {"value": next}})
            .to_string()
            .into_bytes();
        assert_eq!(send(port, &route, &next, reflected, 0), 400);
        assert_eq!(send(port, &route, &next, body(), 0), 202);
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
    }
}
