//! gvproxy: the user-mode NAT behind a vfkit VM's NIC (the gw VM's WAN on macOS). vfkit's
//! `virtio-net,unixSocketPath=` sends the NIC's frames to gvproxy's unixgram socket; gvproxy
//! answers DHCP and DNS and makes every other flow from a socket of its own on the host.
//!
//! The configuration is spike/vz-wiring's (`kit.py gvproxy-config`, checked against gvproxy
//! v0.9.1's `cmd/gvproxy/config.go`):
//!
//! - With a config file gvproxy adds no ssh forward (127.0.0.1:2222 on the host), no DNS zones
//!   and no static lease of its own.
//! - `nat` and `gatewayVirtualIPs` fall back to their defaults (the host address mapped to the
//!   host's 127.0.0.1) only when empty, so each gets a harmless entry: [`HOST`] maps to itself and
//!   gets no ARP reply, which leaves the VM no path to the host's loopback.
//! - A token closes the API gvproxy serves to the VM on [`GATEWAY`]:80 (its forwarder/expose
//!   would let the VM open listeners on the host).
//!
//! Everything lives in the VM's NAT folder ([`crate::VmSpec::nat_dir`], open to the user only):
//! the socket, the config and the token. vfkit binds its own end of the socket there too
//! (`vfkit-<pid>-<n>.sock`).

use std::path::{Path, PathBuf};

pub const SUBNET: &str = "192.168.127.0/24";
pub const GATEWAY: &str = "192.168.127.1";
/// The VM's address (a static DHCP lease for its MAC).
pub const DEVICE: &str = "192.168.127.2";
/// The address gvproxy would map to the host's 127.0.0.1 by default.
pub const HOST: &str = "192.168.127.254";

/// The NAT's files for `vm` in `dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// gvproxy's unixgram socket (gvproxy binds it).
    pub socket: PathBuf,
    pub config: PathBuf,
    pub token: PathBuf,
}

pub fn files(dir: &Path, vm: &str) -> Files {
    Files {
        socket: dir.join(format!("{vm}-wan.sock")),
        config: dir.join(format!("{vm}-gvproxy.json")),
        token: dir.join(format!("{vm}-gvproxy.token")),
    }
}

/// The longest name vfkit gives its own end of the socket in the NAT folder, for the length
/// check of socket paths. vfkit v0.6.4 (pkg/vf/virtionet.go) names it
/// `fmt.Sprintf("vfkit-%x-%x.sock", os.Getpid(), rand.Int31n(0xffff))`, in the folder of
/// `unixSocketPath`: a pid (below 2^32) and a number below 0xffff, both in hex.
pub const VFKIT_END_MAX: &str = "vfkit-ffffffff-ffff.sock";

/// Whether `name` (a file in a NAT folder) is a socket vfkit bound there.
pub fn is_vfkit_end(name: &str) -> bool {
    name.strip_prefix("vfkit-")
        .and_then(|r| r.strip_suffix(".sock"))
        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
}

/// gvproxy's `-config` (JSON, which gvproxy reads as YAML) for a NIC with `mac`.
pub fn config(f: &Files, mac: &str, log: &Path) -> serde_json::Value {
    serde_json::json!({
        "log-level": "info",
        "stack": {
            "mtu": 1500,
            "subnet": SUBNET,
            "gatewayIP": GATEWAY,
            "deviceIP": DEVICE,
            "hostIP": HOST,
            "gatewayMacAddress": "5a:94:ef:e4:0c:dd",
            "nat": { HOST: HOST },
            "gatewayVirtualIPs": [GATEWAY],
            "dhcpStaticLeases": { DEVICE: mac },
        },
        "interfaces": { "vfkit": format!("unixgram://{}", f.socket.display()) },
        "log-file": log.display().to_string(),
        "api-token-file": f.token.display().to_string(),
    })
}

/// gvproxy's command line.
pub fn args(f: &Files) -> Vec<String> {
    vec!["-config".into(), f.config.display().to_string()]
}

/// A token from 32 random bytes, as hex.
pub fn token(random: &[u8; 32]) -> String {
    random.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Unix paths in the expectations; gvproxy runs on macOS only
    #[cfg(unix)]
    #[test]
    fn the_config_is_the_spikes() {
        let f = files(Path::new("/h/net"), "gw");
        assert_eq!(f.socket, PathBuf::from("/h/net/gw-wan.sock"));
        let c = config(&f, "02:5e:c0:00:00:01", Path::new("/h/log/gw-gvproxy.log"));
        assert_eq!(c["interfaces"]["vfkit"], "unixgram:///h/net/gw-wan.sock");
        assert_eq!(c["stack"]["dhcpStaticLeases"][DEVICE], "02:5e:c0:00:00:01");
        // the host's loopback stays out of reach: HOST maps to itself, not to 127.0.0.1
        assert_eq!(c["stack"]["nat"][HOST], HOST);
        assert_eq!(c["stack"]["gatewayVirtualIPs"][0], GATEWAY);
        assert_eq!(c["api-token-file"], "/h/net/gw-gvproxy.token");
        assert_eq!(args(&f), ["-config", "/h/net/gw-gvproxy.json"]);
    }

    #[test]
    fn vfkits_own_ends_are_recognised() {
        assert!(is_vfkit_end("vfkit-1a2b-3c.sock"));
        assert!(is_vfkit_end(VFKIT_END_MAX));
        for no in [
            "vfkit-.sock",
            "vfkit-x-1.sock",
            "gw-wan.sock",
            "vfkit-1-2.sock.bak",
            "xvfkit-1.sock",
        ] {
            assert!(!is_vfkit_end(no), "{no}");
        }
    }

    #[test]
    fn a_token_is_64_hex_digits() {
        let t = token(&[0xab; 32]);
        assert_eq!(t.len(), 64);
        assert!(t.starts_with("abab"));
    }
}
