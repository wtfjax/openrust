//! Native host for the original browser compositor. The renderer only receives dock IPC.

#[path = "browser_dock_frame.rs"]
mod frame_sizing;

use super::{Bounds, after_callback, focus_main_renderer, main_dock_tab, main_page, window};
use crate::{ipc::Backend, ob::Ob};
use frame_sizing::{DEFAULT_WIDTH, FrameSizing, INITIAL_HEIGHT};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cell::RefCell, sync::Arc, time::Instant};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    },
    ProcessFailedEventHandler,
};

const LABEL_PREFIX: &str = "browser-dock-";
const PAGE: &str = "helper.html?surface=browser-dock";
const PRESENTATION: &str = "browser-dock:presentation";
const ACTION: &str = "browser-dock:action";
const SHOWN: &str = "browser-dock:shown";
const FRAME_LIMIT: f64 = 16_384.0;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

thread_local! {
    static DOCK: RefCell<Dock> = RefCell::new(Dock::default());
}

#[derive(Default)]
struct Dock {
    label: Option<String>,
    window: Option<WebviewWindow>,
    presentation: Value,
    ready: bool,
    frame: FrameSizing,
    placement: Option<Placement>,
}

impl Dock {
    fn on_tab(&self, tab: Option<&str>) -> bool {
        tab.is_some_and(|id| self.presentation["openrustTabId"].as_str() == Some(id))
    }

    fn accepts(&self, tab: Option<&str>, scope: Option<&str>) -> bool {
        self.ready
            && self.on_tab(tab)
            && scope
                .is_some_and(|scope| self.presentation["openrustDockScope"].as_str() == Some(scope))
    }

    fn clear_stale(&mut self, tab: Option<&str>) -> bool {
        if self.presentation.is_null() || self.on_tab(tab) {
            return false;
        }
        self.presentation = Value::Null;
        self.frame.reset();
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Placement {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

#[derive(Clone, Deserialize)]
pub(super) struct Frame {
    seq: u64,
    height: f64,
    glass: Vec<Glass>,
    anchor: Option<Anchor>,
    #[serde(rename = "openrustDockScope")]
    scope: Option<String>,
}

#[derive(Clone, Deserialize)]
struct Glass {
    left: f64,
    bottom: f64,
    width: f64,
    height: f64,
    radius: f64,
    blur: f64,
}

#[derive(Clone, Deserialize)]
struct Anchor {
    width: f64,
}

impl Frame {
    fn parse(value: &Value) -> Result<Self, String> {
        let frame: Self =
            serde_json::from_value(value.clone()).map_err(|_| "Invalid browser dock frame.")?;
        let size = |number| (0.0..=FRAME_LIMIT).contains(&number);
        let offset = |number| (-FRAME_LIMIT..=FRAME_LIMIT).contains(&number);
        if frame.seq > MAX_SAFE_INTEGER
            || !size(frame.height)
            || frame.glass.len() > 16
            || !frame.glass.iter().all(|shape| {
                offset(shape.left)
                    && offset(shape.bottom)
                    && size(shape.width)
                    && size(shape.height)
                    && size(shape.radius)
                    && (0.0..=64.0).contains(&shape.blur)
            })
            || frame
                .anchor
                .as_ref()
                .is_some_and(|anchor| !size(anchor.width))
            || value.get("anchor").is_some_and(Value::is_null)
        {
            return Err("Invalid browser dock frame.".into());
        }
        Ok(frame)
    }

    fn width(&self) -> f64 {
        self.anchor
            .as_ref()
            .filter(|anchor| anchor.width > 0.0)
            .map_or(DEFAULT_WIDTH, |anchor| anchor.width)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Preference {
    Language,
    Appearance,
    Logo,
    AppInfo,
}

impl Preference {
    fn channel(self) -> &'static str {
        match self {
            Self::Language => "app:get-language-preference",
            Self::Appearance => "app:get-appearance-preference",
            Self::Logo => "app:get-logo-color-preference",
            Self::AppInfo => "app:get-info",
        }
    }
}

pub(super) enum Request {
    Publish(Value),
    Get,
    Frame(Frame),
    Perform(Value),
    Preference(Preference),
}

impl Request {
    pub(super) fn authorized(&self, sender: &str) -> bool {
        match self {
            Self::Publish(_) => sender == "main",
            Self::Preference(_) => owns(sender) || super::pip::owns(sender),
            _ => owns(sender),
        }
    }
}

pub(super) fn parse(
    channel: &str,
    input: &Value,
    secondary: bool,
) -> Option<Result<Request, String>> {
    Some(match channel {
        "browser-dock:publish-presentation" => presentation(input).map(Request::Publish),
        "browser-dock:get-presentation" => Ok(Request::Get),
        // coverage-partial: browser-dock:set-frame — dimensões, âncora e recolhimento temporizado; vidro nativo pendente
        "browser-dock:set-frame" => Frame::parse(input).map(Request::Frame),
        "browser-dock:perform-action" => action(input).map(Request::Perform),
        _ if secondary => return preference_request(channel).map(Ok),
        _ => return None,
    })
}

pub(super) fn preference_request(channel: &str) -> Option<Request> {
    Some(Request::Preference(match channel {
        "app:get-language-preference" => Preference::Language,
        "app:get-appearance-preference" => Preference::Appearance,
        "app:get-logo-color-preference" => Preference::Logo,
        "app:get-info" => Preference::AppInfo,
        _ => return None,
    }))
}

fn presentation(value: &Value) -> Result<Value, String> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    // The renderer bridge validates the complete upstream contract before IPC.
    let list = |field: &str, limit| {
        value[field]
            .as_array()
            .is_some_and(|items| items.len() <= limit)
    };
    let boolean = |field: &str| value[field].is_boolean();
    if value["agent"]["id"].as_str().is_none()
        || !list("agents", 500)
        || !list("skills", 500)
        || !list("mcpServers", 100)
        || !list("deliveries", 200)
        || !value["notes"].is_array()
        || !bounded_text(&value["draft"]["text"], 100_000)
        || !count(&value["draft"]["revision"])
        || !count(&value["focusRequest"])
        || !matches!(
            value["sendShortcut"].as_str(),
            Some("enter" | "meta-enter" | "ctrl-enter")
        )
        || ![
            "working",
            "canSteer",
            "steerSupported",
            "canRunAsTask",
            "handoffPending",
            "canHandoff",
        ]
        .into_iter()
        .all(boolean)
    {
        return Err("Invalid browser dock presentation.".into());
    }
    Ok(value.clone())
}

fn count(value: &Value) -> bool {
    value
        .as_u64()
        .is_some_and(|number| number <= MAX_SAFE_INTEGER)
}

fn bounded_text(value: &Value, limit: usize) -> bool {
    value
        .as_str()
        .is_some_and(|text| crate::js::len(text) <= limit)
}

fn identifier(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| !text.is_empty() && crate::js::len(text) <= 128)
}

fn request_id(value: &Value) -> bool {
    identifier(value) || value.is_number()
}

fn valid_answers(value: &Value) -> bool {
    let Some(answers) = value.as_object().filter(|answers| answers.len() <= 32) else {
        return false;
    };
    let mut length = 0;
    for (question, values) in answers {
        let Some(values) = values.as_array().filter(|values| values.len() <= 32) else {
            return false;
        };
        if crate::js::len(question) > 128 {
            return false;
        }
        for value in values {
            let Some(text) = value.as_str() else {
                return false;
            };
            length += crate::js::len(text);
            if length > 100_000 {
                return false;
            }
        }
    }
    true
}

fn action(value: &Value) -> Result<Value, String> {
    let valid = match value["type"].as_str() {
        Some("value-change" | "send") => bounded_text(&value["text"], 100_000),
        Some("steer" | "run-as-task" | "cancel" | "edit") => identifier(&value["deliveryId"]),
        Some("reorder") => value["deliveryIds"]
            .as_array()
            .is_some_and(|ids| ids.len() <= 200 && ids.iter().all(identifier)),
        Some("dismiss-reply" | "open-note" | "remove-note") => identifier(&value["id"]),
        Some("answer-prompt") => {
            request_id(&value["requestId"]) && valid_answers(&value["answers"])
        }
        Some("respond-approval") => {
            request_id(&value["requestId"])
                && matches!(value["decision"].as_str(), Some("accept" | "decline"))
        }
        Some("select-agent") => identifier(&value["agentId"]),
        Some("open-link") => value["url"]
            .as_str()
            .is_some_and(|url| !url.is_empty() && crate::js::len(url) <= 8192),
        Some("stop" | "cancel-edit" | "handoff" | "open-chat") => true,
        _ => false,
    };
    valid
        .then(|| value.clone())
        .ok_or_else(|| "Invalid browser dock action.".into())
}

pub(super) fn is_renderer_label(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

fn owns(label: &str) -> bool {
    DOCK.with_borrow(|dock| dock.label.as_deref() == Some(label))
}

fn current() -> Option<WebviewWindow> {
    DOCK.with_borrow(|dock| dock.window.clone())
}

pub(super) fn dispatch(app: &AppHandle, ob: &Ob, request: Request) -> Result<Value, String> {
    match request {
        Request::Publish(value) => publish(app, value)?,
        Request::Get => {
            DOCK.with_borrow_mut(|dock| dock.ready = true);
            refresh();
            return Ok(DOCK.with_borrow(|dock| dock.presentation.clone()));
        }
        Request::Frame(frame) => {
            let tab = main_dock_tab();
            let accepted = DOCK.with_borrow_mut(|dock| {
                if !dock.accepts(tab.as_deref(), frame.scope.as_deref()) {
                    return Err("The browser dock frame is obsolete.");
                }
                Ok(dock
                    .frame
                    .accept(frame.seq, frame.width(), frame.height, Instant::now()))
            })?;
            if accepted {
                refresh();
                schedule_shrink(app);
            }
        }
        Request::Perform(mut action) => {
            let tab = main_dock_tab();
            DOCK.with_borrow(|dock| {
                if dock.placement.is_none() {
                    return Err("The browser dock is hidden.");
                }
                if !dock.accepts(tab.as_deref(), action["openrustDockScope"].as_str()) {
                    return Err("The browser dock action is obsolete.");
                }
                action["openrustTabId"] = dock.presentation["openrustTabId"].clone();
                action["openrustAgentId"] = dock.presentation["agent"]["id"].clone();
                Ok(())
            })?;
            window::emit_to(app, "main", ACTION, action)?;
        }
        Request::Preference(Preference::AppInfo) => {
            let backend = app
                .try_state::<Arc<Backend>>()
                .ok_or("App information is unavailable.")?;
            return crate::app_channels::handle(
                backend.inner(),
                Preference::AppInfo.channel(),
                &Value::Null,
                None,
            )
            .unwrap_or_else(|| Err("App information is unavailable.".into()));
        }
        Request::Preference(preference) => {
            return crate::prefs::current_in(&ob.store, preference.channel())
                .ok_or_else(|| "Browser dock preference is unavailable.".into());
        }
    }
    Ok(Value::Null)
}

fn schedule_shrink(app: &AppHandle) {
    let wake = DOCK.with_borrow_mut(|dock| Some((dock.label.clone()?, dock.frame.arm_wake()?)));
    let Some((label, deadline)) = wake else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if !owns(&label) {
                return;
            }
            if DOCK.with_borrow_mut(|dock| dock.frame.wake(Instant::now())) {
                refresh();
            }
            schedule_shrink(&handle);
        });
    });
}

fn publish(app: &AppHandle, mut value: Value) -> Result<(), String> {
    let tab = main_dock_tab();
    if !value.is_null()
        && !tab
            .as_deref()
            .is_some_and(|id| value["openrustTabId"].as_str() == Some(id))
    {
        return Err("The browser dock presentation is obsolete.".into());
    }
    let (changed, create) = DOCK.with_borrow_mut(|dock| {
        if !value.is_null() {
            value["openrustDockScope"] = if dock.on_tab(tab.as_deref())
                && dock.presentation["agent"]["id"] == value["agent"]["id"]
            {
                dock.presentation["openrustDockScope"].clone()
            } else {
                dock.frame.reset();
                json!(uuid::Uuid::new_v4().to_string())
            };
        } else if !dock.presentation.is_null() {
            dock.frame.reset();
        }
        let changed = dock.presentation != value;
        if changed {
            dock.presentation = value.clone();
        }
        (changed, !value.is_null() && dock.label.is_none())
    });
    if create {
        create_window(app)?;
    } else if changed && let Some(window) = current() {
        if let Err(error) = window::emit_renderer(&window, PRESENTATION, value) {
            dismiss(app);
            return Err(error);
        }
    }
    refresh();
    Ok(())
}

fn create_window(app: &AppHandle) -> Result<(), String> {
    let main = app
        .get_webview_window("main")
        .ok_or("Main window is unavailable.")?;
    let trusted = main
        .url()
        .map_err(|error| error.to_string())?
        .join(PAGE)
        .map_err(|error| error.to_string())?;
    let label = format!("{LABEL_PREFIX}{}", uuid::Uuid::new_v4());
    let builder = WebviewWindowBuilder::new(app, label.clone(), WebviewUrl::App(PAGE.into()))
        .title("OpenRust Browser Dock")
        .owner(&main)
        .map_err(|error| error.to_string())?
        .theme(main.theme().ok())
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .skip_taskbar(true)
        .drag_and_drop(false)
        .zoom_hotkeys_enabled(false)
        .visible(false)
        .focused(false)
        .inner_size(DEFAULT_WIDTH, INITIAL_HEIGHT)
        .on_navigation(move |url| url == &trusted)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
    DOCK.with_borrow_mut(|dock| dock.label = Some(label.clone()));
    match builder.build() {
        Ok(window) if owns(&label) => {
            watch_renderer(&window);
            DOCK.with_borrow_mut(|dock| dock.window = Some(window));
            Ok(())
        }
        Ok(window) => {
            let _ = window.destroy();
            Ok(())
        }
        Err(error) => {
            if owns(&label) {
                DOCK.with_borrow_mut(|dock| dock.label = None);
            }
            Err(error.to_string())
        }
    }
}

fn watch_renderer(window: &WebviewWindow) {
    let label = window.label().to_owned();
    let app = window.app_handle().clone();
    let _ = window.with_webview(move |webview| unsafe {
        if let Ok(view) = webview.controller().CoreWebView2() {
            let mut token = 0;
            let _ = view.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                        if args.ProcessFailedKind(&mut kind).is_ok()
                            && matches!(
                                kind,
                                COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                                    | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                            )
                        {
                            let app_handle = app.clone();
                            let label = label.clone();
                            after_callback(&app, move || {
                                if owns(&label) {
                                    dismiss(&app_handle);
                                }
                            });
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
        }
    });
}

fn layout(page: Bounds, size: (f64, f64)) -> Bounds {
    let width = size.0.min(page.width);
    let height = size.1.min(page.height);
    Bounds {
        x: page.x + ((page.width - width) / 2.0).round(),
        y: page.y + page.height - height,
        width,
        height,
    }
}

fn placement(
    main: &WebviewWindow,
    page: Bounds,
    size: (f64, f64),
) -> tauri::Result<Option<Placement>> {
    if !main.is_visible()? || main.is_minimized()? {
        return Ok(None);
    }
    let scale = main.scale_factor()?;
    let client = main.inner_size()?.to_logical::<f64>(scale);
    let page = Bounds {
        width: page.width.min(client.width - page.x),
        height: page.height.min(client.height - page.y),
        ..page
    };
    let bounds = layout(page, size);
    if !bounds.has_area() {
        return Ok(None);
    }
    let origin = main.inner_position()?;
    Ok(Some(Placement {
        position: PhysicalPosition::new(
            origin.x.saturating_add((bounds.x * scale).round() as i32),
            origin.y.saturating_add((bounds.y * scale).round() as i32),
        ),
        size: PhysicalSize::new(
            ((bounds.width * scale).round() as u32).max(1),
            ((bounds.height * scale).round() as u32).max(1),
        ),
    }))
}

pub(super) fn refresh() {
    let Some(window) = current() else {
        return;
    };
    let app = window.app_handle();
    let tab = main_dock_tab();
    let stale = DOCK.with_borrow_mut(|dock| dock.clear_stale(tab.as_deref()));
    if stale && window::emit_renderer(&window, PRESENTATION, Value::Null).is_err() {
        dismiss(app);
        return;
    }
    if sync(&window).is_err() {
        dismiss(app);
    }
}

fn sync(window: &WebviewWindow) -> Result<(), String> {
    let app = window.app_handle();
    let main = app
        .get_webview_window("main")
        .ok_or("Main window is unavailable.")?;
    let (previous, dimensions) = DOCK.with_borrow(|dock| {
        let dimensions = (dock.ready && !dock.presentation.is_null()).then(|| {
            let (width, height) = dock.frame.dimensions();
            // A zero-height measurement still belongs to the mounted compositor.
            (width, height.max(1.0))
        });
        (dock.placement, dimensions)
    });
    let next = if let Some((page, size)) = main_page().zip(dimensions) {
        placement(&main, page, size).map_err(|error| error.to_string())?
    } else {
        None
    };
    if next == previous {
        return Ok(());
    }
    match next {
        Some(next) => {
            window
                .set_position(next.position)
                .and_then(|()| window.set_size(next.size))
                .and_then(|()| {
                    if previous.is_none() {
                        window.show()
                    } else {
                        Ok(())
                    }
                })
                .map_err(|error| error.to_string())?;
        }
        None => {
            relinquish_focus(&main, window);
            window.hide().map_err(|error| error.to_string())?;
        }
    }
    if owns(window.label()) {
        DOCK.with_borrow_mut(|dock| dock.placement = next);
        if previous.is_some() != next.is_some() {
            window::emit_to(app, "main", SHOWN, json!(next.is_some()))?;
        }
    }
    Ok(())
}

fn relinquish_focus(main: &WebviewWindow, dock: &WebviewWindow) {
    if dock.is_focused().unwrap_or(false)
        && main.is_visible().unwrap_or(false)
        && !main.is_minimized().unwrap_or(true)
    {
        let _ = main.set_focus();
        focus_main_renderer(main.app_handle());
    }
}

fn dismiss(app: &AppHandle) {
    let previous = DOCK.take();
    if let Some(window) = previous.window {
        if let Some(main) = app.get_webview_window("main") {
            relinquish_focus(&main, &window);
        }
        let _ = window.destroy();
    }
    if previous.placement.is_some() {
        let _ = window::emit_to(app, "main", SHOWN, json!(false));
    }
}

pub(super) fn shutdown() {
    if let Some(window) = DOCK.take().window {
        let _ = window.destroy();
    }
}

pub(super) fn page_loading(renderer: &str) {
    if owns(renderer) {
        DOCK.with_borrow_mut(|dock| {
            dock.ready = false;
            dock.frame.reset();
            if !dock.presentation.is_null() {
                dock.presentation["openrustDockScope"] = json!(uuid::Uuid::new_v4().to_string());
            }
        });
        refresh();
    }
}

pub(super) fn on_event(window: &tauri::Window, event: &WindowEvent) {
    if window.label() == "main" {
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) {
            refresh();
        }
        return;
    }
    if !owns(window.label()) {
        return;
    }
    let app = window.app_handle();
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            dismiss(app);
        }
        WindowEvent::Destroyed => {
            if DOCK.take().placement.is_some() {
                let _ = window::emit_to(app, "main", SHOWN, json!(false));
            }
        }
        _ => {}
    }
}

pub(super) fn preference_changed(app: &AppHandle, channel: &str, value: &Value) {
    if matches!(
        channel,
        "app:appearance-preference" | "app:language-preference" | "app:logo-color-preference"
    ) {
        let channel = channel.to_owned();
        let value = value.clone();
        let _ = app.run_on_main_thread(move || {
            super::pip::emit_renderer(&channel, &value);
            if let Some(window) = current() {
                let _ = window::emit_renderer(&window, &channel, value);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_switch_discards_the_previous_dock_scope_and_shrink() {
        let now = Instant::now();
        let mut dock = Dock {
            ready: true,
            presentation: json!({"openrustTabId": "first", "openrustDockScope": "old"}),
            ..Dock::default()
        };
        assert!(dock.accepts(Some("first"), Some("old")));
        assert!(dock.frame.accept(40, 450.0, 96.0, now));
        let stale_wake = dock.frame.arm_wake().unwrap();
        assert!(!dock.clear_stale(Some("first")));

        assert!(dock.clear_stale(Some("second")));
        dock.presentation = json!({"openrustTabId": "second", "openrustDockScope": "new"});
        assert!(!dock.accepts(Some("second"), Some("old")));
        assert!(dock.accepts(Some("second"), Some("new")));
        assert!(dock.frame.accept(1, 410.0, 192.0, now));
        assert!(!dock.frame.wake(stale_wake));
        assert_eq!(dock.frame.dimensions(), (410.0, 192.0));

        assert!(dock.clear_stale(None));
        assert!(dock.presentation.is_null());
        assert!(!dock.accepts(Some("second"), Some("new")));
    }
}
