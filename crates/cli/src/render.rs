//! The CLI's text: one line per VM and one per wire, results only. `-v` adds the details.

use std::fmt::Write;

use sekimore_vm_api::ProxyStatus;
use sekimore_vm_api::{
    ContainerSizes, CredentialStatus, SecretStatus, Status, VmState, VmStatus, WireStatus,
};
use sekimore_vm_approve::review::safe;
use sekimore_vm_service::sizes::{gib, summary};

fn vm_line(v: &VmStatus) -> String {
    let mut s = format!("{:<5} {:<8}", v.name, v.state.as_str());
    if let Some(pid) = v.pid {
        let _ = write!(s, " pid {pid}");
    }
    if matches!(v.state, VmState::Running | VmState::Starting) {
        s.push_str(if v.ctl { "  ctl ok" } else { "  ctl -" });
    }
    if let Some(saved) = &v.saved {
        let _ = write!(
            s,
            "  saved {}, {}",
            when(saved.at),
            gib(saved.bytes.div_ceil(1 << 20))
        );
    }
    if let Some(r) = &v.resumed {
        let _ = match (r.restored, &r.why) {
            (true, _) => write!(s, "  resumed (saved {})", when(r.saved_at)),
            (false, None) => write!(s, "  booted from its disk, its saved state discarded"),
            (false, Some(why)) => write!(
                s,
                "  booted from its disk: the saved state was not used ({why})"
            ),
        };
    }
    if let Some(e) = &v.error {
        let _ = write!(s, "  {e}");
    }
    s.trim_end().to_string()
}

/// A time of the host, Unix time, to the minute (UTC).
pub fn when(unix: u64) -> String {
    let t = sekimore_vm_approve::versions::rfc3339(unix);
    format!("{} UTC", t.get(..16).unwrap_or(&t).replace('T', " "))
}

/// The VM and the forge chose some of these words.
fn secret_line(r: &SecretStatus) -> String {
    let mut s = format!("secret {}", safe(&r.name));
    if let Some(h) = &r.host {
        let _ = write!(s, "  {}", safe(h));
    }
    if let Some(l) = &r.login {
        let _ = write!(s, " as {}", safe(l));
    }
    let zones = match r.zones.is_empty() {
        true => "in no rules now".into(),
        false => r.zones.join(", "),
    };
    let _ = write!(s, "  {zones}");
    if let Some(w) = &r.why {
        let _ = write!(s, "  {}", safe(w));
    }
    s
}

/// How long until `t`.
fn left(now: u64, t: u64) -> String {
    match t.saturating_sub(now) {
        0 => "ended".into(),
        s @ 1..=5399 => format!("ends in {} min", s.div_ceil(60)),
        s @ 5400..=172_799 => format!("ends in {} h", (s + 1800) / 3600),
        s => format!("ends in {} days", (s + 43_200) / 86_400),
    }
}

/// One credential for a model provider: never its value. The gateway chose some of the words.
pub fn credential_line(r: &CredentialStatus, now: u64) -> String {
    let mut s = format!("credential {}", safe(&r.name));
    if !r.kind.is_empty() {
        let _ = write!(s, "  {}", safe(&r.kind));
    }
    let zones = match r.zones.is_empty() {
        true => "in no rules now".into(),
        false => r.zones.join(", "),
    };
    let _ = write!(s, "  {zones}  {}", safe(&r.state));
    if let (Some(t), "set" | "expiring") = (r.expires_unix, r.state.as_str()) {
        let _ = write!(s, ", {}", left(now, t));
    }
    if let Some(src) = &r.source {
        let _ = write!(s, "  {}", safe(src));
    }
    if let Some(w) = &r.why {
        let _ = write!(s, "  {}", safe(w));
    }
    s
}

fn proxy_line(p: &ProxyStatus) -> String {
    let mut s = String::from("proxy");
    if !p.url.is_empty() {
        let _ = write!(s, "  {}", safe(&p.url));
    }
    if let Some(u) = &p.user {
        let _ = write!(s, " as {}", safe(u));
    }
    let _ = match &p.why {
        Some(w) => write!(s, "  {}", safe(w)),
        None => write!(
            s,
            "  it looks the names up itself, and where they lead is not checked"
        ),
    };
    s
}

fn wire_word(w: &WireStatus) -> &'static str {
    match (w.relay, w.gw, w.zone) {
        (false, _, _) => "down",
        (true, true, true) => "linked",
        (true, true, false) => "gw only",
        (true, false, true) => "zone only",
        (true, false, false) => "waiting",
    }
}

fn wire_line(w: &WireStatus) -> String {
    let mut s = format!("wire {}  {}", w.name, wire_word(w));
    let bad = w.bad[0] + w.bad[1];
    if bad > 0 {
        let _ = write!(s, "  bad frames {bad}");
    }
    s
}

fn ago(now: u64, t: u64) -> String {
    if t > now + 3600 {
        return "at a time still to come, by its clock".into();
    }
    match now.saturating_sub(t) / 3600 {
        0 => "within the last hour".into(),
        h @ 1..=47 => format!("{h} h ago"),
        h => format!("{} days ago", h / 24),
    }
}

pub fn render(st: &Status, verbose: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut out = String::new();
    if verbose {
        match &st.daemon {
            Some(d) => {
                let vmm = if d.vmm.is_empty() {
                    format!("openvmm {}", d.openvmm_commit)
                } else {
                    d.vmm.clone()
                };
                let _ = writeln!(out, "daemon pid {}  version {}  {vmm}", d.pid, d.version);
            }
            None => out.push_str("daemon not running\n"),
        }
    }
    for v in &st.vms {
        out.push_str(&vm_line(v));
        let sizes = st.sizes.as_ref().filter(|_| v.name == "zone");
        if let Some(s) = sizes {
            let _ = write!(out, "  {}", summary(s));
        }
        out.push('\n');
        if let (Some(new), Some(k)) = (&v.newer_kernel, &v.kernel) {
            let _ = writeln!(
                out,
                "  Debian has a newer kernel, {new} (this VM: {k}): build the {} image again",
                v.name
            );
        }
        if verbose {
            let _ = writeln!(out, "  disk {}", v.disk);
            match (&v.boot, &v.kernel) {
                (Some(b), Some(k)) => {
                    let looked = match v.kernel_checked {
                        Some(t) => format!("looked for a newer one {}", ago(now, t)),
                        None => "no word from the VM about newer ones".into(),
                    };
                    let _ = writeln!(out, "  boot {b}  kernel {k}  {looked}");
                }
                (Some(b), None) => {
                    let _ = writeln!(out, "  boot {b}");
                }
                (None, _) => {}
            }
            let _ = writeln!(out, "  console {}", v.console);
            // macOS: gvproxy, a process of the person, makes the gw VM's connections
            let vfkit = st
                .daemon
                .as_ref()
                .is_some_and(|d| d.vmm.starts_with("vfkit"));
            if v.name == "gw" && vfkit {
                out.push_str("  way out  as this Mac's own connections, by its routes\n");
            }
            if let Some(s) = sizes {
                for (n, c) in [("sandbox", &s.sandbox), ("trusted", &s.trusted)] {
                    let _ = writeln!(out, "  {n} up to {}", container(c));
                }
                let _ = writeln!(out, "  /work up to {}", part(s.work_mib));
            }
        }
    }
    if let Some(s) = st.daemon.as_ref().map(|d| &d.signing) {
        // off without a reason is how it is unless the person asks for it
        if verbose || s.on || s.why.is_some() {
            let _ = write!(out, "signing  {}", if s.on { "on" } else { "off" });
            if let Some(w) = &s.why {
                let _ = write!(out, "  {w}");
            }
            out.push('\n');
        }
    }
    if let Some(p) = st.daemon.as_ref().and_then(|d| d.proxy.as_ref()) {
        out.push_str(&proxy_line(p));
        out.push('\n');
    }
    for r in st.daemon.iter().flat_map(|d| &d.secrets) {
        // one that no rules have is no news
        if verbose || !r.zones.is_empty() {
            out.push_str(&secret_line(r));
            out.push('\n');
        }
    }
    for r in st.daemon.iter().flat_map(|d| &d.credentials) {
        out.push_str(&credential_line(r, now));
        out.push('\n');
        if verbose && !r.variables.is_empty() {
            let _ = writeln!(out, "  in the containers as {}", r.variables.join(", "));
        }
    }
    for w in &st.wires {
        out.push_str(&wire_line(w));
        out.push('\n');
        if verbose {
            let _ = writeln!(
                out,
                "  vsock {}  frames gw>zone {} zone>gw {}  dropped {} {}  bad {} {}",
                w.port, w.frames[0], w.frames[1], w.dropped[0], w.dropped[1], w.bad[0], w.bad[1]
            );
        }
    }
    out.push_str(&crate::folders::render(&st.folders, verbose));
    for n in &st.notes {
        let _ = writeln!(out, "note  {n}");
    }
    out
}

fn container(c: &ContainerSizes) -> String {
    format!(
        "{}, {} CPUs, {} processes, disk {}",
        gib(c.memory_mib),
        c.cpus,
        c.processes,
        part(c.disk_mib)
    )
}

/// A part of the disk; 0 is one that is not recorded, until the VM runs and says it.
fn part(mib: u64) -> String {
    if mib == 0 {
        "not known".into()
    } else {
        gib(mib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vm_stopped_by_force_says_so() {
        let why = "did not power off within 60 s: stopped by force";
        let v = vm("zone", VmState::Stopped, None, false, Some(why));
        assert_eq!(vm_line(&v), format!("zone  stopped   {why}"));
        let v = vm("zone", VmState::Stopped, None, false, None);
        assert_eq!(vm_line(&v), "zone  stopped");
    }

    #[test]
    fn how_a_vm_was_booted_shows_with_v_only() {
        let mut v = vm("gw", VmState::Running, Some(1), true, None);
        v.boot = Some("direct".into());
        v.kernel = Some("6.12.1".into());
        let mut z = vm("zone", VmState::Running, Some(2), true, None);
        z.boot = Some("uefi".into());
        let st = Status {
            folders: vec![],
            daemon: None,
            vms: vec![v, z, vm("off", VmState::Stopped, None, false, None)],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        let out = render(&st, true);
        assert!(
            out.contains("  boot direct  kernel 6.12.1  no word from the VM about newer ones\n"),
            "{out}"
        );
        assert!(out.contains("  boot uefi\n"), "{out}");
        assert_eq!(out.matches("  boot ").count(), 2, "{out}");
        assert!(!render(&st, false).contains("boot"));
    }

    #[test]
    fn a_newer_kernel_shows_with_what_to_do_also_without_v() {
        let mut v = vm("gw", VmState::Running, Some(1), true, None);
        v.kernel = Some("6.12.1-cloud-arm64".into());
        v.boot = Some("direct".into());
        let mut st = Status {
            folders: vec![],
            daemon: None,
            vms: vec![v],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        assert_eq!(render(&st, false).lines().count(), 1);
        st.vms[0].newer_kernel = Some("6.12.9-cloud-arm64".into());
        let line = "  Debian has a newer kernel, 6.12.9-cloud-arm64 (this VM: 6.12.1-cloud-arm64): build the gw image again\n";
        assert!(render(&st, false).ends_with(line));
        assert!(render(&st, true).contains(line));
    }

    #[test]
    fn how_long_ago() {
        let t = 1_767_000_000;
        assert_eq!(ago(t, t + 5), "within the last hour");
        assert_eq!(ago(t, t + 7200), "at a time still to come, by its clock");
        assert_eq!(ago(t + 3599, t), "within the last hour");
        assert_eq!(ago(t + 3600, t), "1 h ago");
        assert_eq!(ago(t + 47 * 3600, t), "47 h ago");
        assert_eq!(ago(t + 48 * 3600, t), "2 days ago");
    }

    fn vm(
        name: &str,
        state: VmState,
        pid: Option<u32>,
        ctl: bool,
        error: Option<&str>,
    ) -> VmStatus {
        VmStatus {
            name: name.into(),
            state,
            pid,
            ctl,
            boot: None,
            kernel: None,
            newer_kernel: None,
            kernel_checked: None,
            error: error.map(String::from),
            disk: format!("/d/{name}/disk.raw"),
            console: format!("/l/{name}-com1.log"),
            saved: None,
            resumed: None,
        }
    }

    #[test]
    fn a_suspended_zone_says_when_and_how_large_and_a_resumed_one_how_it_came_back() {
        let mut z = vm("zone", VmState::Suspended, None, false, None);
        z.saved = Some(sekimore_vm_api::Saved {
            at: 1_798_740_120,
            bytes: 1_503_238_553,
        });
        assert_eq!(
            vm_line(&z),
            "zone  suspended  saved 2026-12-31 18:02 UTC, 1.4 GiB"
        );
        let mut z = vm("zone", VmState::Running, Some(7), true, None);
        let r = |restored, why: Option<&str>| sekimore_vm_api::Resumed {
            saved_at: 1_798_740_120,
            restored,
            why: why.map(String::from),
        };
        z.resumed = Some(r(true, None));
        assert_eq!(
            vm_line(&z),
            "zone  running  pid 7  ctl ok  resumed (saved 2026-12-31 18:02 UTC)"
        );
        z.resumed = Some(r(false, Some("its disk changed since the save")));
        assert!(vm_line(&z).ends_with(
            "ctl ok  booted from its disk: the saved state was not used (its disk changed since the save)"
        ));
        z.resumed = Some(r(false, None));
        assert!(vm_line(&z).ends_with("its saved state discarded"));
    }

    fn wire(name: &str, port: u32, relay: bool, gw: bool, zone: bool, bad: [u64; 2]) -> WireStatus {
        WireStatus {
            name: name.into(),
            port,
            relay,
            gw,
            zone,
            frames: [5, 6],
            dropped: [0, 1],
            bad,
        }
    }

    #[test]
    fn running_is_one_line_per_vm_and_per_wire() {
        let st = Status {
            folders: vec![],
            daemon: None,
            vms: vec![
                vm("gw", VmState::Running, Some(4242), true, None),
                vm("zone", VmState::Running, Some(4250), false, None),
            ],
            wires: vec![
                wire("a", 1024, true, true, true, [0, 0]),
                wire("b", 1026, true, false, true, [0, 2]),
            ],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        assert_eq!(
            render(&st, false),
            "gw    running  pid 4242  ctl ok\n\
             zone  running  pid 4250  ctl -\n\
             wire a  linked\n\
             wire b  zone only  bad frames 2\n"
        );
    }

    #[test]
    fn stopped_and_failed() {
        let st = Status {
            folders: vec![],
            daemon: None,
            vms: vec![
                vm("gw", VmState::Stopped, None, false, None),
                vm(
                    "zone",
                    VmState::Failed,
                    None,
                    false,
                    Some("openvmm exited with 1"),
                ),
            ],
            wires: vec![wire("a", 1024, false, true, true, [0, 0])],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        assert_eq!(
            render(&st, false),
            "gw    stopped\nzone  failed    openvmm exited with 1\nwire a  down\n"
        );
    }

    #[test]
    fn verbose_adds_the_daemon_paths_and_counters() {
        let st = Status {
            folders: vec![],
            daemon: Some(sekimore_vm_api::DaemonInfo {
                pid: 7,
                version: "0.1.0".into(),
                openvmm_commit: "22d0ffd".into(),
                vmm: String::new(),
                signing: Default::default(),
                secrets: vec![],
                proxy: None,
                credentials: vec![],
            }),
            vms: vec![vm("gw", VmState::Starting, Some(1), false, None)],
            wires: vec![wire("a", 1024, true, false, false, [0, 0])],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        let out = render(&st, true);
        assert_eq!(
            out,
            "daemon pid 7  version 0.1.0  openvmm 22d0ffd\n\
             gw    starting pid 1  ctl -\n  disk /d/gw/disk.raw\n  console /l/gw-com1.log\nsigning  off\n\
             wire a  waiting\n  vsock 1024  frames gw>zone 5 zone>gw 6  dropped 0 1  bad 0 0\n"
        );
    }

    #[test]
    fn verbose_says_which_way_the_traffic_takes_on_a_mac() {
        let mut st = Status {
            daemon: Some(sekimore_vm_api::DaemonInfo {
                pid: 7,
                version: "0.1.0".into(),
                openvmm_commit: String::new(),
                vmm: "vfkit v0.6.4".into(),
                signing: Default::default(),
                secrets: vec![],
                proxy: None,
                credentials: vec![],
            }),
            folders: vec![],
            vms: vec![
                vm("gw", VmState::Running, Some(1), true, None),
                vm("zone", VmState::Running, Some(2), true, None),
            ],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        let line = "gw-com1.log\n  way out  as this Mac's own connections, by its routes\nzone";
        let out = render(&st, true);
        assert!(out.contains(line), "{out}");
        assert_eq!(out.matches("way out").count(), 1, "{out}");
        assert!(!render(&st, false).contains("way out"));
        st.daemon.as_mut().unwrap().vmm = "openvmm 22d0ffd".into();
        assert!(!render(&st, true).contains("way out"));
    }

    #[test]
    fn signing_shows_once_the_person_asked_for_it() {
        let mut st = Status {
            daemon: Some(sekimore_vm_api::DaemonInfo {
                pid: 7,
                version: "0.1.0".into(),
                openvmm_commit: "22d0ffd".into(),
                vmm: String::new(),
                signing: Default::default(),
                secrets: vec![],
                proxy: None,
                credentials: vec![],
            }),
            folders: vec![],
            vms: vec![],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        for (on, why, line) in [
            (false, None, ""),
            (false, Some("no key"), "signing  off  no key\n"),
            (true, None, "signing  on\n"),
            (true, Some("no agent"), "signing  on  no agent\n"),
        ] {
            let why = why.map(String::from);
            st.daemon.as_mut().unwrap().signing = sekimore_vm_api::Signing { on, why };
            assert_eq!(render(&st, false), line);
        }
    }

    #[test]
    fn a_secret_says_whose_it_is_or_what_to_do() {
        let r = |login: Option<&str>, why: Option<&str>| SecretStatus {
            name: "github".into(),
            host: Some("github.com".into()),
            zones: vec!["sandbox".into(), "trusted".into()],
            kept: login.is_some(),
            login: login.map(String::from),
            why: why.map(String::from),
        };
        assert_eq!(
            secret_line(&r(Some("octocat"), None)),
            "secret github  github.com as octocat  sandbox, trusted"
        );
        assert_eq!(
            secret_line(&r(None, Some("not signed in: sekimore-vm login github"))),
            "secret github  github.com  sandbox, trusted  not signed in: sekimore-vm login github"
        );
        assert!(!secret_line(&r(None, Some("\u{1b}[2J"))).contains('\u{1b}'));
    }
}
