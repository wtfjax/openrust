//! Local WebView2 geolocation prompts. Native choices never persist in the profile.

#[path = "browser_permission_request.rs"]
mod request;

use super::{BROWSER, NativeHost, Tab, emit, find, text_property};
use crate::browser_profiles::{self, BrowserSession};
pub(super) use request::Answer;
use request::{EXPIRED, Scope, TIMEOUT};
use std::{
    rc::Rc,
    sync::mpsc::{self, RecvTimeoutError},
    time::Instant,
};
use tauri::{Manager, WebviewWindow};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{PermissionRequestedEventHandler, ProcessFailedEventHandler};
use windows_core::Interface;
use wry::WebViewExtWindows;

pub(super) type Pending = request::Pending<BrowserSession>;

pub(super) fn bind(tab: &Rc<Tab>, view: &ICoreWebView2) -> windows_core::Result<()> {
    let mut token = 0;
    let weak = Rc::downgrade(tab);
    unsafe {
        view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let can_defer = args
                    .cast::<ICoreWebView2PermissionRequestedEventArgs3>()
                    .and_then(|args| args.SetSavesInProfile(false))
                    .is_ok();
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                if can_defer && let (Some(tab), Some(sender)) = (weak.upgrade(), sender) {
                    offer(&tab, &sender, args)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    }

    let weak = Rc::downgrade(tab);
    unsafe {
        view.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |sender, args| {
                if let (Some(tab), Some(sender), Some(args)) = (weak.upgrade(), sender, args) {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                    if args.ProcessFailedKind(&mut kind).is_ok()
                        && matches!(
                            kind,
                            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                                | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                        )
                        && owns_view(&tab, &sender)
                        && cancel(&tab)
                    {
                        emit(&tab.ob);
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

fn offer(
    tab: &Tab,
    view: &ICoreWebView2,
    args: ICoreWebView2PermissionRequestedEventArgs,
) -> windows_core::Result<()> {
    let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
    unsafe { args.PermissionKind(&mut kind)? };
    if kind != COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION
        || !tab.visible.get()
        || tab.permission.borrow().is_some()
        || !owns_view(tab, view)
    {
        return Ok(());
    }
    let Some(scope) = current_scope(tab, view) else {
        return Ok(());
    };
    let requesting_origin = origin(&text_property(|value| unsafe { args.Uri(value) }));
    if requesting_origin.as_deref() != Some(scope.origin.as_str()) {
        return Ok(());
    }
    let deferral = unsafe { args.GetDeferral()? };
    let id = uuid::Uuid::new_v4().to_string();
    let deadline = Instant::now() + TIMEOUT;
    let (cancel_timer, timer) = mpsc::channel::<()>();
    let pending = Pending::new(id.clone(), scope, deadline, move |allow| {
        drop(cancel_timer);
        let state = if allow {
            unsafe { args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW) }
        } else {
            Ok(())
        };
        let completed = unsafe { deferral.Complete() };
        state
            .and(completed)
            .map_err(|error| format!("WebView2 could not answer the location request: {error}"))
    });
    tab.permission.replace(Some(pending));
    emit(&tab.ob);

    let app = tab.app.clone();
    let tab_id = tab.id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(RecvTimeoutError::Timeout) =
            timer.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            let _ = app.run_on_main_thread(move || {
                if let Ok(tab) = find(&tab_id)
                    && let Some(pending) = take_matching(&tab, &id)
                {
                    drop(pending);
                    emit(&tab.ob);
                }
            });
        }
    });
    Ok(())
}

fn owns_view(tab: &Tab, view: &ICoreWebView2) -> bool {
    tab.view
        .borrow()
        .as_ref()
        .is_some_and(|current| current.webview().as_raw() == view.as_raw())
}

fn origin(uri: &str) -> Option<String> {
    let uri = Url::parse(uri).ok()?;
    matches!(uri.scheme(), "http" | "https").then(|| uri.origin().ascii_serialization())
}

fn main_panel_window(tab: &Tab) -> Option<WebviewWindow> {
    if tab.closed.get()
        || (tab.agent.is_none() && tab.thread.is_none())
        || tab.host.get() != NativeHost::Main
        || NativeHost::active() != NativeHost::Main
        || !BROWSER.with_borrow(|browser| browser.active.as_deref() == Some(tab.id.as_str()))
    {
        return None;
    }
    let window = tab.app.get_webview_window("main")?;
    (window.is_visible().ok()? && !window.is_minimized().ok()?).then_some(window)
}

fn current_scope(tab: &Tab, view: &ICoreWebView2) -> Option<Scope<BrowserSession>> {
    let window = main_panel_window(tab)?;
    let source = text_property(|value| unsafe { view.Source(value) });
    let session = browser_profiles::browser_session(&tab.ob, tab.agent.as_deref()).ok()?;
    if session.0 != tab.session.0 || !window.is_focused().ok()? {
        return None;
    }
    Some(Scope {
        origin: origin(&source)?,
        document: tab.page.borrow().generation,
        session: tab.session.0.clone(),
        window: window.hwnd().ok()?.0 as isize,
        view: view.as_raw() as usize,
    })
}

fn take_matching(tab: &Tab, id: &str) -> Option<Pending> {
    Pending::take_matching(&mut tab.permission.borrow_mut(), id)
}

pub(super) fn answer(answer: Answer) -> Result<(), String> {
    let tab = find(&answer.tab_id)?;
    let pending = take_matching(&tab, &answer.request_id).ok_or(EXPIRED)?;
    let view = tab.view.borrow().as_ref().map(|view| view.webview());
    let scope = view.and_then(|view| current_scope(&tab, &view));
    let result = pending.answer(scope, Instant::now(), answer.allow);
    emit(&tab.ob);
    result
}

pub(super) fn cancel(tab: &Tab) -> bool {
    let pending = tab.permission.take();
    pending.is_some()
}

pub(super) fn cancel_inactive() {
    cancel_where(|tab| main_panel_window(tab).is_none());
}

pub(super) fn cancel_for_tab_switch(next: &str) {
    cancel_where(|tab| tab.id != next);
}

fn cancel_where(should_cancel: impl Fn(&Tab) -> bool) {
    let tabs = BROWSER.with_borrow(|browser| browser.tabs.clone());
    for tab in tabs {
        let pending = tab.permission.borrow().is_some();
        if pending && should_cancel(&tab) && cancel(&tab) {
            emit(&tab.ob);
        }
    }
}
