//! The local browser runs in native WebView2 child views, outside Tauri's IPC and protocols.

#[path = "browser_dock.rs"]
mod dock;
#[path = "browser_element_notes.rs"]
mod element_notes;
#[path = "browser_permissions.rs"]
mod permissions;
#[path = "browser_pip.rs"]
mod pip;
#[path = "browser_teach.rs"]
mod teach;
#[path = "browser_window.rs"]
mod window;

use crate::{
    browser_profiles::{self, BrowserDataChange, BrowserSession, BrowserSessionLease},
    ipc::Backend,
    ob::Ob,
    store::Store,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tauri::{AppHandle, Emitter, EventTarget, Manager};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    ClearBrowsingDataCompletedHandler, CoTaskMemPWSTR, DocumentTitleChangedEventHandler,
    DownloadStartingEventHandler, FocusChangedEventHandler, HistoryChangedEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, SourceChangedEventHandler, WindowCloseRequestedEventHandler,
};
use windows_core::{BOOL, HSTRING, Interface, PWSTR, w};
use wry::{WebContext, WebView, WebViewBuilder, WebViewExtWindows};

const DISPLAY_EVENT: &str = "browser:display-state-event";
const TAB_NOT_FOUND: &str = "Browser tab not found.";
const URL_PROTOCOL: &str = "Only HTTP(S) browser URLs are allowed.";
const TAB_LIMIT: usize = 25;
const INITIAL_VIEWPORT: (i32, i32) = (1200, 800);
const PREVIEW_WIDTH: u32 = 960;
const PREVIEW_HEIGHT: u32 = 600;
const PREVIEW_MAX_DATA_URL: usize = 2_000_000;
const CAPTURE_MAX_BASE64: usize = 24 * 1024 * 1024;
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(8);
const PREVIEW_CHANGED: &str = "The browser page changed during the preview. Try again.";
const BROWSER_COORDINATE_MAX: f64 = 100_000.0;
const BROWSER_DIMENSION_MAX: f64 = 16_384.0;
const STATE_KEY: &str = "browser-tabs";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

struct Reply {
    id: u64,
    sender: mpsc::Sender<Result<Value, String>>,
}

impl Reply {
    fn send(self, response: Result<Value, String>) {
        let _ = self.sender.send(response);
    }
}

thread_local! {
    // Wry and WebView2 controllers must stay on the Windows UI thread.
    static BROWSER: RefCell<Browser> = RefCell::new(Browser::default());
}

#[derive(Default)]
struct Browser {
    tabs: Vec<Rc<Tab>>,
    active: Option<String>,
    visible: bool,
    bounds: Option<Bounds>,
    clearing: HashMap<u64, PendingClear>,
}

struct Tab {
    id: String,
    initial_url: RefCell<Url>,
    thread: Option<String>,
    agent: Option<String>,
    view: RefCell<Option<Rc<WebView>>>,
    session: BrowserSessionLease,
    ob: Arc<Ob>,
    app: AppHandle,
    page: RefCell<Page>,
    notes: RefCell<element_notes::State>,
    permission: RefCell<Option<permissions::Pending>>,
    teach: RefCell<teach::State>,
    size: Cell<(i32, i32)>,
    visible: Cell<bool>,
    focused: Cell<bool>,
    focus_on_visible: Cell<bool>,
    host: Cell<NativeHost>,
    pending_restore: Cell<bool>,
    creating_view: Cell<bool>,
    closed: Cell<bool>,
}

struct PendingClear {
    view: WebView,
    change: BrowserDataChange,
    reply: Reply,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredTab {
    id: String,
    url: String,
    owner_thread_id: Option<String>,
    #[serde(alias = "ownerBotId")]
    owner_agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
}

#[derive(Default)]
struct Page {
    loading: HashSet<u64>,
    current: Option<Navigation>,
    queued: VecDeque<(Action, Reply)>,
    generation: u64,
    preview: Option<PreviewCapture>,
}

struct Navigation {
    id: Option<u64>,
    action: Action,
    reply: Reply,
}

struct PreviewCapture {
    generation: u64,
    retry: bool,
    reply: Reply,
}

#[derive(Clone)]
enum Action {
    Open,
    Load(Url),
    Back,
    Forward,
    Reload,
    Preview { retry: bool },
}

enum Request {
    Open {
        url: Url,
        thread: Option<String>,
        agent: Option<String>,
        focus: bool,
    },
    Activate(String),
    Navigate(String, Action),
    Stop(String),
    Close(String),
    Preview(String),
    List,
    Profiles,
    ChangeData {
        payload: Value,
        delete: bool,
    },
    Display,
    ChangeElementNotes(String, element_notes::Change),
    TakeElementNotes(String),
    AnswerPermission(permissions::Answer),
    TeachStart(String),
    TeachStop(String, bool),
    Pip(pip::Request),
    Dock(dock::Request),
    Window(window::Request),
    Visible {
        visible: bool,
        bounds: Option<Bounds>,
        target: ViewTarget,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum ViewTarget {
    Main,
    Auxiliary,
}

#[derive(Clone, Copy, PartialEq)]
enum NativeHost {
    Main,
    Detached,
    Pip,
}

impl NativeHost {
    fn active() -> Self {
        if pip::is_open() {
            Self::Pip
        } else if window::is_open() {
            Self::Detached
        } else {
            Self::Main
        }
    }

    fn bounds(self) -> Option<Bounds> {
        match self {
            Self::Main => BROWSER.with_borrow(|browser| {
                browser
                    .bounds
                    .filter(|bounds| browser.visible && bounds.has_area())
            }),
            Self::Detached => window::surface(),
            Self::Pip => pip::surface(),
        }
    }

    fn hwnd(self, app: &AppHandle) -> Result<isize, String> {
        match self {
            Self::Main => main_hwnd(app),
            Self::Detached => window::hwnd(),
            Self::Pip => pip::hwnd(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Bounds {
    fn parse(value: &Value) -> Result<Self, String> {
        if !value.is_object() {
            return Err("Invalid browser bounds.".into());
        }
        let number = |field| {
            value[field]
                .as_f64()
                .filter(|value| value.is_finite())
                .ok_or_else(|| format!("Invalid browser bound: {field}."))
        };
        Ok(Self {
            x: number("x")?.floor().clamp(0.0, BROWSER_COORDINATE_MAX),
            y: number("y")?.floor().clamp(0.0, BROWSER_COORDINATE_MAX),
            width: number("width")?.ceil().clamp(0.0, BROWSER_DIMENSION_MAX),
            height: number("height")?.ceil().clamp(0.0, BROWSER_DIMENSION_MAX),
        })
    }

    fn has_area(self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }
}

pub(crate) fn is_auxiliary_renderer(renderer: &str) -> bool {
    window::is_renderer_label(renderer)
        || dock::is_renderer_label(renderer)
        || pip::is_renderer_label(renderer)
}

pub fn handle(
    backend: &Backend,
    channel: &str,
    payload: &Value,
    server: Option<&Value>,
    renderer: &str,
) -> Option<Result<Value, String>> {
    let request = if dock::is_renderer_label(renderer) {
        dock::parse(channel, payload, true).map(|request| request.map(Request::Dock))
    } else if pip::is_renderer_label(renderer) {
        dock::preference_request(channel)
            .map(|request| Ok(Request::Dock(request)))
            .or_else(|| parse(channel, payload))
    } else {
        parse(channel, payload)
    }?;
    Some((|| {
        let request = request?;
        let timeout = match &request {
            Request::Preview(_) => PREVIEW_TIMEOUT,
            _ => Duration::from_secs(60),
        };
        if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
            return Err("This browser is only available on the local server.".into());
        }
        let app = backend
            .app
            .get()
            .ok_or("Browser window is unavailable.")?
            .clone();
        let ob = backend.ob.clone();
        let (sender, result) = mpsc::channel();
        let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        let reply = Reply { id, sender };
        let handle = app.clone();
        let renderer = renderer.to_owned();
        app.clone()
            .run_on_main_thread(move || dispatch(app, ob, request, reply, &renderer))
            .map_err(|error| error.to_string())?;
        match result.recv_timeout(timeout) {
            Ok(value) => value,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = handle.run_on_main_thread(move || expire(id));
                Err("Browser operation timed out.".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("Browser window is unavailable.".into())
            }
        }
    })())
}

fn required<'a>(value: &'a Value, field: &str, max: usize) -> Result<&'a str, String> {
    let input = value
        .as_str()
        .filter(|text| !crate::js::trim(text).is_empty());
    let input = input.ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(input) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(input)
}

fn web_url(input: &str, require_protocol: bool) -> Result<Url, String> {
    let has_http_prefix = input
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || input
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
    if require_protocol && !has_http_prefix {
        return Err(URL_PROTOCOL.into());
    }
    let input = crate::js::trim(input);
    let has_scheme = input.split_once(':').is_some_and(|(scheme, _)| {
        scheme
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
    });
    let normalized = if has_scheme {
        Url::parse(input)
    } else {
        Url::parse(&format!("https://{input}"))
    };
    let url = normalized.map_err(|_| "Invalid URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(URL_PROTOCOL.into());
    }
    Ok(url)
}

fn parse(channel: &str, payload: &Value) -> Option<Result<Request, String>> {
    let id = |value| required(value, "tabId", 128).map(str::to_owned);
    Some(match channel {
        "browser:open" => (|| {
            let object = payload.as_object().ok_or("Invalid browser open request.")?;
            let focus = match object.get("focus") {
                Some(value) => value.as_bool().ok_or("Invalid browser focus request.")?,
                None => false,
            };
            let url = required(&payload["url"], "url", 8192)?;
            let owner = |field| match &payload[field] {
                Value::Null => Ok(None),
                value => required(value, field, 128).map(|id| Some(id.to_owned())),
            };
            let thread = owner("ownerThreadId")?;
            let agent = owner("ownerAgentId")?;
            Ok(Request::Open {
                url: web_url(url, false)?,
                thread,
                agent,
                focus,
            })
        })(),
        "browser:navigate" => (|| {
            let object = payload
                .as_object()
                .ok_or("Invalid browser navigation request.")?;
            let action = match (object.get("direction"), object.get("url")) {
                (None, Some(url)) => Action::Load(web_url(required(url, "url", 8192)?, true)?),
                (Some(direction), None) if direction == "back" => Action::Back,
                (Some(direction), None) if direction == "forward" => Action::Forward,
                _ => return Err("Invalid browser navigation request.".into()),
            };
            Ok(Request::Navigate(id(&payload["tabId"])?, action))
        })(),
        "browser:activate" => id(payload).map(Request::Activate),
        "browser:reload" => id(payload).map(|id| Request::Navigate(id, Action::Reload)),
        "browser:stop" => id(payload).map(Request::Stop),
        "browser:close" => id(payload).map(Request::Close),
        "browser:capture-preview" => id(payload).map(Request::Preview),
        "browser:list-tabs" => Ok(Request::List),
        "agent:admin:list-browser-tab-profiles" => Ok(Request::Profiles),
        "agent:admin:clear-browser-data" => Ok(Request::ChangeData {
            payload: payload.clone(),
            delete: false,
        }),
        "agent:admin:delete-browser-profile" => Ok(Request::ChangeData {
            payload: payload.clone(),
            delete: true,
        }),
        "browser:get-display-state" => Ok(Request::Display),
        // coverage-partial: browser:teach-start — observação manual da página principal do WebView2; frames e controle por agente pendentes
        "browser:teach-start" => id(payload).map(Request::TeachStart),
        // coverage-partial: browser:teach-stop — exporta os passos locais de navegação e os papéis de controles clicados; nomes dos alvos e frames pendentes
        "browser:teach-stop" => {
            teach::parse_stop(payload).map(|(id, save)| Request::TeachStop(id, save))
        }
        "browser:element-notes-change" => element_notes::parse_change(payload)
            .map(|(tab, change)| Request::ChangeElementNotes(tab, change)),
        "browser:element-notes-take" => id(payload).map(Request::TakeElementNotes),
        // coverage-partial: browser:answer-permission — geolocalização pontual na aba ativa da janela principal; permitir sempre, coordenadas remotas e bloqueios legados pendentes
        "browser:answer-permission" => {
            permissions::Answer::parse(payload).map(Request::AnswerPermission)
        }
        "browser:set-visible" => (|| {
            let visible = payload["visible"]
                .as_bool()
                .ok_or("Invalid browser visibility request.")?;
            let bounds = payload.get("bounds").map(Bounds::parse).transpose()?;
            let target = match payload.get("target").map(Value::as_str) {
                None | Some(Some("main")) => ViewTarget::Main,
                Some(Some("picture-in-picture")) => ViewTarget::Auxiliary,
                _ => return Err("Invalid browser view target.".into()),
            };
            Ok(Request::Visible {
                visible,
                bounds,
                target,
            })
        })(),
        _ => {
            return window::parse(channel, payload)
                .map(|request| request.map(Request::Window))
                .or_else(|| pip::parse(channel, payload).map(|request| request.map(Request::Pip)))
                .or_else(|| {
                    dock::parse(channel, payload, false).map(|request| request.map(Request::Dock))
                });
        }
    })
}

fn dispatch(app: AppHandle, ob: Arc<Ob>, request: Request, reply: Reply, renderer: &str) {
    let authorized = match &request {
        Request::Pip(request) => request.authorized(renderer),
        Request::Dock(request) => request.authorized(renderer),
        Request::Window(request) => request.authorized(renderer),
        Request::Display => renderer == "main" || pip::owns(renderer),
        Request::Visible {
            visible,
            target: ViewTarget::Auxiliary,
            ..
        } => window::owns(renderer) || pip::owns(renderer) || (!visible && renderer == "main"),
        _ => renderer == "main",
    };
    if !authorized {
        return reply.send(Err("Browser IPC is unavailable in this window.".into()));
    }
    let result = match request {
        Request::Pip(request) => pip::dispatch(&app, request),
        Request::Dock(request) => dock::dispatch(&app, &ob, request),
        Request::Window(request) => window::dispatch(&app, request),
        Request::Open {
            url,
            thread,
            agent,
            focus,
        } => match open(app, ob, url, thread, agent, focus) {
            Ok(tab) => return tab.enqueue(Action::Open, reply),
            Err(error) => Err(error),
        },
        Request::Navigate(id, action) => match find(&id).and_then(|tab| {
            tab.ensure_view()?;
            if matches!(&action, Action::Load(_)) {
                tab.pending_restore.set(false);
            } else {
                tab.wake();
            }
            Ok(tab)
        }) {
            Ok(tab) => return tab.enqueue(action, reply),
            Err(error) => Err(error),
        },
        Request::Preview(id) => match find(&id)
            .map_err(|_| format!("Unknown browser tab: {id}"))
            .and_then(|tab| {
                tab.ensure_view()?;
                tab.wake();
                Ok(tab)
            }) {
            Ok(tab) => return tab.enqueue(Action::Preview { retry: true }, reply),
            Err(error) => Err(error),
        },
        Request::Activate(id) => find(&id).and_then(|_| {
            permissions::cancel_for_tab_switch(&id);
            BROWSER.with_borrow_mut(|browser| browser.active = Some(id));
            let saved = persist(&ob);
            let synced = sync_view();
            emit(&ob);
            saved?;
            synced?;
            Ok(Value::Null)
        }),
        Request::Stop(id) => find(&id).and_then(|tab| tab.stop()).map(|()| Value::Null),
        Request::Close(id) => close(&ob, &id).map(|()| Value::Null),
        Request::List => Ok(display()["tabs"].take()),
        Request::Profiles => Ok(BROWSER.with_borrow(|browser| {
            json!(
                browser
                    .tabs
                    .iter()
                    .filter_map(|tab| {
                        crate::browser_profiles::tab_profile(&ob, &tab.id, &tab.session.0)
                    })
                    .collect::<Vec<_>>()
            )
        })),
        Request::ChangeData { payload, delete } => {
            return clear_data(app, ob, &payload, delete, reply);
        }
        Request::Display if pip::owns(renderer) => Ok(display_for_auxiliary(display())),
        Request::Display => Ok(display()),
        Request::ChangeElementNotes(id, change) => find(&id).and_then(|tab| {
            if tab.teach.borrow().active()
                && matches!(
                    change,
                    element_notes::Change::Start(_) | element_notes::Change::Open(_)
                )
            {
                return Err(
                    "The browser note picker is unavailable while recording a lesson.".into(),
                );
            }
            element_notes::change(&tab, change)
        }),
        Request::TakeElementNotes(id) => find(&id).map(|tab| element_notes::take(&tab)),
        Request::AnswerPermission(answer) => permissions::answer(answer).map(|()| Value::Null),
        Request::TeachStart(id) => find(&id)
            .and_then(|tab| teach::start(&tab))
            .map(|()| Value::Null),
        Request::TeachStop(id, save) => {
            Ok(find(&id).map_or_else(|_| json!([]), |tab| teach::finish(&tab, save)))
        }
        Request::Visible {
            visible,
            bounds,
            target: ViewTarget::Auxiliary,
        } => {
            if renderer == "main" {
                // Older renderers send a hide request for the floating window when leaving PiP.
                Ok(Value::Null)
            } else {
                if pip::owns(renderer) {
                    pip::set_surface(visible, bounds);
                } else {
                    window::set_surface(visible, bounds);
                }
                sync_view().map(|()| Value::Null)
            }
        }
        Request::Visible {
            visible,
            bounds,
            target: ViewTarget::Main,
        } => {
            let (changed, restore_focus) = BROWSER.with_borrow_mut(|browser| {
                let next = bounds.or(browser.bounds);
                let changed = browser.visible != visible || browser.bounds != next;
                let restore_focus = (!visible || !next.is_some_and(Bounds::has_area))
                    && browser.tabs.iter().any(|tab| {
                        tab.visible.get() && tab.focused.get() && tab.host.get() == NativeHost::Main
                    });
                browser.visible = visible;
                browser.bounds = next;
                (changed, restore_focus)
            });
            sync_view().map(|()| {
                if restore_focus {
                    focus_main_renderer(&app);
                }
                if changed {
                    emit(&ob);
                }
                Value::Null
            })
        }
    };
    reply.send(result);
}

fn expire(request_id: u64) {
    let clear = BROWSER.with_borrow_mut(|browser| browser.clearing.remove(&request_id));
    drop(clear);
    let tabs = BROWSER.with_borrow(|browser| browser.tabs.clone());
    for tab in tabs {
        let mut page = tab.page.borrow_mut();
        page.queued.retain(|(_, reply)| reply.id != request_id);
        if page
            .preview
            .as_ref()
            .is_some_and(|capture| capture.reply.id == request_id)
        {
            page.preview = None;
            drop(page);
            tab.hide_preview();
            tab.start_next();
            continue;
        }
        if page
            .current
            .as_ref()
            .is_some_and(|nav| nav.reply.id == request_id)
        {
            drop(page);
            let _ = tab.interrupt(Err("Browser operation timed out.".into()));
        }
    }
}

pub fn close_all() {
    dock::shutdown();
    let browser = BROWSER.take();
    for tab in &browser.tabs {
        permissions::cancel(tab);
    }
    drop(browser);
    window::shutdown();
    pip::shutdown();
}

pub fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() == "main" && matches!(event, tauri::WindowEvent::Resized(_)) {
        permissions::cancel_inactive();
    }
    window::on_event(window, event);
    pip::on_event(window, event);
    dock::on_event(window, event);
}

pub fn main_page_loading(app: &AppHandle) {
    dock::shutdown();
    let tabs = BROWSER.with_borrow_mut(|browser| {
        browser.visible = false;
        browser.bounds = None;
        browser.tabs.clone()
    });
    for tab in tabs {
        permissions::cancel(&tab);
        teach::discard(&tab);
    }
    window::main_page_loading(app);
    pip::main_page_loading(app);
    let _ = sync_view();
}

pub fn main_visibility_changed() {
    permissions::cancel_inactive();
    dock::refresh();
}

pub fn secondary_page_loading(renderer: &str) {
    dock::page_loading(renderer);
    pip::page_loading(renderer);
}

pub fn dock_preference_changed(app: &AppHandle, channel: &str, value: &Value) {
    dock::preference_changed(app, channel, value);
}

pub fn restore(app: &AppHandle, ob: &Arc<Ob>) {
    let Some(state) = ob.store.setting(STATE_KEY).and_then(|state| {
        serde_json::from_str::<Value>(&state)
            .ok()
            .filter(|state| matches!(state["version"].as_u64(), Some(1 | 2)))
    }) else {
        return;
    };
    let Some(stored_tabs) = state["tabs"].as_array() else {
        return;
    };
    let mut ids = HashSet::new();
    let tabs: Vec<_> = stored_tabs
        .iter()
        .filter_map(|value| {
            let saved: StoredTab = serde_json::from_value(value.clone()).ok()?;
            required(&value["id"], "tabId", 128).ok()?;
            required(&value["url"], "url", 8192).ok()?;
            for owner in [&saved.owner_thread_id, &saved.owner_agent_id] {
                if owner.as_ref().is_some_and(|id| crate::js::len(id) > 128) {
                    return None;
                }
            }
            let url = web_url(&saved.url, true).ok()?;
            if !ids.insert(saved.id.clone()) {
                return None;
            }
            let session = browser_profiles::restore_session(
                ob,
                saved.profile.as_deref(),
                saved.agent_session.as_deref(),
            )
            .ok()?;
            Some(Tab::new(
                app.clone(),
                ob.clone(),
                saved,
                url,
                session,
                false,
                true,
            ))
        })
        .collect();
    let active = state["activeTabId"]
        .as_str()
        .filter(|id| tabs.iter().any(|tab| tab.id == *id))
        .map(str::to_owned)
        .or_else(|| tabs.first().map(|tab| tab.id.clone()));
    BROWSER.with_borrow_mut(|browser| {
        browser.tabs = tabs;
        browser.active = active;
    });
}

fn persist(ob: &Ob) -> Result<(), String> {
    let state = BROWSER.with_borrow(|browser| {
        json!({
            "version": 2,
            "activeTabId": browser.active,
            "tabs": browser.tabs.iter().map(|tab| tab.stored()).collect::<Vec<_>>()
        })
    });
    Store::set_setting_in(&ob.store.db(), STATE_KEY, &state.to_string())
        .map_err(|error| format!("Unable to save browser tabs: {error}"))
}

fn after_callback(app: &AppHandle, task: impl FnOnce() + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = app.run_on_main_thread(task);
    });
}

fn find(id: &str) -> Result<Rc<Tab>, String> {
    BROWSER
        .with_borrow(|browser| browser.tabs.iter().find(|tab| tab.id == id).cloned())
        .ok_or_else(|| TAB_NOT_FOUND.into())
}

fn display() -> Value {
    let (tabs, active) =
        BROWSER.with_borrow(|browser| (browser.tabs.clone(), browser.active.clone()));
    json!({"tabs": tabs.iter().map(|tab| tab.public()).collect::<Vec<_>>(), "activeTabId": active})
}

fn emit(ob: &Ob) {
    let state = display();
    if pip::is_open() {
        pip::emit_renderer(DISPLAY_EVENT, &display_for_auxiliary(state.clone()));
    }
    ob.emit_channel(DISPLAY_EVENT, state);
}

fn display_for_auxiliary(mut state: Value) -> Value {
    if let Some(tabs) = state["tabs"].as_array_mut() {
        for tab in tabs.iter_mut().filter_map(Value::as_object_mut) {
            tab.remove("elementNotes");
            tab.remove("permissionRequest");
        }
    }
    state
}

pub fn emit_private_browser_state(app: &AppHandle, channel: &str, state: &Value) -> bool {
    if channel != DISPLAY_EVENT
        || !state["tabs"].as_array().is_some_and(|tabs| {
            tabs.iter().any(|tab| {
                tab.get("elementNotes").is_some() || tab.get("permissionRequest").is_some()
            })
        })
    {
        return false;
    }
    let _ = app.emit_to(
        EventTarget::labeled("main"),
        "openbot-ipc",
        json!({"channel": channel, "value": state}),
    );
    let _ = app.emit_filter(
        "openbot-ipc",
        json!({"channel": channel, "value": display_for_auxiliary(state.clone())}),
        |target| match target {
            EventTarget::AnyLabel { label }
            | EventTarget::Webview { label }
            | EventTarget::WebviewWindow { label }
            | EventTarget::Window { label } => label != "main",
            _ => false,
        },
    );
    true
}

fn focus_main_renderer(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main")
        && window.is_focused().unwrap_or(false)
    {
        let _ = window.with_webview(|webview| unsafe {
            let _ = webview
                .controller()
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        });
    }
}

fn sync_view() -> Result<(), String> {
    for tab in BROWSER.with_borrow(|browser| browser.tabs.clone()) {
        if !can_pick_elements(&tab) {
            element_notes::stop(&tab);
            teach::discard(&tab);
        }
    }
    let result = sync_native_view();
    dock::refresh();
    result
}

fn main_dock_tab() -> Option<String> {
    if NativeHost::active() == NativeHost::Main {
        BROWSER.with_borrow(|browser| browser.active.clone())
    } else {
        None
    }
}

// Used by native window controllers on the UI thread.
pub(crate) fn has_agent_tab(agent: &str, id: &str) -> bool {
    BROWSER.with_borrow(|browser| {
        browser
            .tabs
            .iter()
            .any(|tab| tab.id == id && tab.agent.as_deref() == Some(agent) && !tab.closed.get())
    })
}

fn can_pick_elements(tab: &Tab) -> bool {
    tab.visible.get()
        && tab.host.get() == NativeHost::Main
        && main_dock_tab().as_deref() == Some(tab.id.as_str())
        && NativeHost::Main.bounds().is_some()
}

fn main_page() -> Option<Bounds> {
    if NativeHost::active() != NativeHost::Main {
        return None;
    }
    BROWSER.with_borrow(|browser| {
        browser.bounds.filter(|bounds| {
            browser.visible
                && bounds.has_area()
                && browser.tabs.iter().any(|tab| {
                    Some(&tab.id) == browser.active.as_ref()
                        && tab.visible.get()
                        && tab.host.get() == NativeHost::Main
                })
        })
    })
}

fn sync_native_view() -> Result<(), String> {
    permissions::cancel_inactive();
    let (tabs, active) =
        BROWSER.with_borrow(|browser| (browser.tabs.clone(), browser.active.clone()));
    let host = NativeHost::active();
    let bounds = host.bounds();
    for tab in tabs
        .iter()
        .filter(|tab| Some(&tab.id) != active.as_ref() || bounds.is_none())
    {
        if tab.visible.get() {
            if tab.page.borrow().preview.is_some() {
                tab.park_preview()?;
            } else {
                tab.view()
                    .set_visible(false)
                    .map_err(|error| error.to_string())?;
            }
            tab.visible.set(false);
        }
    }
    if let (Some(active), Some(bounds)) = (active, bounds) {
        let tab = find(&active)?;
        tab.ensure_view()?;
        // Creating a WebView can process another request on the UI thread.
        if NativeHost::active() != host
            || host.bounds() != Some(bounds)
            || !BROWSER.with_borrow(|browser| browser.active.as_ref() == Some(&active))
        {
            return Ok(());
        }
        if host != tab.host.get() {
            tab.reparent(host.hwnd(&tab.app)?, host)?;
        }
        tab.wake();
        use wry::dpi::{LogicalPosition, LogicalSize};
        tab.view()
            .set_bounds(wry::Rect {
                position: LogicalPosition::new(bounds.x, bounds.y).into(),
                size: LogicalSize::new(bounds.width, bounds.height).into(),
            })
            .map_err(|error| error.to_string())?;
        tab.size
            .set((bounds.width.round() as i32, bounds.height.round() as i32));
        if !tab.visible.get() {
            tab.view()
                .set_visible(true)
                .map_err(|error| error.to_string())?;
            tab.visible.set(true);
        }
        if tab.focus_on_visible.replace(false) {
            let _ = tab.view().focus();
        }
        teach::document_loaded(&tab);
    }
    Ok(())
}

fn main_hwnd(app: &AppHandle) -> Result<isize, String> {
    app.get_webview_window("main")
        .ok_or("Browser window is unavailable.")?
        .hwnd()
        .map(|hwnd| hwnd.0 as isize)
        .map_err(|error| error.to_string())
}

fn release_host(app: &AppHandle, host: NativeHost) -> Result<(), String> {
    let tabs = BROWSER.with_borrow(|browser| browser.tabs.clone());
    if !tabs.iter().any(|tab| tab.host.get() == host) {
        return Ok(());
    }
    let parent = main_hwnd(app)?;
    for tab in tabs.iter().filter(|tab| tab.host.get() == host) {
        tab.reparent(parent, NativeHost::Main)?;
    }
    Ok(())
}

fn forget_destroyed_views(host: NativeHost) {
    let tabs = BROWSER.with_borrow(|browser| browser.tabs.clone());
    for tab in tabs.iter().filter(|tab| tab.host.get() == host) {
        let url = tab.url();
        permissions::cancel(tab);
        tab.initial_url.replace(url);
        let page = tab.page.take();
        let error = "The browser window closed.";
        if let Some(current) = page.current {
            current.reply.send(Err(error.into()));
        }
        for (_, reply) in page.queued {
            reply.send(Err(error.into()));
        }
        tab.visible.set(false);
        tab.focused.set(false);
        tab.host.set(NativeHost::Main);
        tab.pending_restore.set(true);
        element_notes::view_discarded(tab);
        teach::discard(tab);
        drop(tab.view.take());
    }
}

fn open(
    app: AppHandle,
    ob: Arc<Ob>,
    url: Url,
    thread: Option<String>,
    agent: Option<String>,
    focus: bool,
) -> Result<Rc<Tab>, String> {
    let session = browser_profiles::browser_session(&ob, agent.as_deref())?;
    check_capacity(thread.as_deref(), agent.as_deref())?;
    let saved = StoredTab {
        id: uuid::Uuid::new_v4().to_string(),
        url: url.to_string(),
        owner_thread_id: thread,
        owner_agent_id: agent,
        agent_session: None,
        profile: None,
    };
    let tab = Tab::new(app, ob, saved, url, session, focus, false);
    tab.ensure_view()
        .map_err(|error| format!("Unable to open {}: {error}", tab.initial_url.borrow()))?;
    // Wry may pump the event loop while creating a controller.
    check_capacity(tab.thread.as_deref(), tab.agent.as_deref())?;
    let previous = BROWSER.with_borrow_mut(|browser| {
        let previous = browser.active.replace(tab.id.clone());
        browser.tabs.push(tab.clone());
        previous
    });
    if let Err(error) = persist(&tab.ob).and_then(|()| sync_view()) {
        remove_tab(&tab.id);
        BROWSER.with_borrow_mut(|browser| {
            if browser.active.as_ref() != previous.as_ref()
                && previous
                    .as_ref()
                    .is_some_and(|id| browser.tabs.iter().any(|tab| &tab.id == id))
            {
                browser.active = previous;
            }
        });
        let _ = persist(&tab.ob);
        let _ = sync_view();
        emit(&tab.ob);
        return Err(error);
    }
    emit(&tab.ob);
    Ok(tab)
}

fn session_directory(session: &BrowserSession) -> Result<(PathBuf, bool), String> {
    let root = crate::paths::root();
    let directory = session.directory();
    let relative = directory
        .strip_prefix(&root)
        .map_err(|_| "Invalid browser session directory.")?;
    let mut current = root;
    for component in relative.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata)
                if metadata.is_dir()
                    && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
            Ok(_) => return Err("Invalid browser session directory.".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((directory, false));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((directory, true))
}

fn create_view(app: &AppHandle, session: &BrowserSession) -> Result<WebView, String> {
    let parent = app
        .get_webview_window("main")
        .ok_or("Browser window is unavailable.")?;
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some_and(|folder| !folder.is_empty()) {
        return Err("WebView2 could not isolate the browser session directory.".into());
    }
    let (directory, _) = session_directory(session)?;
    let mut context = WebContext::new(Some(directory.clone()));
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(wry::Rect {
            position: wry::dpi::LogicalPosition::new(0, 0).into(),
            size: wry::dpi::LogicalSize::new(INITIAL_VIEWPORT.0, INITIAL_VIEWPORT.1).into(),
        })
        .with_visible(false)
        .with_focused(false)
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .build_as_child(&parent)
        .map_err(|error| error.to_string())?;
    // System policy and environment variables can override the user data directory.
    let environment = view
        .environment()
        .cast::<ICoreWebView2Environment7>()
        .map_err(|error| error.to_string())?;
    let actual_directory = text_property(|value| unsafe { environment.UserDataFolder(value) });
    let (_, exists) = session_directory(session)?;
    if !exists
        || actual_directory.is_empty()
        || std::fs::canonicalize(&directory)
            .ok()
            .filter(|expected| {
                std::fs::canonicalize(&actual_directory).is_ok_and(|actual| &actual == expected)
            })
            .is_none()
    {
        return Err("WebView2 could not isolate the browser session directory.".into());
    }
    Ok(view)
}

fn clear_data(app: AppHandle, ob: Arc<Ob>, payload: &Value, delete: bool, reply: Reply) {
    let prepare = || {
        let change = BrowserDataChange::start(&ob, payload, delete)?;
        let (_, exists) = session_directory(&change.session)?;
        let ids = BROWSER.with_borrow(|browser| {
            browser
                .tabs
                .iter()
                .filter(|tab| tab.session.0 == change.session)
                .map(|tab| tab.id.clone())
                .collect::<Vec<_>>()
        });
        if !ids.is_empty() {
            for id in ids {
                remove_tab(&id);
            }
            let saved = persist(&ob);
            let _ = sync_view();
            emit(&ob);
            saved?;
        }
        change.ensure_idle()?;
        let view = exists
            .then(|| create_view(&app, &change.session))
            .transpose()?;
        Ok::<_, String>((change, view))
    };
    let (change, view) = match prepare() {
        Ok(result) => result,
        Err(error) => return reply.send(Err(error)),
    };
    let Some(view) = view else {
        return reply.send(change.finish(&ob));
    };
    let profile = view
        .webview()
        .cast::<ICoreWebView2_13>()
        .and_then(|webview| unsafe { webview.Profile() })
        .and_then(|profile| profile.cast::<ICoreWebView2Profile2>());
    let profile = match profile {
        Ok(profile) => profile,
        Err(error) => {
            drop(view);
            return reply.send(Err(error.to_string()));
        }
    };
    let id = reply.id;
    let callback_app = app.clone();
    let callback_ob = ob.clone();
    let callback = ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
        let result = result.map_err(|error| error.to_string());
        after_callback(&callback_app, move || {
            finish_clear(&callback_ob, id, result)
        });
        Ok(())
    }));
    BROWSER.with_borrow_mut(|browser| {
        browser.clearing.insert(
            id,
            PendingClear {
                view,
                change,
                reply,
            },
        );
    });
    if let Err(error) = unsafe { profile.ClearBrowsingDataAll(&callback) } {
        finish_clear(&ob, id, Err(error.to_string()));
    }
}

fn finish_clear(ob: &Ob, id: u64, result: Result<(), String>) {
    let pending = BROWSER.with_borrow_mut(|browser| browser.clearing.remove(&id));
    if let Some(PendingClear {
        view,
        change,
        reply,
    }) = pending
    {
        drop(view);
        reply.send(result.and_then(|()| change.finish(ob)));
    }
}

fn check_capacity(thread: Option<&str>, agent: Option<&str>) -> Result<(), String> {
    let count = BROWSER.with_borrow(|browser| {
        browser
            .tabs
            .iter()
            .filter(|tab| {
                tab.thread.as_deref() == thread
                    && (tab.agent.is_none() || tab.agent.as_deref() == agent)
            })
            .count()
    });
    if count >= TAB_LIMIT {
        return Err(format!("The browser can have up to {TAB_LIMIT} open tabs."));
    }
    Ok(())
}

fn remove_tab(id: &str) -> bool {
    let tab = BROWSER.with_borrow_mut(|browser| {
        let index = browser.tabs.iter().position(|tab| tab.id == id)?;
        let tab = browser.tabs.remove(index);
        if browser.active.as_deref() == Some(id) {
            browser.active = browser
                .tabs
                .get(index)
                .or_else(|| browser.tabs.last())
                .map(|tab| tab.id.clone());
        }
        Some(tab)
    });
    if let Some(tab) = tab {
        tab.closed.set(true);
        permissions::cancel(&tab);
        let page = tab.page.take();
        for reply in page
            .current
            .into_iter()
            .map(|nav| nav.reply)
            .chain(page.preview.into_iter().map(|capture| capture.reply))
            .chain(page.queued.into_iter().map(|(_, reply)| reply))
        {
            reply.send(Err(TAB_NOT_FOUND.into()));
        }
        return true;
    }
    false
}

fn close(ob: &Ob, id: &str) -> Result<(), String> {
    if remove_tab(id) {
        let saved = persist(ob);
        let result = sync_view();
        emit(ob);
        saved?;
        result?;
    }
    Ok(())
}

impl Tab {
    fn new(
        app: AppHandle,
        ob: Arc<Ob>,
        saved: StoredTab,
        url: Url,
        session: BrowserSessionLease,
        focus: bool,
        restore: bool,
    ) -> Rc<Self> {
        Rc::new(Self {
            id: saved.id,
            initial_url: RefCell::new(url),
            thread: saved.owner_thread_id,
            agent: saved.owner_agent_id,
            view: RefCell::new(None),
            session,
            ob,
            app,
            page: RefCell::default(),
            notes: RefCell::default(),
            permission: RefCell::default(),
            teach: RefCell::default(),
            size: Cell::new(INITIAL_VIEWPORT),
            visible: Cell::new(false),
            focused: Cell::new(false),
            focus_on_visible: Cell::new(focus),
            host: Cell::new(NativeHost::Main),
            pending_restore: Cell::new(restore),
            creating_view: Cell::new(false),
            closed: Cell::new(false),
        })
    }

    fn view(&self) -> Rc<WebView> {
        self.view
            .borrow()
            .clone()
            .expect("browser tab has a WebView")
    }

    fn reparent(&self, parent: isize, host: NativeHost) -> Result<(), String> {
        if self.visible.get() {
            self.view()
                .set_visible(false)
                .map_err(|error| error.to_string())?;
            self.visible.set(false);
        }
        let view = self.view();
        view.reparent(parent).map_err(|error| error.to_string())?;
        let previous = self.host.replace(host);
        if host == NativeHost::Pip || previous == NativeHost::Pip {
            // SetParent moves the child. Keep the page above the host renderer without taking focus.
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
            };
            let mut child = Default::default();
            unsafe {
                view.controller()
                    .ParentWindow(&mut child)
                    .map_err(|error| error.to_string())?;
                if SetWindowPos(
                    child.0,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
                ) == 0
                {
                    return Err(std::io::Error::last_os_error().to_string());
                }
            }
        }
        Ok(())
    }

    fn ensure_view(self: &Rc<Self>) -> Result<(), String> {
        if self.view.borrow().is_some() {
            return Ok(());
        }
        if self.creating_view.replace(true) {
            return Err("The browser tab is starting. Try again.".into());
        }
        let result = browser_profiles::check_session_proxy(&self.ob, &self.session.0)
            .and_then(|()| create_view(&self.app, &self.session.0));
        self.creating_view.set(false);
        let view = result?;
        if self.closed.get() {
            return Err(TAB_NOT_FOUND.into());
        }
        self.bind_events(&view).map_err(|error| error.to_string())?;
        self.view.replace(Some(Rc::new(view)));
        Ok(())
    }

    fn wake(self: &Rc<Self>) {
        if self.pending_restore.replace(false) {
            let (sender, _) = mpsc::channel();
            self.enqueue(Action::Open, Reply { id: 0, sender });
        }
    }

    fn url(&self) -> Url {
        let view = self.view.borrow().clone();
        view.and_then(|view| {
            let source = text_property(|value| unsafe { view.webview().Source(value) });
            Url::parse(&source)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
        })
        .unwrap_or_else(|| self.initial_url.borrow().clone())
    }

    fn stored(&self) -> StoredTab {
        let mut url = self.url();
        let _ = url.set_username("");
        let _ = url.set_password(None);
        if matches!(url.host_str(), Some("x.com" | "www.x.com"))
            && url.path() == "/i/jf/onboarding/web"
        {
            url = Url::parse("https://x.com/").expect("valid X landing URL");
        }
        let (agent_session, profile) = match &self.session.0 {
            BrowserSession::Shared => (None, None),
            BrowserSession::Agent(key) => (Some(key.clone()), None),
            BrowserSession::Profile(id) => (
                Some(browser_profiles::session_key(&format!(
                    "browser-profile:{id}"
                ))),
                Some(id.clone()),
            ),
        };
        StoredTab {
            id: self.id.clone(),
            url: url.to_string(),
            owner_thread_id: self.thread.clone(),
            owner_agent_id: self.agent.clone(),
            agent_session,
            profile,
        }
    }

    fn public(&self) -> Value {
        let view = self.view.borrow().as_ref().map(|view| view.webview());
        let title = view
            .as_ref()
            .map(|view| text_property(|value| unsafe { view.DocumentTitle(value) }))
            .unwrap_or_default();
        let (width, height) = self.size.get();
        let page = self.page.borrow();
        let loading = page.current.is_some() || !page.loading.is_empty();
        drop(page);
        let mut details = json!({
            "id": self.id, "title": if title.is_empty() { "New tab" } else { &title },
            "url": self.url().as_str(),
            "loading": loading, "ownerThreadId": self.thread, "ownerAgentId": self.agent,
            "environment": {"viewport": {"mode": "fill", "width": width, "height": height,
                "deviceScaleFactor": 1, "preset": null}, "colorScheme": "system", "reducedMotion": false},
            "recording": false, "diagnosticErrorCount": 0,
            "canGoBack": view.as_ref().is_some_and(|view| read_bool(|value| unsafe { view.CanGoBack(value) })),
            "canGoForward": view.as_ref().is_some_and(|view| read_bool(|value| unsafe { view.CanGoForward(value) }))
        });
        if let Some(notes) = self.notes.borrow().snapshot() {
            details["elementNotes"] = notes;
        }
        if let Some(permission) = self.permission.borrow().as_ref() {
            details["permissionRequest"] = permission.public();
        }
        if self.teach.borrow().active() {
            details["userControl"] = Value::Bool(true);
        }
        details
    }

    fn enqueue(self: &Rc<Self>, action: Action, reply: Reply) {
        self.page.borrow_mut().queued.push_back((action, reply));
        self.start_next();
    }

    fn start_next(self: &Rc<Self>) {
        let mut page = self.page.borrow_mut();
        if page.current.is_some() || page.preview.is_some() {
            return;
        }
        if !page.loading.is_empty()
            && matches!(page.queued.front(), Some((Action::Preview { .. }, _)))
        {
            return;
        }
        let Some((action, reply)) = page.queued.pop_front() else {
            return;
        };
        let request_id = reply.id;
        if let Action::Preview { retry } = action {
            page.preview = Some(PreviewCapture {
                generation: page.generation,
                retry,
                reply,
            });
            drop(page);
            if let Err(error) = self.capture_preview(request_id) {
                self.finish_preview(request_id, Err(error));
            }
            return;
        }
        page.current = Some(Navigation {
            id: None,
            action: action.clone(),
            reply,
        });
        drop(page);
        let view = self.view().webview();
        let start = match action {
            Action::Open => {
                let url = self.initial_url.borrow().clone();
                self.load(&url)
            }
            Action::Load(url) => self.load(&url),
            Action::Back if read_bool(|value| unsafe { view.CanGoBack(value) }) => {
                unsafe { view.GoBack() }.map_err(|e| e.to_string())
            }
            Action::Forward if read_bool(|value| unsafe { view.CanGoForward(value) }) => {
                unsafe { view.GoForward() }.map_err(|e| e.to_string())
            }
            Action::Back | Action::Forward => {
                self.finish(Ok(()));
                return;
            }
            Action::Reload => self.reload(request_id),
            Action::Preview { .. } => unreachable!(),
        };
        if let Err(error) = start {
            self.finish(Err(error));
        } else {
            emit(&self.ob);
        }
    }

    fn capture_preview(self: &Rc<Self>, request_id: u64) -> Result<(), String> {
        if !self.visible.get() {
            self.park_preview()?;
        }
        let id = self.id.clone();
        let app = self.app.clone();
        let callback =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, frame| {
                // Decode and resize away from the WebView2 thread. Return to it to check the tab's lifetime and page.
                let result = result.map_err(|error| error.to_string());
                tauri::async_runtime::spawn_blocking(move || {
                    let result = result.and_then(|()| preview_frame(&frame));
                    let _ = app.run_on_main_thread(move || {
                        if let Ok(tab) = find(&id) {
                            tab.finish_preview(request_id, result);
                        }
                    });
                });
                Ok(())
            }));
        unsafe {
            self.view().webview().CallDevToolsProtocolMethod(
                w!("Page.captureScreenshot"),
                w!("{\"format\":\"png\",\"fromSurface\":true,\"captureBeyondViewport\":false}"),
                &callback,
            )
        }
        .map_err(|error| error.to_string())
    }

    fn park_preview(&self) -> Result<(), String> {
        // WebView2 stops producing frames while its controller is hidden.
        // Render the child outside the parent's client area during capture.
        let (width, height) = self.size.get();
        self.view()
            .set_bounds(wry::Rect {
                position: wry::dpi::LogicalPosition::new(-width - 1, 0).into(),
                size: wry::dpi::LogicalSize::new(width, height).into(),
            })
            .and_then(|()| self.view().set_visible(true))
            .map_err(|error| error.to_string())
    }

    fn hide_preview(&self) {
        if !self.visible.get()
            && let Err(error) = self.view().set_visible(false)
        {
            eprintln!("Could not hide the browser preview: {error}");
        }
    }

    fn finish_preview(self: &Rc<Self>, request_id: u64, result: Result<Value, String>) {
        let mut page = self.page.borrow_mut();
        if page
            .preview
            .as_ref()
            .is_none_or(|capture| capture.reply.id != request_id)
        {
            return;
        }
        let Some(capture) = page.preview.take() else {
            return;
        };
        drop(page);
        self.hide_preview();
        let mut page = self.page.borrow_mut();
        if capture.generation != page.generation {
            if capture.retry {
                page.queued
                    .push_front((Action::Preview { retry: false }, capture.reply));
            } else {
                capture.reply.send(Err(PREVIEW_CHANGED.into()));
            }
        } else {
            capture.reply.send(result);
        }
        drop(page);
        self.start_next();
    }

    fn load(&self, url: &Url) -> Result<(), String> {
        let navigate = || -> windows_core::Result<()> {
            let environment = self
                .view()
                .environment()
                .cast::<ICoreWebView2Environment9>()?;
            let view = self.view().webview().cast::<ICoreWebView2_10>()?;
            unsafe {
                let request = environment.CreateWebResourceRequest(
                    &HSTRING::from(url.as_str()),
                    w!("GET"),
                    None,
                    w!(""),
                )?;
                let headers = request.Headers()?;
                headers.SetHeader(w!("Cache-Control"), w!("no-cache"))?;
                headers.SetHeader(w!("Pragma"), w!("no-cache"))?;
                view.NavigateWithWebResourceRequest(&request)
            }
        };
        navigate().map_err(|error| error.to_string())
    }

    fn reload(self: &Rc<Self>, request_id: u64) -> Result<(), String> {
        let weak = Rc::downgrade(self);
        let callback =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
                if let (Err(error), Some(tab)) = (result, weak.upgrade()) {
                    let matches = tab
                        .page
                        .borrow()
                        .current
                        .as_ref()
                        .is_some_and(|nav| nav.reply.id == request_id);
                    if matches {
                        tab.finish(Err(error.to_string()));
                    }
                }
                Ok(())
            }));
        unsafe {
            self.view().webview().CallDevToolsProtocolMethod(
                w!("Page.reload"),
                w!("{\"ignoreCache\":true}"),
                &callback,
            )
        }
        .map_err(|error| error.to_string())
    }

    fn stop(self: &Rc<Self>) -> Result<(), String> {
        let page = self.page.borrow();
        let loading = page.current.is_some() || !page.loading.is_empty();
        drop(page);
        if loading {
            self.interrupt(Ok(()))?;
        }
        Ok(())
    }

    fn interrupt(self: &Rc<Self>, result: Result<(), String>) -> Result<(), String> {
        let mut page = self.page.borrow_mut();
        let current = page.current.take();
        page.loading.clear();
        drop(page);
        let stopped = unsafe { self.view().webview().Stop() }.map_err(|error| error.to_string());
        self.complete(current, stopped.clone().and(result));
        stopped
    }

    fn finish(self: &Rc<Self>, result: Result<(), String>) {
        let current = self.page.borrow_mut().current.take();
        self.complete(current, result);
    }

    fn complete(self: &Rc<Self>, current: Option<Navigation>, result: Result<(), String>) {
        emit(&self.ob);
        if let Some(Navigation { action, reply, .. }) = current {
            let response = match (action, result) {
                (Action::Open, Ok(())) => Ok(self.public()),
                (Action::Open, Err(error)) => Err(format!(
                    "Unable to open {}: {error}",
                    self.initial_url.borrow()
                )),
                (Action::Load(_), Ok(())) => {
                    if self.visible.get() {
                        let _ = self.view().focus();
                    }
                    Ok(Value::Null)
                }
                (_, result) => result.map(|()| Value::Null),
            };
            reply.send(response);
            // Avoid starting a second COM operation from inside a WebView2 callback.
            let id = self.id.clone();
            after_callback(&self.app, move || {
                if let Ok(tab) = find(&id) {
                    tab.start_next();
                }
            });
        }
    }

    fn bind_events(self: &Rc<Self>, view: &WebView) -> windows_core::Result<()> {
        let controller = view.controller();
        let view = view.webview();
        element_notes::bind_context_events(self, &view);
        permissions::bind(self, &view)?;
        let mut token = 0;
        unsafe {
            let weak = Rc::downgrade(self);
            controller.add_GotFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(tab) = weak.upgrade() {
                        tab.focused.set(true);
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            controller.add_LostFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(tab) = weak.upgrade() {
                        tab.focused.set(false);
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let settings = view.Settings()?;
            settings.SetIsWebMessageEnabled(false)?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            let weak = Rc::downgrade(self);
            view.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let (Some(tab), Some(args)) = (weak.upgrade(), args) else {
                        return Ok(());
                    };
                    let uri = text_property(|value| args.Uri(value));
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    if !Url::parse(&uri).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) {
                        args.SetCancel(true)?;
                    }
                    let mut page = tab.page.borrow_mut();
                    page.generation = page.generation.wrapping_add(1);
                    page.loading.insert(id);
                    if let Some(current) = &mut page.current {
                        current.id.get_or_insert(id);
                    }
                    drop(page);
                    permissions::cancel(&tab);
                    teach::invalidate(&tab);
                    emit(&tab.ob);
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            view.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    let (Some(tab), Some(args)) = (weak.upgrade(), args) else {
                        return Ok(());
                    };
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    let mut page = tab.page.borrow_mut();
                    page.loading.remove(&id);
                    let current = page.current.as_ref().is_some_and(|nav| nav.id == Some(id));
                    drop(page);
                    if current {
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                        args.WebErrorStatus(&mut status)?;
                        let mut http_status = 0;
                        if let Ok(args) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()
                        {
                            let _ = args.HttpStatusCode(&mut http_status);
                        }
                        let result =
                            if read_bool(|value| args.IsSuccess(value)) || http_status >= 400 {
                                Ok(())
                            } else {
                                Err(format!("WebView2 navigation failed ({}).", status.0))
                            };
                        tab.finish(result);
                    } else {
                        emit(&tab.ob);
                        let id = tab.id.clone();
                        after_callback(&tab.app, move || {
                            if let Ok(tab) = find(&id) {
                                tab.start_next();
                            }
                        });
                    }
                    element_notes::document_loaded(&tab);
                    teach::document_loaded(&tab);
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            view.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |_, args| {
                    if let (Some(tab), Some(args)) = (weak.upgrade(), args) {
                        let new_document = read_bool(|value| args.IsNewDocument(value));
                        let mut page = tab.page.borrow_mut();
                        page.generation = page.generation.wrapping_add(1);
                        let waiting = page.current.as_ref().is_some_and(|nav| nav.id.is_none());
                        drop(page);
                        permissions::cancel(&tab);
                        teach::invalidate(&tab);
                        element_notes::document_changed(&tab, new_document);
                        if let Err(error) = persist(&tab.ob) {
                            eprintln!("{error}");
                        }
                        if waiting && !new_document {
                            tab.finish(Ok(()));
                            element_notes::document_loaded(&tab);
                        } else {
                            emit(&tab.ob);
                        }
                        if !new_document {
                            teach::document_loaded(&tab);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            view.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(tab) = weak.upgrade() {
                        emit(&tab.ob);
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            view.add_HistoryChanged(
                &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(tab) = weak.upgrade() {
                        emit(&tab.ob);
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            view.add_WindowCloseRequested(
                &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                    if let Some(tab) = weak.upgrade() {
                        let id = tab.id.clone();
                        let ob = tab.ob.clone();
                        after_callback(&tab.app, move || {
                            let _ = close(&ob, &id);
                        });
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            view.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        args.SetCancel(true)?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            // The native challenge does not identify the requesting frame or navigation.
            view.cast::<ICoreWebView2_10>()?
                .add_BasicAuthenticationRequested(
                    &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
                        if let Some(args) = args {
                            args.SetCancel(true)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
        }
        if let Ok(view18) = view.cast::<ICoreWebView2_18>() {
            unsafe {
                view18.add_LaunchingExternalUriScheme(
                    &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                        if let Some(args) = args {
                            args.SetCancel(true)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
            }
        }
        Ok(())
    }
}

fn preview_frame(frame: &str) -> Result<Value, String> {
    use base64::engine::general_purpose::STANDARD;
    use image::{
        ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder, imageops::FilterType,
    };

    const INVALID: &str = "Invalid browser preview.";
    #[derive(serde::Deserialize)]
    struct Screenshot<'a> {
        data: &'a str,
    }
    if frame.len() > CAPTURE_MAX_BASE64 + 64 {
        return Err("Browser preview is too large.".into());
    }
    let Screenshot { data } = serde_json::from_str(frame).map_err(|_| INVALID)?;
    if data.is_empty() || data.len() > CAPTURE_MAX_BASE64 {
        return Err(INVALID.into());
    }
    let png = STANDARD.decode(data).map_err(|_| INVALID)?;
    let mut reader = ImageReader::with_format(std::io::Cursor::new(png), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| INVALID)?;
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Err("Browser preview is empty.".into());
    }
    let crop_height = (width * 10 + 8) / 16;
    let (crop_width, crop_height) = if crop_height > height {
        (((height * 16 + 5) / 10).max(1), height)
    } else {
        (width, crop_height.max(1))
    };
    let cropped = image.crop_imm((width - crop_width) / 2, 0, crop_width, crop_height);
    let resized = cropped.resize_exact(PREVIEW_WIDTH, PREVIEW_HEIGHT, FilterType::Triangle);
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 72)
        .encode_image(&resized)
        .map_err(|_| INVALID)?;
    let data_url = format!("data:image/jpeg;base64,{}", STANDARD.encode(jpeg));
    if data_url.len() > PREVIEW_MAX_DATA_URL {
        return Err("Browser preview is too large.".into());
    }
    Ok(json!({"dataUrl": data_url, "width": PREVIEW_WIDTH, "height": PREVIEW_HEIGHT}))
}

fn read_bool(read: impl FnOnce(&mut BOOL) -> windows_core::Result<()>) -> bool {
    let mut value = BOOL::default();
    read(&mut value).is_ok() && value.as_bool()
}

fn text_property(read: impl FnOnce(&mut PWSTR) -> windows_core::Result<()>) -> String {
    let mut output = PWSTR::null();
    let result = read(&mut output);
    let value = CoTaskMemPWSTR::from(output);
    if result.is_ok() {
        value.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_bounds_round_and_cap_without_showing_collapsed_rectangles() {
        let bounds = Bounds::parse(&json!({
            "x": -0.75, "y": 200_001, "width": 300.01, "height": 50_000,
        }))
        .unwrap();
        assert_eq!(bounds.x, 0.0);
        assert_eq!(bounds.y, BROWSER_COORDINATE_MAX);
        assert_eq!(bounds.width, 301.0);
        assert_eq!(bounds.height, BROWSER_DIMENSION_MAX);
        assert!(bounds.has_area());
        let collapsed = Bounds::parse(&json!({"x": 0, "y": 0, "width": 4, "height": 0})).unwrap();
        assert!(!collapsed.has_area());
    }

    #[test]
    fn open_normalizes_input_without_allowing_non_web_urls() {
        assert_eq!(
            web_url(" Example.com ", false).unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(
            web_url("http://127.0.0.1:8000", true).unwrap().as_str(),
            "http://127.0.0.1:8000/"
        );
        assert_eq!(web_url("example.com", true).unwrap_err(), URL_PROTOCOL);
        assert_eq!(web_url("file:///C:/", false).unwrap_err(), URL_PROTOCOL);
        assert_eq!(web_url("https://", true).unwrap_err(), "Invalid URL");
    }

    #[test]
    fn navigate_validates_direction_and_url_before_dispatch() {
        let request = parse(
            "browser:navigate",
            &json!({"direction": "back", "url": "https://example.com", "tabId": "a"}),
        );
        assert!(
            matches!(request, Some(Err(message)) if message == "Invalid browser navigation request.")
        );
        let request = parse(
            "browser:navigate",
            &json!({"direction": "forward", "tabId": "a"}),
        );
        assert!(matches!(request, Some(Ok(Request::Navigate(id, Action::Forward))) if id == "a"));
        let request = parse(
            "browser:open",
            &json!({"url": "example.com", "focus": null}),
        );
        assert!(
            matches!(request, Some(Err(message)) if message == "Invalid browser focus request.")
        );
    }
}
