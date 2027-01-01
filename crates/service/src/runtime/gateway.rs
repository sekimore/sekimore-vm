//! The way to sekimore-gw in the running gw VM: its API is a unix socket there, so a request goes
//! through the control channel. Nothing here reads the rules, and nothing here has a key that
//! signs them.

use std::time::Duration;

use sekimore_vm_api::{GatewayAnswer, GatewayCall, GatewayKeys, VmState, ZoneFiles};
use sekimore_vm_proto::enter::{Zone, MODEL_VARS};
use sekimore_vm_proto::files::Set;

use super::Service;
use crate::bundle;
use crate::host::{Host, EXEC_OUTPUT_MAX};
use crate::term::one_line;

/// The gateway's start while the VM boots, and its slowest answer.
const TIMEOUT: Duration = Duration::from_secs(90);
/// What one command carries of a body. The control channel takes 64 KiB with the rest of it.
const PART: usize = 48 * 1024;
/// Exit code of the scripts: the gw VM has no sekimore-gw.
const NO_GATEWAY: i32 = 20;
/// How an agent refuses a set with a variable it does not know.
const REFUSED_VAR: &str = "a variable that a gateway may not set";

/// `start` returns once the service is ready, also while the VM boots.
const START: &str =
    "set -eu\ncommand -v sekimore-gw >/dev/null || exit 20\nsystemctl start sekimore-gw.service\n";

/// A path of the gateway's API: nothing the guest's shell or curl reads as more than that.
fn valid_path(p: &str) -> bool {
    p.starts_with("/v1/")
        && p.len() <= 256
        && !p.contains("..")
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_:.-".contains(&b))
}

/// Bytes of a query: `after` and `limit` of a records page need some 50.
const QUERY_MAX: usize = 256;
/// What a page of the gateway's records may take: what the client takes but the frame of the
/// daemon's answer (`{"code": 200, "body": ...}`).
const RECORDS_MAX: usize = crate::http::RESPONSE_MAX - (64 << 10);

/// A query of the gateway's API, without its `?`: `name=digits` joined by `&`, which is all the
/// API reads (`after=N&limit=N` of a page of records). The gateway decodes no `%`, so nothing in
/// it needs one; whether it knows a name is for the gateway to say.
fn valid_query(q: &str) -> bool {
    q.len() <= QUERY_MAX
        && q.split('&').all(|p| {
            p.split_once('=').is_some_and(|(k, v)| {
                (1..=32).contains(&k.len())
                    && k.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                    && (1..=20).contains(&v.len())
                    && v.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

/// Whether `c` is a request the gateway's API takes: its method, its path and its query. Nothing
/// else goes into the gw VM's shell.
pub(super) fn check(c: &GatewayCall) -> Result<(), String> {
    let (path, query) = match c.path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (c.path.as_str(), None),
    };
    if !matches!(c.method.as_str(), "GET" | "PUT" | "POST" | "DELETE") || !valid_path(path) {
        return Err("not a request to the gateway's API".into());
    }
    match query {
        Some(q) if c.method != "GET" || !valid_query(q) => Err(
            "not a query of the gateway's API: only a GET has one, name=digits joined by &, as in ?after=10&limit=100".into(),
        ),
        _ => Ok(()),
    }
}

/// `ed25519:` and the base64 of 32 bytes.
fn valid_key(k: &str) -> bool {
    k.strip_prefix("ed25519:").is_some_and(|b| {
        b.len() == 44
            && b.ends_with('=')
            && b[..43]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    })
}

/// JSON as printable ASCII without a single quote, to stand in single quotes in the shell. Both
/// only occur within JSON's strings, where `\u` says the same.
fn quoted(v: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii_graphic() && c != '\'' || c == ' ' {
            out.push(c);
        } else {
            let mut b = [0u16; 2];
            for u in c.encode_utf16(&mut b) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

impl<H: Host> Service<H> {
    /// Runs `script` in the gw VM; its output.
    fn in_gw(&self, script: &str) -> Result<String, String> {
        self.in_gw_long(script, EXEC_OUTPUT_MAX)
    }

    fn in_gw_long(&self, script: &str, max: usize) -> Result<String, String> {
        let running = self
            .lock()
            .vms
            .iter()
            .any(|v| v.name == "gw" && v.state == VmState::Running);
        if !running {
            return Err("the gw VM does not run: run up".into());
        }
        match self.host.exec_long("gw", script, TIMEOUT, max) {
            Ok((out, 0)) => Ok(out),
            Ok((_, NO_GATEWAY)) => Err("no sekimore-gw in the gw VM".into()),
            Ok((out, code)) => Err(format!(
                "the gateway in the gw VM: exit {code}: {}",
                out.split_whitespace().collect::<Vec<_>>().join(" ")
            )),
            Err(e) => Err(format!("the gw VM: {e}")),
        }
    }

    pub(super) fn pass_on(&self, c: &GatewayCall) -> Result<GatewayAnswer, String> {
        let max = if c.method == "GET" && c.path.starts_with("/v1/records/") {
            RECORDS_MAX
        } else {
            EXEC_OUTPUT_MAX
        };
        let (code, body) = self.ask(c, max)?;
        let body = serde_json::from_str(&body)
            .map_err(|e| format!("the gateway answered {code}, not JSON: {e}"))?;
        Ok(GatewayAnswer { code, body })
    }

    /// For each zone what its container gets from the gateway, from there to the container. Both at
    /// once: one that is slow must not add its time to the other's.
    pub(super) fn bundles(&self, approved: bool) -> Vec<ZoneFiles> {
        let one = |zone: Zone| {
            let has = if approved {
                self.bundle(zone)?
            } else {
                // the gateway is not asked: it could have been taken over
                None
            };
            let lacks = approved && has.is_none();
            // with no rules for the zone, what it had from before goes
            let set = has.unwrap_or_else(|| bundle::none(zone));
            let empty = set.files.is_empty() && set.env.is_empty();
            let disk = self.host.paths().map(|p| p.disk("zone"));
            // noted before: once handed over, part of it may be there also when it failed
            if let (false, Some(d)) = (empty, &disk) {
                bundle::note_given(d, zone)
                    .map_err(|e| format!("the note that its container gets files: {e}"))?;
            }
            let guest = self.host.open("zone")?;
            let models = set.env.iter().any(|(n, _)| MODEL_VARS.contains(&&**n));
            bundle::hand_over(guest, &set).map_err(|e| match models && e.contains(REFUSED_VAR) {
                true => format!("{e}: the zone VM's image takes no variables for model credentials yet, build it again"),
                false => e,
            })?;
            if let (true, Some(d)) = (empty, &disk) {
                // a note left says that there may be some: no harm
                let _ = bundle::forget_given(d, zone);
            }
            if lacks {
                return Err("the gateway has no rules for it".into());
            }
            Ok(set.files.len())
        };
        std::thread::scope(|s| {
            Zone::ALL
                .map(|zone| (zone, s.spawn(move || one(zone))))
                .into_iter()
                .map(|(zone, t)| {
                    let r: Result<usize, String> = t
                        .join()
                        .unwrap_or_else(|_| Err("a fault of the daemon".into()));
                    ZoneFiles {
                        zone: zone.as_str().into(),
                        files: *r.as_ref().unwrap_or(&0),
                        error: r.err(),
                    }
                })
                .collect()
        })
    }

    /// None: the gateway has no rules for the zone.
    fn bundle(&self, zone: Zone) -> Result<Option<Set>, String> {
        let c = GatewayCall {
            method: "GET".into(),
            path: format!("/v1/tenants/{}/bundle", zone.as_str()),
            body: None,
        };
        let mut set = match self.ask(&c, bundle::ANSWER_MAX)? {
            (200, b) => {
                bundle::read(zone, b.as_bytes()).map_err(|e| format!("the gateway's files: {e}"))?
            }
            (404 | 409, _) => return Ok(None),
            (code, b) => return Err(format!("the gateway answered {code}: {}", one_line(&b))),
        };
        set.env.extend(self.model_vars(zone)?);
        set.check()
            .map_err(|e| format!("the gateway's files with the credentials' variables: {e}"))?;
        Ok(Some(set))
    }

    /// The variables for the credentials of model providers that the approved rules give `zone`
    /// ([`crate::credentials::variables`]): none when they give it none.
    fn model_vars(&self, zone: Zone) -> Result<Vec<(String, String)>, String> {
        let Some(c) = &self.credentials else {
            return Ok(vec![]);
        };
        let approved = c.approved();
        if !approved.credentials.iter().any(|a| a.zone == zone.as_str()) {
            return Ok(vec![]);
        }
        let call = GatewayCall {
            method: "GET".into(),
            path: format!("/v1/tenants/{}/credentials", zone.as_str()),
            body: None,
        };
        let v = match self.ask(&call, EXEC_OUTPUT_MAX)? {
            (200, b) => serde_json::from_str(&b).unwrap_or(serde_json::Value::Null),
            (code, b) => {
                return Err(format!(
                    "the gateway's credentials: it answered {code}: {}",
                    one_line(&b)
                ))
            }
        };
        crate::credentials::variables(&approved, zone.as_str(), &v)
    }

    /// The code and the body of the gateway's answer, which has at most `max` bytes.
    fn ask(&self, c: &GatewayCall, max: usize) -> Result<(u16, String), String> {
        check(c)?;
        let mut data = String::new();
        // a folder of its own, which the last command removes; /run is gone with the next boot
        let dir = self.in_gw(&format!("{START}mktemp -d /run/sekivm-api.XXXXXX\n"))?;
        let dir = dir.trim();
        if !dir.starts_with("/run/sekivm-api.") || !valid_path(&dir.replacen("/run/", "/v1/", 1)) {
            return Err("the gw VM gave no folder for the request".into());
        }
        if let Some(b) = &c.body {
            // ASCII, so it can be cut anywhere
            let b = quoted(b);
            for part in b.as_bytes().chunks(PART) {
                let part = String::from_utf8_lossy(part);
                self.in_gw(&format!("printf %s '{part}' >> {dir}/body\n"))?;
            }
            data = format!(" -H 'Content-Type: application/json' --data-binary @{dir}/body");
        }
        let out = self.in_gw_long(&format!(
            "r=0\ncurl -sS -m 60 --unix-socket /run/sekimore-gw/api.sock -X {}{data} -o {dir}/answer -w '%{{http_code}}\\n' 'http://localhost{}' 2>&1 || r=$?\n[ $r != 0 ] || cat {dir}/answer\nrm -rf {dir}\nexit $r\n",
            c.method, c.path
        ), max)?;
        let (code, body) = out.split_once('\n').unwrap_or((&out, ""));
        let code = code
            .trim()
            .parse()
            .map_err(|_| "no answer from the gateway".to_string())?;
        Ok((code, body.into()))
    }

    /// Writes gateway.yml: managed, these keys. It stays on the gw VM's disk, so the next boot
    /// starts managed and closed. The gateway judges the file before it takes the old one's place.
    pub(super) fn set_keys(&self, k: &GatewayKeys) -> Result<(), String> {
        if k.keys.is_empty() || k.keys.len() > 4 || !k.keys.iter().all(|k| valid_key(k)) {
            return Err("approval keys: 1 to 4 of ed25519:<base64 of 32 bytes>".into());
        }
        // one that does not know the line would refuse the file
        let c = GatewayCall {
            method: "GET".into(),
            path: "/v1/upstream-proxy".into(),
            body: None,
        };
        let proxy = match self.ask(&c, EXEC_OUTPUT_MAX)? {
            (404, _) => "",
            _ => "upstream_proxy: {from_api: true}\n",
        };
        let keys: Vec<String> = k.keys.iter().map(|k| format!("\"{k}\"")).collect();
        self.in_gw(&format!(
            "{START}f=/etc/sekimore-gw/gateway.yml
cat > $f.new <<'E'
# Written by sekimore-vm. The rules come over the API, signed by one of these keys.
mode: managed
approval:
  keys: [{}]
{proxy}E
chmod 0644 $f.new
sekimore-gw config check $f.new 2>&1
mv $f.new $f
systemctl restart sekimore-gw.service 2>&1
",
            keys.join(", ")
        ))
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_stands_in_single_quotes_and_means_the_same() {
        let v = serde_json::json!({"a": "it's \u{e9}\u{1f600}\n\u{7f}", "b": ["$(x)", "`y`"]});
        let q = quoted(&v);
        assert!(
            q.is_ascii() && !q.contains('\'') && !q.contains('\n'),
            "{q}"
        );
        assert_eq!(serde_json::from_str::<serde_json::Value>(&q).unwrap(), v);
    }

    #[test]
    fn only_paths_of_the_api_and_keys_pass() {
        assert!(valid_path("/v1/requests:check") && valid_path("/v1/tenants/sandbox/rules"));
        for p in [
            "/", "/v2/x", "/v1/a b", "/v1/'x", "/v1/../x", "/v1/x?y", "/v1/$x", "/v1/x\n",
        ] {
            assert!(!valid_path(p), "{p:?}");
        }
        assert!(valid_query("after=10&limit=100") && valid_query("limit=1"));
        let long = format!("after={}", "1".repeat(21));
        for q in [
            "",
            "after",
            "after=",
            "=1",
            "after=1&",
            "&after=1",
            "after=-1",
            "after=1 ",
            "after=%31",
            "after=1;id",
            "after=$(id)",
            "after=`id`",
            "after='1'",
            "after=1\r\nX: y",
            "after=1#x",
            "after=1&&limit=2",
            "after=1?limit=2",
            "After=1",
            "a.b=1",
            &long,
        ] {
            assert!(!valid_query(q), "{q:?}");
        }
        // within QUERY_MAX and over it
        assert!(valid_query(&"a=1&".repeat(64)[..255]));
        assert!(!valid_query(&"a=1&".repeat(65)[..259]));
        assert!(valid_key(
            "ed25519:11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
        ));
        for k in [
            "",
            "ed25519:",
            "ed25519:11qY\"KxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=",
            "rsa:x",
        ] {
            assert!(!valid_key(k), "{k:?}");
        }
    }
}
