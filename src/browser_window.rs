//! The trusted detached renderer controls browser chrome. Site content keeps its existing Wry view.

use super::{
    BROWSER_COORDINATE_MAX, BROWSER_DIMENSION_MAX, Bounds, NativeHost, pip, release_host, required,
    sync_view,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, PhysicalPosition, PhysicalSize, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

const LABEL_PREFIX: &str = "browser-window-";

pub(super) fn is_renderer_label(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}
const PAGE: &str = "browser-window.html";
const MODEL_EVENT: &str = "browser:window-model-event";
const WINDOW_EVENT: &str = "browser:window-event";
const MIN_WIDTH: f64 = 480.0;
const MIN_HEIGHT: f64 = 360.0;
const LIST_LIMIT: usize = 1_000;

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

#[derive(Default)]
struct State {
    window: Option<WebviewWindow>,
    creating: bool,
    model: Option<Value>,
    surface: Option<Bounds>,
    normal_bounds: Option<Bounds>,
}

pub(super) enum Request {
    Open(Option<Bounds>),
    Close,
    Focus,
    Dock,
    Publish(Value),
    Model,
    Action(Value),
}

impl Request {
    pub(super) fn authorized(&self, renderer: &str) -> bool {
        match self {
            Self::Dock | Self::Model | Self::Action(_) => owns(renderer),
            _ => renderer == "main",
        }
    }
}

pub(super) fn parse(channel: &str, payload: &Value) -> Option<Result<Request, String>> {
    Some(match channel {
        "browser:window-open" => {
            if payload.is_null() {
                Ok(Request::Open(None))
            } else {
                window_bounds(payload).map(|bounds| Request::Open(Some(bounds)))
            }
        }
        "browser:window-close" => Ok(Request::Close),
        "browser:window-focus" => Ok(Request::Focus),
        "browser:window-dock" => Ok(Request::Dock),
        "browser:window-model-publish" => validate_model(payload).map(Request::Publish),
        "browser:window-model-get" => Ok(Request::Model),
        "browser:window-action" => validate_action(payload).map(Request::Action),
        _ => return None,
    })
}

fn window_bounds(value: &Value) -> Result<Bounds, String> {
    let position = |key: &str| {
        value[key]
            .as_f64()
            .filter(|n: &f64| n.is_finite() && n.abs() <= BROWSER_COORDINATE_MAX)
            .ok_or_else(|| format!("Invalid browser window bound: {key}."))
    };
    let size = |key: &str| {
        value[key]
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.0 && *n <= BROWSER_DIMENSION_MAX)
            .ok_or_else(|| format!("Invalid browser window bound: {key}."))
    };
    Ok(Bounds {
        x: position("x")?,
        y: position("y")?,
        width: size("width")?,
        height: size("height")?,
    })
}

fn validate_model(value: &Value) -> Result<Value, String> {
    let record = value.as_object().ok_or("Invalid browser window model.")?;
    for key in ["tabs", "details", "history"] {
        if !record
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|entries| entries.len() <= LIST_LIMIT)
        {
            return Err("Invalid browser window model.".into());
        }
    }
    if !["canReopen", "canCloseTabs", "liveViewClipboard"]
        .iter()
        .all(|key| record.get(*key).is_some_and(Value::is_boolean))
        || !record
            .get("activeTabId")
            .is_some_and(|id| id.is_null() || required(id, "activeTabId", 128).is_ok())
        || !record.get("liveViewTabId").is_some_and(Value::is_null)
        || !record
            .get("shortcuts")
            .is_some_and(|value| value.is_null() || matches!(value.as_str(), Some("mac" | "pc")))
    {
        return Err("Invalid local browser window model.".into());
    }
    Ok(super::display_for_auxiliary(value.clone()))
}

fn validate_action(value: &Value) -> Result<Value, String> {
    let record = value.as_object().ok_or("Invalid browser window action.")?;
    let tab = |id: &Value| required(id, "tabId", 128).map(|_| ());
    match value["type"].as_str() {
        Some("activate" | "duplicate" | "reload" | "stop") => tab(&value["tabId"])?,
        Some("move")
            if value["index"]
                .as_u64()
                .is_some_and(|index| index <= 9_007_199_254_740_991) =>
        {
            tab(&value["tabId"])?
        }
        Some("navigate") if matches!(value["direction"].as_str(), Some("back" | "forward")) => {
            tab(&value["tabId"])?
        }
        Some("close") => {
            let tabs = value["tabIds"]
                .as_array()
                .filter(|tabs| tabs.len() <= LIST_LIMIT)
                .ok_or("Invalid browser window tab list.")?;
            for id in tabs {
                tab(id)?;
            }
        }
        Some("reopen") => {}
        Some("new-tab") => {
            if let Some(id) = record.get("afterId") {
                tab(id)?;
            }
        }
        Some("open-address") => {
            required(&value["url"], "url", 8192)?;
            if let Some(id) = record.get("tabId") {
                tab(id)?;
            }
        }
        _ => return Err("Invalid browser window action.".into()),
    }
    Ok(value.clone())
}

fn current() -> Option<WebviewWindow> {
    STATE.with_borrow(|state| state.window.clone())
}

pub(super) fn owns(renderer: &str) -> bool {
    STATE.with_borrow(|state| {
        state
            .window
            .as_ref()
            .is_some_and(|window| window.label() == renderer)
    })
}

pub(super) fn is_open() -> bool {
    STATE.with_borrow(|state| state.window.is_some())
}

pub(super) fn hwnd() -> Result<isize, String> {
    current()
        .ok_or("Browser window is unavailable.")?
        .hwnd()
        .map(|handle| handle.0 as isize)
        .map_err(|error| error.to_string())
}

pub(super) fn surface() -> Option<Bounds> {
    STATE.with_borrow(|state| state.surface)
}

pub(super) fn set_surface(visible: bool, bounds: Option<Bounds>) {
    STATE.with_borrow_mut(|state| {
        state.surface = if visible {
            bounds.or(state.surface).filter(|bounds| bounds.has_area())
        } else {
            None
        };
    });
}

pub(super) fn dispatch(app: &AppHandle, request: Request) -> Result<Value, String> {
    match request {
        Request::Open(saved) => return open(app, saved).map(bounds_value),
        Request::Close => close(app, None)?,
        Request::Focus => {
            if let Some(window) = current() {
                if window.is_minimized().map_err(|error| error.to_string())? {
                    window.unminimize().map_err(|error| error.to_string())?;
                }
                window
                    .show()
                    .and_then(|()| window.set_focus())
                    .map_err(|error| error.to_string())?;
            }
        }
        Request::Dock => close(app, Some("dock"))?,
        Request::Publish(model) => {
            STATE.with_borrow_mut(|state| state.model = Some(model.clone()));
            if let Some(window) = current() {
                emit_renderer(&window, MODEL_EVENT, model)?;
            }
        }
        Request::Model => {
            return Ok(STATE
                .with_borrow(|state| state.model.clone())
                .unwrap_or(Value::Null));
        }
        Request::Action(action) => emit_to(
            app,
            "main",
            WINDOW_EVENT,
            json!({"type": "action", "action": action}),
        )?,
    }
    Ok(Value::Null)
}

pub(super) fn emit_renderer(
    window: &WebviewWindow,
    channel: &str,
    value: Value,
) -> Result<(), String> {
    // Secondary renderers do not have access to Tauri's application event bus.
    let payload = json!({"channel": channel, "value": value});
    let encoded = Value::String(payload.to_string());
    window.eval(format!("window.dispatchEvent(new CustomEvent('openrust-browser-renderer-event', {{ detail: JSON.parse({encoded}) }}));"))
        .map_err(|error| error.to_string())
}

pub(super) fn emit_to(
    app: &AppHandle,
    label: &str,
    channel: &str,
    value: Value,
) -> Result<(), String> {
    app.emit_to(
        EventTarget::labeled(label),
        "openbot-ipc",
        json!({"channel": channel, "value": value}),
    )
    .map_err(|error| error.to_string())
}

pub(super) fn bounds_value(bounds: Bounds) -> Value {
    json!({"x": bounds.x, "y": bounds.y, "width": bounds.width, "height": bounds.height})
}

pub(super) fn read_bounds(window: &WebviewWindow) -> tauri::Result<Bounds> {
    let scale = window.scale_factor()?;
    let position = window.outer_position()?.to_logical::<f64>(scale);
    let size = window.outer_size()?.to_logical::<f64>(scale);
    Ok(Bounds {
        x: position.x.round(),
        y: position.y.round(),
        width: size.width.round(),
        height: size.height.round(),
    })
}

fn normal_bounds(window: &WebviewWindow) -> Option<Bounds> {
    if window.is_minimized().ok()? || window.is_maximized().ok()? {
        return STATE.with_borrow(|state| state.normal_bounds);
    }
    read_bounds(window).ok()
}

fn open(app: &AppHandle, saved: Option<Bounds>) -> Result<Bounds, String> {
    if let Some(window) = current() {
        return normal_bounds(&window)
            .ok_or_else(|| "Browser window bounds are unavailable.".into());
    }
    if STATE.with_borrow_mut(|state| std::mem::replace(&mut state.creating, true)) {
        return Err("The browser window is starting. Try again.".into());
    }
    let result = pip::close_for_switch(app).and_then(|()| create(app, saved));
    STATE.with_borrow_mut(|state| state.creating = false);
    result
}

fn create(app: &AppHandle, saved: Option<Bounds>) -> Result<Bounds, String> {
    let main = app
        .get_webview_window("main")
        .ok_or("Main window is unavailable.")?;
    let mut trusted = main.url().map_err(|error| error.to_string())?;
    trusted.set_path(&format!("/{PAGE}"));
    trusted.set_query(None);
    trusted.set_fragment(None);
    let label = format!("{LABEL_PREFIX}{}", uuid::Uuid::new_v4());
    let (bounds, scale) = placement(&main, saved).map_err(|error| error.to_string())?;
    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::App(PAGE.into()))
        .title("OpenRust Browser")
        .theme(main.theme().ok())
        .visible(false)
        .inner_size(bounds.width, bounds.height)
        .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
        .drag_and_drop(false)
        .on_navigation(move |url| url == &trusted)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .build()
        .map_err(|error| error.to_string())?;
    STATE.with_borrow_mut(|state| {
        state.window = Some(window.clone());
        state.normal_bounds = Some(bounds);
    });
    let result = apply_placement(&window, bounds, scale)
        .map_err(|error| error.to_string())
        .and_then(|()| sync_view())
        .and_then(|()| {
            window
                .show()
                .and_then(|()| window.set_focus())
                .map_err(|error| error.to_string())
        });
    if let Err(error) = result {
        let _ = close(app, None);
        return Err(error);
    }
    let actual = normal_bounds(&window).unwrap_or(bounds);
    STATE.with_borrow_mut(|state| state.normal_bounds = Some(actual));
    Ok(actual)
}

pub(super) fn apply_placement(
    window: &WebviewWindow,
    bounds: Bounds,
    scale: f64,
) -> tauri::Result<()> {
    window.set_position(PhysicalPosition::new(
        (bounds.x * scale).round() as i32,
        (bounds.y * scale).round() as i32,
    ))?;
    let outer = window.outer_size()?;
    let inner = window.inner_size()?;
    let width = ((bounds.width * scale).round() as u32)
        .saturating_sub(outer.width.saturating_sub(inner.width));
    let height = ((bounds.height * scale).round() as u32)
        .saturating_sub(outer.height.saturating_sub(inner.height));
    window.set_size(PhysicalSize::new(width, height))
}

pub(super) fn work_areas(main: &WebviewWindow) -> tauri::Result<Vec<(Bounds, f64)>> {
    Ok(main
        .available_monitors()?
        .into_iter()
        .map(|monitor| {
            let scale = monitor.scale_factor();
            let area = monitor.work_area();
            let position = area.position.to_logical::<f64>(scale);
            let size = area.size.to_logical::<f64>(scale);
            (
                Bounds {
                    x: position.x,
                    y: position.y,
                    width: size.width,
                    height: size.height,
                },
                scale,
            )
        })
        .collect())
}

fn placement(main: &WebviewWindow, saved: Option<Bounds>) -> tauri::Result<(Bounds, f64)> {
    let areas = work_areas(main)?;
    if let Some(saved) = saved {
        if let Some((area, scale)) = areas.iter().find(|(area, _)| intersects(saved, *area)) {
            let width = saved.width.max(MIN_WIDTH).min(area.width);
            let height = saved.height.max(MIN_HEIGHT).min(area.height);
            return Ok((
                Bounds {
                    x: saved.x.min(area.x + area.width - width).max(area.x),
                    y: saved.y.min(area.y + area.height - height).max(area.y),
                    width,
                    height,
                },
                *scale,
            ));
        }
    }
    let main_bounds = read_bounds(main)?;
    let main_scale = main.scale_factor()?;
    let center = Bounds {
        x: main_bounds.x + main_bounds.width / 2.0,
        y: main_bounds.y + main_bounds.height / 2.0,
        width: 1.0,
        height: 1.0,
    };
    let main_area = areas
        .iter()
        .position(|(area, _)| intersects(center, *area))
        .unwrap_or(0);
    if let Some((_, other)) = areas.iter().enumerate().find(|(i, _)| *i != main_area) {
        return Ok(*other);
    }
    let (area, scale) = areas
        .get(main_area)
        .copied()
        .unwrap_or((main_bounds, main_scale));
    let width = area.width.min(1200.0);
    let height = area.height.min(820.0);
    Ok((
        Bounds {
            x: area.x + (area.width - width) / 2.0,
            y: area.y + (area.height - height) / 2.0,
            width,
            height,
        },
        scale,
    ))
}

pub(super) fn intersects(a: Bounds, b: Bounds) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn forget_window() -> Option<WebviewWindow> {
    STATE.with_borrow_mut(|state| {
        state.surface = None;
        state.normal_bounds = None;
        state.window.take()
    })
}

fn close(app: &AppHandle, reason: Option<&str>) -> Result<(), String> {
    let Some(window) = current() else {
        return Ok(());
    };
    // Keep the host alive until every native child is safely back in the main window.
    if let Err(error) = release_host(app, NativeHost::Detached) {
        let _ = sync_view();
        return Err(error);
    }
    let surface = surface();
    let bounds = normal_bounds(&window);
    forget_window();
    if let Err(error) = window.destroy() {
        STATE.with_borrow_mut(|state| {
            state.window = Some(window);
            state.surface = surface;
            state.normal_bounds = bounds;
        });
        let _ = sync_view();
        return Err(error.to_string());
    }
    if let Some(reason) = reason {
        emit_to(app, "main", WINDOW_EVENT, json!({"type": reason}))?;
    }
    sync_view()
}

pub(super) fn close_for_switch(app: &AppHandle) -> Result<(), String> {
    if STATE.with_borrow(|state| state.creating) {
        return Err("The detached browser window is starting. Try again.".into());
    }
    close(app, None)
}

pub(super) fn main_page_loading(app: &AppHandle) {
    STATE.with_borrow_mut(|state| state.model = None);
    let _ = close(app, None);
}

pub(super) fn shutdown() {
    if let Some(window) = forget_window() {
        let _ = window.destroy();
    }
}

pub(super) fn on_event(window: &tauri::Window, event: &WindowEvent) {
    if !owns(window.label()) {
        return;
    }
    let app = window.app_handle();
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let _ = close(app, Some("hide"));
        }
        WindowEvent::Destroyed => {
            forget_window();
            super::forget_destroyed_views(NativeHost::Detached);
            let _ = emit_to(app, "main", WINDOW_EVENT, json!({"type": "hide"}));
        }
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            if let Some(bounds) = current().and_then(|window| normal_bounds(&window)) {
                STATE.with_borrow_mut(|state| state.normal_bounds = Some(bounds));
                let _ = emit_to(
                    app,
                    "main",
                    WINDOW_EVENT,
                    json!({"type": "bounds-changed", "bounds": bounds_value(bounds)}),
                );
            }
        }
        _ => {}
    }
}
