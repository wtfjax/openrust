//! Rust side of OpenBot's IPC contract (packages/contracts/src/ipc-endpoints.ts).
//! The renderer's preload calls `openbot_ipc(channel, args)`; this module
//! answers each channel and emits backend events on `openbot-ipc`.

use crate::ob::Ob;
use crate::runtime::Runtime;
use crate::store::Store;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub struct Backend {
    pub store: Arc<Store>,
    pub(crate) central_account: Option<crate::central_account::Account>,
    pub(crate) telegram_relay: crate::messaging::TelegramRelay,
    pub ob: Arc<Ob>,
    pub(crate) webhooks: crate::workflow_webhooks::LocalWebhooks,
    pub detected: crate::detect::Shared,
    pub secondary_windows: crate::secondary_windows::SecondaryWindows,
    pub updates: crate::updates::Updates,
    pub provider_runtimes: Arc<crate::provider_runtimes::Runtimes>,
    pub side_runs: crate::agent_side_requests::Runs,
    pub(crate) custom_agent_usage: crate::custom_agents::UsageCache,
    pub(crate) custom_agent_models: Mutex<crate::custom_agents::DiscoveryDrafts>,
    pub(crate) acp_registry: crate::acp_registry::Lifecycle,
    pub(crate) skill_package_drafts: crate::skills::submission::Drafts,
    pub workspace_ready: AtomicBool,
    agent_import: crate::agent_import::PreviewSession,
    instance_transfer: crate::instance_transfer::Session,
    vault: crate::vault::Vault,
    pub quit: crate::app_quit::QuitState,
    #[cfg(windows)]
    pub(crate) agent_dock: crate::agent_dock::AgentDock,
    #[cfg(windows)]
    pub(crate) dynamic_island: crate::dynamic_island::DynamicIsland,
    #[cfg(windows)]
    pub(crate) overlay_messages: crate::overlay_actions::Messages,
    #[cfg(windows)]
    pub(crate) keep_awake: crate::keep_awake::KeepAwake,
    seen: Mutex<HashSet<String>>,
    log: Mutex<Option<std::fs::File>>,
    bench: Mutex<Option<Instant>>,
    /// Runs once when the interface reports the workspace is ready.
    pub on_ready: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Set in setup; lets --bench-startup close the app cleanly.
    pub app: std::sync::OnceLock<tauri::AppHandle>,
}

impl Backend {
    pub fn start(store: Arc<Store>, emit: Emit, bench: Option<Instant>) -> Arc<Backend> {
        crate::agent_import::recover(&store);
        let ob_cell: Arc<std::sync::OnceLock<Arc<Ob>>> = Arc::new(std::sync::OnceLock::new());
        let cell = ob_cell.clone();
        let rt = Runtime::start(
            store.clone(),
            Arc::new(move |ev| {
                if let Some(ob) = cell.get() {
                    ob.on_runtime(ev);
                }
            }),
        );
        let ob = Ob::new(store.clone(), rt, emit);
        let _ = ob_cell.set(ob.clone());
        crate::attention::init(ob.clone());
        crate::personality::load(&store);
        crate::host_settings::load(&store);
        crate::memories::init(store.clone());
        crate::routines::start(ob.clone());
        crate::sidebar_layout::reconcile(&ob);
        crate::messaging::results::start(ob.clone());
        crate::workflow_runs::start(ob.clone());
        let discord = ob.clone();
        crate::messaging::start(store.clone(), move |mention| {
            crate::messaging::receive(&discord, &mention);
        });
        crate::messaging::start_telegram(ob.clone());
        let webhooks = crate::workflow_webhooks::LocalWebhooks::restore(&ob);
        crate::routine_feed::start(ob.clone());
        // Detect installed agent CLIs in the background; tell the renderer when done.
        let on_detect = ob.clone();
        let detected = crate::detect::spawn(store.clone(), move |shared| {
            on_detect.event(serde_json::json!({
                "type": "status",
                "status": crate::provider_admin::status(&on_detect.store, shared),
            }));
        });
        crate::usage_limits::init(ob.clone(), detected.clone());
        crate::attachments::init();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(crate::paths::root().join(".openrust").join("ipc.log"))
            .ok();
        let central_account = crate::central_account::Account::configured();
        let telegram_relay = crate::messaging::TelegramRelay::new(store.clone());
        if central_account.is_some() {
            let _ = telegram_relay
                .credentials
                .set(Arc::new(crate::team_host::relay_credentials));
        }
        Arc::new(Backend {
            telegram_relay,
            store,
            central_account,
            ob,
            webhooks,
            detected,
            secondary_windows: crate::secondary_windows::SecondaryWindows::default(),
            updates: crate::updates::Updates::default(),
            provider_runtimes: Arc::new(crate::provider_runtimes::Runtimes::restore(
                &crate::paths::root(),
            )),
            side_runs: Default::default(),
            custom_agent_usage: Default::default(),
            custom_agent_models: Default::default(),
            acp_registry: Default::default(),
            skill_package_drafts: Default::default(),
            workspace_ready: AtomicBool::new(false),
            agent_import: crate::agent_import::PreviewSession::default(),
            instance_transfer: crate::instance_transfer::Session::default(),
            vault: Default::default(),
            quit: crate::app_quit::QuitState::default(),
            #[cfg(windows)]
            agent_dock: Default::default(),
            #[cfg(windows)]
            dynamic_island: Default::default(),
            #[cfg(windows)]
            overlay_messages: Default::default(),
            #[cfg(windows)]
            keep_awake: Default::default(),
            seen: Mutex::new(HashSet::new()),
            log: Mutex::new(log),
            bench: Mutex::new(bench),
            on_ready: Mutex::new(None),
            app: std::sync::OnceLock::new(),
        })
    }

    #[cfg(windows)]
    pub(crate) fn sync_keep_awake(&self, preference: crate::keep_awake::Preference) {
        if let Err(error) = self.keep_awake.apply(preference) {
            self.log(&format!("keep awake: {error}"));
        }
    }

    /// First renderer timing report = the interface is up (used by --bench-startup).
    pub fn renderer_ready(&self) {
        self.workspace_ready.store(true, Ordering::Release);
        if let Some(hook) = self
            .on_ready
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            hook();
        }
        if let Some(start) = self.bench.lock().unwrap_or_else(|e| e.into_inner()).take() {
            bench_line(&format!(
                "interface_ready_ms={}",
                start.elapsed().as_millis()
            ));
            // Close normally so WebView2 shuts down with us (no orphan processes).
            match self.app.get() {
                Some(app) => app.exit(0),
                None => std::process::exit(0),
            }
        }
    }

    pub fn log(&self, line: &str) {
        eprintln!("{line}");
        if let Some(f) = self.log.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }

    #[cfg(windows)]
    pub(crate) fn send_overlay_message(
        &self,
        message: &crate::overlay_actions::Message,
    ) -> Result<Option<Value>, String> {
        self.overlay_messages.send(message, |channel, payload| {
            match channel {
                "agent:send-message" => Some(self.ob.send(payload)),
                "agent:tasks:start" => crate::tasks::handle(&self.ob, channel, payload),
                "agent:channels:command" => crate::channels::handle(self, channel, payload, None),
                _ => None,
            }
            .ok_or_else(|| "The local overlay message route is unavailable.".to_owned())?
        })
    }

    pub fn handle(&self, channel: &str, args: Vec<Value>, renderer: &str) -> Result<Value, String> {
        let first = self
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel.to_string());
        if first {
            if let Some(start) = *self.bench.lock().unwrap_or_else(|e| e.into_inner()) {
                bench_line(&format!("{:>6} ms  {channel}", start.elapsed().as_millis()));
            }
        }
        let arg = args.into_iter().next().unwrap_or(Value::Null);
        // A handler that panics answers with an error instead of leaving the interface waiting.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.dispatch(channel, arg.clone(), renderer)
        }))
        .unwrap_or_else(|_| Err(format!("OpenRust could not finish {channel}.")));
        if first || result.is_err() {
            if crate::provider_admin::contains_secret(channel)
                || crate::central_account::requires_online_account(channel)
                || crate::central_account::handles_team_directory(channel)
                || crate::custom_providers::contains_secret(channel)
                || crate::custom_agents::handles(channel)
                || crate::message_links::contains_secret(channel)
                || crate::agent_side_requests::handles(channel)
                || channel == crate::skills::suggestion::CHANNEL
                || channel.starts_with("servers:mcp:")
                || matches!(
                    channel,
                    "host:configure"
                        | "host:update-identity"
                        | "host-admin:update-identity"
                        | "auth:update-avatar"
                        | "agent:respond-to-prompt"
                        | "provider-detection:set-settings"
                )
                || (channel == "agent:channels:command"
                    && arg.get("payload").unwrap_or(&arg)["type"] == "send")
                || channel.starts_with("browser:window-")
                || channel == "browser:answer-permission"
                || channel.starts_with("browser-dock:")
                || channel == "workflows:rotate-webhook-secret"
                || channel == "workflows:github-options"
                || channel.starts_with("instance-transfer:")
                || crate::vault::owns_channel(channel)
                || crate::voice_server::contains_private_input(channel)
                || channel == "workflows:github-run-last-event"
            {
                let outcome = if result.is_ok() { "" } else { " -> ERR" };
                self.log(&format!("[ipc] {channel} [redacted]{outcome}"));
            } else {
                let shown = crate::providers::short(&arg.to_string(), 160);
                match &result {
                    Ok(_) => self.log(&format!("[ipc] {channel} {shown}")),
                    Err(e) => self.log(&format!("[ipc] {channel} {shown} -> ERR {e}")),
                }
            }
        }
        result
    }

    fn dispatch(&self, channel: &str, arg: Value, renderer: &str) -> Result<Value, String> {
        // Scoped requests arrive as { serverId, payload }; OpenRust is a single local server.
        let payload = match &arg {
            Value::Object(o)
                if o.contains_key("serverId") && o.contains_key("payload") && o.len() == 2 =>
            {
                o["payload"].clone()
            }
            _ => arg.clone(),
        };
        let server = arg.get("serverId");
        if let Some(result) = self.vault.handle(self, channel, &payload, server) {
            return result;
        }
        #[cfg(windows)]
        if crate::browser_runtime::is_auxiliary_renderer(renderer) {
            return crate::browser_runtime::handle(self, channel, &payload, server, renderer)
                .unwrap_or_else(|| Err("IPC is unavailable in this window.".into()));
        }
        if let Some(result) = crate::acp_registry::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::custom_agents::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::maintenance::handle(self, channel) {
            return result;
        }
        if let Some(result) =
            crate::background_processes::handle(channel, &arg, |id| self.store.agent(id).is_some())
        {
            return result;
        }
        if let Some(result) = self
            .instance_transfer
            .handle(self, channel, &payload, server)
        {
            return result;
        }
        if let Some(result) = crate::agent_side_requests::handle(self, channel, &payload, server) {
            return result;
        }
        if channel == crate::skills::suggestion::CHANNEL {
            return crate::skills::suggestion::handle(self, &payload, server);
        }
        if let Some(result) = crate::agent_waits::handle(&self.ob, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::channels::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = self.ob.handle(channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_templates::handle(&self.ob, channel, &arg) {
            return result;
        }
        if let Some(result) = self.agent_import.dispatch(self, channel, &arg) {
            return result;
        }
        if let Some(result) =
            crate::shared_tables::handle(crate::paths::shared, channel, &payload, server)
        {
            return result;
        }
        if channel == "marketplace-agents:install" {
            return crate::marketplace::install(&self.ob, &payload);
        }
        // addMarketplaceAgent: the same install, answered with the agent's id and name (addedAgent).
        if channel == "agent:admin:add-marketplace-agent" {
            return crate::marketplace::install(&self.ob, &payload).map(
                |v| serde_json::json!({ "id": v["agent"]["id"], "name": v["agent"]["name"] }),
            );
        }
        if let Some(result) = crate::routine_feed::handle(&self.ob, channel) {
            return result;
        }
        if channel.starts_with("routine-results:")
            && server.is_some_and(|server| server.as_str() != Some(crate::ob::LOCAL_SERVER))
        {
            return Err("This server cannot list messaging destinations from here.".into());
        }
        if let Some(result) = crate::messaging::results::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::routines::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_folders::handle(self, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_settings::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_profile::handle(self, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_instructions::handle(&self.store, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::tasks::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::conversation_reads::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::turn_state::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::message_marks::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::message_links::handle(self, channel, &arg) {
            return result;
        }
        if let Some(result) = crate::queue_controls::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::memories::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::personality::handle(&self.store, channel, &payload) {
            return result;
        }
        if channel.starts_with("workflows:")
            && server.is_some_and(|server| server.as_str() != Some(crate::ob::LOCAL_SERVER))
        {
            return Err("This server cannot manage workflows from here.".into());
        }
        if let Some(result) = crate::workflow_webhooks::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::workflow_runs::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::workflow_exports::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::workflow_github::handle(&self.store, channel, &payload, server)
        {
            return result;
        }
        if let Some(result) = crate::workflows::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::workflow_folders::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::timezone::handle(&self.store, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::sidebar_layout::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_admin::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::agent_duplicate::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::attention::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::central_account::handle_team_directory(
            &self.store,
            self.central_account.as_ref(),
            channel,
            &arg,
        ) {
            return result;
        }
        if let Some(result) =
            crate::team_host::handle(&self.ob, self.central_account.as_ref(), channel, &arg)
        {
            return result;
        }
        if let Some(result) = crate::sidebar::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::notification_rules::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::server_admin::handle(&self.store, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::context::handle(&self.ob, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::host_settings::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::host_identity::handle(&self.ob, channel, &arg) {
            return result;
        }
        #[cfg(windows)]
        if let Some(result) =
            crate::browser_runtime::handle(self, channel, &payload, server, renderer)
        {
            return result;
        }
        if let Some(result) = crate::browser_profiles::handle(&self.ob, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::skills::handle(self, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::marketplace::handle(channel, &payload) {
            return result;
        }
        if let Some(result) = crate::provider_admin::handle(self, channel, &arg, &payload) {
            return result;
        }
        if let Some(result) = crate::provider_detection::handle(&self.store, channel, &arg) {
            return result;
        }
        if let Some(result) = crate::mcp_servers::handle(&self.store, channel, &arg, &payload) {
            return result;
        }
        if let Some(result) = crate::messaging::handle(
            &self.store,
            channel,
            &arg,
            |url| crate::external_links::open(self, url.as_str()).map(|_| ()),
            Some(&self.telegram_relay),
        ) {
            return result;
        }
        if let Some(result) = crate::messaging::add_orchestrator(&self.ob, channel, &arg) {
            return result;
        }
        if let Some(result) = crate::app_local::handle(&self.store, channel) {
            return result;
        }
        if let Some(result) = crate::secondary_windows::handle(self, channel, &arg) {
            return result;
        }
        if let Some(result) = crate::app_channels::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::library_folders::handle(&self.ob, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::dashboard::handle(&self.ob, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::storage::handle(self, channel, &payload, server) {
            return result;
        }
        if let Some(result) = crate::attachments::handle(self, channel, &payload, server, renderer)
        {
            return result;
        }
        if let Some(result) = crate::workspace_files::handle(self, channel, &payload) {
            return result;
        }
        if let Some(result) = crate::prefs::handle(self, channel, &payload) {
            return result;
        }
        Err(format!("OpenRust ainda não implementa {channel}"))
    }
}

/// Bench output; a closed pipe must not crash the app.
pub fn bench_line(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{line}");
}

#[tauri::command]
pub async fn openbot_ipc(
    state: tauri::State<'_, Arc<Backend>>,
    links: tauri::State<'_, crate::deep_links::Links>,
    webview: tauri::Webview,
    channel: String,
    args: Vec<Value>,
) -> Result<Value, String> {
    let backend = state.inner().clone();
    if crate::vault::owns_channel(&channel) && !main_webview_allowed(&webview) {
        return Err("The Vault is only available in the main window.".into());
    }
    if crate::voice_server::requires_main(channel.as_str()) && !main_webview_allowed(&webview) {
        return Err("Voice server configuration is only available in the main window.".into());
    }
    if let Some(target) = crate::deep_links::Target::from_channel(&channel) {
        if !main_webview_allowed(&webview) {
            return Err("Deep links are only available in the main window.".into());
        }
        return Ok(links.take(target));
    }
    if (crate::central_account::requires_online_account(&channel)
        || (backend.central_account.is_some()
            && (crate::central_account::Account::handles(&channel)
                || crate::team_host::needs_main_window(&channel))))
        && !main_webview_allowed(&webview)
    {
        return Err("Account sign-in is only available in the main window.".into());
    }
    if crate::central_account::handles_team_directory(&channel) && !main_webview_allowed(&webview) {
        return Err(
            "Team member and invitation settings are only available in the main window.".into(),
        );
    }
    if backend.central_account.is_some()
        && crate::messaging::telegram_account_request(
            &channel,
            args.first().unwrap_or(&Value::Null),
        )
        && !main_webview_allowed(&webview)
    {
        return Err("Telegram account connections are only available in the main window.".into());
    }
    #[cfg(windows)]
    if crate::dynamic_island::owns_ipc(&channel, webview.label()) {
        return crate::dynamic_island::invoke(backend, webview, channel, args).await;
    }
    #[cfg(windows)]
    if channel == "browser:answer-permission" && !main_webview_allowed(&webview) {
        return Err("Browser permission IPC is unavailable in this window.".into());
    }
    #[cfg(windows)]
    if matches!(
        channel.as_str(),
        "browser:teach-start" | "browser:teach-stop"
    ) && !main_webview_allowed(&webview)
    {
        return Err("Browser teaching IPC is unavailable in this window.".into());
    }
    #[cfg(windows)]
    if matches!(
        channel.as_str(),
        crate::agent_dock_displays::LIST | "agent-dock:set-xwayland"
    ) {
        let allowed = webview.url().is_ok_and(|url| {
            main_webview_url_allowed(&webview, &url)
                && crate::agent_dock_displays::is_main_document(&url)
        });
        if !allowed {
            return Err("Rejected Agent Dock request outside the main window.".into());
        }
        if channel == "agent-dock:set-xwayland" {
            return crate::dynamic_island_input::set_xwayland(args.first().unwrap_or(&Value::Null));
        }
        return tauri::async_runtime::spawn_blocking(move || {
            crate::agent_dock_displays::list(&webview)
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    if crate::provider_admin::account_mutation_channel(&channel) && !main_webview_allowed(&webview)
    {
        return Err("Provider accounts can only be changed in the main window.".into());
    }
    if crate::acp_registry::mutation_channel(&channel) && !main_webview_allowed(&webview) {
        return Err("ACP registry installations can only be changed in the main window.".into());
    }
    #[cfg(windows)]
    if crate::agent_dock::owns_ipc(&channel, webview.label()) {
        return crate::agent_dock::invoke(backend, webview, channel, args).await;
    }
    if crate::terminal::is_request(&channel) {
        if !main_webview_allowed(&webview) {
            return Err("Rejected terminal IPC request outside the main window.".into());
        }
        // Terminal input can include secrets. Keep the generic IPC payload logger out of this path.
        return tauri::async_runtime::spawn_blocking(move || {
            let input = args.into_iter().next().unwrap_or(Value::Null);
            crate::terminal::handle(&backend, &channel, &input)
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    if matches!(
        channel.as_str(),
        "provider-detection:set-settings"
            | "provider-detection:scan-model-servers"
            | "provider-detection:discover-models"
    ) && !main_webview_allowed(&webview)
    {
        return Err("Rejected model detection IPC request outside the main window.".into());
    }
    #[cfg(windows)]
    if matches!(
        channel.as_str(),
        "browser-dock:publish-presentation"
            | "browser:element-notes-change"
            | "browser:element-notes-take"
    ) && !main_webview_allowed(&webview)
    {
        return Err("Browser IPC is unavailable in this window.".into());
    }
    let renderer = webview.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || backend.handle(&channel, args, &renderer))
        .await
        .map_err(|e| e.to_string())?
}

fn main_webview_allowed(webview: &tauri::Webview) -> bool {
    webview
        .url()
        .is_ok_and(|url| main_webview_url_allowed(webview, &url))
}

pub(crate) fn main_webview_url_allowed(webview: &tauri::Webview, url: &url::Url) -> bool {
    use tauri::Manager;

    if webview.label() != "main" || webview.window().label() != "main" {
        return false;
    }
    main_document_url_allowed(webview.app_handle(), url)
}

pub(crate) fn main_document_url_allowed(app: &tauri::AppHandle, url: &url::Url) -> bool {
    let bundled = url.port().is_none()
        && matches!(
            (url.scheme(), url.host_str()),
            ("http" | "https", Some("tauri.localhost")) | ("tauri", Some("localhost"))
        );
    bundled
        || (tauri::is_dev()
            && app
                .config()
                .build
                .dev_url
                .as_ref()
                .is_some_and(|dev| url.origin() == dev.origin()))
}

#[tauri::command]
pub fn openrust_log(
    state: tauri::State<'_, Arc<Backend>>,
    webview: tauri::Webview,
    level: String,
    text: String,
) {
    if webview.label() != "main" {
        return;
    }
    state.log(&format!(
        "[renderer:{level}] {}",
        crate::providers::short(&text, 600)
    ));
}
