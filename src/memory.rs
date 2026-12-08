//! WebView2 memory: drop startup caches once the interface is ready, and keep
//! less memory while the window is minimized (ICoreWebView2_19
//! MemoryUsageTargetLevel).

use tauri::WebviewWindow;

pub fn set_low(window: &WebviewWindow, low: bool) {
    #[cfg(windows)]
    let _ = window.with_webview(move |webview| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
        };
        use windows_core::Interface;
        // SAFETY: COM calls on the webview's own thread (with_webview runs there).
        unsafe {
            if let Ok(core) = webview.controller().CoreWebView2() {
                if let Ok(core) = core.cast::<ICoreWebView2_19>() {
                    let level = if low {
                        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                    } else {
                        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                    };
                    let _ = core.SetMemoryUsageTargetLevel(level);
                }
            }
        }
    });
    #[cfg(not(windows))]
    let _ = (window, low);
}

/// Asks the page's renderer to release the memory it only needed while the
/// interface was loading (caches, parsed sources, garbage), the same as a
/// system memory-pressure signal.
fn purge(window: &WebviewWindow) {
    #[cfg(windows)]
    let _ = window.with_webview(|webview| {
        use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2CallDevToolsProtocolMethodCompletedHandler;
        use windows_core::w;
        // SAFETY: COM call on the webview's own thread.
        unsafe {
            if let Ok(core) = webview.controller().CoreWebView2() {
                let _ = core.CallDevToolsProtocolMethod(
                    w!("Memory.simulatePressureNotification"),
                    w!("{\"level\":\"critical\"}"),
                    None::<&ICoreWebView2CallDevToolsProtocolMethodCompletedHandler>,
                );
            }
        }
    });
    #[cfg(not(windows))]
    let _ = window;
}

/// Right after startup: release the loading memory, then trim the working set.
pub fn trim_after_start(window: WebviewWindow) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        if window.is_minimized().unwrap_or(false) {
            return;
        }
        purge(&window);
        std::thread::sleep(std::time::Duration::from_secs(1));
        set_low(&window, true);
        std::thread::sleep(std::time::Duration::from_secs(2));
        if !window.is_minimized().unwrap_or(false) {
            set_low(&window, false);
        }
    });
}
