use super::PowerTransport;
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, SYSTEM_POWER_STATUS,
    SetThreadExecutionState,
};

pub(super) struct Power;

impl PowerTransport for Power {
    fn on_ac_power(&mut self) -> bool {
        let mut status = SYSTEM_POWER_STATUS::default();
        (unsafe { GetSystemPowerStatus(&mut status) }) != 0 && status.ACLineStatus == 1
    }

    fn set_hold(&mut self, hold: bool) -> bool {
        let flags = if hold {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        (unsafe { SetThreadExecutionState(flags) }) != 0
    }
}
