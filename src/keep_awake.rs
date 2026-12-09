use std::{
    io,
    sync::{
        Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[path = "keep_awake_windows.rs"]
mod windows;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Preference {
    pub enabled: bool,
    pub on_battery: bool,
}

trait PowerTransport {
    fn on_ac_power(&mut self) -> bool;
    fn set_hold(&mut self, hold: bool) -> bool;
}

#[derive(Default)]
struct Blocker {
    held: bool,
}

impl Blocker {
    fn sync(&mut self, power: &mut impl PowerTransport, preference: Preference) -> bool {
        let hold = preference.enabled && (preference.on_battery || power.on_ac_power());
        if self.held != hold && power.set_hold(hold) {
            self.held = hold;
        }
        self.held == hold
    }
}

fn run(receiver: Receiver<Preference>, mut preference: Preference, mut power: impl PowerTransport) {
    // Windows associates the request with this thread, including its release.
    let mut blocker = Blocker::default();
    loop {
        let settled = blocker.sync(&mut power, preference);
        let watch_power = preference.enabled && !preference.on_battery;
        let next = if watch_power || !settled {
            receiver.recv_timeout(Duration::from_secs(5))
        } else {
            receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match next {
            Ok(next) => preference = next,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    blocker.sync(&mut power, Preference::default());
}

struct Worker {
    sender: Sender<Preference>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Running(Worker),
    Closed,
}

#[derive(Default)]
pub(crate) struct KeepAwake(Mutex<State>);

impl KeepAwake {
    pub(crate) fn apply(&self, preference: Preference) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        match &*state {
            State::Running(worker) => worker
                .sender
                .send(preference)
                .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error)),
            State::Idle if preference.enabled => {
                let (sender, receiver) = mpsc::channel();
                let thread = thread::Builder::new()
                    .name("openrust-keep-awake".into())
                    .spawn(move || run(receiver, preference, windows::Power))?;
                *state = State::Running(Worker { sender, thread });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn shutdown(&self) {
        let state = {
            let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
            std::mem::replace(&mut *state, State::Closed)
        };
        if let State::Running(Worker { sender, thread }) = state {
            drop(sender);
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakePower {
        ac: bool,
        fail: bool,
        holds: Vec<bool>,
    }

    impl PowerTransport for FakePower {
        fn on_ac_power(&mut self) -> bool {
            self.ac
        }

        fn set_hold(&mut self, hold: bool) -> bool {
            self.holds.push(hold);
            !self.fail
        }
    }

    #[test]
    fn ac_only_tracks_power_changes_without_duplicate_holds() {
        let mut power = FakePower {
            ac: true,
            ..Default::default()
        };
        let mut blocker = Blocker::default();
        blocker.sync(&mut power, Preference::default());
        let preference = Preference {
            enabled: true,
            on_battery: false,
        };
        blocker.sync(&mut power, preference);
        blocker.sync(&mut power, preference);
        power.ac = false;
        blocker.sync(&mut power, preference);
        power.ac = true;
        blocker.sync(&mut power, preference);
        assert_eq!(power.holds, [true, false, true]);
    }

    #[test]
    fn battery_option_is_independent_of_the_main_switch() {
        let mut power = FakePower::default();
        let mut blocker = Blocker::default();
        let battery_only = Preference {
            enabled: false,
            on_battery: true,
        };
        blocker.sync(&mut power, battery_only);
        blocker.sync(
            &mut power,
            Preference {
                enabled: true,
                ..battery_only
            },
        );
        blocker.sync(&mut power, battery_only);
        assert_eq!(power.holds, [true, false]);
    }

    #[test]
    fn failed_native_changes_are_retried_on_the_next_sync() {
        let mut power = FakePower {
            ac: true,
            fail: true,
            ..Default::default()
        };
        let mut blocker = Blocker::default();
        let enabled = Preference {
            enabled: true,
            on_battery: false,
        };
        assert!(!blocker.sync(&mut power, enabled));
        power.fail = false;
        assert!(blocker.sync(&mut power, enabled));
        power.fail = true;
        assert!(!blocker.sync(&mut power, Preference::default()));
        power.fail = false;
        assert!(blocker.sync(&mut power, Preference::default()));
        assert_eq!(power.holds, [true, true, false, false]);
    }

    #[test]
    fn worker_clears_the_hold_when_its_sender_closes() {
        struct RecordingPower(Sender<(thread::ThreadId, bool)>);
        impl PowerTransport for RecordingPower {
            fn on_ac_power(&mut self) -> bool {
                true
            }
            fn set_hold(&mut self, hold: bool) -> bool {
                self.0.send((thread::current().id(), hold)).unwrap();
                true
            }
        }
        let (preference, receiver) = mpsc::channel();
        let (events, observed) = mpsc::channel();
        let worker = thread::spawn(move || {
            run(
                receiver,
                Preference {
                    enabled: true,
                    on_battery: false,
                },
                RecordingPower(events),
            )
        });
        let thread = worker.thread().id();
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(2)).unwrap(),
            (thread, true)
        );
        preference.send(Preference::default()).unwrap();
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(2)).unwrap(),
            (thread, false)
        );
        preference
            .send(Preference {
                enabled: true,
                on_battery: true,
            })
            .unwrap();
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(2)).unwrap(),
            (thread, true)
        );
        drop(preference);
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(2)).unwrap(),
            (thread, false)
        );
        worker.join().unwrap();
    }
}
