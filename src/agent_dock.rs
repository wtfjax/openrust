use crate::{
    agent_dock_displays::{self, DesktopDisplay},
    agent_dock_drag::{DragState, Phase, moved_event},
    agent_dock_layout::{
        Bounds, DisplayChoice, Layout, display_offset, extent_valid, local_action, message_action,
    },
    dynamic_island_input::{Change, INPUT_REGION, InputState},
    dynamic_island_windows_input::WindowsInput,
    ipc::Backend,
    overlay_actions::Message,
    secondary_windows::on_ui,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Webview, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use url::Url;

pub(crate) const PREFIX: &str = "agent-dock-";
const PAGE: &str = "helper.html?surface=agent-dock";
const PUBLISH: &str = "agent-dock:publish-presentation";
const GET: &str = "agent-dock:get-presentation";
const PRESENTATION: &str = "agent-dock:presentation";
// coverage-partial: agent-dock:perform-action — envia mensagens e opera assentos, threads e pedidos locais; faltam servidores remotos e resolução de takeover.
const PERFORM: &str = "agent-dock:perform-action";
// coverage-partial: agent-dock:action — emite ações locais e abertura de threads para a janela principal; faltam servidores remotos e resolução de takeover.
const ACTION: &str = "agent-dock:action";
const CLOSE_CHAT: &str = "agent-dock:close-chat";
const INTERACTIVE: &str = "agent-dock:set-interactive";
const REGION: &str = "agent-dock:set-input-region";
const EXTENT: &str = "agent-dock:set-extent";
const DRAG: &str = "agent-dock:drag";
const MOVED: &str = "agent-dock:moved";
const REJECTED: &str = "Rejected Agent Dock IPC request from this window.";

#[derive(Default)]
pub(crate) struct AgentDock {
    state: Mutex<State>,
    updates: Mutex<()>,
    following: AtomicBool,
}

#[derive(Default)]
struct State {
    presentation: Value,
    windows: HashMap<u64, Overlay>,
    main: Option<Url>,
    chat_owner: Option<String>,
    drag: DragState,
    closed: bool,
}

#[derive(Clone)]
struct Overlay {
    label: String,
    url: Url,
    input: InputState,
    zoom: f64,
    placement: Option<Placement>,
}

#[derive(Clone, Copy)]
struct Placement {
    monitor: Bounds,
    work_area: Bounds,
    window: Bounds,
}

impl Placement {
    fn position(self, offset: f64) -> PhysicalPosition<i32> {
        PhysicalPosition::new(
            self.window.x,
            self.work_area.dock_y(self.window.height, offset),
        )
    }
}

impl State {
    fn helper(&self, label: &str, window: &str, url: &Url) -> Option<(u64, &Overlay)> {
        (!self.closed && label == window).then_some(())?;
        self.windows
            .iter()
            .find(|(_, entry)| entry.label == label && &entry.url == url)
            .map(|(display, entry)| (*display, entry))
    }
}

pub(crate) fn owns_ipc(channel: &str, renderer: &str) -> bool {
    channel.starts_with("agent-dock:") || renderer.starts_with(PREFIX)
}

pub(crate) async fn invoke(
    backend: Arc<Backend>,
    view: Webview,
    channel: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    let url = view.url().map_err(|_| REJECTED)?;
    let app = view.app_handle().clone();
    let dock = &backend.agent_dock;
    let value = args.into_iter().next().unwrap_or(Value::Null);
    if channel == PUBLISH
        && crate::ipc::main_webview_url_allowed(&view, &url)
        && agent_dock_displays::is_main_document(&url)
    {
        let layout = Layout::parse(&value)?;
        if value.to_string().len() > 8_000_000 {
            return Err("Agent Dock presentation is too large.".into());
        }
        return tauri::async_runtime::spawn_blocking(move || {
            let dock = &backend.agent_dock;
            let _update = dock.updates.lock().unwrap();
            let changed = {
                let mut state = dock.state.lock().unwrap();
                if state.closed {
                    return Err(REJECTED.into());
                }
                let changed = state.presentation != value;
                state.drag.acknowledge(&value);
                state.presentation = value.clone();
                state.main = Some(url.clone());
                changed
            };
            dock.reconcile(&app, &url, &value, layout, changed)?;
            Ok(Value::Null)
        })
        .await
        .map_err(|error| error.to_string())?;
    }

    let generation = {
        let state = dock.state.lock().unwrap();
        let (_, entry) = state
            .helper(view.label(), view.window().label(), &url)
            .ok_or(REJECTED)?;
        if channel == GET {
            return Ok(state.presentation.clone());
        }
        entry.input.generation()
    };
    if channel == DRAG {
        let phase = Phase::parse(&value)?;
        let label = view.label().to_owned();
        return tauri::async_runtime::spawn_blocking(move || {
            let _update = backend.agent_dock.updates.lock().unwrap();
            on_ui(&app, move |app| {
                app.state::<Arc<Backend>>()
                    .agent_dock
                    .drag(&app, &label, &url, generation, phase)?;
                Ok(Value::Null)
            })
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    if channel == PERFORM {
        let label = view.label().to_owned();
        return tauri::async_runtime::spawn_blocking(move || {
            let message = {
                let _update = backend.agent_dock.updates.lock().unwrap();
                on_ui(&app, move |app| {
                    app.state::<Arc<Backend>>()
                        .agent_dock
                        .perform(&app, &label, &url, generation, &value)
                })?
            };
            if let Some(message) = message
                && let Some(event) = backend.send_overlay_message(&message)?
            {
                // The thread already exists. A renderer reload must not turn a
                // successful send into a retry.
                let _ = on_ui(&app, move |app| emit(&main_window(&app)?, ACTION, &event));
            }
            Ok(Value::Null)
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    let change = match channel.as_str() {
        REGION => Change::parse(INPUT_REGION, &value)?,
        INTERACTIVE => Change::keyboard(&value, false)?,
        // The original adjusts the native extent only for macOS panels.
        EXTENT if extent_valid(&value) => return Ok(Value::Null),
        EXTENT => return Err("Agent Dock extent is invalid.".into()),
        "app:get-info" => return Ok(crate::app_channels::app_info()),
        "app:get-language-preference"
        | "app:get-logo-color-preference"
        | "app:get-appearance-preference" => {
            return Ok(crate::prefs::current(&backend, &channel).unwrap_or(Value::Null));
        }
        _ => return Err(REJECTED.into()),
    };
    let label = view.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let _update = backend.agent_dock.updates.lock().unwrap();
        on_ui(&app, move |app| {
            let window = app.get_webview_window(&label).ok_or(REJECTED)?;
            if !window.url().is_ok_and(|current| current == url) {
                return Err(REJECTED.into());
            }
            app.state::<Arc<Backend>>().agent_dock.update_input(
                &window,
                Some(generation),
                change,
            )?;
            Ok(Value::Null)
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

impl AgentDock {
    fn drag(
        &self,
        app: &AppHandle,
        label: &str,
        url: &Url,
        generation: u64,
        phase: Phase,
    ) -> Result<(), String> {
        let window = app.get_webview_window(label).ok_or(REJECTED)?;
        if !window.url().is_ok_and(|current| &current == url) {
            return Err(REJECTED.into());
        }
        let (display, placement) = {
            let state = self.state.lock().unwrap();
            let (display, entry) = state
                .helper(label, label, url)
                .filter(|(_, entry)| entry.input.generation() == generation)
                .ok_or(REJECTED)?;
            if phase != Phase::Start && !state.drag.owns(display) {
                return Ok(());
            }
            (display, entry.placement.ok_or(REJECTED)?)
        };
        if !window
            .current_monitor()
            .ok()
            .flatten()
            .is_some_and(|monitor| monitor_bounds(&monitor) == placement.monitor)
        {
            self.state.lock().unwrap().drag.cancel(display);
            return Err("The Agent Dock display changed during the drag.".into());
        }

        let pointer = app.cursor_position();
        if phase == Phase::Start {
            let pointer = pointer.map_err(|error| error.to_string())?;
            let y = window
                .outer_position()
                .map_err(|error| error.to_string())?
                .y;
            let mut state = self.state.lock().unwrap();
            let offset = state.drag.offset(display).unwrap_or_else(|| {
                placement
                    .work_area
                    .dock_offset(placement.window.height, f64::from(y))
            });
            state.drag.start(display, pointer.y, y, offset);
            return Ok(());
        }
        let pointer_y = match pointer {
            Ok(position) => Some(position.y),
            Err(_) if phase == Phase::End => None,
            Err(error) => return Err(error.to_string()),
        };
        let offset = self.state.lock().unwrap().drag.calculate(
            display,
            pointer_y,
            placement.work_area,
            placement.window.height,
        );
        if let Some(offset) = offset {
            let position = placement.position(offset);
            if window.outer_position().ok() != Some(position)
                && let Err(error) = window.set_position(position)
            {
                self.state.lock().unwrap().drag.cancel(display);
                return Err(error.to_string());
            }
            let finished = self
                .state
                .lock()
                .unwrap()
                .drag
                .applied(display, phase, offset);
            if finished {
                let main = main_window(app)?;
                emit(
                    &main,
                    MOVED,
                    &moved_event(display, offset, placement.monitor),
                )?;
            }
        }
        Ok(())
    }

    fn perform(
        &self,
        app: &AppHandle,
        label: &str,
        url: &Url,
        generation: u64,
        input: &Value,
    ) -> Result<Option<Message>, String> {
        let dock = app.get_webview_window(label).ok_or(REJECTED)?;
        if !dock.url().is_ok_and(|current| &current == url) {
            return Err(REJECTED.into());
        }
        let (main, action, previous_owner) = {
            let mut state = self.state.lock().unwrap();
            if !state
                .helper(label, label, url)
                .is_some_and(|(_, entry)| entry.input.generation() == generation)
            {
                return Err(REJECTED.into());
            }
            if matches!(input["type"].as_str(), Some("send" | "start-thread")) {
                return message_action(input, &state.presentation).map(Some);
            }
            let main = main_window(app)?;
            let action = local_action(input, &state.presentation)?;
            if action.event["type"] == "open-browser-takeover"
                && !action.event["agentId"]
                    .as_str()
                    .zip(action.event["tabId"].as_str())
                    .is_some_and(|(agent, tab)| crate::browser_runtime::has_agent_tab(agent, tab))
            {
                return Err(REJECTED.into());
            }
            let previous_owner = if action.event["type"] == "open-chat" {
                let previous = state.chat_owner.as_deref();
                if action.event["seat"].is_null() {
                    if previous != Some(label) {
                        return Ok(None);
                    }
                    state.chat_owner = None;
                    None
                } else {
                    state
                        .chat_owner
                        .replace(label.into())
                        .filter(|previous| previous != label)
                }
            } else {
                None
            };
            (main, action, previous_owner)
        };
        if let Some(previous) = previous_owner
            && let Some(window) = app.get_webview_window(&previous)
        {
            let _ = emit(&window, CLOSE_CHAT, &Value::Null);
        }
        if action.reveal {
            crate::tray::show_window(app);
        }
        emit(&main, ACTION, &action.event)?;
        Ok(None)
    }

    fn reconcile(
        &self,
        app: &AppHandle,
        root: &Url,
        value: &Value,
        layout: Option<Layout>,
        changed: bool,
    ) -> Result<(), String> {
        let main = app.get_webview_window("main").ok_or(REJECTED)?;
        let mut desired = Vec::new();
        if let Some(layout) = layout {
            let window = main.as_ref().window();
            let displays = agent_dock_displays::snapshot(&window)?;
            let connected: Vec<_> = displays.iter().map(DesktopDisplay::id).collect();
            self.state.lock().unwrap().drag.retain_connected(&connected);
            let current = window
                .current_monitor()
                .map_err(|error| error.to_string())?;
            for display in selected(&displays, layout.display, current.as_ref()) {
                let area = display.monitor.work_area();
                let work_area = Bounds {
                    x: area.position.x,
                    y: area.position.y,
                    width: area.size.width,
                    height: area.size.height,
                };
                let monitor = monitor_bounds(&display.monitor);
                let id = display.id();
                let offset = self
                    .state
                    .lock()
                    .unwrap()
                    .drag
                    .offset(id)
                    .unwrap_or_else(|| display_offset(value, id, monitor, &connected));
                let bounds = layout.placement(work_area, display.monitor.scale_factor(), offset);
                if bounds.width > 0 && bounds.height > 0 {
                    desired.push((
                        id,
                        Placement {
                            monitor,
                            work_area,
                            window: bounds,
                        },
                        layout.zoom,
                    ));
                }
            }
        }
        let (obsolete, close_owned_chat) = {
            let mut state = self.state.lock().unwrap();
            let remove: Vec<_> = state
                .windows
                .keys()
                .copied()
                .filter(|id| !desired.iter().any(|(wanted, _, _)| wanted == id))
                .collect();
            let obsolete = remove
                .into_iter()
                .filter_map(|id| {
                    state.drag.cancel(id);
                    state.windows.remove(&id)
                })
                .collect::<Vec<_>>();
            let close_owned_chat = state
                .chat_owner
                .as_ref()
                .is_some_and(|owner| obsolete.iter().any(|entry| &entry.label == owner));
            if close_owned_chat {
                state.chat_owner = None;
            }
            (obsolete, close_owned_chat)
        };
        if !obsolete.is_empty() {
            on_ui(app, move |app| {
                for entry in obsolete {
                    close(&app, entry);
                }
                if close_owned_chat {
                    notify_chat_closed(&app);
                }
                Ok(())
            })?;
        }
        for (id, placement, zoom) in desired {
            let existing = self.state.lock().unwrap().windows.get(&id).cloned();
            if let Some(entry) = existing
                && let Some(window) = app.get_webview_window(&entry.label)
            {
                let presentation = changed.then(|| value.clone());
                on_ui(app, move |app| {
                    let backend = app.state::<Arc<Backend>>();
                    backend.agent_dock.configure(&window, placement, zoom)?;
                    if let Some(presentation) = presentation {
                        emit(&window, PRESENTATION, &presentation)?;
                    }
                    Ok(())
                })?;
            } else {
                self.open(app, id, root, placement, zoom)?;
            }
        }
        Ok(())
    }

    fn open(
        &self,
        app: &AppHandle,
        id: u64,
        root: &Url,
        placement: Placement,
        zoom: f64,
    ) -> Result<(), String> {
        let label = format!("{PREFIX}{}", uuid::Uuid::new_v4());
        let url = root.join(PAGE).map_err(|error| error.to_string())?;
        let mut input = InputState::default();
        input.begin_document();
        {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(REJECTED.into());
            }
            state.drag.cancel(id);
            state.windows.insert(
                id,
                Overlay {
                    label: label.clone(),
                    url: url.clone(),
                    input,
                    zoom: 1.0,
                    placement: None,
                },
            );
        }
        let allowed = url.clone();
        let result = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
            .title("OpenRust Agent Dock")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .resizable(false)
            .minimizable(false)
            .maximizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .zoom_hotkeys_enabled(false)
            .disable_drag_drop_handler()
            .visible(false)
            .focused(false)
            .focusable(false)
            .on_navigation(move |candidate| candidate == &allowed)
            .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
            .build()
            .map_err(|error| error.to_string())
            .and_then(|window| {
                on_ui(app, move |app| {
                    let backend = app.state::<Arc<Backend>>();
                    let result = backend
                        .agent_dock
                        .configure(&window, placement, zoom)
                        .and_then(|()| window.show().map_err(|error| error.to_string()));
                    if result.is_err() {
                        let _ = window.destroy();
                    }
                    result
                })
            });
        if result.is_err() {
            self.forget(&label);
        }
        result
    }

    fn configure(
        &self,
        window: &WebviewWindow,
        placement: Placement,
        zoom: f64,
    ) -> Result<(), String> {
        let bounds = placement.window;
        let old_zoom = {
            let mut state = self.state.lock().unwrap();
            let entry = state
                .windows
                .values_mut()
                .find(|entry| entry.label == window.label())
                .ok_or(REJECTED)?;
            entry.zoom
        };
        let position = PhysicalPosition::new(bounds.x, bounds.y);
        let size = PhysicalSize::new(bounds.width, bounds.height);
        if window.outer_position().ok() != Some(position) {
            window.set_position(position).map_err(|e| e.to_string())?;
        }
        if window.inner_size().ok() != Some(size) {
            window.set_size(size).map_err(|e| e.to_string())?;
        }
        if old_zoom != zoom {
            window.set_zoom(zoom).map_err(|e| e.to_string())?;
        }
        if let Some(entry) = self
            .state
            .lock()
            .unwrap()
            .windows
            .values_mut()
            .find(|entry| entry.label == window.label())
        {
            entry.zoom = zoom;
            entry.placement = Some(placement);
        }
        self.update_input(window, None, Change::Refresh)
    }

    fn update_input(
        &self,
        window: &WebviewWindow,
        generation: Option<u64>,
        change: Change,
    ) -> Result<(), String> {
        let label = window.label();
        let mut entry = self
            .state
            .lock()
            .unwrap()
            .windows
            .values()
            .find(|entry| entry.label == label)
            .cloned()
            .ok_or(REJECTED)?;
        let current = entry.input.generation();
        if generation.is_some_and(|generation| generation != current) {
            return Err(REJECTED.into());
        }
        let result = entry
            .input
            .update(change, &mut WindowsInput(window, entry.zoom));
        if entry.input.needs_clear() {
            if self.forget(label) {
                notify_chat_closed(window.app_handle());
            }
            let _ = window.hide();
            let _ = window.destroy();
        } else if let Some(registered) = self
            .state
            .lock()
            .unwrap()
            .windows
            .values_mut()
            .find(|entry| entry.label == label && entry.input.generation() == current)
        {
            registered.input = entry.input;
        }
        result
    }

    fn forget(&self, label: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        if let Some(id) = state
            .windows
            .iter()
            .find(|(_, entry)| entry.label == label)
            .map(|(id, _)| *id)
        {
            state.windows.remove(&id);
            state.drag.cancel(id);
        }
        if state.chat_owner.as_deref() == Some(label) {
            state.chat_owner = None;
            return true;
        }
        false
    }

    pub(crate) fn destroyed(&self, app: &AppHandle, label: &str) {
        if label != "main" {
            if label.starts_with(PREFIX) && self.forget(label) {
                notify_chat_closed(app);
            }
            return;
        }
        let windows = {
            let mut state = self.state.lock().unwrap();
            state.closed = true;
            state.drag = DragState::default();
            std::mem::take(&mut state.windows)
        };
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            for (_, entry) in windows {
                close(&handle, entry);
            }
        });
    }
}

fn close(app: &AppHandle, mut entry: Overlay) {
    if let Some(window) = app.get_webview_window(&entry.label) {
        let _ = entry
            .input
            .update(Change::Reset, &mut WindowsInput(&window, entry.zoom));
        let _ = window.hide();
        let _ = window.destroy();
    }
}

fn emit(window: &WebviewWindow, channel: &str, value: &Value) -> Result<(), String> {
    let event = Value::String(json!({"channel": channel, "value": value}).to_string());
    window.eval(format!(
        "window.dispatchEvent(new CustomEvent('openrust-agent-dock-event', {{detail: JSON.parse({event})}}));"
    )).map_err(|error| error.to_string())
}

fn main_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    let main = app.get_webview_window("main").ok_or(REJECTED)?;
    let url = main.url().map_err(|_| REJECTED)?;
    if !crate::ipc::main_webview_url_allowed(main.as_ref(), &url)
        || !agent_dock_displays::is_main_document(&url)
    {
        return Err(REJECTED.into());
    }
    Ok(main)
}

fn notify_chat_closed(app: &AppHandle) {
    if let Ok(main) = main_window(app) {
        let _ = emit(
            &main,
            ACTION,
            &json!({"type":"open-chat", "serverId":"local", "seat":null}),
        );
    }
}

pub(crate) fn main_loading(app: &AppHandle) {
    if let Some(backend) = app.try_state::<Arc<Backend>>() {
        let (owner, restore) = {
            let mut state = backend.agent_dock.state.lock().unwrap();
            let dragging = state
                .windows
                .iter()
                .find(|(id, _)| state.drag.owns(**id))
                .map(|(id, entry)| (*id, entry.label.clone(), entry.placement));
            let restore = dragging.and_then(|(id, label, placement)| {
                let offset = state.drag.cancel(id)?;
                Some((label, placement?.position(offset)))
            });
            (state.chat_owner.take(), restore)
        };
        if let Some((label, position)) = restore
            && let Some(window) = app.get_webview_window(&label)
        {
            let _ = window.set_position(position);
        }
        if let Some(owner) = owner
            && let Some(window) = app.get_webview_window(&owner)
        {
            let _ = emit(&window, CLOSE_CHAT, &Value::Null);
        }
    }
}

fn selected<'a>(
    displays: &'a [DesktopDisplay],
    choice: DisplayChoice,
    current: Option<&tauri::window::Monitor>,
) -> Vec<&'a DesktopDisplay> {
    let primary = displays
        .iter()
        .find(|display| display.primary())
        .or(displays.first());
    let matching = || {
        current
            .and_then(|current| {
                displays
                    .iter()
                    .find(|display| match (display.monitor.name(), current.name()) {
                        (Some(name), Some(current)) => name == current,
                        _ => {
                            display.monitor.position() == current.position()
                                && display.monitor.size() == current.size()
                        }
                    })
            })
            .or(primary)
    };
    match choice {
        DisplayChoice::All => displays.iter().collect(),
        DisplayChoice::Window => matching().into_iter().collect(),
        DisplayChoice::Primary => primary.into_iter().collect(),
        DisplayChoice::Display(id) => displays
            .iter()
            .find(|display| display.id() == id)
            .or_else(matching)
            .into_iter()
            .collect(),
    }
}

fn monitor_bounds(monitor: &tauri::window::Monitor) -> Bounds {
    Bounds {
        x: monitor.position().x,
        y: monitor.position().y,
        width: monitor.size().width,
        height: monitor.size().height,
    }
}

pub(crate) fn refresh_input(app: &AppHandle, label: &str, reload: bool) {
    let restore = if reload {
        app.try_state::<Arc<Backend>>().and_then(|backend| {
            let mut state = backend.agent_dock.state.lock().unwrap();
            let (id, entry) = state
                .windows
                .iter_mut()
                .find(|(_, entry)| entry.label == label)?;
            entry.input.begin_document();
            let (id, placement) = (*id, entry.placement);
            let offset = state.drag.cancel(id)?;
            Some((id, placement?.position(offset)))
        })
    } else {
        None
    };
    let handle = app.clone();
    let label = label.to_owned();
    let _ = app.run_on_main_thread(move || {
        if let (Some(backend), Some(window)) = (
            handle.try_state::<Arc<Backend>>(),
            handle.get_webview_window(&label),
        ) {
            let restore =
                restore.filter(|(id, _)| !backend.agent_dock.state.lock().unwrap().drag.owns(*id));
            if let Some((_, position)) = restore {
                let _ = window.set_position(position);
            }
            let _ = backend
                .agent_dock
                .update_input(&window, None, Change::Refresh);
        }
    });
}

pub(crate) fn follow_main(app: &AppHandle) {
    let Some(backend) = app
        .try_state::<Arc<Backend>>()
        .map(|state| state.inner().clone())
    else {
        return;
    };
    let dock = &backend.agent_dock;
    if dock.state.lock().unwrap().presentation["display"]["kind"] != "window"
        || dock.following.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let dock = &backend.agent_dock;
        let _update = dock.updates.lock().unwrap();
        dock.following.store(false, Ordering::Release);
        let (url, value) = {
            let state = dock.state.lock().unwrap();
            if state.closed || state.presentation["display"]["kind"] != "window" {
                return;
            }
            (state.main.clone(), state.presentation.clone())
        };
        if let Some(url) = url
            && let Ok(layout) = Layout::parse(&value)
        {
            let _ = dock.reconcile(&app, &url, &value, layout, false);
        }
    });
}
