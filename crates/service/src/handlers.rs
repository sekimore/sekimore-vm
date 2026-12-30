//! The REST routes: a pure function from a request to a status code and a JSON body, so the
//! tests need no socket.

use sekimore_vm_api::{ErrorBody, PATH_DOWN, PATH_RESTART_GW, PATH_STATUS, PATH_UP};
use serde::Serialize;

use crate::runtime::{Api, ApiError};

fn json<T: Serialize>(code: u16, v: &T) -> (u16, Vec<u8>) {
    (
        code,
        serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec()),
    )
}

fn error(code: u16, msg: impl Into<String>) -> (u16, Vec<u8>) {
    json(code, &ErrorBody { error: msg.into() })
}

pub fn route(api: &dyn Api, method: &str, path: &str) -> (u16, Vec<u8>) {
    let want = match path {
        PATH_STATUS => "GET",
        PATH_UP | PATH_DOWN | PATH_RESTART_GW => "POST",
        _ => return error(404, format!("no such path: {path}")),
    };
    if method != want {
        return error(405, format!("{path} takes {want}"));
    }
    let r = match path {
        PATH_STATUS => Ok(api.status()),
        PATH_UP => api.up(),
        PATH_RESTART_GW => api.restart("gw"),
        _ => api.down(),
    };
    match r {
        Ok(st) => json(200, &st),
        Err(ApiError::Busy(m)) => error(409, m),
        Err(ApiError::Failed(m)) => error(500, m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sekimore_vm_api::{Status, VmState, VmStatus};
    use std::sync::Mutex;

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
            }],
            wires: vec![],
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
        fn down(&self) -> Result<Status, ApiError> {
            self.calls.lock().unwrap().push("down");
            Ok(st(VmState::Stopped))
        }
        fn restart(&self, vm: &str) -> Result<Status, ApiError> {
            assert_eq!(vm, "gw");
            self.calls.lock().unwrap().push("restart");
            Ok(st(VmState::Running))
        }
    }

    fn api(up: Result<(), ApiError>) -> FakeApi {
        FakeApi {
            up,
            calls: Mutex::new(vec![]),
        }
    }

    #[test]
    fn routes_answer_status_json() {
        let a = api(Ok(()));
        let (code, body) = route(&a, "POST", "/v1/up");
        assert_eq!(code, 200);
        let s: Status = serde_json::from_slice(&body).unwrap();
        assert_eq!(s.vms[0].state, VmState::Running);
        assert_eq!(route(&a, "GET", "/v1/status").0, 200);
        assert_eq!(route(&a, "POST", "/v1/down").0, 200);
        assert_eq!(route(&a, "POST", "/v1/vms/gw/restart").0, 200);
        assert_eq!(
            *a.calls.lock().unwrap(),
            ["up", "status", "down", "restart"]
        );
    }

    #[test]
    fn errors_map_to_codes_with_a_message() {
        for (e, code) in [
            (ApiError::Busy("busy".into()), 409),
            (ApiError::Failed("pin".into()), 500),
        ] {
            let (c, body) = route(&api(Err(e.clone())), "POST", "/v1/up");
            assert_eq!(c, code);
            let b: ErrorBody = serde_json::from_slice(&body).unwrap();
            assert_eq!(b.error, e.to_string());
        }
    }

    #[test]
    fn wrong_methods_and_paths_touch_nothing() {
        let a = api(Ok(()));
        assert_eq!(route(&a, "GET", "/v1/up").0, 405);
        assert_eq!(route(&a, "POST", "/v1/status").0, 405);
        assert_eq!(route(&a, "DELETE", "/v1/down").0, 405);
        assert_eq!(route(&a, "GET", "/v1/vms/gw/restart").0, 405);
        assert_eq!(route(&a, "POST", "/v1/vms/zone/restart").0, 404);
        assert_eq!(route(&a, "GET", "/").0, 404);
        assert_eq!(route(&a, "GET", "/v1/status/../up").0, 404);
        assert!(a.calls.lock().unwrap().is_empty());
    }
}
