//! `sekimore-vm approve`: a person decides on the host which version of a project's rules is in
//! force, and what `up`, `restart gw` and `status` do about that version. The work is
//! `sekimore_vm_approve`'s; the daemon only passes requests to the gateway.

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use sekimore_vm_api::{
    ErrorBody, GatewayAnswer, GatewayCall, GatewayKeys, Status, VmState, PATH_GATEWAY,
    PATH_GATEWAY_KEYS, PATH_STATUS,
};
use sekimore_vm_approve::key::Key;
use sekimore_vm_approve::review::{review, safe};
use sekimore_vm_approve::store::{Approval, Request, Store};
use sekimore_vm_approve::{apply, check, close, in_force, settings, Gateway, InForce, Zone};
use sekimore_vm_service::config::{Paths, WIRES, WIRE_PREFIX};
use sekimore_vm_service::{daemon, sys};
use serde::Serialize;
use serde_json::Value;

use crate::{fail, USAGE};

const PROJECT_FILE: &str = ".sekimore/config.yml";

struct Rest<'a>(&'a Paths);

impl Rest<'_> {
    fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, String> {
        let b = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        // the daemon gives each of its steps in the gw VM 90s
        let (code, b) = daemon::request(self.0, "POST", path, &b, Duration::from_secs(400))
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                    "no daemon runs: run up".to_string()
                }
                _ => e.to_string(),
            })?;
        if code != 200 {
            return Err(serde_json::from_slice::<ErrorBody>(&b)
                .map(|b| safe(&b.error))
                .unwrap_or_else(|_| format!("the daemon answered {code}")));
        }
        serde_json::from_slice(&b).map_err(|e| format!("bad answer from the daemon: {e}"))
    }
}

impl Gateway for Rest<'_> {
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        let a: GatewayAnswer = self.post(
            PATH_GATEWAY,
            &GatewayCall {
                method: method.into(),
                path: path.into(),
                body: body.cloned(),
            },
        )?;
        Ok((a.code, a.body))
    }

    fn manage(&self, keys: &[String]) -> Result<(), String> {
        self.post::<Value>(PATH_GATEWAY_KEYS, &GatewayKeys { keys: keys.into() })
            .map(|_| ())
    }
}

fn zones() -> Vec<Zone> {
    WIRES
        .iter()
        .map(|w| Zone {
            name: w.tenant.into(),
            trusted: w.tenant == "trusted",
            mac: w.gw_mac.into(),
            address: format!("{}/{WIRE_PREFIX}", w.gw_addr),
            peer_mac: w.zone_mac.into(),
            peer_address: w.zone_addr.into(),
        })
        .collect()
}

/// A name as the glossary has it, so it is safe wherever it is shown or sent.
fn valid_project(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && !p.starts_with('-')
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn shown(p: &Path) -> String {
    safe(&p.display().to_string())
}

#[derive(Default)]
struct Args {
    project: Option<String>,
    file: Option<PathBuf>,
    id: Option<String>,
    withdraw: bool,
}

fn parse(args: &[String]) -> Option<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--file" => a.file = Some(it.next()?.into()),
            "--id" => a.id = Some(it.next()?.clone()),
            "--withdraw" => a.withdraw = true,
            p if !p.starts_with('-') && a.project.is_none() => a.project = Some(p.into()),
            _ => return None,
        }
    }
    (!a.withdraw || (a.file.is_none() && a.id.is_none())).then_some(a)
}

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    let Some(a) = parse(args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let r = if a.withdraw {
        withdraw(paths, &a)
    } else {
        approve(paths, &a)
    };
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => fail("approve", e),
    }
}

fn open_store(paths: &Paths) -> Result<Store, String> {
    sys::private_dir(&paths.approvals)
        .map_err(|e| format!("{}: {e}", paths.approvals.display()))?;
    Ok(Store::new(paths.approvals.clone()))
}

fn project_of(a: &Args, current: Option<&Approval>) -> Result<String, String> {
    let p = match (&a.project, current) {
        (Some(p), _) => p.clone(),
        (None, Some(c)) => c.project.clone(),
        (None, None) => return Err("name the project: sekimore-vm approve <project>".into()),
    };
    if !valid_project(&p) {
        return Err("a project's name is a-z 0-9 -".into());
    }
    Ok(p)
}

/// `Ok(false)`: not approved; what to do is on the screen.
fn approve(paths: &Paths, a: &Args) -> Result<bool, String> {
    let store = open_store(paths)?;
    let current = store.current().map_err(|e| e.to_string())?;
    let project = project_of(a, current.as_ref())?;
    let same = current.as_ref().filter(|c| c.project == project);
    let file = match (&a.file, same) {
        (Some(f), _) => f.clone(),
        (None, Some(c)) => c.file.clone(),
        (None, None) => {
            return Err(format!(
                "which file: sekimore-vm approve {project} --file <folder>/{PROJECT_FILE}"
            ))
        }
    };
    let file = std::path::absolute(&file).map_err(|e| e.to_string())?;
    // read once: from here on only these bytes
    let req = Request::read(&file).map_err(|e| format!("{}: {e}", shown(&file)))?;
    let id = req.id();
    let settings = settings::load(&paths.settings)?;
    let gw = Rest(paths);
    // a copy that is damaged or gone is nothing to compare with: all of the file is new then
    let before = same.map(|c| store.approved(c));
    let damaged = before.as_ref().and_then(|b| b.as_ref().err());
    let damaged = damaged.map(|e| safe(&e.to_string()));
    let before = before.and_then(Result::ok);
    let (checked, others) = check(&gw, &req, &project, before.as_deref(), &settings)?;

    let zs = zones();
    println!("project {project}  {}", shown(&file));
    println!(
        "zones   {}",
        zs.iter()
            .map(|z| z.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("version {id}");
    println!("now     {}", now_line(&gw, &store, &zs, current.as_ref())?);
    if let Some(c) = current.as_ref().filter(|c| c.project != project) {
        println!("        the rules of {} go", c.project);
    }
    if let Some(e) = damaged {
        println!("        all of the file counts as new: {e}");
    }
    println!();
    let text = review(&req.bytes, &checked, &others)
        .map_err(|e| format!("the gateway refuses {}:\n{e}", shown(&file)))?;
    print!("{text}");
    println!();
    // the command again as it was given, for a caller without a terminal
    let mut again = format!("sekimore-vm approve {project}");
    if a.file.is_some() {
        let _ = write!(again, " --file {}", shown(&file));
    }
    if !agreed(a.id.as_deref(), &id, &again)? {
        return Ok(false);
    }

    let _lock = store.lock().map_err(|e| e.to_string())?;
    if store.current().map_err(|e| e.to_string())? != current {
        return Err("another version was approved meanwhile: look again".into());
    }
    let key = Key::load_or_create(&store.key_file())
        .map_err(|e| format!("{}: {e}", store.key_file().display()))?;
    let approval = store
        .approve(&project, &file, &req, others)
        .map_err(|e| format!("keeping the approval: {e}"))?;
    apply(&gw, &zs, &key, &approval, &req.bytes, &settings)
        .map_err(|e| format!("approved {id}, but not in force (up tries again): {e}"))?;
    print!("{}", render(&look(paths, None)));
    println!("withdraw it: sekimore-vm approve {project} --withdraw");
    Ok(true)
}

/// The answer of a person at a terminal, or the id of exactly this version.
fn agreed(given: Option<&str>, id: &str, again: &str) -> Result<bool, String> {
    if let Some(g) = given {
        if g == id {
            return Ok(true);
        }
        return Err(format!(
            "the file is version {id}, not the one given: look again"
        ));
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(format!(
            "not a terminal, nothing changed. To approve this version: {again} --id {id}"
        ));
    }
    print!("approve? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let yes = matches!(line.trim(), "y" | "Y" | "yes");
    if !yes {
        println!("not approved, nothing changed");
    }
    Ok(yes)
}

fn withdraw(paths: &Paths, a: &Args) -> Result<bool, String> {
    let store = open_store(paths)?;
    let _lock = store.lock().map_err(|e| e.to_string())?;
    let Some(c) = store.current().map_err(|e| e.to_string())? else {
        println!("nothing is approved");
        return Ok(true);
    };
    if a.project.as_ref().is_some_and(|p| *p != c.project) {
        return Err(format!(
            "{} is approved, not that project: nothing changed",
            c.project
        ));
    }
    store.withdraw(&c).map_err(|e| e.to_string())?;
    // a gateway that does not run has forgotten its rules
    if gw_state(paths)? != VmState::Stopped {
        close(&Rest(paths), &zones()).map_err(|e| {
            format!(
                "withdrawn, but the gateway may still have the rules (restart gw drops them): {e}"
            )
        })?;
    }
    println!(
        "withdrawn {} {}: both zones are closed",
        c.project, c.approval_id
    );
    Ok(true)
}

fn gw_state(paths: &Paths) -> Result<VmState, String> {
    let st = crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30))?;
    Ok(st
        .and_then(|s| s.vms.into_iter().find(|v| v.name == "gw"))
        .map_or(VmState::Stopped, |v| v.state))
}

/// What is in force before the question.
fn now_line(
    gw: &dyn Gateway,
    store: &Store,
    zs: &[Zone],
    current: Option<&Approval>,
) -> Result<String, String> {
    let key = Key::load(&store.key_file())
        .map_err(|e| e.to_string())?
        .map(|k| k.public())
        .unwrap_or_default();
    let v = in_force(gw, zs, &key)?;
    let mut words: Vec<String> = v
        .iter()
        .zip(zs)
        .map(|(f, z)| format!("{} {}", z.name, word(f)))
        .collect();
    words.dedup();
    let mut s = words.join(", ");
    if let Some(c) = current {
        if !v.iter().all(|f| is(f, c)) {
            let _ = write!(
                s,
                " (approved: {} {}, not in force)",
                c.project, c.approval_id
            );
        }
    }
    Ok(s)
}

fn word(f: &InForce) -> String {
    match f {
        InForce::Closed => "closed".into(),
        InForce::OwnFile { entries } => {
            format!("{entries} entries of the gateway's own file")
        }
        InForce::Approved {
            project,
            approval_id,
            ..
        } => format!("{project} {approval_id}"),
    }
}

fn is(f: &InForce, a: &Approval) -> bool {
    matches!(f, InForce::Approved { project, approval_id, ours: true, .. }
        if *project == a.project && *approval_id == a.approval_id)
}

/// The rules as `status` shows them.
#[derive(Debug, Default, Serialize)]
pub struct Rules {
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    /// The approved version, in force or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    approved: Option<String>,
    zones: Vec<ZoneRules>,
    /// The version of the project's file, when it is not the approved one.
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ZoneRules {
    zone: String,
    in_force: bool,
    /// What the gateway has.
    rules: String,
}

/// `st`: the status just taken; without it the gateway is taken to run.
pub fn look(paths: &Paths, st: Option<&Status>) -> Rules {
    let store = Store::new(paths.approvals.clone());
    let a = match store.current() {
        Ok(Some(a)) => a,
        Ok(None) => return Rules::default(),
        Err(e) => {
            return Rules {
                error: Some(e.to_string()),
                ..Default::default()
            }
        }
    };
    let mut r = Rules {
        project: Some(a.project.clone()),
        approved: Some(a.approval_id.clone()),
        ..Default::default()
    };
    match Request::read(&a.file) {
        Ok(q) if q.id() != a.approval_id => r.waiting = Some(q.id()),
        Ok(_) => {}
        Err(e) => r.error = Some(format!("{}: {e}", shown(&a.file))),
    }
    let runs = st.is_none_or(|s| {
        s.vms
            .iter()
            .any(|v| v.name == "gw" && v.state == VmState::Running)
    });
    if !runs {
        return r;
    }
    let zs = zones();
    let v = Key::load(&store.key_file())
        .map_err(|e| e.to_string())
        .and_then(|k| {
            in_force(
                &Rest(paths),
                &zs,
                &k.map(|k| k.public()).unwrap_or_default(),
            )
        });
    match v {
        Ok(v) => {
            r.zones = zs
                .iter()
                .zip(&v)
                .map(|(z, f)| ZoneRules {
                    zone: z.name.clone(),
                    in_force: is(f, &a),
                    rules: word(f),
                })
                .collect();
        }
        Err(e) => r.error = Some(e),
    }
    r
}

pub fn render(r: &Rules) -> String {
    let mut out = String::new();
    let (Some(p), Some(id)) = (&r.project, &r.approved) else {
        match &r.error {
            Some(e) => {
                let _ = writeln!(out, "rules  {e}");
            }
            None => out.push_str("rules  nothing approved\n"),
        }
        return out;
    };
    if r.zones.is_empty() {
        let _ = writeln!(out, "rules  {p} {id} approved, not in force");
    }
    for z in &r.zones {
        let _ = if z.in_force {
            writeln!(out, "rules {:<8} {} in force", z.zone, z.rules)
        } else {
            writeln!(
                out,
                "rules {:<8} {}; {p} {id} is approved, not in force: run up",
                z.zone, z.rules
            )
        };
    }
    if let Some(w) = &r.waiting {
        let _ = writeln!(out, "rules  {p} {w} waits for you: sekimore-vm approve {p}");
    }
    if let Some(e) = &r.error {
        let _ = writeln!(out, "rules  {e}");
    }
    out
}

/// After the gw VM started: the approved version again. The person is not asked, the key signs.
pub fn again(paths: &Paths) -> Result<(), String> {
    let store = Store::new(paths.approvals.clone());
    if store.current().map_err(|e| e.to_string())?.is_none() {
        return Ok(());
    }
    let _lock = store.lock().map_err(|e| e.to_string())?;
    // withdrawn while this waited
    let Some(a) = store.current().map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let config = store
        .approved(&a)
        .map_err(|e| format!("{e}: approve again"))?;
    let key = Key::load(&store.key_file())
        .map_err(|e| format!("{}: {e}", store.key_file().display()))?
        .ok_or("the approval key is gone: approve again")?;
    let settings = settings::load(&paths.settings)?;
    apply(&Rest(paths), &zones(), &key, &a, &config, &settings)
}
