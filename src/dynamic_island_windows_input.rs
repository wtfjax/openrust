use crate::dynamic_island_input::{FocusTarget, Rect, Transport, Viewport};
use std::ptr;
use tauri::WebviewWindow;
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, ERROR, HRGN, RGN_OR, SetWindowRgn},
    UI::{
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            SetForegroundWindow,
        },
    },
};

pub(crate) struct WindowsInput<'a>(pub(crate) &'a WebviewWindow, pub(crate) f64);

impl WindowsInput<'_> {
    fn hwnd(&self) -> Result<HWND, String> {
        self.0
            .hwnd()
            .map(|handle| handle.0)
            .map_err(|error| error.to_string())
    }
}

impl Transport for WindowsInput<'_> {
    fn viewport(&self) -> Result<Viewport, String> {
        let size = self.0.inner_size().map_err(|error| error.to_string())?;
        let scale = self.0.scale_factor().map_err(|error| error.to_string())? * self.1;
        Ok(Viewport {
            scale,
            width: i32::try_from(size.width).map_err(|error| error.to_string())?,
            height: i32::try_from(size.height).map_err(|error| error.to_string())?,
        })
    }

    fn set_region(&mut self, rects: &[Rect]) -> Result<(), String> {
        let hwnd = self.hwnd()?;
        let region = Region::rectangle(Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        })?;
        for &rect in rects {
            let part = Region::rectangle(rect)?;
            if unsafe { CombineRgn(region.0, region.0, part.0, RGN_OR) } == ERROR {
                return Err("Could not combine the Dynamic Island input rectangles.".into());
            }
        }
        if unsafe { SetWindowRgn(hwnd, region.0, 1) } == 0 {
            return Err("Could not apply the Dynamic Island input region.".into());
        }
        // Windows owns the region after SetWindowRgn succeeds.
        std::mem::forget(region);
        Ok(())
    }

    fn take_keyboard(&mut self) -> Result<Option<FocusTarget>, String> {
        let hwnd = self.hwnd()?;
        if !self.0.is_visible().map_err(|error| error.to_string())?
            || unsafe { IsIconic(hwnd) } != 0
        {
            return Err("The Dynamic Island window is hidden.".into());
        }
        let foreground = unsafe { GetForegroundWindow() };
        let previous = if foreground == hwnd {
            None
        } else {
            focus_target(foreground)
        };
        self.0
            .set_focusable(true)
            .map_err(|error| error.to_string())?;
        if foreground != hwnd && unsafe { SetForegroundWindow(hwnd) } == 0 {
            let _ = self.0.set_focusable(false);
            return Err("Windows did not give keyboard focus to the Dynamic Island.".into());
        }
        Ok(previous)
    }

    fn release_keyboard(&mut self, previous: Option<FocusTarget>) -> Result<(), String> {
        let hwnd = self.hwnd()?;
        self.0
            .set_focusable(false)
            .map_err(|error| error.to_string())?;
        if unsafe { GetForegroundWindow() } != hwnd {
            return Ok(());
        }
        if let Some(previous) = previous {
            let target = previous.handle as HWND;
            if focus_target(target).is_some_and(|current| {
                current.thread == previous.thread && current.process == previous.process
            }) && unsafe {
                IsWindowVisible(target) != 0
                    && IsIconic(target) == 0
                    && SetForegroundWindow(target) != 0
            } {
                return Ok(());
            }
        }
        if unsafe { GetForegroundWindow() } == hwnd {
            unsafe { SetFocus(ptr::null_mut()) };
        }
        Ok(())
    }
}

fn focus_target(hwnd: HWND) -> Option<FocusTarget> {
    if hwnd.is_null() {
        return None;
    }
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut process) };
    (thread != 0 && process != 0).then_some(FocusTarget {
        handle: hwnd as usize,
        process,
        thread,
    })
}

struct Region(HRGN);

impl Region {
    fn rectangle(rect: Rect) -> Result<Self, String> {
        let region = unsafe { CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom) };
        if region.is_null() {
            return Err("Could not allocate the Dynamic Island input region.".into());
        }
        Ok(Self(region))
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}
