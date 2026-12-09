//! Picture-in-picture hosts the active local tab without rebuilding its WebView2 controller.

use super::{Bounds, NativeHost, forget_destroyed_views, release_host, sync_view, window};
use serde_json::{Value, json};
use std::cell::RefCell;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

const PAGE: &str = "browser-pip.html";
const LABEL_PREFIX: &str = "browser-pip-";
const EVENT: &str = "browser:picture-in-picture-event";
const MIN_WIDTH: f64 = 300.0;
const MIN_HEIGHT: f64 = 220.0;

thread_local! {
    static PIP: RefCell<State> = RefCell::new(State::default());
}

#[derive(Default)]
struct State {
    label: Option<String>,
    window: Option<WebviewWindow>,
    surface: Option<Bounds>,
    normal_bounds: Option<Bounds>,
}

pub(super) enum Request {
    Open(Option<Bounds>),
    Close,
    Dock,
    Hide,
    Drag,
}

impl Request {
    pub(super) fn authorized(&self, renderer: &str) -> bool {
        match self {
            Self::Open(_) | Self::Close => renderer == "main",
            Self::Dock | Self::Hide | Self::Drag => owns(renderer),
        }
    }
}

pub(super) fn parse(channel: &str, value: &Value) -> Option<Result<Request, String>> {
    Some(match channel {
        // coverage-partial: browser:picture-in-picture-open — janela flutuante para a aba WebView2 local; transmissão remota pendente
        "browser:picture-in-picture-open" if value.is_null() => Ok(Request::Open(None)),
        "browser:picture-in-picture-open" => {
            saved_bounds(value).map(|bounds| Request::Open(Some(bounds)))
        }
        "browser:picture-in-picture-close" => Ok(Request::Close),
        "browser:picture-in-picture-dock" => Ok(Request::Dock),
        "browser:picture-in-picture-hide" => Ok(Request::Hide),
        "openrust:browser-pip-drag" => Ok(Request::Drag),
        _ => return None,
    })
}

fn saved_bounds(value: &Value) -> Result<Bounds, String> {
    let bound = |field: &str| {
        value[field]
            .as_f64()
            .filter(|number| number.is_finite())
            .ok_or_else(|| format!("Invalid browser bound: {field}."))
    };
    Ok(Bounds {
        x: bound("x")?,
        y: bound("y")?,
        width: bound("width")?,
        height: bound("height")?,
    })
}

pub(super) fn dispatch(app: &AppHandle, request: Request) -> Result<Value, String> {
    match request {
        Request::Open(saved) => return open(app, saved).map(window::bounds_value),
        Request::Close => close(app, None)?,
        Request::Dock => close(app, Some("dock"))?,
        Request::Hide => close(app, Some("hide"))?,
        Request::Drag => current()
            .ok_or("The floating browser is unavailable.")?
            .start_dragging()
            .map_err(|error| error.to_string())?,
    }
    Ok(Value::Null)
}

pub(super) fn is_renderer_label(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

pub(super) fn owns(label: &str) -> bool {
    PIP.with_borrow(|state| state.label.as_deref() == Some(label))
}

pub(super) fn is_open() -> bool {
    PIP.with_borrow(|state| state.window.is_some())
}

fn current() -> Option<WebviewWindow> {
    PIP.with_borrow(|state| state.window.clone())
}

pub(super) fn hwnd() -> Result<isize, String> {
    current()
        .ok_or("The floating browser is unavailable.")?
        .hwnd()
        .map(|handle| handle.0 as isize)
        .map_err(|error| error.to_string())
}

pub(super) fn surface() -> Option<Bounds> {
    PIP.with_borrow(|state| state.surface)
}

pub(super) fn set_surface(visible: bool, bounds: Option<Bounds>) {
    PIP.with_borrow_mut(|state| {
        state.surface = if visible {
            bounds.or(state.surface).filter(|bounds| bounds.has_area())
        } else {
            None
        };
    });
}

pub(super) fn emit_renderer(channel: &str, value: &Value) {
    if let Some(window) = current() {
        let _ = window::emit_renderer(&window, channel, value.clone());
    }
}

fn open(app: &AppHandle, saved: Option<Bounds>) -> Result<Bounds, String> {
    if let Some(window) = current() {
        window.show().map_err(|error| error.to_string())?;
        return window::read_bounds(&window).map_err(|error| error.to_string());
    }
    let label = format!("{LABEL_PREFIX}{}", uuid::Uuid::new_v4());
    let reserved = PIP.with_borrow_mut(|state| {
        if state.label.is_some() {
            return false;
        }
        state.label = Some(label.clone());
        true
    });
    if !reserved {
        return Err("The floating browser is starting. Try again.".into());
    }
    let result = window::close_for_switch(app).and_then(|()| create(app, &label, saved));
    if result.is_err() && owns(&label) {
        let _ = close(app, None);
    }
    result
}

fn create(app: &AppHandle, label: &str, saved: Option<Bounds>) -> Result<Bounds, String> {
    let main = app
        .get_webview_window("main")
        .ok_or("Main window is unavailable.")?;
    let trusted = main
        .url()
        .map_err(|error| error.to_string())?
        .join(PAGE)
        .map_err(|error| error.to_string())?;
    let main_bounds = window::read_bounds(&main).map_err(|error| error.to_string())?;
    let main_scale = main.scale_factor().map_err(|error| error.to_string())?;
    let areas = window::work_areas(&main).map_err(|error| error.to_string())?;
    let (bounds, scale) = placement(saved, (main_bounds, main_scale), &areas);
    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::App(PAGE.into()))
        .title("OpenRust Browser")
        .theme(main.theme().ok())
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .maximizable(false)
        .minimizable(false)
        .visible(false)
        .focused(false)
        .drag_and_drop(false)
        .inner_size(bounds.width, bounds.height)
        .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
        .on_navigation(move |url| url == &trusted)
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .build()
        .map_err(|error| error.to_string())?;
    if !owns(label) {
        let _ = window.destroy();
        return Err("The floating browser was closed while opening.".into());
    }
    PIP.with_borrow_mut(|state| state.window = Some(window.clone()));
    window::apply_placement(&window, bounds, scale).map_err(|error| error.to_string())?;
    sync_view()?;
    window.show().map_err(|error| error.to_string())?;
    let actual = window::read_bounds(&window).unwrap_or(bounds);
    PIP.with_borrow_mut(|state| state.normal_bounds = Some(actual));
    Ok(actual)
}

fn placement(saved: Option<Bounds>, main: (Bounds, f64), areas: &[(Bounds, f64)]) -> (Bounds, f64) {
    let center_x = main.0.x + main.0.width / 2.0;
    let center_y = main.0.y + main.0.height / 2.0;
    let main_area = areas
        .iter()
        .copied()
        .find(|(area, _)| {
            (area.x..=area.x + area.width).contains(&center_x)
                && (area.y..=area.y + area.height).contains(&center_y)
        })
        .or_else(|| areas.first().copied())
        .unwrap_or(main);
    let (area, scale) = saved
        .and_then(|bounds| {
            areas
                .iter()
                .copied()
                .find(|(area, _)| window::intersects(bounds, *area))
        })
        .unwrap_or(main_area);
    let width = saved
        .map_or(420.0, |bounds| bounds.width.max(MIN_WIDTH))
        .min(area.width);
    let height = saved
        .map_or(300.0, |bounds| bounds.height.max(MIN_HEIGHT))
        .min(area.height);
    let x = saved.map_or(area.x + area.width - width - 16.0, |bounds| bounds.x);
    let y = saved.map_or(area.y + area.height - height - 16.0, |bounds| bounds.y);
    (
        Bounds {
            x: x.min(area.x + area.width - width).max(area.x).round(),
            y: y.min(area.y + area.height - height).max(area.y).round(),
            width: width.round(),
            height: height.round(),
        },
        scale,
    )
}

fn close(app: &AppHandle, reason: Option<&str>) -> Result<(), String> {
    if !is_open() {
        PIP.take();
        return Ok(());
    }
    // The native page windows must leave the PiP HWND before Windows destroys it.
    if let Err(error) = release_host(app, NativeHost::Pip) {
        let _ = sync_view();
        return Err(error);
    }
    let previous = PIP.take();
    if let Some(window) = &previous.window
        && let Err(error) = window.destroy()
    {
        PIP.with_borrow_mut(|state| *state = previous);
        let _ = sync_view();
        return Err(error.to_string());
    }
    if let Some(reason) = reason {
        let _ = window::emit_to(app, "main", EVENT, json!({"type": reason}));
    }
    sync_view()
}

pub(super) fn close_for_switch(app: &AppHandle) -> Result<(), String> {
    if PIP.with_borrow(|state| state.label.is_some() && state.window.is_none()) {
        return Err("The floating browser is starting. Try again.".into());
    }
    close(app, None)
}

pub(super) fn shutdown() {
    if let Some(window) = PIP.take().window {
        let _ = window.destroy();
    }
}

pub(super) fn main_page_loading(app: &AppHandle) {
    let _ = close(app, None);
}

pub(super) fn page_loading(renderer: &str) {
    if owns(renderer) {
        set_surface(false, None);
        let _ = sync_view();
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
            PIP.take();
            forget_destroyed_views(NativeHost::Pip);
            let _ = window::emit_to(app, "main", EVENT, json!({"type": "hide"}));
            let _ = sync_view();
        }
        WindowEvent::Moved(_)
        | WindowEvent::Resized(_)
        | WindowEvent::ScaleFactorChanged { .. } => {
            if let Some(bounds) = current().and_then(|window| window::read_bounds(&window).ok()) {
                let changed = PIP
                    .with_borrow_mut(|state| state.normal_bounds.replace(bounds) != Some(bounds));
                if changed {
                    let _ = window::emit_to(
                        app,
                        "main",
                        EVENT,
                        json!({"type": "bounds-changed", "bounds": window::bounds_value(bounds)}),
                    );
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> Bounds {
        Bounds {
            x,
            y,
            width,
            height,
        }
    }

    fn dimensions(bounds: Bounds) -> (f64, f64, f64, f64) {
        (bounds.x, bounds.y, bounds.width, bounds.height)
    }

    #[test]
    fn opens_at_the_lower_right_of_the_main_monitor() {
        let main = (bounds(0.0, 0.0, 1280.0, 820.0), 1.0);
        let other = (bounds(-1600.0, -120.0, 1600.0, 900.0), 1.25);
        let (actual, scale) = placement(None, main, &[other, main]);
        assert_eq!(dimensions(actual), (844.0, 504.0, 420.0, 300.0));
        assert_eq!(scale, 1.0);
    }

    #[test]
    fn keeps_saved_bounds_on_their_monitor_and_enforces_the_minimum_size() {
        let main = (bounds(0.0, 0.0, 1280.0, 820.0), 1.0);
        let other = (bounds(-1600.0, -120.0, 1600.0, 900.0), 1.25);
        let saved = bounds(-1700.0, -150.0, 200.0, 110.0);
        let (actual, scale) = placement(Some(saved), main, &[main, other]);
        assert_eq!(dimensions(actual), (-1600.0, -120.0, 300.0, 220.0));
        assert_eq!(scale, 1.25);
    }

    #[test]
    fn brings_bounds_from_a_removed_monitor_onto_the_main_work_area() {
        let main = (bounds(0.0, 0.0, 1280.0, 820.0), 1.0);
        let saved = bounds(9000.0, -3000.0, 1800.0, 1000.0);
        let (actual, _) = placement(Some(saved), main, &[main]);
        assert_eq!(dimensions(actual), (0.0, 0.0, 1280.0, 820.0));
    }
}
