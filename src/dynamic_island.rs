use crate::{
    dynamic_island_actions::{self, ACTION, CriticalAction, OPEN_BROWSER, PERFORM},
    dynamic_island_input::{self, Change, INPUT_REGION, INTERACTIVE},
    dynamic_island_presentation::*,
    dynamic_island_windows_input::WindowsInput,
    ipc::Backend,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, PhysicalPosition, PhysicalSize, Webview, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder,
};

const REJECTED: &str = "Rejected Dynamic Island IPC request from this window.";
const CLOSED: &str = "The main window is closed.";
const HAPTIC: &str = "dynamic-island:perform-haptic";
const XWAYLAND: &str = "dynamic-island:set-xwayland";

#[derive(Default)]
pub(crate) struct DynamicIsland {
    state: Mutex<State>,
    updates: Mutex<()>,
}

pub(crate) fn owns_ipc(channel: &str, renderer: &str) -> bool {
    channel.starts_with("dynamic-island:") || renderer.starts_with(OVERLAY_PREFIX)
}

pub(crate) async fn invoke(
    backend: Arc<Backend>,
    webview: Webview,
    channel: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    let app = webview.app_handle().clone();
    let url = webview.url().map_err(|_| REJECTED)?;
    let input = args.into_iter().next().unwrap_or(Value::Null);
    let (sender, input_generation) = {
        let state = backend.dynamic_island.state.lock().unwrap();
        let sender = state.sender(
            webview.label(),
            webview.window().label(),
            url.as_str(),
            trusted_main_route(&webview, &url),
        );
        let generation = state
            .overlay
            .as_ref()
            .map(|overlay| overlay.input.generation());
        (sender, generation)
    };
    match (sender, channel.as_str()) {
        (Sender::Main, PUBLISH | SET_PREFERENCE) => {
            tauri::async_runtime::spawn_blocking(move || {
                backend
                    .dynamic_island
                    .update(&app, &backend, &url, &channel, input)
            })
            .await
            .map_err(|error| error.to_string())?
        }
        (Sender::Overlay, GET) => {
            let presentation = {
                let island = backend.dynamic_island.state.lock().unwrap();
                if island.sender(
                    webview.label(),
                    webview.window().label(),
                    url.as_str(),
                    false,
                ) != Sender::Overlay
                {
                    return Err(REJECTED.into());
                }
                island.presentation.clone()
            };
            // The renderer requests its first snapshot while setting up the event listeners.
            let _ = emit(&webview, GEOMETRY, &windows_notch_geometry());
            Ok(presentation)
        }
        (Sender::Overlay, PERFORM) => tauri::async_runtime::spawn_blocking(move || {
            backend.dynamic_island.perform_action(
                &app,
                &backend,
                webview.label(),
                url.as_str(),
                input_generation.ok_or(REJECTED)?,
                &input,
            )
        })
        .await
        .map_err(|error| error.to_string())?,
        (Sender::Other, OPEN_BROWSER) if webview.window().label() == webview.label() => {
            let label = webview.label().to_owned();
            tauri::async_runtime::spawn_blocking(move || {
                crate::secondary_windows::on_ui(&app, move |app| {
                    let chat = app.get_webview_window(&label).ok_or(REJECTED)?;
                    let current = chat.url().map_err(|_| REJECTED)?;
                    let action = dynamic_island_actions::browser_takeover(&input, |agent, _| {
                        backend
                            .secondary_windows
                            .matches_chat(&app, &label, &current, agent)
                    })?;
                    dispatch_to_main(&app, action)
                })
            })
            .await
            .map_err(|error| error.to_string())?
        }
        // Haptic feedback uses the macOS alignment API in upstream.
        (Sender::Overlay, HAPTIC) => Ok(Value::Null),
        (Sender::Main, XWAYLAND) => dynamic_island_input::set_xwayland(&input),
        (Sender::Main | Sender::Overlay, GET_PREFERENCE) => Ok(preference(&backend)),
        (Sender::Main, "dynamic-island:get-built-in-display-geometry") => {
            Ok(windows_notch_geometry())
        }
        (Sender::Overlay, "app:get-info") => Ok(crate::app_channels::app_info()),
        (Sender::Overlay, "app:get-language-preference" | "app:get-logo-color-preference") => {
            Ok(crate::prefs::current(&backend, &channel).unwrap_or(Value::Null))
        }
        (Sender::Overlay, INTERACTIVE | INPUT_REGION) => {
            let generation = input_generation.ok_or(REJECTED)?;
            let change = Change::parse(&channel, &input)?;
            tauri::async_runtime::spawn_blocking(move || {
                backend.dynamic_island.set_input(
                    &app,
                    webview.label(),
                    url.as_str(),
                    generation,
                    change,
                )?;
                Ok(Value::Null)
            })
            .await
            .map_err(|error| error.to_string())?
        }
        _ => Err(REJECTED.into()),
    }
}

fn dispatch_to_main(
    app: &AppHandle,
    action: dynamic_island_actions::LocalAction,
) -> Result<Value, String> {
    action.validate_browser_tab(crate::browser_runtime::has_agent_tab)?;
    let main = main_window(app)?;
    action.dispatch(
        || crate::tray::show_window(app),
        |payload| emit(main.as_ref(), ACTION, payload),
    )
}

fn main_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    let main = app.get_webview_window("main").ok_or(CLOSED)?;
    let url = main.url().map_err(|_| REJECTED)?;
    if !trusted_main_route(main.as_ref(), &url) {
        return Err(REJECTED.into());
    }
    Ok(main)
}

fn trusted_main_route(webview: &Webview, url: &url::Url) -> bool {
    crate::ipc::main_webview_url_allowed(webview, url)
        && matches!(url.path(), "/" | "/index.html")
        && !url
            .query_pairs()
            .any(|(key, _)| key == "window" || key == "surface")
}

fn preference(backend: &Backend) -> Value {
    backend
        .store
        .setting(&format!("value:{GET_PREFERENCE}"))
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .filter(valid_preference)
        .unwrap_or_else(default_preference)
}

pub(crate) fn reload_input(app: &AppHandle, label: &str) {
    if let Some(backend) = app.try_state::<Arc<Backend>>()
        && let Some(overlay) = backend
            .dynamic_island
            .state
            .lock()
            .unwrap()
            .overlay
            .as_mut()
            .filter(|overlay| overlay.label == label)
    {
        // Invalidate queued requests before posting the native clear.
        overlay.input.begin_document();
    }
    refresh_input(app, label);
}

pub(crate) fn refresh_input(app: &AppHandle, label: &str) {
    let handle = app.clone();
    let label = label.to_owned();
    let _ = app.run_on_main_thread(move || {
        if let (Some(backend), Some(window)) = (
            handle.try_state::<Arc<Backend>>(),
            handle.get_webview_window(&label),
        ) {
            // If the new document already supplied its shape, the refresh
            // preserves it. Otherwise it clears the previous document's shape.
            let _ = backend
                .dynamic_island
                .apply_input(&window, None, Change::Refresh);
        }
    });
}

impl DynamicIsland {
    fn set_input(
        &self,
        app: &AppHandle,
        label: &str,
        url: &str,
        generation: u64,
        change: Change,
    ) -> Result<(), String> {
        let _update = self.updates.lock().unwrap();
        if self.state.lock().unwrap().sender(label, label, url, false) != Sender::Overlay {
            return Err(REJECTED.into());
        }
        let label = label.to_owned();
        let url = url.to_owned();
        crate::secondary_windows::on_ui(app, move |app| {
            let window = app.get_webview_window(&label).ok_or(REJECTED)?;
            if !window.url().is_ok_and(|current| current.as_str() == url) {
                return Err(REJECTED.into());
            }
            let backend = app.state::<Arc<Backend>>();
            backend
                .dynamic_island
                .apply_input(&window, Some(generation), change)
        })
    }

    fn apply_input(
        &self,
        window: &WebviewWindow,
        generation: Option<u64>,
        change: Change,
    ) -> Result<(), String> {
        let label = window.label();
        let mut input = self
            .state
            .lock()
            .unwrap()
            .overlay
            .as_ref()
            .filter(|overlay| overlay.label == label)
            .ok_or(REJECTED)?
            .input
            .clone();
        let current = input.generation();
        if generation.is_some_and(|generation| generation != current) {
            return Err(REJECTED.into());
        }
        let result = input.update(change, &mut WindowsInput(window, 1.0));
        let retire = input.needs_clear();
        {
            let mut state = self.state.lock().unwrap();
            if retire {
                state.forget(label);
            } else if let Some(overlay) = state
                .overlay
                .as_mut()
                .filter(|overlay| overlay.label == label && overlay.input.generation() == current)
            {
                overlay.input = input;
            }
        }
        if retire {
            // If Windows could not clear the obsolete region, remove the
            // window so it cannot keep receiving clicks.
            let _ = window.hide();
            let _ = window.destroy();
        }
        result
    }

    fn perform_action(
        &self,
        app: &AppHandle,
        backend: &Backend,
        label: &str,
        url: &str,
        generation: u64,
        input: &Value,
    ) -> Result<Value, String> {
        let critical = {
            let _update = self.updates.lock().unwrap();
            let preference = preference(backend);
            let mut action = {
                let state = self.state.lock().unwrap();
                if !visible(&state.presentation, &preference)
                    || !state
                        .overlay
                        .as_ref()
                        .is_some_and(|window| window.input.generation() == generation)
                {
                    return Err(REJECTED.into());
                }
                dynamic_island_actions::plan(
                    state.sender(label, label, url, false),
                    input,
                    &state.presentation,
                    |agent| backend.store.agent(agent).is_some(),
                )?
            };
            let label = label.to_owned();
            let url = url.to_owned();
            crate::secondary_windows::on_ui(app, move |app| {
                let overlay = app.get_webview_window(&label).ok_or(REJECTED)?;
                if !overlay.url().is_ok_and(|current| current.as_str() == url) {
                    return Err(REJECTED.into());
                }
                let current = app.state::<Arc<Backend>>();
                let is_current = {
                    let state = current.dynamic_island.state.lock().unwrap();
                    state.sender(&label, &label, &url, false) == Sender::Overlay
                        && state
                            .overlay
                            .as_ref()
                            .is_some_and(|window| window.input.generation() == generation)
                };
                if !is_current {
                    return Err(REJECTED.into());
                }
                if let Some(critical) = action.critical.take() {
                    if critical.is_response() {
                        main_window(&app)?;
                    }
                    return Ok(Some(critical));
                }
                dispatch_to_main(&app, action)?;
                Ok(None)
            })?
        };

        match critical {
            Some(CriticalAction::Send(message)) => {
                backend.send_overlay_message(&message)?;
            }
            Some(CriticalAction::Stop { agent, turn }) => {
                if !backend.ob.rt.cancel_overlay_turn(&agent, &turn) {
                    return Err("The Dynamic Island turn is no longer active.".into());
                }
            }
            Some(CriticalAction::Respond(event)) => {
                let agent = event["agentId"].as_str().ok_or(REJECTED)?;
                crate::attention::respond_from_island(&backend.ob, &event, agent)?;
                // As in upstream, completion is authoritative even if the renderer reloaded.
                let _ = crate::secondary_windows::on_ui(app, move |app| {
                    emit(main_window(&app)?.as_ref(), ACTION, &event)
                });
            }
            None => {}
        }
        Ok(Value::Null)
    }

    fn update(
        &self,
        app: &AppHandle,
        backend: &Backend,
        main_url: &url::Url,
        channel: &str,
        input: Value,
    ) -> Result<Value, String> {
        let _update = self.updates.lock().unwrap();
        if self.state.lock().unwrap().closed {
            return Err(CLOSED.into());
        }
        if channel == SET_PREFERENCE {
            let raw = input.to_string();
            if !valid_preference(&input) || raw.len() > 4_000_000 {
                return Err("Dynamic Island preference is invalid.".into());
            }
            crate::store::Store::set_setting_in(
                &backend.store.db(),
                &format!("value:{GET_PREFERENCE}"),
                &raw,
            )
            .map_err(|error| error.to_string())?;
            if let Err(error) = self.reconcile(app, main_url, &input, Some((PREFERENCE, &input))) {
                backend.log(&format!("Dynamic Island window: {error}"));
            }
            let _ = app.emit_to(
                EventTarget::webview("main"),
                "openbot-ipc",
                json!({
                    "channel": PREFERENCE, "value": input
                }),
            );
            return Ok(input);
        }
        if !valid(&input) || input.to_string().len() > 4_000_000 {
            return Err("Dynamic Island presentation is invalid.".into());
        }
        let changed = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(CLOSED.into());
            }
            let changed = state.presentation != input;
            if changed {
                state.presentation = input.clone();
            }
            changed
        };
        self.reconcile(
            app,
            main_url,
            &preference(backend),
            changed.then_some((PRESENTATION, &input)),
        )?;
        Ok(Value::Null)
    }

    fn reconcile(
        &self,
        app: &AppHandle,
        main_url: &url::Url,
        preference: &Value,
        event: Option<(&str, &Value)>,
    ) -> Result<(), String> {
        let overlay = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(CLOSED.into());
            }
            if !visible(&state.presentation, preference) {
                // Retire the renderer before destroying the window so its
                // pending requests cannot repaint a later presentation.
                let old = state.overlay.take();
                drop(state);
                return match old {
                    Some(overlay) => crate::secondary_windows::on_ui(app, move |app| {
                        destroy_overlay(&app, overlay)
                    }),
                    None => Ok(()),
                };
            }
            state.overlay.clone()
        };

        if let Some(overlay) = overlay {
            if let Some(window) = app.get_webview_window(&overlay.label) {
                if let Some((channel, value)) = event {
                    emit(window.as_ref(), channel, value)?;
                }
                return Ok(());
            }
            self.state.lock().unwrap().forget(&overlay.label);
        }
        self.create_window(app, main_url)
    }

    fn create_window(&self, app: &AppHandle, main_url: &url::Url) -> Result<(), String> {
        let main = app.get_webview_window("main").ok_or(CLOSED)?;
        let url = main_url.join(PAGE).map_err(|error| error.to_string())?;
        let monitor = main
            .primary_monitor()
            .map_err(|error| error.to_string())?
            .ok_or("The primary display is unavailable.")?;
        let work = monitor.work_area();
        let scale = monitor.scale_factor();
        let width = ((614.0 * scale).round() as u32).min(work.size.width);
        let height = ((380.0 * scale).round() as u32).min(work.size.height);
        let x = work.position.x + ((work.size.width - width) / 2) as i32;
        let y = work.position.y;
        let label = format!("{OVERLAY_PREFIX}{}", uuid::Uuid::new_v4());
        {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(CLOSED.into());
            }
            let mut overlay = Overlay {
                label: label.clone(),
                url: url.to_string(),
                input: Default::default(),
            };
            overlay.input.begin_document();
            state.overlay = Some(overlay);
        }
        let allowed = url.clone();
        // WebView2 creation runs on the blocking worker, outside the window event loop.
        let result = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
            .title("OpenRust Dynamic Island")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .resizable(false)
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
            .map_err(|error| error.to_string());
        let result = result.and_then(|window| {
            crate::secondary_windows::on_ui(app, move |app| {
                let backend = app.state::<Arc<Backend>>();
                let current = backend
                    .dynamic_island
                    .state
                    .lock()
                    .unwrap()
                    .overlay
                    .as_ref()
                    .is_some_and(|overlay| overlay.label == window.label());
                let configured = if current {
                    window
                        .set_size(PhysicalSize::new(width, height))
                        .and_then(|()| window.set_position(PhysicalPosition::new(x, y)))
                        .map_err(|error| error.to_string())
                        .and_then(|()| {
                            backend
                                .dynamic_island
                                .apply_input(&window, None, Change::Refresh)
                        })
                        .and_then(|()| window.show().map_err(|error| error.to_string()))
                } else {
                    Err(CLOSED.into())
                };
                if configured.is_err() {
                    let _ = window.destroy();
                }
                configured
            })
        });
        if result.is_err() {
            self.state.lock().unwrap().forget(&label);
        }
        result
    }

    pub(crate) fn destroyed(&self, app: &AppHandle, label: &str) {
        let overlay = self.state.lock().unwrap().destroyed(label);
        if let Some(overlay) = overlay {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                let _ = destroy_overlay(&handle, overlay);
            });
        }
    }
}

fn destroy_overlay(app: &AppHandle, mut overlay: Overlay) -> Result<(), String> {
    let Some(window) = app.get_webview_window(&overlay.label) else {
        return Ok(());
    };
    let _ = overlay
        .input
        .update(Change::Reset, &mut WindowsInput(&window, 1.0));
    let _ = window.hide();
    window.destroy().map_err(|error| error.to_string())
}

fn emit(window: &Webview, channel: &str, value: &Value) -> Result<(), String> {
    let event = json!({"channel": channel, "value": value});
    let encoded = Value::String(event.to_string());
    window.eval(format!(
        "window.dispatchEvent(new CustomEvent('openrust-dynamic-island-event', {{detail: JSON.parse({encoded})}}));"
    )).map_err(|error| error.to_string())
}
