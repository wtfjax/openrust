//! Windows Shell delivery. No shortcut, protocol handler or COM server is registered.

use crate::notification_delivery::{Click, Transport};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{E_ABORT, POINT};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{
    IQueryContinue, IQueryContinue_Impl, IUserNotification2, IUserNotificationCallback,
    IUserNotificationCallback_Impl, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, UserNotification,
};
use windows_core::{Error, PCWSTR, implement};

const MAX_ACTIVE: usize = 8;
const PREPARE_TIMEOUT: Duration = Duration::from_secs(2);
const EXPIRY: Duration = Duration::from_secs(45);

#[derive(Default)]
pub(crate) struct WindowsTransport {
    active: Arc<AtomicUsize>,
}

struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(active: &Arc<AtomicUsize>) -> Result<Self, String> {
        let previous = active.fetch_add(1, Ordering::AcqRel);
        let slot = Self(active.clone());
        if previous >= MAX_ACTIVE {
            return Err("Too many desktop notifications are active.".into());
        }
        Ok(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Transport for WindowsTransport {
    fn available(&self) -> bool {
        true
    }

    fn show(&self, title: &str, body: &str, click: Option<Click>) -> Result<(), String> {
        let slot = Slot::take(&self.active)?;
        let title = wide_text(title, 63);
        let body = wide_text(body, 255);
        let (ready, prepared) = mpsc::sync_channel(0);
        std::thread::Builder::new()
            .name("openrust-notification".into())
            .spawn(move || {
                deliver(slot, &title, &body, click, ready);
            })
            .map_err(|_| "The Windows notification worker could not start.".to_owned())?;
        prepared
            .recv_timeout(PREPARE_TIMEOUT)
            .map_err(|_| "Windows did not prepare the notification in time.".to_owned())?
    }
}

fn wide_text(text: &str, limit: usize) -> Vec<u16> {
    crate::js::slice(text, limit)
        .encode_utf16()
        .map(|value| if value == 0 { u16::from(b' ') } else { value })
        .chain(Some(0))
        .collect()
}

struct Apartment;

impl Apartment {
    fn new() -> windows_core::Result<Self> {
        // SAFETY: this is a fresh worker, and the guard balances successful initialization.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: this guard stays on the worker that initialized COM.
        unsafe { CoUninitialize() };
    }
}

fn prepare(title: &[u16], body: &[u16]) -> windows_core::Result<(Apartment, IUserNotification2)> {
    let apartment = Apartment::new()?;
    // SAFETY: instantiate the Windows Shell notification service in this apartment.
    let notification: IUserNotification2 =
        unsafe { CoCreateInstance(&UserNotification, None, CLSCTX_INPROC_SERVER)? };
    // SAFETY: both buffers come from wide_text and are NUL-terminated for these calls.
    unsafe {
        notification.SetBalloonInfo(
            PCWSTR(title.as_ptr()),
            PCWSTR(body.as_ptr()),
            (NIIF_INFO | NIIF_RESPECT_QUIET_TIME).0,
        )?;
        notification.SetBalloonRetry(10_000, 1_000, 0)?;
    }
    Ok((apartment, notification))
}

fn deliver(
    _slot: Slot,
    title: &[u16],
    body: &[u16],
    click: Option<Click>,
    ready: mpsc::SyncSender<Result<(), String>>,
) {
    let (_apartment, notification) = match prepare(title, body) {
        Ok(prepared) => prepared,
        Err(error) => {
            let _ = ready.send(Err(format!(
                "Windows could not prepare the notification ({}).",
                error.code()
            )));
            return;
        }
    };
    let until: IQueryContinue = Until(Instant::now() + EXPIRY).into();
    let callback: Option<IUserNotificationCallback> =
        click.map(|action| BalloonClick(Mutex::new(Some(action))).into());
    if ready.send(Ok(())).is_err() {
        return;
    }
    // SAFETY: COM and both callback objects remain live until the Shell returns from Show.
    if let Err(error) = unsafe { notification.Show(&until, 500, callback.as_ref()) }
        && error.code() != E_ABORT
    {
        eprintln!("Windows notification delivery failed ({}).", error.code());
    }
}

#[implement(IQueryContinue)]
struct Until(Instant);

impl IQueryContinue_Impl for Until_Impl {
    fn QueryContinue(&self) -> windows_core::Result<()> {
        if Instant::now() >= self.0 {
            return Err(Error::from_hresult(E_ABORT));
        }
        Ok(())
    }
}

#[implement(IUserNotificationCallback)]
struct BalloonClick(Mutex<Option<Click>>);

impl IUserNotificationCallback_Impl for BalloonClick_Impl {
    fn OnBalloonUserClick(&self, _: *const POINT) -> windows_core::Result<()> {
        let action = self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(action) = action {
            action();
        }
        Ok(())
    }

    fn OnLeftClick(&self, _: *const POINT) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnContextMenu(&self, _: *const POINT) -> windows_core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_notification_slots_are_bounded_and_released() {
        let active = Arc::new(AtomicUsize::new(0));
        let mut slots: Vec<_> = (0..MAX_ACTIVE)
            .map(|_| Slot::take(&active).unwrap())
            .collect();
        assert!(Slot::take(&active).is_err());
        slots.pop();
        assert!(Slot::take(&active).is_ok());
    }

    #[test]
    fn windows_notification_strings_respect_native_boundaries() {
        assert_eq!(wide_text("a🦀b", 2), [97, 0]);
        assert_eq!(wide_text("a\0b", 3), [97, 32, 98, 0]);
    }

    #[test]
    fn windows_notification_callback_consumes_only_a_balloon_click() {
        let actions = Arc::new(AtomicUsize::new(0));
        let observed = actions.clone();
        let callback: IUserNotificationCallback =
            BalloonClick(Mutex::new(Some(Box::new(move || {
                observed.fetch_add(1, Ordering::Relaxed);
            }))))
            .into();
        // SAFETY: this is our in-process callback. It ignores the optional position.
        unsafe {
            callback.OnLeftClick(std::ptr::null()).unwrap();
            callback.OnContextMenu(std::ptr::null()).unwrap();
        }
        assert_eq!(actions.load(Ordering::Relaxed), 0);
        // SAFETY: this invokes our simulated callback only. No Shell window is created.
        unsafe {
            callback.OnBalloonUserClick(std::ptr::null()).unwrap();
            callback.OnBalloonUserClick(std::ptr::null()).unwrap();
        }
        assert_eq!(actions.load(Ordering::Relaxed), 1);
    }
}
