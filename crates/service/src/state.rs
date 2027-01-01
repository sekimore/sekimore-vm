//! A VM's state and what moves it.
//!
//! ```text
//! stopped --Start--> starting --CtlReady--> running --Stop--> stopping --Exited--> stopped
//!                       |                      |
//!                       +------Exited----------+------------> failed (not asked for)
//! any --Fail--> failed;  failed --Start--> starting;  failed --Stop--> stopping
//! suspended --Start--> starting (suspended: stopped, with its state saved; the status says it)
//! ```

use sekimore_vm_api::VmState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// `up` starts the VM's process.
    Start,
    /// The guest answered on its control channel.
    CtlReady,
    /// `down` asks the VM to stop.
    Stop,
    /// The VM's process ended.
    Exited,
    /// Something around the VM failed (its relay, the pin, a timeout).
    Fail,
}

/// The state after `ev`, or `None` when `ev` does not apply in `s`.
pub fn next(s: VmState, ev: Event) -> Option<VmState> {
    use Event::*;
    use VmState::*;
    match (s, ev) {
        (Stopped | Failed | Suspended, Start) => Some(Starting),
        (Starting, CtlReady) => Some(Running),
        (Starting | Running | Failed, Stop) => Some(Stopping),
        (Stopping, Exited) => Some(Stopped),
        (Starting | Running, Exited) => Some(Failed),
        (Stopped, Stop) => Some(Stopped),
        (Starting | Running | Stopping, Fail) => Some(Failed),
        (Failed, Fail | Exited) => Some(Failed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Event::*;
    use VmState::*;

    #[test]
    fn the_normal_life_of_a_vm() {
        let mut s = Stopped;
        for (ev, want) in [
            (Start, Starting),
            (CtlReady, Running),
            (Stop, Stopping),
            (Exited, Stopped),
        ] {
            s = next(s, ev).unwrap();
            assert_eq!(s, want);
        }
    }

    #[test]
    fn an_exit_not_asked_for_is_a_failure() {
        assert_eq!(next(Starting, Exited), Some(Failed));
        assert_eq!(next(Running, Exited), Some(Failed));
        assert_eq!(next(Stopping, Exited), Some(Stopped));
    }

    #[test]
    fn a_failed_vm_can_be_started_or_stopped_again() {
        assert_eq!(next(Failed, Start), Some(Starting));
        assert_eq!(next(Failed, Stop), Some(Stopping));
    }

    #[test]
    fn events_that_do_not_apply_are_refused() {
        assert_eq!(next(Running, Start), None);
        assert_eq!(next(Starting, Start), None);
        assert_eq!(next(Stopping, Start), None);
        assert_eq!(next(Stopped, CtlReady), None);
        assert_eq!(next(Running, CtlReady), None);
        assert_eq!(next(Stopped, Exited), None);
        assert_eq!(next(Stopped, Fail), None);
    }
}
