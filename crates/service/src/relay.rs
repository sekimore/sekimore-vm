//! The cable relays, in-process: one [`sekimore_vm_cable::Wire`] per wire, listening on both VMs'
//! `<base>_<port>` sockets. This maps a relay's counters to the API's wire status.

use sekimore_vm_api::WireStatus;
use sekimore_vm_cable::{Stats, A, B};

/// A wire's status from whether its relay runs and its counters.
pub fn wire_status(name: &str, port: u32, relay: bool, st: Option<&Stats>) -> WireStatus {
    let d = Stats::default();
    let st = if relay { st.unwrap_or(&d) } else { &d };
    WireStatus {
        name: name.into(),
        port,
        relay,
        gw: st.ends[A].connected,
        zone: st.ends[B].connected,
        frames: [st.dirs[A].frames, st.dirs[B].frames],
        dropped: [st.dirs[A].dropped, st.dirs[B].dropped],
        bad: [st.ends[A].bad, st.ends[B].bad],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Stats {
        let mut s = Stats::default();
        s.ends[A].connected = true;
        s.ends[B].bad = 1;
        s.dirs[A].frames = 10;
        s.dirs[A].dropped = 2;
        s.dirs[B].frames = 7;
        s
    }

    #[test]
    fn gw_is_end_a_and_each_counter_lands_in_its_place() {
        let w = wire_status("a", 1024, true, Some(&sample()));
        assert!(w.relay && w.gw && !w.zone);
        assert_eq!((w.frames, w.dropped, w.bad), ([10, 7], [2, 0], [0, 1]));
    }

    #[test]
    fn a_wire_without_its_relay_is_down_whatever_the_counters_say() {
        let w = wire_status("a", 1024, false, Some(&sample()));
        assert!(!w.relay && !w.gw && !w.zone && w.frames == [0, 0]);
        let w = wire_status("b", 1026, true, None);
        assert!(w.relay && !w.linked());
    }
}
