//! The local Vault's desktop IPC. The complete record is encrypted before writing to SQLite.

mod csv;
mod record;
mod totp;

use crate::ipc::Backend;
use crate::store::Store;
use record::Record;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::sync::Mutex;

const KEY: &str = "vault:encrypted-record:v1";
const CHANGED: &str = "vault:changed";
const UNAVAILABLE: &str = "The Vault's protected storage is unavailable.";
const UNREADABLE: &str = "The Vault could not be opened.";
const WRITE_FAILED: &str = "The Vault could not save its changes.";
const NOT_LOCAL: &str = "The Vault is only available on the local server.";

#[derive(Default)]
pub(crate) struct Vault {
    mutations: Mutex<()>,
}

enum Action {
    List,
    Save,
    Delete,
    Reveal,
    Copy,
    Import,
    Reset,
    Codes,
}

impl Action {
    fn from_channel(channel: &str) -> Option<(Self, bool)> {
        // These host endpoints additionally require the authenticated remote-host transport.
        // coverage-partial: vault:host-list — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-save — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-delete — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-reveal — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-copy — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-import-csv — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-reset — cofre local no Windows; falta o transporte remoto.
        // coverage-partial: vault:host-codes — cofre local no Windows; falta o transporte remoto.
        Some(match channel {
            "vault:list" => (Self::List, false),
            "vault:host-list" => (Self::List, true),
            "vault:save" => (Self::Save, false),
            "vault:host-save" => (Self::Save, true),
            "vault:delete" => (Self::Delete, false),
            "vault:host-delete" => (Self::Delete, true),
            "vault:reveal" => (Self::Reveal, false),
            "vault:host-reveal" => (Self::Reveal, true),
            "vault:copy" => (Self::Copy, false),
            "vault:host-copy" => (Self::Copy, true),
            "vault:import-csv" => (Self::Import, false),
            "vault:host-import-csv" => (Self::Import, true),
            "vault:reset" => (Self::Reset, false),
            "vault:host-reset" => (Self::Reset, true),
            "vault:codes" => (Self::Codes, false),
            "vault:host-codes" => (Self::Codes, true),
            _ => return None,
        })
    }
}

fn status(value: &str) -> Value {
    json!({ "status": value, "items": [], "agentScope": true })
}

fn load(conn: &Connection) -> Result<Record, &'static str> {
    let stored = Store::setting_in(conn, KEY).map_err(|_| UNREADABLE)?;
    let Some(stored) = stored else {
        return Ok(Record::default());
    };
    let decrypted = crate::secret::unprotect(&stored).ok_or(UNREADABLE)?;
    serde_json::from_str(&decrypted).map_err(|_| UNREADABLE)
}

fn change<T>(
    store: &Store,
    change: impl FnOnce(&mut Record) -> Result<(T, bool), &'static str>,
) -> Result<(T, Value), &'static str> {
    let mut conn = store.db();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| WRITE_FAILED)?;
    let mut record = load(&tx)?;
    let (result, changed) = change(&mut record)?;
    if changed {
        let encoded = serde_json::to_string(&record).map_err(|_| WRITE_FAILED)?;
        let encrypted = crate::secret::protect(&encoded).ok_or(UNAVAILABLE)?;
        Store::set_setting_in(&tx, KEY, &encrypted).map_err(|_| WRITE_FAILED)?;
    }
    tx.commit().map_err(|_| WRITE_FAILED)?;
    Ok((result, record.state()))
}

fn reset(store: &Store) -> Result<Value, &'static str> {
    store
        .db()
        .execute("DELETE FROM settings WHERE key = ?1", [KEY])
        .map_err(|_| WRITE_FAILED)?;
    Ok(Record::default().state())
}

pub(crate) fn owns_channel(channel: &str) -> bool {
    channel.starts_with("vault:")
}

fn require_scope(host: bool, server: Option<&Value>) -> Result<(), &'static str> {
    if (host && server.and_then(Value::as_str) != Some("local")) || (!host && server.is_some()) {
        return Err(NOT_LOCAL);
    }
    Ok(())
}

impl Vault {
    pub(crate) fn handle(
        &self,
        backend: &Backend,
        channel: &str,
        input: &Value,
        server: Option<&Value>,
    ) -> Option<Result<Value, String>> {
        let (action, host) = Action::from_channel(channel)?;
        Some(
            self.run(backend, action, host, input, server)
                .map_err(str::to_owned),
        )
    }

    fn run(
        &self,
        backend: &Backend,
        action: Action,
        host: bool,
        input: &Value,
        server: Option<&Value>,
    ) -> Result<Value, &'static str> {
        require_scope(host, server)?;
        // The non-Windows compatibility encoder in secret.rs is base64, so never persist a Vault with it.
        if !cfg!(windows) {
            return match action {
                Action::List | Action::Reset => Ok(status("unavailable")),
                Action::Codes => Ok(json!({ "codes": [] })),
                _ => Err(UNAVAILABLE),
            };
        }
        let store = &backend.store;
        match action {
            Action::List => {
                return Ok(load(&store.db())
                    .map_or_else(|_| status("unreadable"), |record| record.state()));
            }
            Action::Codes => {
                let now = crate::store::now_ms().max(0) as u64;
                let record = load(&store.db()).unwrap_or_default();
                let codes: Vec<_> = record
                    .logins
                    .iter()
                    .filter_map(|login| {
                        totp::code(&login.item.id, login.two_step_key.as_deref()?, now)
                    })
                    .collect();
                return Ok(json!({ "codes": codes }));
            }
            Action::Reveal | Action::Copy => {
                let record = load(&store.db())?;
                let value = record.reveal(input)?;
                if matches!(action, Action::Copy) {
                    copy(backend, value)?;
                    return Ok(Value::Null);
                }
                return Ok(json!(value));
            }
            _ => {}
        }
        let source = if matches!(action, Action::Import) {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Choose a password CSV")
                .add_filter("CSV", &["csv"]);
            if let Some(window) = backend
                .app
                .get()
                .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
            {
                dialog = dialog.set_parent(&window);
            }
            let Some(path) = dialog.pick_file() else {
                return Ok(Value::Null);
            };
            Some(csv::read(&path)?)
        } else {
            None
        };
        let _serial = self
            .mutations
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let state = match action {
            Action::Save => {
                change(store, |record| {
                    record.save(input)?;
                    Ok(((), true))
                })?
                .1
            }
            Action::Delete => {
                change(store, |record| {
                    record.delete(record::id(input)?)?;
                    Ok(((), true))
                })?
                .1
            }
            Action::Reset => reset(store)?,
            Action::Import => {
                let ((imported, skipped), state) = change(store, |record| {
                    let counts = csv::import(source.as_deref().unwrap_or_default(), record)?;
                    Ok((counts, counts.0 != 0))
                })?;
                if imported > 0 {
                    backend.ob.emit_channel(CHANGED, state.clone());
                }
                return Ok(json!({ "imported": imported, "skipped": skipped, "state": state }));
            }
            _ => unreachable!(),
        };
        backend.ob.emit_channel(CHANGED, state.clone());
        Ok(state)
    }
}

#[cfg(windows)]
fn copy(backend: &Backend, value: &str) -> Result<(), &'static str> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};

    const FAILED: &str = "The Vault could not copy to the clipboard.";
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: HWND) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, memory: HANDLE) -> HANDLE;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> HGLOBAL;
        fn GlobalLock(memory: HGLOBAL) -> *mut c_void;
        fn GlobalUnlock(memory: HGLOBAL) -> i32;
    }
    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            // SAFETY: This guard exists only on the thread that successfully opened the clipboard.
            unsafe {
                CloseClipboard();
            }
        }
    }
    struct Allocation(HGLOBAL);
    impl Drop for Allocation {
        fn drop(&mut self) {
            // SAFETY: A non-null handle is still owned by this process.
            if !self.0.is_null() {
                unsafe {
                    GlobalFree(self.0);
                }
            }
        }
    }
    let owner = backend
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
        .and_then(|window| window.hwnd().ok())
        .ok_or(FAILED)?;
    let text: Vec<u16> = value.encode_utf16().chain([0]).collect();
    // SAFETY: The allocation is sized for the UTF-16 text plus terminator. Windows owns the
    // handle only after a successful SetClipboardData call.
    unsafe {
        let mut memory = Allocation(GlobalAlloc(
            GMEM_MOVEABLE,
            std::mem::size_of_val(text.as_slice()),
        ));
        if memory.0.is_null() {
            return Err(FAILED);
        }
        let destination = GlobalLock(memory.0).cast::<u16>();
        if destination.is_null() {
            return Err(FAILED);
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), destination, text.len());
        GlobalUnlock(memory.0);
        if OpenClipboard(owner.0.cast()) == 0 {
            return Err(FAILED);
        }
        let _clipboard = Clipboard;
        if EmptyClipboard() == 0 || SetClipboardData(CF_UNICODETEXT, memory.0).is_null() {
            return Err(FAILED);
        }
        memory.0 = std::ptr::null_mut();
    }
    Ok(())
}

#[cfg(not(windows))]
fn copy(_: &Backend, _: &str) -> Result<(), &'static str> {
    Err(UNAVAILABLE)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn summaries_hide_secrets_after_reopen_and_reset_recovers_a_corrupt_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let store = Store::open(&path).unwrap();
        let login = json!({
            "kind": "login", "id": null, "website": "example.test", "username": "fixture",
            "notes": "", "password": "fake-fixture-only", "agents": ["agent-fixture"]
        });
        let (_, state) = change(&store, |record| {
            record.save(&login)?;
            Ok(((), true))
        })
        .unwrap();
        let item = &state["items"][0];
        assert_eq!(item["hasPassword"], true);
        assert_eq!(item["agents"], json!(["agent-fixture"]));
        assert!(item.get("password").is_none());
        let encrypted = store.setting(KEY).unwrap();
        assert!(!encrypted.contains("fake-fixture-only"));
        drop(store);
        let store = Store::open(&path).unwrap();
        let request = json!({ "id": item["id"], "field": "password" });
        assert_eq!(
            load(&store.db()).unwrap().reveal(&request).unwrap(),
            "fake-fixture-only"
        );
        store.set_setting(KEY, "invalid-fixture-record");
        assert!(load(&store.db()).is_err());
        assert!(change::<()>(&store, |_| Ok(((), true))).is_err());
        assert_eq!(reset(&store).unwrap()["items"], json!([]));
        assert!(store.setting(KEY).is_none());
    }

    #[test]
    fn duplicate_logins_keep_ids_and_csv_retry_does_not_duplicate_them() {
        let mut record = Record::default();
        let mut input = json!({
            "kind": "login", "id": null, "website": "https://example.test", "username": "fixture",
            "notes": "saved note", "password": "fake-fixture-only"
        });
        record.save(&input).unwrap();
        let first_id = record.state()["items"][0]["id"].clone();
        input["website"] = json!("https://www.example.test/sign-in");
        input["password"] = json!("next-fake-fixture");
        input["notes"] = json!("");
        record.save(&input).unwrap();
        let state = record.state();
        assert_eq!(state["items"].as_array().unwrap().len(), 1);
        assert_eq!(state["items"][0]["id"], first_id);
        assert_eq!(state["items"][0]["notes"], "saved note");
        let data = "login_uri,login_username,login_password,login_totp,type\r\nhttps://example.test,fixture,next-fake-fixture,GEZDGNBVGY3TQOJQ,login\r\nhttps://other.test,test,\"a, b\",,login\r\nignored,other,irrelevant,,note";
        assert_eq!(csv::import(data, &mut record).unwrap(), (2, 1));
        assert_eq!(csv::import(data, &mut record).unwrap(), (0, 3));
        assert_eq!(record.state()["items"][0]["hasTwoStep"], true);
    }

    #[test]
    fn local_scope_cannot_resolve_a_remote_vault_and_contacts_unlink_from_cards() {
        assert!(require_scope(true, Some(&json!("local"))).is_ok());
        assert!(require_scope(true, Some(&json!("remote"))).is_err());
        assert!(require_scope(true, None).is_err());
        assert!(require_scope(false, Some(&json!("local"))).is_err());
        let mut record = Record::default();
        record
            .save(&json!({
                "kind": "contact", "id": null, "label": "", "fullName": "Fixture", "address": "",
                "address2": "", "city": "", "region": "", "postalCode": "", "country": "",
                "phone": "", "email": ""
            }))
            .unwrap();
        let contact = record.state()["items"][0]["id"].clone();
        record.save(&json!({
            "kind": "card", "id": null, "label": "Fixture", "nameOnCard": "Fixture",
            "expMonth": 1, "expYear": 2030, "billingContactId": contact, "number": "4111111111111111",
            "securityCode": null
        })).unwrap();
        assert_eq!(record.state()["items"][0]["last4"], "1111");
        record.delete(contact.as_str().unwrap()).unwrap();
        assert!(record.state()["items"][0]["billingContactId"].is_null());
    }
}
