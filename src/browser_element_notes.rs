//! In-memory annotations belong to the tab, which owns its browser session lease.

use super::{Tab, after_callback, can_pick_elements, emit, find, text_property};
use serde::Serialize;
use serde_json::{Value, json};
use std::rc::Rc;
use url::Url;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2DevToolsProtocolEventReceiver},
};
use windows_core::{HSTRING, w};
use wry::WebViewExtWindows;

const PICKER: &str = include_str!("../ui/browser-element-picker.js");
const NOTE_LIMIT: usize = 20;
const INVALID: &str = "Invalid browser element notes.";
const WORLD_NAME: &str = "openrust-element-notes";
const UNAVAILABLE: &str = "Browser note picker is unavailable.";

pub(super) enum Change {
    Start(Value),
    Stop,
    Remove(String),
    Open(String),
}

#[derive(Default)]
pub(super) struct State {
    queue: Vec<Note>,
    labels: Option<Value>,
    picking: bool,
    generation: u64,
    opening: bool,
    world: Option<World>,
    context: Option<Context>,
    pending_world: Option<PendingWorld>,
    context_receiver: Option<ICoreWebView2DevToolsProtocolEventReceiver>,
    pending_note: Option<String>,
}

#[derive(Clone)]
struct World {
    unique_id: String,
    generation: u64,
}

struct Context {
    id: i64,
    frame: String,
    unique_id: String,
}

struct PendingWorld {
    id: i64,
    frame: String,
    url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    id: String,
    text: String,
    url: String,
    label: String,
    selector: String,
    html: String,
    element_text: String,
    source: String,
}

impl State {
    pub(super) fn snapshot(&self) -> Option<Value> {
        self.labels
            .as_ref()
            .map(|_| json!({"picking": self.picking, "notes": self.queue}))
    }

    fn invalidate_world(&mut self) -> Option<World> {
        self.generation = self.generation.wrapping_add(1);
        self.opening = false;
        self.pending_world = None;
        self.world.take()
    }

    fn stop(&mut self) -> Option<World> {
        self.picking = false;
        self.pending_note = None;
        self.invalidate_world()
    }

    fn take(&mut self) -> (Vec<Note>, Option<World>) {
        (std::mem::take(&mut self.queue), self.stop())
    }

    fn remove(&mut self, id: &str) -> bool {
        let count = self.queue.len();
        self.queue.retain(|note| note.id != id);
        count != self.queue.len()
    }

    fn save(&mut self, note: Note) -> bool {
        if let Some(existing) = self.queue.iter_mut().find(|entry| entry.id == note.id) {
            *existing = note;
        } else if self.queue.len() < NOTE_LIMIT {
            self.queue.push(note);
        } else {
            return false;
        }
        true
    }

    fn pins(&self, url: &str) -> Vec<Value> {
        self.queue.iter().enumerate().filter(|(_, note)| note.url == url)
            .map(|(index, note)| json!({"id": note.id, "number": index + 1, "text": note.text, "selector": note.selector}))
            .collect()
    }

    fn accepts(&self, generation: u64) -> bool {
        self.picking && self.generation == generation
    }
}

pub(super) fn parse_change(value: &Value) -> Result<(String, Change), String> {
    let tab = identifier(&value["tabId"])?;
    let change = match value["kind"].as_str() {
        Some("start") => {
            let mut labels = serde_json::Map::new();
            for key in [
                "placeholder",
                "add",
                "save",
                "remove",
                "close",
                "parent",
                "openNote",
            ] {
                let label = value["labels"][key]
                    .as_str()
                    .filter(|label| crate::js::len(label) <= 120)
                    .ok_or(INVALID)?;
                labels.insert(key.into(), Value::String(label.into()));
            }
            Change::Start(Value::Object(labels))
        }
        Some("stop") => Change::Stop,
        Some("remove") => Change::Remove(identifier(&value["noteId"])?),
        Some("open") => Change::Open(identifier(&value["noteId"])?),
        _ => return Err(INVALID.into()),
    };
    Ok((tab, change))
}

fn identifier(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .filter(|value| !value.is_empty() && crate::js::len(value) <= 128)
        .map(str::to_owned)
        .ok_or_else(|| INVALID.into())
}

fn note_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
    })
}

fn decode_note(value: &Value, url: &str) -> Option<Note> {
    let text = crate::js::trim(value["text"].as_str()?);
    if text.is_empty() || !value["selector"].is_string() {
        return None;
    }
    let field = |key: &str, max| crate::js::slice(value[key].as_str().unwrap_or(""), max);
    Some(Note {
        id: note_id(&value["id"])?.to_owned(),
        text: crate::js::slice(text, 2000),
        url: url.to_owned(),
        label: field("label", 200),
        selector: field("selector", 1000),
        html: field("html", 1000),
        element_text: field("elementText", 500),
        source: field("source", 500),
    })
}

fn page_url(mut url: Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    Some(crate::js::slice(url.as_str(), 2048))
}

pub(super) fn change(tab: &Rc<Tab>, change: Change) -> Result<Value, String> {
    if matches!(change, Change::Start(_) | Change::Open(_)) && !can_pick_elements(tab) {
        return Err("The browser note picker requires the active browser panel.".into());
    }
    match change {
        Change::Start(labels) => {
            tab.ensure_view()?;
            if !context_available(tab) {
                return Err(UNAVAILABLE.into());
            }
            tab.wake();
            let world = {
                let mut state = tab.notes.borrow_mut();
                let world = state.invalidate_world();
                state.labels = Some(labels);
                state.picking = true;
                state.pending_note = None;
                world
            };
            stop_world(tab, world);
            emit(&tab.ob);
            if let Err(error) = launch(tab) {
                stop(tab);
                return Err(error);
            }
        }
        Change::Stop => stop(tab),
        Change::Remove(id) => {
            let changed = tab.notes.borrow_mut().remove(&id);
            if changed {
                emit(&tab.ob);
                refresh_pins(tab);
            }
        }
        Change::Open(id) => {
            let Some(url) = page_url(tab.url()) else {
                return Ok(Value::Null);
            };
            let world = {
                let mut state = tab.notes.borrow_mut();
                if state.labels.is_none()
                    || !state
                        .queue
                        .iter()
                        .any(|note| note.id == id && note.url == url)
                {
                    return Ok(Value::Null);
                }
                if state.world.is_none() {
                    state.picking = true;
                    state.pending_note = Some(id.clone());
                }
                state.world.clone()
            };
            if let Some(world) = world {
                open_note(tab, world, &id);
            } else {
                emit(&tab.ob);
                if let Err(error) = tab.ensure_view().and_then(|()| {
                    tab.wake();
                    launch(tab)
                }) {
                    stop(tab);
                    return Err(error);
                }
            }
        }
    }
    Ok(Value::Null)
}

pub(super) fn take(tab: &Rc<Tab>) -> Value {
    let (notes, world) = tab.notes.borrow_mut().take();
    stop_world(tab, world);
    emit(&tab.ob);
    json!(notes)
}

pub(super) fn stop(tab: &Rc<Tab>) {
    if !tab.notes.borrow().picking {
        return;
    }
    let world = tab.notes.borrow_mut().stop();
    stop_world(tab, world);
    emit(&tab.ob);
}

fn stop_world(tab: &Rc<Tab>, world: Option<World>) {
    if let Some(world) = world {
        let _ = evaluate(
            tab,
            world,
            "globalThis.__openbotPicker?.stop()",
            false,
            |_, _| {},
        );
    }
}

fn open_note(tab: &Rc<Tab>, world: World, id: &str) {
    let expression = format!("globalThis.__openbotPicker?.open({})", json!(id));
    let _ = evaluate(tab, world, &expression, false, |_, _| {});
}

fn refresh_pins(tab: &Rc<Tab>) {
    let Some(world) = tab.notes.borrow().world.clone() else {
        return;
    };
    let Some(url) = page_url(tab.url()) else {
        return;
    };
    let pins = tab.notes.borrow().pins(&url);
    let expression = format!("globalThis.__openbotPicker?.setPins({})", json!(pins));
    let _ = evaluate(tab, world, &expression, false, |_, _| {});
}

pub(super) fn document_changed(tab: &Rc<Tab>, new_document: bool) {
    if new_document {
        let mut state = tab.notes.borrow_mut();
        state.pending_note = None;
        state.context = None;
        state.invalidate_world();
    } else if tab.notes.borrow().world.is_some() {
        let id = tab.id.clone();
        after_callback(&tab.app, move || {
            if let Ok(tab) = find(&id) {
                refresh_pins(&tab);
            }
        });
    }
}

pub(super) fn view_discarded(tab: &Rc<Tab>) {
    document_changed(tab, true);
    tab.notes.borrow_mut().context_receiver = None;
}

pub(super) fn document_loaded(tab: &Rc<Tab>) {
    if !tab.notes.borrow().picking {
        return;
    }
    let id = tab.id.clone();
    after_callback(&tab.app, move || {
        if let Ok(tab) = find(&id)
            && launch(&tab).is_err()
        {
            stop(&tab);
        }
    });
}

fn launch(tab: &Rc<Tab>) -> Result<(), String> {
    let navigating = {
        let page = tab.page.borrow();
        !page.loading.is_empty() || page.current.is_some()
    };
    if tab.pending_restore.get() || navigating {
        return Ok(());
    }
    let generation = {
        let mut state = tab.notes.borrow_mut();
        if !state.picking || state.opening || state.world.is_some() {
            return Ok(());
        }
        if state.context_receiver.is_none() {
            return Err(UNAVAILABLE.into());
        }
        state.opening = true;
        state.generation
    };
    command(tab, "Runtime.enable", json!({}), move |tab, result| {
        if !is_current(&tab, generation) {
            return;
        }
        let started = result.and_then(|_| find_frame(&tab, generation));
        if started.is_err() {
            stop(&tab);
        }
    })
}

fn find_frame(tab: &Rc<Tab>, generation: u64) -> Result<(), String> {
    command(tab, "Page.getFrameTree", json!({}), move |tab, result| {
        if !is_current(&tab, generation) {
            return;
        }
        let result = result.and_then(|result| create_world(&tab, generation, result));
        if result.is_err() {
            stop(&tab);
        }
    })
}

fn create_world(tab: &Rc<Tab>, generation: u64, result: Value) -> Result<(), String> {
    let frame = &result["frameTree"]["frame"];
    let frame_id = frame["id"]
        .as_str()
        .ok_or("Browser note frame is unavailable.")?
        .to_owned();
    let url = frame["url"]
        .as_str()
        .and_then(|value| Url::parse(value).ok())
        .and_then(page_url)
        .ok_or("Browser note page is unavailable.")?;
    if page_url(tab.url()).as_ref() != Some(&url) {
        return Err("Browser note page changed.".into());
    }
    command(
        tab,
        "Page.createIsolatedWorld",
        json!({"frameId": frame_id, "worldName": WORLD_NAME}),
        move |tab, result| {
            if !is_current(&tab, generation) {
                return;
            }
            let result = result.and_then(|result| {
                let id = result["executionContextId"]
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or(UNAVAILABLE)?;
                tab.notes.borrow_mut().pending_world = Some(PendingWorld {
                    id,
                    frame: frame_id,
                    url,
                });
                install_if_ready(&tab)
            });
            if result.is_err() {
                stop(&tab);
            }
        },
    )
}

pub(super) fn bind_context_events(tab: &Rc<Tab>, view: &ICoreWebView2) {
    let weak = Rc::downgrade(tab);
    let registration = unsafe {
        view.GetDevToolsProtocolEventReceiver(w!("Runtime.executionContextCreated"))
            .and_then(|receiver| {
                let callback =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let (Some(tab), Some(args)) = (weak.upgrade(), args) {
                            let response = text_property(|value| args.ParameterObjectAsJson(value));
                            if let Ok(value) = serde_json::from_str::<Value>(&response) {
                                note_context(&tab, &value["context"]);
                                super::teach::context_created(&tab, &value["context"]);
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0;
                receiver.add_DevToolsProtocolEventReceived(&callback, &mut token)?;
                Ok(receiver)
            })
    };
    tab.notes.borrow_mut().context_receiver = registration.ok();
}

pub(super) fn context_available(tab: &Tab) -> bool {
    tab.notes.borrow().context_receiver.is_some()
}

fn note_context(tab: &Rc<Tab>, value: &Value) {
    if value["name"] != WORLD_NAME || value["auxData"]["isDefault"] != false {
        return;
    }
    let (Some(id), Some(unique), Some(frame)) = (
        value["id"].as_i64(),
        value["uniqueId"].as_str(),
        value["auxData"]["frameId"].as_str(),
    ) else {
        return;
    };
    let pending = {
        let mut state = tab.notes.borrow_mut();
        state.context = Some(Context {
            id,
            unique_id: unique.to_owned(),
            frame: frame.to_owned(),
        });
        state.pending_world.is_some()
    };
    if pending {
        let id = tab.id.clone();
        after_callback(&tab.app, move || {
            if let Ok(tab) = find(&id)
                && install_if_ready(&tab).is_err()
            {
                stop(&tab);
            }
        });
    }
}

fn install_if_ready(tab: &Rc<Tab>) -> Result<(), String> {
    let (world, pending) = {
        let mut state = tab.notes.borrow_mut();
        let (Some(context), Some(pending)) = (&state.context, &state.pending_world) else {
            return Ok(());
        };
        if context.id != pending.id || context.frame != pending.frame {
            return Ok(());
        }
        let world = World {
            unique_id: context.unique_id.clone(),
            generation: state.generation,
        };
        (
            world,
            state
                .pending_world
                .take()
                .expect("matched browser note context"),
        )
    };
    if page_url(tab.url()).as_deref() != Some(pending.url.as_str()) {
        return Err("Browser note page changed.".into());
    }
    let generation = world.generation;
    let expression = {
        let state = tab.notes.borrow();
        let labels = state.labels.as_ref().ok_or(INVALID)?;
        let pins = json!(state.pins(&pending.url));
        format!(
            "(() => {{ globalThis.__openbotPicker?.stop(); globalThis.__openrustPickerGeneration = {generation}; return ({PICKER})({labels}, {pins}); }})()"
        )
    };
    tab.notes.borrow_mut().world = Some(world.clone());
    evaluate_raw(
        tab,
        world.clone(),
        &expression,
        false,
        move |tab, result| {
            if !is_current(&tab, generation) {
                stop_world(&tab, Some(world));
                return;
            }
            if result.ok() != Some(Value::Bool(true)) {
                stop(&tab);
                return;
            }
            let pending = {
                let mut state = tab.notes.borrow_mut();
                state.opening = false;
                state.pending_note.take()
            };
            if let Some(id) = pending {
                open_note(&tab, world.clone(), &id);
            }
            poll(&tab, world);
        },
    )
}

fn is_current(tab: &Tab, generation: u64) -> bool {
    can_pick_elements(tab) && tab.notes.borrow().accepts(generation)
}

fn poll(tab: &Rc<Tab>, world: World) {
    if !is_current(tab, world.generation) {
        return;
    }
    let expression =
        "globalThis.__openbotPicker?.next().then(events => ({ events, url: location.href }))";
    let result = evaluate(tab, world.clone(), expression, true, move |tab, result| {
        if !is_current(&tab, world.generation) {
            return;
        }
        let Some(batch) = result.ok().filter(|value| value["events"].is_array()) else {
            stop(&tab);
            return;
        };
        apply(&tab, &batch);
        poll(&tab, world);
    });
    if result.is_err() {
        stop(tab);
    }
}

fn apply(tab: &Rc<Tab>, batch: &Value) {
    let Some(url) = batch["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .and_then(page_url)
    else {
        return;
    };
    if page_url(tab.url()).as_ref() != Some(&url) {
        return;
    }
    let mut changed = false;
    let mut stopped = false;
    if let Some(events) = batch["events"].as_array() {
        let mut state = tab.notes.borrow_mut();
        for event in events.iter().take(100) {
            match event["kind"].as_str() {
                Some("save") => {
                    if let Some(note) = decode_note(&event["note"], &url) {
                        changed |= state.save(note);
                    }
                }
                Some("remove") => {
                    if let Some(id) = note_id(&event["id"]) {
                        changed |= state.remove(id);
                    }
                }
                Some("stop") => stopped = true,
                _ => {}
            }
        }
    }
    if stopped {
        stop(tab);
    } else if changed {
        emit(&tab.ob);
        refresh_pins(tab);
    }
}

fn evaluate(
    tab: &Rc<Tab>,
    world: World,
    expression: &str,
    await_promise: bool,
    callback: impl FnOnce(Rc<Tab>, Result<Value, String>) + Send + 'static,
) -> Result<(), String> {
    let expression = format!(
        "globalThis.__openrustPickerGeneration === {} ? ({expression}) : undefined",
        world.generation
    );
    evaluate_raw(tab, world, &expression, await_promise, callback)
}

fn evaluate_raw(
    tab: &Rc<Tab>,
    world: World,
    expression: &str,
    await_promise: bool,
    callback: impl FnOnce(Rc<Tab>, Result<Value, String>) + Send + 'static,
) -> Result<(), String> {
    command(
        tab,
        "Runtime.evaluate",
        json!({
            // The numeric context id can be reused after a cross-process navigation.
            "expression": expression, "uniqueContextId": world.unique_id, "returnByValue": true, "awaitPromise": await_promise,
        }),
        move |tab, result| {
            let result = result.and_then(|value| {
                if value.get("exceptionDetails").is_some() {
                    return Err("Browser note picker is unavailable.".into());
                }
                Ok(value["result"]["value"].clone())
            });
            callback(tab, result);
        },
    )
}

pub(super) fn command(
    tab: &Rc<Tab>,
    method: &'static str,
    args: Value,
    complete: impl FnOnce(Rc<Tab>, Result<Value, String>) + Send + 'static,
) -> Result<(), String> {
    let view = tab
        .view
        .borrow()
        .clone()
        .ok_or("Browser note view is unavailable.")?;
    let id = tab.id.clone();
    let app = tab.app.clone();
    let receiver =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, response| {
            let decoded = result.map_err(|error| error.to_string()).and_then(|()| {
                serde_json::from_str(&response)
                    .map_err(|_| "Invalid browser note response.".to_owned())
            });
            after_callback(&app, move || {
                if let Ok(tab) = find(&id) {
                    complete(tab, decoded);
                }
            });
            Ok(())
        }));
    unsafe {
        view.webview().CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(args.to_string()),
            &receiver,
        )
    }
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "http://127.0.0.1/fixture";

    fn note(id: impl AsRef<str>, text: &str, page: &str) -> Note {
        decode_note(
            &json!({"id": id.as_ref(), "text": text, "selector": "#fixture"}),
            page,
        )
        .unwrap()
    }

    #[test]
    fn take_consumes_only_its_tab_and_rejects_in_flight_picker_results() {
        let mut first = State {
            picking: true,
            ..State::default()
        };
        let mut second = State::default();
        first.save(note("same-id", "first tab", PAGE));
        second.save(note("same-id", "second tab", PAGE));
        let generation = first.generation;
        assert!(first.accepts(generation));
        let (taken, _) = first.take();
        assert_eq!(taken[0].text, "first tab");
        assert!(!first.accepts(generation));
        assert!(first.take().0.is_empty());
        assert_eq!(second.take().0[0].text, "second tab");
    }

    #[test]
    fn stop_keeps_the_queue_and_pins_are_specific_to_their_page() {
        let mut state = State {
            picking: true,
            ..State::default()
        };
        state.save(note("first", "first page", PAGE));
        state.save(note("second", "second page", "http://127.0.0.1/second"));
        state.stop();
        assert!(!state.picking);
        assert_eq!(state.pins(PAGE)[0]["id"], "first");
        assert_eq!(state.pins("http://127.0.0.1/second")[0]["number"], 2);
        assert!(state.remove("second"));
        assert!(!state.remove("second"));
        assert_eq!(state.take().0.len(), 1);
    }

    #[test]
    fn replaces_a_note_without_moving_it_and_caps_new_notes() {
        let mut state = State::default();
        for number in 0..NOTE_LIMIT {
            assert!(state.save(note(format!("note-{number}"), "original", PAGE)));
        }
        assert!(!state.save(note("overflow", "too many", PAGE)));
        assert!(state.save(note("note-1", "edited", PAGE)));
        assert_eq!(state.queue.len(), NOTE_LIMIT);
        assert_eq!(state.queue[1].text, "edited");
    }

    #[test]
    fn validates_picker_inputs_and_bounds_untrusted_note_fields() {
        assert!(parse_change(&json!({"tabId":"fixture", "kind":"start", "labels":{}})).is_err());
        assert!(parse_change(&json!({"tabId":"fixture", "kind":"open", "noteId":""})).is_err());
        assert!(parse_change(&json!({"tabId":"fixture", "kind":"save"})).is_err());
        assert!(matches!(
            parse_change(&json!({"tabId":"fixture","kind":"stop"})).unwrap(),
            (_, Change::Stop)
        ));
        let note = note("fixture", &"x".repeat(2500), PAGE);
        assert_eq!(crate::js::len(&note.text), 2000);
        assert!(
            decode_note(
                &json!({"id":"not valid", "text":"fixture", "selector":"p"}),
                PAGE
            )
            .is_none()
        );
    }
}
