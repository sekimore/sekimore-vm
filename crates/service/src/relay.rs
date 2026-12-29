//! The cable relay of a wire. For this slice it is spike/win-cable's Go binary `sekivm-cable relay`,
//! started by the daemon; it moves into a Rust crate later. It listens on both VMs'
//! `<base>_<port>` sockets, copies frames between them, and writes its counters as JSON every
//! second (`-stats`).

use std::path::Path;

use serde::Deserialize;

use sekimore_vm_api::WireStatus;

/// The relay's `-stats` file (spike/win-cable's `RelayStats`).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct RelayStats {
    #[serde(rename = "A", default)]
    pub a: String,
    #[serde(rename = "B", default)]
    pub b: String,
    #[serde(default)]
    pub a_connected: bool,
    #[serde(default)]
    pub b_connected: bool,
    #[serde(default)]
    pub ab_frames: u64,
    #[serde(default)]
    pub ab_dropped: u64,
    #[serde(default)]
    pub ba_frames: u64,
    #[serde(default)]
    pub ba_dropped: u64,
    #[serde(default)]
    pub a_bad: u64,
    #[serde(default)]
    pub b_bad: u64,
}

impl RelayStats {
    pub fn parse(s: &str) -> Option<RelayStats> {
        serde_json::from_str(s).ok()
    }

    pub fn read(p: &Path) -> Option<RelayStats> {
        Self::parse(&std::fs::read_to_string(p).ok()?)
    }
}

/// The relay's command line: side A is the gw VM, side B the zone VM.
pub fn args(gw_sock: &Path, zone_sock: &Path, stats: &Path) -> Vec<String> {
    vec![
        "relay".into(),
        "-a".into(),
        gw_sock.display().to_string(),
        "-b".into(),
        zone_sock.display().to_string(),
        "-name-a".into(),
        "gw".into(),
        "-name-b".into(),
        "zone".into(),
        "-stats".into(),
        stats.display().to_string(),
    ]
}

/// A wire's status from whether its relay runs and its last counters.
pub fn wire_status(name: &str, port: u32, relay: bool, st: Option<&RelayStats>) -> WireStatus {
    let d = RelayStats::default();
    let st = if relay { st.unwrap_or(&d) } else { &d };
    WireStatus {
        name: name.into(),
        port,
        relay,
        gw: st.a_connected,
        zone: st.b_connected,
        frames: [st.ab_frames, st.ba_frames],
        dropped: [st.ab_dropped, st.ba_dropped],
        bad: [st.a_bad, st.b_bad],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the shape spike/win-cable's relay writes (RelayStats with its json tags)
    const SAMPLE: &str = r#"{"A":"gw","B":"zone","a_connected":true,"b_connected":false,"ab_frames":10,"ab_bytes":1000,"ab_writes":5,"ab_dropped":2,"ba_frames":7,"ba_bytes":700,"ba_writes":7,"ba_dropped":0,"a_bad":0,"b_bad":1,"connects":[1,2]}"#;

    #[test]
    fn the_spike_relays_stats_parse() {
        let s = RelayStats::parse(SAMPLE).unwrap();
        assert_eq!((s.a.as_str(), s.b.as_str()), ("gw", "zone"));
        assert!(s.a_connected && !s.b_connected);
        assert_eq!(
            (s.ab_frames, s.ab_dropped, s.ba_frames, s.b_bad),
            (10, 2, 7, 1)
        );
        assert!(RelayStats::parse("{not json").is_none());
    }

    #[test]
    fn a_wire_without_its_relay_is_down_whatever_the_stale_file_says() {
        let s = RelayStats::parse(SAMPLE).unwrap();
        let w = wire_status("a", 1024, false, Some(&s));
        assert!(!w.relay && !w.gw && !w.zone && w.frames == [0, 0]);
        let w = wire_status("a", 1024, true, Some(&s));
        assert!(w.gw && !w.zone && w.bad == [0, 1] && w.dropped == [2, 0]);
        let w = wire_status("b", 1026, true, None);
        assert!(w.relay && !w.linked());
    }

    #[test]
    fn the_command_line_names_gw_as_side_a() {
        let a = args(
            Path::new("g_1024"),
            Path::new("z_1024"),
            Path::new("s.json"),
        );
        assert_eq!(
            a.join(" "),
            "relay -a g_1024 -b z_1024 -name-a gw -name-b zone -stats s.json"
        );
    }
}
