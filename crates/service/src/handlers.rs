//! The REST routes: a pure function from a request to a status code and a JSON body, so the
//! tests need no socket.

use sekimore_vm_api::{
    ErrorBody, RenameVm, SetConfig, Status, Wait, PATH_BUNDLES, PATH_CONFIG, PATH_CREDENTIALS,
    PATH_CREDENTIALS_APPROVED, PATH_CREDENTIALS_CLEAR, PATH_CREDENTIALS_SET, PATH_DOWN,
    PATH_FOLDERS, PATH_FOLDER_ANSWER, PATH_GATEWAY, PATH_GATEWAY_KEYS, PATH_LOGOUT, PATH_PROXY,
    PATH_PROXY_PASSWORD, PATH_READY, PATH_RESTART_GW, PATH_SECRETS_APPROVED, PATH_STATUS, PATH_UP,
    PATH_UP_GW, PATH_VMS, PATH_WIRES,
};
use serde::Serialize;

use crate::hostconfig::ConfigError;
use crate::runtime::{Api, ApiError};
use crate::vms::VmsError;

fn json<T: Serialize>(code: u16, v: &T) -> (u16, Vec<u8>) {
    (
        code,
        serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec()),
    )
}

fn error(code: u16, msg: impl Into<String>) -> (u16, Vec<u8>) {
    json(code, &ErrorBody { error: msg.into() })
}

fn answer<T: Serialize>(r: Result<T, ApiError>) -> (u16, Vec<u8>) {
    match r {
        Ok(v) => json(200, &v),
        Err(ApiError::Busy(m)) => error(409, m),
        Err(ApiError::Bad(m)) => error(400, m),
        Err(ApiError::Failed(m)) => error(500, m),
    }
}

/// Where a body is not what it should be, and which kind of mistake: never its words, which may
/// quote a value of the body.
fn body_error(e: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let what = match e.classify() {
        Category::Io | Category::Eof => "it ends too early",
        Category::Syntax => "not JSON",
        Category::Data => "a field is missing, unknown or of the wrong type",
    };
    format!("body: {what} at line {} column {}", e.line(), e.column())
}

/// A request with a JSON body.
fn with_body<A: serde::de::DeserializeOwned, T: Serialize>(
    body: &[u8],
    f: impl FnOnce(A) -> Result<T, ApiError>,
) -> (u16, Vec<u8>) {
    match serde_json::from_slice(body) {
        Ok(a) => answer(f(a)),
        Err(e) => error(400, body_error(&e)),
    }
}

fn vms_answer<T: Serialize>(r: Result<T, VmsError>) -> (u16, Vec<u8>) {
    match r {
        Ok(v) => json(200, &v),
        Err(e) => error(e.code(), e.message()),
    }
}

fn config_answer<T: Serialize>(r: Result<T, ConfigError>) -> (u16, Vec<u8>) {
    match r {
        Ok(v) => json(200, &v),
        Err(e) => error(e.code(), e.message()),
    }
}

fn config_route(api: &dyn Api, method: &str, body: &[u8]) -> (u16, Vec<u8>) {
    match method {
        "GET" => config_answer(api.host_config()),
        "POST" => match serde_json::from_slice::<SetConfig>(body) {
            Ok(c) => config_answer(api.set_config(&c)),
            Err(e) => error(400, body_error(&e)),
        },
        _ => error(405, format!("{method} {PATH_CONFIG}: GET or POST")),
    }
}

/// `/v1/vms` and `/v1/vms/{name}`; `None` for another path.
fn vms_route(api: &dyn Api, method: &str, path: &str, body: &[u8]) -> Option<(u16, Vec<u8>)> {
    if path == PATH_VMS {
        return Some(match method {
            "GET" => vms_answer(api.zone_vms()),
            "POST" => match serde_json::from_slice(body) {
                Ok(c) => vms_answer(api.create_vm(&c)),
                Err(e) => error(400, body_error(&e)),
            },
            _ => error(405, format!("{method} {path}: GET or POST")),
        });
    }
    if let Some((name, action)) = sekimore_vm_api::vm_action_of(path) {
        return Some(match (method, action) {
            ("POST", "up") => answer(api.up_vm(name)),
            ("POST", _) => answer(api.down_vm(name)),
            _ => error(405, format!("{method} {path}: POST")),
        });
    }
    if let Some(name) = sekimore_vm_api::renamed_of(path) {
        return Some(match method {
            "POST" => match serde_json::from_slice::<RenameVm>(body) {
                Ok(r) => vms_answer(api.rename_vm(name, &r.to)),
                Err(e) => error(400, body_error(&e)),
            },
            _ => error(405, format!("{method} {path}: POST")),
        });
    }
    let name = sekimore_vm_api::vm_of(path)?;
    // the gw VM's own routes are below /v1/vms/gw/
    Some(match method {
        "DELETE" => vms_answer(api.destroy_vm(name)),
        _ => error(405, format!("{method} {path}: DELETE")),
    })
}

fn waits(body: &[u8], f: impl FnOnce(Wait) -> Status) -> (u16, Vec<u8>) {
    with_body(body, |w| Ok(f(w)))
}

pub fn route(api: &dyn Api, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    if let Some(vm) = sekimore_vm_api::suspend_of(path) {
        if method != "POST" {
            return error(405, format!("{path} takes POST"));
        }
        return answer(api.suspend(vm));
    }
    if let Some(r) = vms_route(api, method, path, body) {
        return r;
    }
    if path == PATH_CONFIG {
        return config_route(api, method, body);
    }
    let want = match path {
        PATH_STATUS | PATH_CREDENTIALS => "GET",
        PATH_UP
        | PATH_READY
        | PATH_WIRES
        | PATH_DOWN
        | PATH_FOLDERS
        | PATH_FOLDER_ANSWER
        | PATH_RESTART_GW
        | PATH_UP_GW
        | PATH_GATEWAY
        | PATH_GATEWAY_KEYS
        | PATH_BUNDLES
        | PATH_SECRETS_APPROVED
        | PATH_CREDENTIALS_APPROVED
        | PATH_CREDENTIALS_SET
        | PATH_CREDENTIALS_CLEAR
        | PATH_PROXY
        | PATH_PROXY_PASSWORD
        | PATH_LOGOUT => "POST",
        _ => return error(404, format!("no such path: {path}")),
    };
    if method != want {
        return error(405, format!("{path} takes {want}"));
    }
    match path {
        PATH_STATUS => answer(Ok(api.status())),
        PATH_UP => with_body(body, |o| api.up_with(o)),
        PATH_READY => waits(body, |w| api.ready(w)),
        PATH_WIRES => waits(body, |w| api.wires(w)),
        PATH_RESTART_GW => answer(api.restart("gw")),
        PATH_UP_GW => answer(api.up_gw()),
        PATH_BUNDLES => with_body(body, |b| api.bundles(&b)),
        PATH_FOLDERS => answer(api.folders()),
        PATH_FOLDER_ANSWER => with_body(body, |a| api.answer_folder(&a)),
        PATH_GATEWAY => with_body(body, |c| api.gateway(&c)),
        PATH_GATEWAY_KEYS => with_body(body, |k| api.gateway_keys(&k)),
        PATH_SECRETS_APPROVED => with_body(body, |a| {
            let r = api.secrets().map_or(Ok(()), |s| s.approve(a));
            r.map(|()| serde_json::json!({})).map_err(ApiError::Failed)
        }),
        PATH_CREDENTIALS => answer(Ok(api
            .credentials()
            .map(|c| c.status())
            .unwrap_or_default())),
        PATH_CREDENTIALS_APPROVED => with_body(body, |a| {
            let r = api.credentials().map_or(Ok(()), |c| c.approve(a));
            r.map(|()| serde_json::json!({})).map_err(ApiError::Bad)
        }),
        PATH_CREDENTIALS_SET => with_body(body, |s| match api.credentials() {
            Some(c) => c.set(api, s).map_err(ApiError::Bad),
            None => Err(ApiError::Failed("no credentials here".into())),
        }),
        PATH_CREDENTIALS_CLEAR => with_body(body, |s| match api.credentials() {
            Some(c) => c.clear(api, s).map_err(ApiError::Bad),
            None => Err(ApiError::Failed("no credentials here".into())),
        }),
        PATH_PROXY => answer(match api.secrets() {
            Some(s) => s.tell_proxy(api).map_err(ApiError::Failed),
            None => Err(ApiError::Failed("no store".into())),
        }),
        PATH_PROXY_PASSWORD => with_body(body, |p| {
            let s = api.secrets().ok_or_else(|| "no store".to_string());
            s.and_then(|s| s.proxy_password(api, p))
                .map_err(ApiError::Failed)
        }),
        PATH_LOGOUT => with_body(body, |id| {
            let s = api.secrets().ok_or_else(|| "no store".to_string());
            s.and_then(|s| s.logout(api, &id)).map_err(ApiError::Failed)
        }),
        PATH_DOWN => answer(api.down()),
        // one of the list above that has no line here
        _ => error(500, format!("{path} does nothing")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sekimore_vm_api::{VmState, VmStatus};
    use std::sync::Mutex;

    /// A body that is not what it should be: never its words back, which may have a value in them.
    #[test]
    fn a_wrong_body_is_answered_without_what_it_had() {
        for body in [
            &br#"{"name": "a", "value_base64": 5, "secret": "sk-secret-1"}"#[..],
            br#"{"name": "sk-secret-1", "value_base64": "sk-secret-1", "other": "sk-secret-1"}"#,
            br#"{"name": "sk-secret-1"#,
            br#"sk-secret-1"#,
        ] {
            let (code, b) = with_body(body, |s: sekimore_vm_api::SetCredential| {
                Ok::<_, ApiError>(s.name)
            });
            let t = String::from_utf8(b).unwrap();
            if code == 200 {
                continue;
            }
            assert_eq!(code, 400, "{t}");
            assert!(t.contains("body: ") && t.contains("line 1 column"), "{t}");
            assert!(!t.contains("sk-secret"), "{t}");
        }
    }

    struct FakeApi {
        up: Result<(), ApiError>,
        calls: Mutex<Vec<&'static str>>,
    }

    fn st(state: VmState) -> Status {
        Status {
            daemon: None,
            vms: vec![VmStatus {
                name: "gw".into(),
                state,
                pid: None,
                ctl: false,
                boot: None,
                kernel: None,
                newer_kernel: None,
                kernel_checked: None,
                error: None,
                disk: String::new(),
                console: String::new(),
                saved: None,
                resumed: None,
            }],
            wires: vec![],
            folders: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        }
    }

    impl Api for FakeApi {
        fn status(&self) -> Status {
            self.calls.lock().unwrap().push("status");
            st(VmState::Stopped)
        }
        fn up(&self) -> Result<Status, ApiError> {
            self.calls.lock().unwrap().push("up");
            self.up.clone().map(|_| st(VmState::Running))
        }
        fn up_with(&self, o: sekimore_vm_api::Up) -> Result<Status, ApiError> {
            self.calls
                .lock()
                .unwrap()
                .push(if o.fresh { "up, fresh" } else { "up" });
            self.up.clone().map(|_| st(VmState::Running))
        }
        fn suspend(&self, vm: &str) -> Result<Status, ApiError> {
            self.calls.lock().unwrap().push("suspend");
            match vm {
                "zone" => Ok(st(VmState::Suspended)),
                _ => Err(ApiError::Bad(format!("{vm}: no"))),
            }
        }
        fn ready(&self, w: Wait) -> Status {
            let call = if w.closed { "ready, closed" } else { "ready" };
            self.calls.lock().unwrap().push(call);
            st(VmState::Running)
        }
        fn wires(&self, w: Wait) -> Status {
            let call = if w.closed { "wires, closed" } else { "wires" };
            self.calls.lock().unwrap().push(call);
            st(VmState::Running)
        }
        fn folders(&self) -> Result<Status, ApiError> {
            self.calls.lock().unwrap().push("folders");
            Ok(st(VmState::Running))
        }
        fn answer_folder(
            &self,
            _: &sekimore_vm_api::FolderAnswer,
        ) -> Result<serde_json::Value, ApiError> {
            self.calls.lock().unwrap().push("folder answer");
            Ok(serde_json::json!({}))
        }
        fn bundles(
            &self,
            b: &sekimore_vm_api::Bundles,
        ) -> Result<Vec<sekimore_vm_api::ZoneFiles>, ApiError> {
            let call = if b.approved {
                "bundles, approved"
            } else {
                "bundles"
            };
            self.calls.lock().unwrap().push(call);
            Ok(vec![])
        }
        fn gateway_keys(
            &self,
            _: &sekimore_vm_api::GatewayKeys,
        ) -> Result<serde_json::Value, ApiError> {
            self.calls.lock().unwrap().push("keys");
            Ok(serde_json::json!({}))
        }
        fn secrets(&self) -> Option<&crate::secrets::Secrets> {
            self.calls.lock().unwrap().push("secrets");
            None
        }
        fn down(&self) -> Result<Status, ApiError> {
            self.calls.lock().unwrap().push("down");
            Ok(st(VmState::Stopped))
        }
        fn restart(&self, vm: &str) -> Result<Status, ApiError> {
            assert_eq!(vm, "gw");
            self.calls.lock().unwrap().push("restart");
            Ok(st(VmState::Running))
        }
        fn up_gw(&self) -> Result<Status, ApiError> {
            self.calls.lock().unwrap().push("up gw");
            Ok(st(VmState::Running))
        }
        fn gateway(
            &self,
            c: &sekimore_vm_api::GatewayCall,
        ) -> Result<sekimore_vm_api::GatewayAnswer, ApiError> {
            self.calls.lock().unwrap().push("gateway");
            Ok(sekimore_vm_api::GatewayAnswer {
                code: 404,
                body: serde_json::json!({"path": c.path}),
            })
        }
    }

    fn api(up: Result<(), ApiError>) -> FakeApi {
        FakeApi {
            up,
            calls: Mutex::new(vec![]),
        }
    }

    #[test]
    fn zone_vms_have_routes_of_their_own() {
        let a = api(Ok(()));
        // a daemon without them says so; the gw VM's routes stay as they are
        assert_eq!(route(&a, "GET", "/v1/vms", b"").0, 500);
        assert_eq!(route(&a, "DELETE", "/v1/vms/shop", b"").0, 500);
        assert_eq!(route(&a, "POST", "/v1/vms", b"{").0, 400);
        assert_eq!(route(&a, "PUT", "/v1/vms", b"").0, 405);
        assert_eq!(route(&a, "GET", "/v1/vms/shop", b"").0, 405);
        assert_eq!(route(&a, "DELETE", "/v1/vms/gw/restart", b"").0, 405);
        assert_eq!(route(&a, "POST", "/v1/vms/gw/restart", b"").0, 200);
    }

    #[test]
    fn routes_answer_status_json() {
        let a = api(Ok(()));
        let (code, body) = route(&a, "POST", "/v1/up", b"{}");
        assert_eq!(code, 200);
        let s: Status = serde_json::from_slice(&body).unwrap();
        assert_eq!(s.vms[0].state, VmState::Running);
        assert_eq!(route(&a, "GET", "/v1/status", b"").0, 200);
        assert_eq!(route(&a, "POST", "/v1/down", b"").0, 200);
        assert_eq!(route(&a, "POST", "/v1/vms/gw/restart", b"").0, 200);
        assert_eq!(
            *a.calls.lock().unwrap(),
            ["up", "status", "down", "restart"]
        );
    }

    #[test]
    fn each_path_does_what_it_says_and_nothing_else() {
        let id = r#"{"name":"github","host":"github.com"}"#;
        let answer = r#"{"project":"p","folder":"f","id":"1","answer":"apply"}"#;
        let call = r#"{"method":"GET","path":"/v1/tenants"}"#;
        for (method, path, body, code, does) in [
            ("GET", PATH_STATUS, "", 200, "status"),
            ("POST", PATH_UP, "{}", 200, "up"),
            ("POST", PATH_READY, "{}", 200, "ready"),
            ("POST", PATH_WIRES, "{}", 200, "wires"),
            ("POST", PATH_DOWN, "", 200, "down"),
            ("POST", PATH_RESTART_GW, "", 200, "restart"),
            ("POST", PATH_UP_GW, "", 200, "up gw"),
            ("POST", PATH_FOLDERS, "", 200, "folders"),
            ("POST", PATH_FOLDER_ANSWER, answer, 200, "folder answer"),
            ("POST", PATH_GATEWAY, call, 200, "gateway"),
            ("POST", PATH_GATEWAY_KEYS, r#"{"keys":[]}"#, 200, "keys"),
            (
                "POST",
                PATH_BUNDLES,
                r#"{"approved":false}"#,
                200,
                "bundles",
            ),
            (
                "POST",
                PATH_BUNDLES,
                r#"{"approved":true}"#,
                200,
                "bundles, approved",
            ),
            (
                "POST",
                PATH_SECRETS_APPROVED,
                r#"{"project":"p","secrets":[]}"#,
                200,
                "secrets",
            ),
            // this one has no store
            ("POST", PATH_LOGOUT, id, 500, "secrets"),
        ] {
            let a = api(Ok(()));
            assert_eq!(route(&a, method, path, body.as_bytes()).0, code, "{path}");
            assert_eq!(*a.calls.lock().unwrap(), [does], "{path}");
        }
    }

    #[test]
    fn the_wait_is_for_all_unless_the_zones_are_said_to_be_closed() {
        for (path, all, closed) in [
            (PATH_READY, "ready", "ready, closed"),
            (PATH_WIRES, "wires", "wires, closed"),
        ] {
            let a = api(Ok(()));
            for b in ["{}", r#"{"closed":false}"#, r#"{"closed":true}"#] {
                assert_eq!(route(&a, "POST", path, b.as_bytes()).0, 200);
            }
            // a body is asked for: every client of now sends one
            for b in ["", "closed"] {
                assert_eq!(route(&a, "POST", path, b.as_bytes()).0, 400, "{b:?}");
            }
            assert_eq!(*a.calls.lock().unwrap(), [all, all, closed]);
        }
    }

    #[test]
    fn suspend_is_a_post_on_the_zones_path_and_up_may_be_told_to_boot_fresh() {
        let a = api(Ok(()));
        let (code, body) = route(&a, "POST", "/v1/vms/zone/suspend", b"");
        assert_eq!(code, 200);
        let s: Status = serde_json::from_slice(&body).unwrap();
        assert_eq!(s.vms[0].state, VmState::Suspended);
        assert_eq!(route(&a, "POST", "/v1/vms/gw/suspend", b"").0, 400);
        assert_eq!(route(&a, "GET", "/v1/vms/zone/suspend", b"").0, 405);
        assert_eq!(route(&a, "POST", "/v1/vms/zone/x/suspend", b"").0, 404);
        assert_eq!(route(&a, "POST", "/v1/vms//suspend", b"").0, 404);
        for b in ["{}", r#"{"fresh":false}"#, r#"{"fresh":true}"#] {
            assert_eq!(route(&a, "POST", PATH_UP, b.as_bytes()).0, 200);
        }
        // a body is asked for: every client of now sends one
        for b in ["", "fresh"] {
            assert_eq!(route(&a, "POST", PATH_UP, b.as_bytes()).0, 400, "{b:?}");
        }
        assert_eq!(
            *a.calls.lock().unwrap(),
            ["suspend", "suspend", "up", "up", "up, fresh"]
        );
    }

    #[test]
    fn a_gateway_request_takes_a_body_and_gives_the_gateways_own_code() {
        let a = api(Ok(()));
        let call = br#"{"method":"GET","path":"/v1/tenants"}"#;
        let (code, body) = route(&a, "POST", "/v1/vms/gw/gateway", call);
        assert_eq!(code, 200);
        let r: sekimore_vm_api::GatewayAnswer = serde_json::from_slice(&body).unwrap();
        assert_eq!((r.code, &r.body["path"]), (404, &"/v1/tenants".into()));
        assert_eq!(route(&a, "POST", "/v1/vms/gw/gateway", b"").0, 400);
        assert_eq!(route(&a, "GET", "/v1/vms/gw/gateway", call).0, 405);
        assert_eq!(route(&a, "POST", "/v1/vms/gw/gateway/keys", b"{}").0, 400);
    }

    #[test]
    fn errors_map_to_codes_with_a_message() {
        for (e, code) in [
            (ApiError::Busy("busy".into()), 409),
            (ApiError::Bad("query".into()), 400),
            (ApiError::Failed("pin".into()), 500),
        ] {
            let (c, body) = route(&api(Err(e.clone())), "POST", "/v1/up", b"{}");
            assert_eq!(c, code);
            let b: ErrorBody = serde_json::from_slice(&body).unwrap();
            assert_eq!(b.error, e.to_string());
        }
    }

    #[test]
    fn wrong_methods_and_paths_touch_nothing() {
        let a = api(Ok(()));
        assert_eq!(route(&a, "GET", "/v1/up", b"").0, 405);
        assert_eq!(route(&a, "POST", "/v1/status", b"").0, 405);
        assert_eq!(route(&a, "DELETE", "/v1/down", b"").0, 405);
        assert_eq!(route(&a, "GET", "/v1/vms/gw/restart", b"").0, 405);
        assert_eq!(route(&a, "POST", "/v1/vms/zone/restart", b"").0, 404);
        assert_eq!(route(&a, "GET", "/", b"").0, 404);
        assert_eq!(route(&a, "GET", "/v1/status/../up", b"").0, 404);
        assert!(a.calls.lock().unwrap().is_empty());
    }
}
