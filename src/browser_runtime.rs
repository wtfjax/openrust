//! The local browser runs in native WebView2 child views, outside Tauri's IPC and protocols.

use crate::{browser_profiles::BrowserSessionLease, ipc::Backend, ob::Ob};
use base64::Engine;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tauri::{AppHandle, Manager};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    CoTaskMemPWSTR, DocumentTitleChangedEventHandler, DownloadStartingEventHandler,
    HistoryChangedEventHandler, LaunchingExternalUriSchemeEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    PermissionRequestedEventHandler, SourceChangedEventHandler, WindowCloseRequestedEventHandler,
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
const PREVIEW_CHANGED: &str = "The browser page changed during the preview. Try again.";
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
}

struct Tab {
    id: String,
    initial_url: Url,
    thread: Option<String>,
    agent: Option<String>,
    view: WebView,
    session: BrowserSessionLease,
    ob: Arc<Ob>,
    app: AppHandle,
    page: RefCell<Page>,
    size: Cell<(i32, i32)>,
    visible: Cell<bool>,
    focus_on_visible: Cell<bool>,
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
    Display,
    Visible {
        visible: bool,
        bounds: Option<Bounds>,
    },
}

#[derive(Clone, Copy, PartialEq)]
struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

pub fn handle(
    backend: &Backend,
    channel: &str,
    payload: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    let request = parse(channel, payload)?;
    Some((|| {
        let request = request?;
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
        let window = app.clone();
        app.clone()
            .run_on_main_thread(move || dispatch(app, ob, request, reply))
            .map_err(|error| error.to_string())?;
        match result.recv_timeout(Duration::from_secs(60)) {
            Ok(value) => value,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = window.run_on_main_thread(move || expire(id));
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
        "browser:get-display-state" => Ok(Request::Display),
        // coverage-partial: browser:set-visible — janela principal no Windows; picture-in-picture pendente
        "browser:set-visible" => (|| {
            let visible = payload["visible"]
                .as_bool()
                .ok_or("Invalid browser visibility request.")?;
            let bounds = payload
                .get("bounds")
                .map(|value| {
                    if !value.is_object() {
                        return Err("Invalid browser bounds.".into());
                    }
                    let number = |field| {
                        value[field]
                            .as_f64()
                            .ok_or_else(|| format!("Invalid browser bound: {field}."))
                    };
                    Ok::<_, String>(Bounds {
                        x: number("x")?,
                        y: number("y")?,
                        width: number("width")?,
                        height: number("height")?,
                    })
                })
                .transpose()?;
            match payload.get("target").map(Value::as_str) {
                None | Some(Some("main")) => Ok(Request::Visible { visible, bounds }),
                Some(Some("picture-in-picture")) => {
                    Err("Browser picture-in-picture is unavailable.".into())
                }
                _ => Err("Invalid browser view target.".into()),
            }
        })(),
        _ => return None,
    })
}

fn dispatch(app: AppHandle, ob: Arc<Ob>, request: Request, reply: Reply) {
    let result = match request {
        Request::Open {
            url,
            thread,
            agent,
            focus,
        } => match open(app, ob, url, thread, agent, focus) {
            Ok(tab) => return tab.enqueue(Action::Open, reply),
            Err(error) => Err(error),
        },
        Request::Navigate(id, action) => match find(&id) {
            Ok(tab) => return tab.enqueue(action, reply),
            Err(error) => Err(error),
        },
        Request::Preview(id) => match find(&id) {
            Ok(tab) => return tab.enqueue(Action::Preview { retry: true }, reply),
            Err(_) => Err(format!("Unknown browser tab: {id}")),
        },
        Request::Activate(id) => find(&id).and_then(|_| {
            BROWSER.with_borrow_mut(|browser| browser.active = Some(id));
            sync_view()?;
            emit(&ob);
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
        Request::Display => Ok(display()),
        Request::Visible { visible, bounds } => {
            let changed = BROWSER.with_borrow_mut(|browser| {
                let next = bounds.or(browser.bounds);
                let changed = browser.visible != visible || browser.bounds != next;
                browser.visible = visible;
                browser.bounds = next;
                changed
            });
            sync_view().map(|()| {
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
    drop(BROWSER.take());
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
    ob.emit_channel(DISPLAY_EVENT, display());
}

fn sync_view() -> Result<(), String> {
    let (tabs, active, bounds) = BROWSER.with_borrow(|browser| {
        (
            browser.tabs.clone(),
            browser.active.clone(),
            browser.bounds.filter(|_| browser.visible),
        )
    });
    for tab in tabs
        .iter()
        .filter(|tab| Some(&tab.id) != active.as_ref() || bounds.is_none())
    {
        if tab.visible.get() {
            tab.view
                .set_visible(false)
                .map_err(|error| error.to_string())?;
            tab.visible.set(false);
        }
    }
    if let (Some(active), Some(bounds)) = (active, bounds) {
        let tab = find(&active)?;
        if bounds.width < 1.0 || bounds.height < 1.0 {
            tab.view
                .set_visible(false)
                .map_err(|error| error.to_string())?;
            tab.visible.set(false);
            return Ok(());
        }
        use wry::dpi::{LogicalPosition, LogicalSize};
        tab.view
            .set_bounds(wry::Rect {
                position: LogicalPosition::new(bounds.x, bounds.y).into(),
                size: LogicalSize::new(bounds.width, bounds.height).into(),
            })
            .map_err(|error| error.to_string())?;
        tab.size
            .set((bounds.width.round() as i32, bounds.height.round() as i32));
        if !tab.visible.get() {
            tab.view
                .set_visible(true)
                .map_err(|error| error.to_string())?;
            tab.visible.set(true);
        }
        if tab.focus_on_visible.replace(false) {
            let _ = tab.view.focus();
        }
    }
    Ok(())
}

fn open(
    app: AppHandle,
    ob: Arc<Ob>,
    url: Url,
    thread: Option<String>,
    agent: Option<String>,
    focus: bool,
) -> Result<Rc<Tab>, String> {
    let parent = app
        .get_webview_window("main")
        .ok_or("Browser window is unavailable.")?;
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some_and(|folder| !folder.is_empty()) {
        return Err("WebView2 could not isolate the browser session directory.".into());
    }
    let session = crate::browser_profiles::browser_session(&ob, agent.as_deref())?;
    check_capacity(thread.as_deref(), agent.as_deref())?;
    let id = uuid::Uuid::new_v4().to_string();
    let directory = session.0.directory();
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
        .map_err(|error| format!("Unable to open {url}: {error}"))?;
    // System policy and environment variables can override the user data directory.
    let environment = view
        .environment()
        .cast::<ICoreWebView2Environment7>()
        .map_err(|error| error.to_string())?;
    let actual_directory = text_property(|value| unsafe { environment.UserDataFolder(value) });
    if actual_directory.is_empty()
        || std::fs::canonicalize(&directory)
            .ok()
            .filter(|expected| {
                std::fs::canonicalize(&actual_directory).is_ok_and(|actual| &actual == expected)
            })
            .is_none()
    {
        return Err("WebView2 could not isolate the browser session directory.".into());
    }
    // Wry may pump the event loop while creating a controller.
    check_capacity(thread.as_deref(), agent.as_deref())?;
    let tab = Rc::new(Tab {
        id,
        initial_url: url,
        thread,
        agent,
        view,
        session,
        ob,
        app,
        page: RefCell::default(),
        size: Cell::new(INITIAL_VIEWPORT),
        visible: Cell::new(false),
        focus_on_visible: Cell::new(focus),
    });
    tab.bind_events().map_err(|error| error.to_string())?;
    BROWSER.with_borrow_mut(|browser| {
        browser.active = Some(tab.id.clone());
        browser.tabs.push(tab.clone());
    });
    if let Err(error) = sync_view() {
        let _ = close(&tab.ob, &tab.id);
        return Err(error);
    }
    emit(&tab.ob);
    Ok(tab)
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

fn close(ob: &Ob, id: &str) -> Result<(), String> {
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
        drop(tab);
        let result = sync_view();
        emit(ob);
        result?;
    }
    Ok(())
}

impl Tab {
    fn public(&self) -> Value {
        let view = self.view.webview();
        let title = text_property(|value| unsafe { view.DocumentTitle(value) });
        let url = text_property(|value| unsafe { view.Source(value) });
        let url = Url::parse(&url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"));
        let (width, height) = self.size.get();
        let page = self.page.borrow();
        let loading = page.current.is_some() || !page.loading.is_empty();
        drop(page);
        json!({
            "id": self.id, "title": if title.is_empty() { "New tab" } else { &title },
            "url": url.as_ref().unwrap_or(&self.initial_url).as_str(),
            "loading": loading, "ownerThreadId": self.thread, "ownerAgentId": self.agent,
            "environment": {"viewport": {"mode": "fill", "width": width, "height": height,
                "deviceScaleFactor": 1, "preset": null}, "colorScheme": "system", "reducedMotion": false},
            "recording": false, "diagnosticErrorCount": 0,
            "canGoBack": read_bool(|value| unsafe { view.CanGoBack(value) }),
            "canGoForward": read_bool(|value| unsafe { view.CanGoForward(value) })
        })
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
        let view = self.view.webview();
        let start = match action {
            Action::Open => self.load(&self.initial_url),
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
            self.view.webview().CallDevToolsProtocolMethod(
                w!("Page.captureScreenshot"),
                w!("{\"format\":\"png\",\"fromSurface\":true,\"captureBeyondViewport\":false}"),
                &callback,
            )
        }
        .map_err(|error| error.to_string())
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
                .view
                .environment()
                .cast::<ICoreWebView2Environment9>()?;
            let view = self.view.webview().cast::<ICoreWebView2_10>()?;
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
            self.view.webview().CallDevToolsProtocolMethod(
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
        let stopped = unsafe { self.view.webview().Stop() }.map_err(|error| error.to_string());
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
                (Action::Open, Err(error)) => {
                    Err(format!("Unable to open {}: {error}", self.initial_url))
                }
                (Action::Load(_), Ok(())) => {
                    if self.visible.get() {
                        let _ = self.view.focus();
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

    fn bind_events(self: &Rc<Self>) -> windows_core::Result<()> {
        let view = self.view.webview();
        let mut token = 0;
        unsafe {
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
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(self);
            view.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |_, args| {
                    if let (Some(tab), Some(args)) = (weak.upgrade(), args) {
                        let mut page = tab.page.borrow_mut();
                        page.generation = page.generation.wrapping_add(1);
                        let waiting = page.current.as_ref().is_some_and(|nav| nav.id.is_none());
                        drop(page);
                        if waiting && !read_bool(|value| args.IsNewDocument(value)) {
                            tab.finish(Ok(()));
                        } else {
                            emit(&tab.ob);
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
            view.add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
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
