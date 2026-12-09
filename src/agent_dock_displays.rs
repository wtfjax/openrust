mod model;

use model::{Display, Monitor, Target, resolve_displays};
use serde_json::Value;
use std::{collections::HashMap, mem::size_of, ptr};
use tauri::{Webview, Window, window::Monitor as TauriMonitor};
use windows_sys::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS},
};

pub(crate) const LIST: &str = "agent-dock:list-displays";
pub(crate) use model::is_main_document;

pub(crate) struct DesktopDisplay {
    info: Display,
    pub(crate) monitor: TauriMonitor,
}

impl DesktopDisplay {
    pub(crate) fn id(&self) -> u64 {
        self.info.id
    }

    pub(crate) fn primary(&self) -> bool {
        self.info.primary
    }
}

pub(crate) fn list(webview: &Webview) -> Result<Value, String> {
    Ok(Value::Array(
        snapshot(&webview.window())?
            .iter()
            .map(|display| display.info.info())
            .collect(),
    ))
}

pub(crate) fn snapshot(window: &Window) -> Result<Vec<DesktopDisplay>, String> {
    let monitors = window
        .available_monitors()
        .map_err(|error| error.to_string())?;
    let primary = window
        .primary_monitor()
        .map_err(|error| error.to_string())?;
    Ok(resolve_displays(
        monitors.iter().map(monitor).collect(),
        primary.as_ref().map(monitor),
        &display_targets(),
    )
    .into_iter()
    .map(|info| DesktopDisplay {
        monitor: monitors[info.index].clone(),
        info,
    })
    .collect())
}

fn monitor(monitor: &TauriMonitor) -> Monitor {
    Monitor {
        source: monitor
            .name()
            .filter(|name| !name.is_empty())
            .map(|name| name.to_ascii_uppercase()),
        // Use the common physical desktop space for positions on both monitors.
        x: monitor.position().x,
        y: monitor.position().y,
        width: monitor.size().width,
        height: monitor.size().height,
    }
}

fn display_targets() -> HashMap<String, Target> {
    let mut targets = HashMap::<String, Target>::new();
    for path in active_paths() {
        if let Some((source, target)) = display_target(&path) {
            // Mirrored outputs share a desktop source. Prefer its built-in panel,
            // otherwise keep the first active target in Windows' path order.
            if targets
                .get(&source)
                .is_none_or(|current| target.internal && !current.internal)
            {
                targets.insert(source, target);
            }
        }
    }
    targets
}

fn active_paths() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    // The topology can change between sizing the buffers and filling them.
    for _ in 0..3 {
        let (mut path_count, mut mode_count) = (0, 0);
        if unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        } != ERROR_SUCCESS
            || path_count == 0
        {
            break;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let status = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                ptr::null_mut(),
            )
        };
        match status {
            ERROR_SUCCESS => {
                paths.truncate(path_count as usize);
                return paths;
            }
            ERROR_INSUFFICIENT_BUFFER => continue,
            _ => break,
        }
    }
    Vec::new()
}

fn display_target(path: &DISPLAYCONFIG_PATH_INFO) -> Option<(String, Target)> {
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(ptr::from_mut(&mut source).cast()) } != 0 {
        return None;
    }
    let source = read_name(&source.viewGdiDeviceName).to_ascii_uppercase();
    if source.is_empty() {
        return None;
    }
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    let has_name = unsafe { DisplayConfigGetDeviceInfo(ptr::from_mut(&mut target).cast()) } == 0;
    let mut info = Target {
        internal: matches!(
            path.targetInfo.outputTechnology,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
        ),
        ..Default::default()
    };
    if has_name {
        info.device_path = read_name(&target.monitorDevicePath);
        info.label = read_name(&target.monitorFriendlyDeviceName);
    }
    Some((source, info))
}

fn read_name(wide: &[u16]) -> String {
    let end = wide
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}
