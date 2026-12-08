//! Browser selection for the app's external HTTP(S) links.

use crate::ipc::Backend;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use tauri::{Manager, Url};

const GET_PREFERENCE: &str = "app:get-external-link-preference";
const BAD_PREFERENCE: &str = "The external link setting is required.";

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && crate::js::len(path) <= 1_024
        && crate::js::trim(path) == path
        && !path.contains(['\0', '\r', '\n'])
}

pub fn preference(value: &Value) -> Result<Value, String> {
    let target = &value["target"];
    let target = match target["kind"].as_str() {
        Some(kind @ ("default" | "openbot")) => json!({"kind": kind}),
        Some("app") => {
            let path = target["path"]
                .as_str()
                .filter(|path| valid_path(path))
                .ok_or(BAD_PREFERENCE)?;
            json!({"kind": "app", "path": path})
        }
        _ => return Err(BAD_PREFERENCE.into()),
    };
    Ok(json!({"target": target}))
}

fn app_name(path: &str) -> &str {
    let name = path
        .rsplit(['/', '\\'])
        .find(|name| !name.is_empty())
        .unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("app") => {
            stem
        }
        _ => name,
    }
}

pub fn choose(b: &Backend) -> Value {
    let pt = crate::tray::portuguese_in(&b.store);
    let mut dialog = rfd::FileDialog::new().set_title(if pt {
        "Escolher aplicativo para links externos"
    } else {
        "Choose an app for external links"
    });
    if cfg!(windows) {
        dialog = dialog.add_filter(if pt { "Aplicativos" } else { "Applications" }, &["exe"]);
    }
    if cfg!(target_os = "macos") {
        dialog = dialog
            .set_directory("/Applications")
            .add_filter(if pt { "Aplicativos" } else { "Applications" }, &["app"]);
    }
    if let Some(window) = b.app.get().and_then(|app| app.get_webview_window("main")) {
        dialog = dialog.set_parent(&window);
    }
    let Some(path) = dialog.pick_file() else {
        return Value::Null;
    };
    let path = path.to_string_lossy();
    if !valid_path(&path) {
        return Value::Null;
    }
    json!({"name": app_name(&path), "path": path})
}

pub fn open(b: &Backend, text: &str) -> Result<Value, String> {
    let url = Url::parse(text).map_err(|_| "Invalid URL")?;
    if !matches!(url.scheme(), "https" | "http" | "mailto") {
        return Err("Endereço não permitido.".into());
    }
    let setting = crate::prefs::current(b, GET_PREFERENCE).unwrap_or(Value::Null);
    open_with(&setting, &url, launch_app, launch_default, |name| {
        b.ob.emit_channel("app:external-link-fallback", json!({"name": name}));
    })?;
    Ok(Value::Null)
}

fn open_with(
    setting: &Value,
    url: &Url,
    launch: impl FnOnce(&str, &Url) -> Result<(), String>,
    fallback: impl FnOnce(&Url) -> Result<(), String>,
    notify: impl FnOnce(&str),
) -> Result<(), String> {
    let target = &setting["target"];
    if matches!(url.scheme(), "http" | "https")
        && target["kind"] == "app"
        && let Some(path) = target["path"].as_str().filter(|path| valid_path(path))
    {
        if launch(path, url).is_ok() {
            return Ok(());
        }
        fallback(url)?;
        notify(app_name(path));
        return Ok(());
    }
    fallback(url)
}

fn spawn(mut command: Command) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::proc::no_window(&mut command);
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn launch_app(program: &str, url: &Url) -> Result<(), String> {
    let path = Path::new(program);
    if !path.is_absolute() || !path.exists() {
        return Err("The selected app was not found.".into());
    }
    #[cfg(windows)]
    if !path.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err("The selected app is not an executable.".into());
    }
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg("-a").arg(path);
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(path);
    command.arg(url.as_str());
    spawn(command)
}

fn launch_default(url: &Url) -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    command.arg(url.as_str());
    spawn(command)
}

pub fn open_notification_settings() -> Result<(), String> {
    open_notification_settings_with(std::env::consts::OS, launch_default)
}

fn open_notification_settings_with(
    platform: &str,
    launch: impl FnOnce(&Url) -> Result<(), String>,
) -> Result<(), String> {
    let target = match platform {
        "windows" => "ms-settings:notifications",
        "macos" => "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
        _ => return Err("Notification settings are not available on this platform.".into()),
    };
    let url = Url::parse(target).map_err(|error| error.to_string())?;
    launch(&url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_settings_open_only_a_fixed_local_target() {
        for (platform, target) in [
            ("windows", "ms-settings:notifications"),
            (
                "macos",
                "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
            ),
        ] {
            open_notification_settings_with(platform, |url| {
                assert_eq!(url.as_str(), target);
                Ok(())
            })
            .unwrap();
        }
        assert!(open_notification_settings_with("linux", |_| panic!("unexpected launch")).is_err());
        assert_eq!(
            open_notification_settings_with("windows", |_| Err("launcher failed".into())),
            Err("launcher failed".into())
        );
    }

    #[test]
    fn selected_browser_falls_back_only_after_a_launch_failure() {
        let url = Url::parse("https://example.test/help").unwrap();
        let setting =
            preference(&json!({"target":{"kind":"app","path":"C:\\Examples\\Test Browser.EXE"}}))
                .unwrap();
        let mut notice = String::new();
        open_with(
            &setting,
            &url,
            |_, _| Err("missing".into()),
            |opened| {
                assert_eq!(opened, &url);
                Ok(())
            },
            |name| notice.push_str(name),
        )
        .unwrap();
        assert_eq!(notice, "Test Browser");
        open_with(
            &setting,
            &url,
            |_, _| Ok(()),
            |_| panic!("unexpected fallback"),
            |_| panic!("unexpected notice"),
        )
        .unwrap();
        let mail = Url::parse("mailto:fixture@example.test").unwrap();
        open_with(
            &setting,
            &mail,
            |_, _| panic!("mail must open in its registered handler"),
            |_| Ok(()),
            |_| panic!("unexpected notice"),
        )
        .unwrap();
        assert!(preference(&json!({"target":{"kind":"app","path":"bad\npath"}})).is_err());
    }
}
