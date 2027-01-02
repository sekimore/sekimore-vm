//! `sekimore-vm approve`: a person decides on the host which version of a project's rules is in
//! force, and what `up`, `restart gw` and `status` do about that version. The work is
//! `sekimore_vm_approve`'s; the daemon only passes requests to the gateway.

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use sekimore_vm_api::enter::{build_path, BuildRequest};
use sekimore_vm_api::{
    ApprovedCredential, ApprovedCredentials, ApprovedSecret, ApprovedSecrets, Bundles, ErrorBody,
    GatewayAnswer, GatewayCall, GatewayKeys, Status, VmState, ZoneFiles, PATH_BUNDLES,
    PATH_CREDENTIALS_APPROVED, PATH_GATEWAY, PATH_GATEWAY_KEYS, PATH_SECRETS_APPROVED, PATH_STATUS,
};
use sekimore_vm_api::{ProxyStatus, ProxyTold, PATH_PROXY};
use sekimore_vm_approve::dockerfile;
use sekimore_vm_approve::key::Key;
use sekimore_vm_approve::review::{against, review, safe, warning, TrustedImage};
use sekimore_vm_approve::settings::Settings;
use sekimore_vm_approve::store::{sha256_hex, short, Approval, Request, Store};
use sekimore_vm_approve::versions::{self, TrustedDockerfile, Version, ZoneVersions};
use sekimore_vm_approve::way_out;
use sekimore_vm_approve::{
    apply, check, close, closed_by_choice, in_force, settings, Gateway, InForce, Zone,
};
use sekimore_vm_proto::enter::Zone as Tenant;
use sekimore_vm_service::config::{Paths, WIRES, WIRE_PREFIX};
use sekimore_vm_service::{daemon, sys};
use serde::Serialize;
use serde_json::Value;

use crate::{fail, USAGE};

const PROJECT_FILE: &str = ".sekimore/config.yml";

pub struct Rest<'a>(pub &'a Paths);

impl Rest<'_> {
    pub fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, String> {
        let b = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        // the daemon gives each of its steps in the gw VM 90s; the files take two of them and 120s for a
        // container, for both zones at once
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

    fn way_out(&self) -> Result<bool, String> {
        self.post(PATH_PROXY, &Value::Null)
            .map(|ProxyTold { taken }| taken)
    }
}

pub(crate) fn zones() -> Vec<Zone> {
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

/// The person's own part of the rules, from the host config.
pub fn host_settings(paths: &Paths) -> Result<Settings, String> {
    let text = sekimore_vm_service::hostconfig::text(paths)?;
    settings::from_text(text.as_deref()).map_err(|e| format!("the host config: {e}"))
}

fn shown(p: &Path) -> String {
    safe(&p.display().to_string())
}

#[derive(Default)]
struct Args {
    project: Option<String>,
    file: Option<PathBuf>,
    id: Option<String>,
    /// The sha256 of the trusted Dockerfile, with `--id`.
    trusted_id: Option<String>,
    withdraw: bool,
    /// Every rule for a forge by itself
    all: bool,
    history: bool,
    /// For a client without a terminal: the look, or with `--id` the result, as one JSON object
    json: bool,
}

fn parse(args: &[String]) -> Option<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--file" => a.file = Some(it.next()?.into()),
            "--id" => a.id = Some(it.next()?.clone()),
            "--trusted-id" => a.trusted_id = Some(it.next()?.clone()),
            "--withdraw" => a.withdraw = true,
            "--all" => a.all = true,
            "--history" => a.history = true,
            "--json" => a.json = true,
            p if !p.starts_with('-') && a.project.is_none() => a.project = Some(p.into()),
            _ => return None,
        }
    }
    let alone = a.file.is_none() && a.id.is_none() && a.trusted_id.is_none() && !a.all && !a.json;
    let ok = match (a.withdraw, a.history) {
        (true, true) => false,
        (true, false) => alone,
        (false, true) => alone && a.project.is_some(),
        (false, false) => true,
    };
    ok.then_some(a)
}

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    let Some(a) = parse(args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let r = if a.withdraw {
        withdraw(paths, &a)
    } else if a.history {
        history(paths, a.project.as_deref().unwrap_or_default())
    } else {
        approve(paths, &a)
    };
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => fail("approve", e),
    }
}

pub(crate) fn open_store(paths: &Paths) -> Result<Store, String> {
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

/// The approval, or what to do when its record cannot be read.
fn current(store: &Store) -> Result<Option<Approval>, String> {
    store
        .current()
        .map_err(|e| format!("{e}: sekimore-vm approve --withdraw clears it and closes the zones"))
}

/// What the person's settings kept closed when `a` was approved and do not any more.
fn limits_gone(a: &Approval, s: &Settings) -> Vec<String> {
    let now = s.limits(&a.project);
    a.limits
        .iter()
        .filter(|l| !now.contains(l))
        .map(|l| safe(l))
        .collect()
}

/// `Ok(false)`: not approved; what to do is on the screen.
fn approve(paths: &Paths, a: &Args) -> Result<bool, String> {
    let store = open_store(paths)?;
    let current = current(&store)?;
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
    let version = req.version();
    // the same for trusted's Dockerfile beside it, and checked before anything is asked
    let df_path = dockerfile::beside(&file);
    let df = dockerfile::read(&file).map_err(|e| format!("{}: {e}", shown(&df_path)))?;
    if let Some(b) = &df {
        let bad = dockerfile::check(b);
        if !bad.is_empty() {
            return Err(format!(
                "{} cannot be approved:\n{}",
                shown(&df_path),
                bad.join("\n")
            ));
        }
    }
    let df_version = df.as_deref().map(sha256_hex);
    let settings = host_settings(paths)?;
    let gw = Rest(paths);
    // a copy that is damaged or gone is nothing to compare with: all of the file is new then
    let before = same.map(|c| (c, store.approved(c)));
    let damaged = match &before {
        Some((_, Err(e))) => Some(safe(&e.to_string())),
        _ => None,
    };
    let approved = match &before {
        Some((c, Ok(b))) => Some((b.as_slice(), c.caller_keys.as_slice())),
        _ => None,
    };
    let look_at = |approved| -> Result<_, String> {
        let (c, others) = check(&gw, &req, &project, approved, &settings.document)?;
        let key = settings.signing_key.as_deref();
        let r = review(&req.bytes, &c, &others, key, a.all)
            .map_err(|e| format!("the gateway refuses {}:\n{e}", shown(&file)))?;
        Ok((r, others))
    };

    let zs = zones();
    let (now, in_force) = now_line(&gw, &store, &zs, current.as_ref())?;
    let head = Head {
        project: project.clone(),
        file: shown(&file),
        zones: zs.iter().map(|z| z.name.clone()).collect(),
        version: version.clone(),
        trusted_id: df_version.clone(),
        now,
        others_go: current
            .as_ref()
            .filter(|c| c.project != project)
            .map(|c| c.project.clone()),
        damaged,
        settings: settings.describe(),
    };
    if !a.json {
        print!("{}", head.text());
    }
    let (mut r, others) = look_at(approved)?;
    // what is approved but closed opens as well: then all of it is shown, not the difference
    let mut again = None;
    let basis = against(approved, in_force);
    if let (Some(c), true, None) = (same, approved.is_some(), basis) {
        let v = short(&c.sha256);
        again = Some(if c.sha256 == version {
            format!("opens the approved version {v} again: it is not in force now")
        } else {
            format!(
                "not the version you approved ({v}, not in force now); against that one: {}",
                r.count
            )
        });
        r = look_at(basis)?.0;
    }
    // against what trusted may be built from now: of whichever project is approved
    let df_before = current
        .as_ref()
        .and_then(|c| c.trusted_dockerfile.as_deref());
    let trusted = TrustedImage::of(df_before, df_version.as_deref());
    // last, directly before the question: what a long list above may have scrolled away. What
    // `status --json` gives as the waiting version's warnings; those of the count are in it
    let gone = same.map_or(Vec::new(), |c| limits_gone(c, &settings));
    let said = r.warnings(&gone, settings.proxy, trusted);
    // the command again as it was given, for a caller without a terminal
    let mut command = format!("sekimore-vm approve {project}");
    if a.file.is_some() {
        let f = shown(&file);
        let q = if f.contains(' ') { "\"" } else { "" };
        let _ = write!(command, " --file {q}{f}{q}");
    }
    let _ = write!(command, " --id {version}");
    if let Some(d) = &df_version {
        let _ = write!(command, " --trusted-id {d}");
    }
    let body = Body {
        lines: r.text.lines().map(str::to_string).collect(),
        together: r.together,
        again,
        count: r.count.clone(),
        warnings: said.into_iter().map(Into::into).collect(),
        dockerfile: show_dockerfile(&store, same, &df_path, df.as_deref()).map(|t| TrustedFile {
            path: shown(&df_path),
            lines: t.lines().map(str::to_string).collect(),
        }),
        command,
    };
    let asked = Asked {
        id: a.id.as_deref(),
        trusted_id: a.trusted_id.as_deref(),
    };
    if a.json && asked.id.is_none() {
        // the look alone, changing nothing: `--id` stays the only way without a terminal
        if asked.trusted_id.is_some() {
            return Err("--trusted-id goes with --id".into());
        }
        json_line(&Look { head, body });
        return Ok(true);
    }
    if !a.json {
        print!("{}", body.text());
    }
    if !agreed(asked, &version, df_version.as_deref(), &body.command)? {
        return Ok(false);
    }

    let _lock = store.lock().map_err(|e| e.to_string())?;
    if store.current().map_err(|e| e.to_string())? != current {
        return Err("another version was approved meanwhile: look again".into());
    }
    let key = Key::load_or_create(&store.key_file())
        .map_err(|e| format!("{}: {e}", store.key_file().display()))?;
    let approval = store
        .approve(
            &project,
            &file,
            &req,
            df.as_deref(),
            others,
            settings.limits(&project),
        )
        .map_err(|e| format!("keeping the approval: {e}"))?;
    // trusted built from a Dockerfile that is no longer approved is not taken again: done once the
    // rules are in force. Every start checks it all the same (`trusted_start`)
    let before = current.as_ref().and_then(|c| c.trusted_dockerfile.as_ref());
    let back = before.is_some() && before != approval.trusted_dockerfile.as_ref();
    let named = name_secrets(paths, &approval, &req.bytes);
    let applied = way_out(&gw, &zs, &key, settings.proxy)
        .and_then(|()| apply(&gw, &zs, &key, &approval, &req.bytes, &settings.document));
    // with --json, stdout has the result alone: what a person reads goes to stderr
    let say = |t: &str| match a.json {
        true => eprint!("{t}"),
        false => print!("{t}"),
    };
    let in_force = applied.is_ok();
    let done = applied
        .map_err(|e| {
            format!(
                "approved {}, but not in force (up tries again): {e}",
                short(&version)
            )
        })
        .and_then(|()| {
            let named = named.map_err(|e| {
                format!(
                    "approved {} and in force, but without its secrets: {e}",
                    short(&version)
                )
            });
            say(&render(&look(paths, None), false));
            // in force, whatever comes of these
            let files = both(named, bring(paths, true));
            let back = match back {
                true => trusted_back(paths).map(|said| say(&format!("{said}\n"))),
                false => Ok(()),
            };
            if approval.trusted_dockerfile.is_some() && trusted.is_some() {
                say("build trusted from it: sekimore-vm build trusted\n");
            }
            say(&format!(
                "withdraw it: sekimore-vm approve {project} --withdraw\n"
            ));
            both(files, back)
        });
    if a.json {
        json_line(&Approved {
            approved: &version,
            in_force,
            error: done.as_ref().err().map(String::as_str),
        });
    }
    done.map(|()| true)
}

/// What `approve --json` prints of the file before anything is approved: what the terminal
/// shows before its question, made from the same values ([`Head::text`], [`Body::text`]).
#[derive(Serialize)]
struct Look {
    #[serde(flatten)]
    head: Head,
    #[serde(flatten)]
    body: Body,
}

/// What comes before the review.
#[derive(Serialize)]
struct Head {
    project: String,
    file: String,
    zones: Vec<String>,
    /// All 64 digits; the terminal shows the first 12
    version: String,
    /// The trusted Dockerfile's beside the file, all 64 digits
    trusted_id: Option<String>,
    now: String,
    /// The other approved project whose rules go
    others_go: Option<String>,
    /// Why the approved copy is nothing to compare with
    damaged: Option<String>,
    settings: String,
}

impl Head {
    fn text(&self) -> String {
        let mut t = String::new();
        let _ = writeln!(t, "project {}  {}", self.project, self.file);
        let _ = writeln!(t, "zones   {}", self.zones.join(", "));
        let _ = writeln!(t, "version {}", short(&self.version));
        let _ = writeln!(t, "now     {}", self.now);
        if let Some(p) = &self.others_go {
            let _ = writeln!(t, "        the rules of {p} go");
        }
        if let Some(e) = &self.damaged {
            let _ = writeln!(t, "        all of the file counts as new: {e}");
        }
        let _ = writeln!(t, "{}\n", self.settings);
        t
    }
}

/// The review and what stands before the question.
#[derive(Serialize)]
struct Body {
    /// The review's lines: all of the file when nothing of the project is approved or in force,
    /// else what changes against that
    lines: Vec<String>,
    together: bool,
    again: Option<String>,
    count: String,
    /// As `status --json` has them for a waiting version
    warnings: Vec<Warned>,
    dockerfile: Option<TrustedFile>,
    /// What approves this version without a terminal
    command: String,
}

impl Body {
    fn text(&self) -> String {
        let mut t = String::new();
        self.lines.iter().for_each(|l| {
            let _ = writeln!(t, "{l}");
        });
        if self.together {
            let _ = writeln!(t, "each rule for a forge by itself: --all");
        }
        t.push('\n');
        if let Some(d) = &self.dockerfile {
            d.lines.iter().for_each(|l| {
                let _ = writeln!(t, "{l}");
            });
            t.push('\n');
        }
        let mut kind = |k: &str| {
            self.warnings.iter().filter(|w| w.kind == k).for_each(|w| {
                let _ = writeln!(t, "{}", w.text);
            })
        };
        kind(warning::LIMITS_GONE);
        if let Some(l) = &self.again {
            let _ = writeln!(t, "{l}");
        }
        let _ = writeln!(t, "{}", self.count);
        let mut kind = |k: &str| {
            self.warnings.iter().filter(|w| w.kind == k).for_each(|w| {
                let _ = writeln!(t, "{}", w.text);
            })
        };
        kind(warning::PROXY_WILDCARD);
        kind(warning::TRUSTED_IMAGE);
        t
    }
}

/// A warning before the question; `lines` is there also when it is empty.
#[derive(Serialize)]
struct Warned {
    kind: &'static str,
    text: String,
    lines: Vec<String>,
}

impl From<sekimore_vm_approve::review::Warning> for Warned {
    fn from(w: sekimore_vm_approve::review::Warning) -> Warned {
        Warned {
            kind: w.kind,
            text: w.text,
            lines: w.lines,
        }
    }
}

/// Trusted's Dockerfile as the terminal shows it.
#[derive(Serialize)]
struct TrustedFile {
    path: String,
    lines: Vec<String>,
}

/// What `approve --id .. --json` prints once the approval is kept. An error before that is on
/// stderr, and stdout has nothing.
#[derive(Serialize)]
struct Approved<'a> {
    approved: &'a str,
    in_force: bool,
    error: Option<&'a str>,
}

/// One JSON object on a line on stdout.
fn json_line(v: &impl Serialize) {
    if let Ok(t) = serde_json::to_string(v) {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{t}").and_then(|()| o.flush());
    }
}

/// The versions given on the command line.
#[derive(Clone, Copy)]
struct Asked<'a> {
    id: Option<&'a str>,
    trusted_id: Option<&'a str>,
}

/// The answer of a person at a terminal, or exactly this version, whole: the digits shown are not
/// enough to tell two files apart. With a trusted Dockerfile beside the file, its version too:
/// either could have been changed since it was shown.
fn agreed(
    given: Asked,
    version: &str,
    dockerfile: Option<&str>,
    command: &str,
) -> Result<bool, String> {
    if let Some(g) = given.id {
        if g != version {
            return Err(format!(
                "the file is version {version}, not the one given (--id takes all 64 digits): look again"
            ));
        }
        return match (dockerfile, given.trusted_id) {
            (None, None) => Ok(true),
            (Some(d), Some(t)) if d == t => Ok(true),
            (Some(d), _) => Err(format!(
                "{} is version {d}, not the one given (--trusted-id takes all 64 digits): look again",
                dockerfile::FILE
            )),
            (None, Some(_)) => Err(format!(
                "there is no {} beside the file, and --trusted-id names one: look again",
                dockerfile::FILE
            )),
        };
    }
    if given.trusted_id.is_some() {
        return Err("--trusted-id goes with --id".into());
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(format!(
            "not a terminal, nothing changed. To approve this version: {command}"
        ));
    }
    // an answer from before the question is not one
    sys::drop_typed().map_err(|e| {
        format!("this terminal cannot be asked ({e}), nothing changed. To approve this version: {command}")
    })?;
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

/// Closes both zones, also when nothing is approved: a withdrawal before this one may have failed
/// to reach the gateway.
fn withdraw(paths: &Paths, a: &Args) -> Result<bool, String> {
    let store = open_store(paths)?;
    let _lock = store.lock().map_err(|e| e.to_string())?;
    let mut back = false;
    let done = match store.current() {
        Ok(None) => "nothing was approved".to_string(),
        Ok(Some(c)) => {
            if a.project.as_ref().is_some_and(|p| *p != c.project) {
                return Err(format!(
                    "{} is approved, not that project: nothing changed",
                    c.project
                ));
            }
            store.withdraw(Some(&c)).map_err(|e| e.to_string())?;
            back = c.trusted_dockerfile.is_some();
            format!("withdrawn {} {}", c.project, short(&c.sha256))
        }
        Err(e) => {
            store.withdraw(None).map_err(|e| e.to_string())?;
            // what was approved is not known, a trusted Dockerfile among it
            back = true;
            format!(
                "withdrawn what could not be read ({})",
                safe(&e.to_string())
            )
        }
    };
    let (named, (closed, files)) = no_secrets_and(paths, || {
        let st = crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30));
        let runs = |name: &str| {
            let mut vms = st.iter().flatten().flat_map(|s| &s.vms);
            vms.any(|v| v.name == name && v.state != VmState::Stopped)
        };
        let closed = match &st {
            Err(e) => Err(e.clone()),
            Ok(_) if runs("gw") => close(&Rest(paths), &zones()),
            // it has forgotten its rules
            Ok(_) => Ok(()),
        };
        if closed.is_ok() {
            println!("{done}: both zones are closed");
        }
        // whatever the gateway says to it, the containers no longer trust it. Those that do not run
        // now hear of it from the next `up`
        let files = if st.is_err() || runs("zone") {
            bring(paths, false)
        } else {
            Ok(())
        };
        (closed, files)
    });
    let mut bad = Vec::new();
    if let Err(e) = closed {
        bad.push(format!("{done}, but not closed: {e}"));
    }
    if let Err(n) = named.map_err(not_told) {
        bad.push(match bad.is_empty() {
            true => format!("{done} and closed, but {n}"),
            false => n,
        });
    }
    bad.extend(files.err());
    // after the zones are closed: nothing waits for this
    if back {
        match trusted_back(paths) {
            Ok(said) => println!("{said}"),
            Err(e) => bad.push(e),
        }
    }
    match bad.is_empty() {
        true => Ok(true),
        false => Err(bad.join(". And ")),
    }
}

/// What `approve` shows of trusted's Dockerfile beside the file, against the one approved with
/// `same` (the approval of the same project): all of it when it is new, the lines that changed
/// otherwise. None: there is none, and none was approved.
fn show_dockerfile(
    store: &Store,
    same: Option<&Approval>,
    path: &Path,
    now: Option<&[u8]>,
) -> Option<String> {
    let approved = same.and_then(|c| c.trusted_dockerfile.as_deref());
    let name = shown(path);
    let mut out = String::new();
    match now {
        None => {
            let v = short(approved?);
            let _ = writeln!(
                out,
                "trusted  no {} beside the file: the approved one ({v}) goes",
                dockerfile::FILE
            );
        }
        Some(b) => {
            let v = short(&sha256_hex(b));
            let (head, lines) = match same.map(|c| store.trusted_dockerfile(c)) {
                Some(Ok(Some(o))) if o == b => (format!("{v}, the approved one"), vec![]),
                Some(Ok(Some(o))) => (
                    format!(
                        "{v}, against the approved {}:",
                        short(approved.unwrap_or_default())
                    ),
                    dockerfile::changes(&o, b),
                ),
                Some(Err(e)) => (
                    format!("{v}, all of it counts as new: {}", safe(&e.to_string())),
                    dockerfile::lines(b),
                ),
                _ => (format!("{v}, new:"), dockerfile::lines(b)),
            };
            let _ = writeln!(out, "trusted  {name} {head}");
            lines.iter().for_each(|l| {
                let _ = writeln!(out, "  {l}");
            });
        }
    }
    Some(out)
}

/// Has the zone VM make trusted's next container the image's own, so that one built from a
/// Dockerfile that is no longer approved is not taken again. When the zone VM does not run, its next
/// start does not take it either ([`trusted_start`]).
fn trusted_back(paths: &Paths) -> Result<String, String> {
    let st = crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30));
    let zone = st
        .iter()
        .flatten()
        .flat_map(|s| &s.vms)
        .any(|v| v.name == "zone" && v.state == VmState::Running);
    if !zone {
        return Ok("trusted is the image's own container from the next up on".into());
    }
    let req = BuildRequest {
        image: true,
        ..BuildRequest::default()
    };
    match ask_zone(paths, &req) {
        Ok((0, said)) => Ok(format!(
            "trusted: {said}. It is taken at the next sekimore-vm down and up"
        )),
        Ok((c, _)) => Err(not_back(&format!("exit {c}; the next up does it"))),
        Err(e) => Err(not_back(&format!("{e}; the next up does it"))),
    }
}

fn not_back(e: &str) -> String {
    format!("trusted is not taken back to the image's own container now: {e}")
}

/// At each `up`, before the containers are waited for: the zone VM starts trusted, which it holds
/// at its boot when it is built from a Dockerfile, only if that is the Dockerfile approved now;
/// otherwise the image's own in its place. None: nothing to say.
pub fn trusted_start(paths: &Paths) -> Option<Result<String, String>> {
    let store = Store::new(paths.approvals.clone());
    // what cannot be read approves nothing
    let approved = store
        .current()
        .ok()
        .flatten()
        .and_then(|a| a.trusted_dockerfile);
    let req = BuildRequest {
        start: true,
        approved,
        ..BuildRequest::default()
    };
    match ask_zone(paths, &req) {
        Ok((0, said)) if said.is_empty() => None,
        Ok((0, said)) => Some(Ok(format!("trusted: {said}"))),
        Ok((c, said)) => Some(Err(format!("trusted is not started (exit {c}): {said}"))),
        Err(e) => Some(Err(format!("trusted is not started: {e}"))),
    }
}

/// One of the zone VM's `ct-build.sh` without a Dockerfile, for trusted: its exit code and stdout.
fn ask_zone(paths: &Paths, req: &BuildRequest) -> Result<(u8, String), String> {
    let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    let conn = crate::enter::ask(paths, &build_path(Tenant::Trusted.as_str()), &body)?;
    let mut out = Vec::new();
    let code = crate::enter::session(conn, false, Some(Vec::new()), |b| {
        out.extend_from_slice(b);
        Ok(())
    })?;
    Ok((code, safe(String::from_utf8_lossy(&out).trim())))
}

/// For `build trusted`: the project, the version and the bytes of the trusted Dockerfile that is
/// approved, from the approval's own copy: never the project's file, which may have changed since.
pub fn approved_dockerfile(paths: &Paths) -> Result<(String, String, Vec<u8>), String> {
    let store = Store::new(paths.approvals.clone());
    let Some(a) = current(&store)? else {
        return Err(format!(
            "nothing is approved: write {} beside the project's config.yml and run sekimore-vm approve <project>",
            dockerfile::FILE
        ));
    };
    let b = store
        .trusted_dockerfile(&a)
        .map_err(|e| format!("{}: approve it again", safe(&e.to_string())))?
        .ok_or_else(|| {
            format!(
                "no {} is approved with {}: write one beside {} and run sekimore-vm approve {}",
                dockerfile::FILE,
                a.project,
                shown(&a.file),
                a.project
            )
        })?;
    // it was checked before it was approved; a copy is checked again all the same
    let bad = dockerfile::check(&b);
    if !bad.is_empty() {
        return Err(format!(
            "the approved {} is refused: {}",
            dockerfile::FILE,
            bad.join("; ")
        ));
    }
    Ok((a.project.clone(), sha256_hex(&b), b))
}

fn not_told(e: String) -> String {
    format!("the daemon was not told that it may give no secrets ({e}): sekimore-vm down ends it")
}

/// Tells the daemon which secrets and which credentials for model providers the approved rules
/// have: only those does it give the gateway, and a credential only for the hosts read here.
fn name_secrets(paths: &Paths, a: &Approval, config: &[u8]) -> Result<(), String> {
    both(
        name_only_secrets(paths, a, config),
        name_models(paths, a, config),
    )
}

fn name_models(paths: &Paths, a: &Approval, config: &[u8]) -> Result<(), String> {
    let all = match sekimore_vm_approve::models(config, &a.caller_keys) {
        Ok(v) => v,
        Err(e) => {
            send_models(paths, &ApprovedCredentials::default())?;
            return Err(format!("model credentials: {e}"));
        }
    };
    let zs = zones();
    let credentials = zs.iter().flat_map(|z| {
        all.iter()
            .filter(|m| m.trusted == z.trusted)
            .map(|m| ApprovedCredential {
                zone: z.name.clone(),
                name: m.name.clone(),
                kind: m.kind.clone(),
                region: m.region.clone(),
                header: m.header.clone(),
                hosts: m.hosts.clone(),
            })
    });
    send_models(
        paths,
        &ApprovedCredentials {
            project: a.project.clone(),
            credentials: credentials.collect(),
        },
    )
}

fn send_models(paths: &Paths, c: &ApprovedCredentials) -> Result<(), String> {
    match Rest(paths).post::<Value>(PATH_CREDENTIALS_APPROVED, c) {
        Ok(_) => Ok(()),
        // a daemon of before, which gives none: nothing lost while there are none
        Err(e) if e.contains("no such path") && c.credentials.is_empty() => Ok(()),
        Err(e) if e.contains("no such path") => Err(
            "model credentials: the daemon is an older one: down, then up, brings the new daemon"
                .into(),
        ),
        Err(e) => Err(format!("model credentials: {e}")),
    }
}

fn name_only_secrets(paths: &Paths, a: &Approval, config: &[u8]) -> Result<(), String> {
    let all = match sekimore_vm_approve::secrets(config, &a.caller_keys) {
        Ok(v) => v,
        Err(e) => {
            // those of the rules before go in any case
            send_secrets(paths, &ApprovedSecrets::default())?;
            return Err(e);
        }
    };
    let zs = zones();
    let secrets = zs.iter().flat_map(|z| {
        all.iter()
            .filter(|s| s.trusted == z.trusted)
            .map(|s| ApprovedSecret {
                zone: z.name.clone(),
                name: s.name.clone(),
                host: s.forge.clone(),
            })
    });
    send_secrets(
        paths,
        &ApprovedSecrets {
            project: a.project.clone(),
            secrets: secrets.collect(),
        },
    )
}

/// Closes the zones while the daemon is told to give no secrets any more: neither waits for the
/// other, as the daemon's answer can depend on the gw VM. First what came of the secrets.
fn no_secrets_and<T>(paths: &Paths, close: impl FnOnce() -> T) -> (Result<(), String>, T) {
    std::thread::scope(|t| {
        let named = t.spawn(|| match daemon::running(paths) {
            true => both(
                send_secrets(paths, &ApprovedSecrets::default()),
                send_models(paths, &ApprovedCredentials::default()),
            ),
            false => Ok(()),
        });
        let closed = close();
        let named = named.join();
        (
            named.unwrap_or_else(|_| Err("secrets: failed".into())),
            closed,
        )
    })
}

fn send_secrets(paths: &Paths, s: &ApprovedSecrets) -> Result<(), String> {
    let r = Rest(paths).post::<Value>(PATH_SECRETS_APPROVED, s);
    r.map(|_| ()).map_err(|e| format!("secrets: {e}"))
}

/// Neither error hides the other.
fn both(a: Result<(), String>, b: Result<(), String>) -> Result<(), String> {
    match (a, b) {
        (Err(a), Err(b)) => Err(format!("{a}; {b}")),
        (a, b) => a.and(b),
    }
}

/// What is in force before the question, and whether that is what is approved.
fn now_line(
    gw: &dyn Gateway,
    store: &Store,
    zs: &[Zone],
    current: Option<&Approval>,
) -> Result<(String, bool), String> {
    let v = in_force(gw, zs, &public_key(store)?)?;
    let mut s = v
        .iter()
        .zip(zs)
        .map(|(f, z)| format!("{} {}", z.name, word(f)))
        .collect::<Vec<_>>()
        .join(", ");
    let all = current.is_some_and(|c| v.iter().all(|f| is(f, c)));
    if let Some(c) = current.filter(|_| !all) {
        let _ = write!(
            s,
            " (approved: {} {}, not in force)",
            c.project,
            short(&c.sha256)
        );
    }
    Ok((s, all))
}

/// Empty while there is no key: nothing in force is by it then.
fn public_key(store: &Store) -> Result<String, String> {
    let f = store.key_file();
    Ok(Key::load(&f)
        .map_err(|e| format!("{}: {e}", f.display()))?
        .map(|k| k.public())
        .unwrap_or_default())
}

fn word(f: &InForce) -> String {
    match f {
        InForce::Closed => "closed".into(),
        InForce::OwnFile { entries } => {
            format!("open by the image's own rules ({entries} entries)")
        }
        InForce::Approved {
            project, version, ..
        } => format!("{project} {}", short(version)),
    }
}

fn is(f: &InForce, a: &Approval) -> bool {
    matches!(f, InForce::Approved { project, version, ours: true, .. }
        if *project == a.project && *version == a.sha256)
}

/// The rules as `status` shows them.
#[derive(Debug, Default, Serialize)]
pub struct Rules {
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    /// The approved version, in force or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    approved: Option<String>,
    /// The person's ceiling, or that there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    ceiling: Option<String>,
    zones: Vec<ZoneRules>,
    /// Why it is not known what the gateway has.
    #[serde(skip_serializing_if = "Option::is_none")]
    unknown: Option<String>,
    /// What the person's settings kept closed at the approval and do not any more: `up` closes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    limits_gone: Vec<String>,
    /// The version of the project's file, when it is not the approved one.
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<String>,
    /// The sha256 of the trusted Dockerfile approved with the rules, which `build trusted` builds.
    #[serde(skip_serializing_if = "Option::is_none")]
    trusted_dockerfile: Option<String>,
    /// The project's trusted Dockerfile, when it is not the approved one (as in `versions`).
    #[serde(skip_serializing_if = "Option::is_none")]
    trusted_dockerfile_waiting: Option<TrustedDockerfile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
    /// The key for signatures of git that the settings name now.
    #[serde(skip_serializing_if = "Option::is_none")]
    signing_key: Option<String>,
    /// The settings have an upstream proxy, as `approve` reads them for its warnings. None: the
    /// host config does not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    proxy: Option<bool>,
    /// For each zone: when the approved version and the ones before it were approved, and what
    /// each changes; from the approval store and the project's file, not from the gateway.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    versions: Vec<ZoneVersions>,
    /// What the gateway says of the upstream proxy. None: not known.
    #[serde(skip)]
    way: Option<Value>,
}

#[derive(Debug, Serialize)]
struct ZoneRules {
    zone: String,
    /// What is approved is in force.
    in_force: bool,
    /// What the gateway has.
    rules: String,
    /// The hosts at private addresses it reaches.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    private: Vec<String>,
    /// Those of them that open nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    private_closed: Vec<String>,
    #[serde(skip)]
    has: InForce,
}

/// What is approved, and what the gateway has: asked also when nothing is approved, as rules may
/// be left there. `st`: the status just taken; without it the gateway is taken to run.
pub fn look(paths: &Paths, st: Option<&Status>) -> Rules {
    let store = Store::new(paths.approvals.clone());
    let mut r = Rules::default();
    let a = current(&store).unwrap_or_else(|e| {
        r.errors.push(e);
        None
    });
    let mut gw_settings = None;
    match host_settings(paths) {
        Ok(s) => {
            gw_settings = versions::Settings::read(&s.document).ok();
            if let Some(a) = &a {
                r.ceiling = Some(s.describe());
                r.limits_gone = limits_gone(a, &s);
            }
            r.proxy = Some(s.proxy);
            r.signing_key = s.signing_key;
        }
        Err(e) if a.is_some() => r.errors.push(e),
        // nothing of it is in use; the daemon says what is wrong with the key
        Err(_) => {}
    }
    let mut waiting = None;
    if let Some(a) = &a {
        r.project = Some(a.project.clone());
        r.approved = Some(a.sha256.clone());
        match Request::read(&a.file) {
            Ok(q) if q.version() != a.sha256 => {
                r.waiting = Some(q.version());
                waiting = Some(q.bytes);
            }
            Ok(_) => {}
            Err(e) => r.errors.push(format!("{}: {e}", shown(&a.file))),
        }
        r.trusted_dockerfile = a.trusted_dockerfile.clone();
        match dockerfile::read(&a.file) {
            Ok(d) => {
                let now = d.as_deref().map(sha256_hex);
                r.trusted_dockerfile_waiting =
                    TrustedDockerfile::of(a.trusted_dockerfile.as_deref(), now.as_deref());
            }
            Err(e) => r
                .errors
                .push(format!("{}: {e}", shown(&dockerfile::beside(&a.file)))),
        }
    }
    let runs = st.is_none_or(|s| {
        s.vms
            .iter()
            .any(|v| v.name == "gw" && v.state == VmState::Running)
    });
    if runs {
        gateway_side(paths, &store, a.as_ref(), &mut r);
    }
    // as `approve` judges it: with the person's settings, or not at all
    if let (Some(a), Some(settings)) = (&a, &gw_settings) {
        let zs: Vec<(String, bool)> = zones().into_iter().map(|z| (z.name, z.trusted)).collect();
        let df = r.trusted_dockerfile_waiting.clone();
        let c = versions::Context {
            settings,
            zones: &zs,
            signing_key: r.signing_key.as_deref(),
            proxy: r.proxy.unwrap_or(false),
            limits_gone: &r.limits_gone,
            // as `approve` finds it at the gateway. Not known (the gw VM does not run, or does not
            // say): the next `up` puts the approved version in force again
            in_force: r.zones.is_empty() || r.zones.iter().all(|z| z.in_force),
            trusted_dockerfile: df.as_ref(),
        };
        r.versions = versions::of_zones(&store, a, waiting.as_deref(), &c);
    }
    r
}

/// What the gateway has, and what it says of the way out.
fn gateway_side(paths: &Paths, store: &Store, a: Option<&Approval>, r: &mut Rules) {
    let zs = zones();
    match public_key(store).and_then(|k| in_force(&Rest(paths), &zs, &k)) {
        Ok(v) => {
            r.zones = zs
                .iter()
                .zip(v)
                .map(|(z, f)| ZoneRules {
                    zone: z.name.clone(),
                    in_force: a.is_some_and(|a| is(&f, a)),
                    rules: word(&f),
                    private: f.private().0.to_vec(),
                    private_closed: f.private().1.to_vec(),
                    has: f,
                })
                .collect();
        }
        Err(e) => r.unknown = Some(e),
    }
    r.way = way(paths).ok();
}

/// What the gateway says of the way out.
pub fn way(paths: &Paths) -> Result<Value, String> {
    match Rest(paths).call("GET", "/v1/upstream-proxy", None)? {
        (200, v) => Ok(v),
        (code, _) => Err(format!("the gateway answered {code}")),
    }
}

/// What the daemon says of the upstream proxy is the host's side only: here is the gateway's, too.
pub fn proxy(st: &mut Status, r: &Rules) {
    let (Some(d), Some(way)) = (st.daemon.as_mut(), &r.way) else {
        return;
    };
    let text = |v: &Value| v.as_str().map(safe);
    let state = way["state"].as_str().unwrap_or_default();
    match &mut d.proxy {
        // a mistake in the settings, or no password: the first thing to mend
        Some(p) if p.why.is_some() => {}
        Some(p) if state == "proxy" => {
            p.why = match way["url"] == p.url.as_str() && way["user"].as_str() == p.user.as_deref()
            {
                true => {
                    text(&way["error"]["why"]).map(|w| match way["error"]["kind"] == "password" {
                        true => format!("{w}: sekimore-vm proxy password"),
                        false => w,
                    })
                }
                false => Some(format!(
                    "counts after the next up, the gateway has {}",
                    text(&way["url"]).unwrap_or_default()
                )),
            }
        }
        Some(p) => p.why = Some("the gateway was not told of it: run up".into()),
        None => {
            let why = match state {
                "proxy" => "not in your settings, and the gateway has it until the next up",
                "none" => return,
                _ => "the gateway was not told whether there is one, so nothing goes out: run up",
            };
            d.proxy = Some(ProxyStatus {
                url: text(&way["url"]).unwrap_or_default(),
                user: None,
                why: Some(why.into()),
            })
        }
    }
}

/// `verbose`: also when each version was approved and what it changes.
pub fn render(r: &Rules, verbose: bool) -> String {
    let mut out = String::new();
    if let (Some(p), Some(v)) = (&r.project, &r.approved) {
        let v = short(v);
        let next = if r.limits_gone.is_empty() {
            "run up".to_string()
        } else {
            format!("sekimore-vm approve {p}")
        };
        if r.zones.is_empty() && r.unknown.is_none() {
            let _ = writeln!(out, "rules  {p} {v} approved, not in force");
        } else if r.zones.is_empty() {
            let _ = writeln!(out, "rules  {p} {v} approved");
        }
        for z in &r.zones {
            let _ = if z.in_force {
                writeln!(out, "rules {:<8} {} in force", z.zone, z.rules)
            } else {
                writeln!(
                    out,
                    "rules {:<8} {}; {p} {v} is approved, not in force: {next}",
                    z.zone, z.rules
                )
            };
            for p in &z.private {
                let _ = if z.private_closed.contains(p) {
                    writeln!(
                        out,
                        "rules {:<8} does not reach {p}: the gateway's own networks have all of this range",
                        z.zone
                    )
                } else {
                    writeln!(out, "rules {:<8} reaches {p}, a private address", z.zone)
                };
            }
        }
        if let Some(c) = &r.ceiling {
            let _ = writeln!(out, "rules  {c}");
        }
        if !r.limits_gone.is_empty() {
            let _ = writeln!(
                out,
                "rules  your settings no longer keep {} closed, as when you approved: sekimore-vm approve {p}",
                r.limits_gone.join(", ")
            );
        }
        if let Some(w) = &r.waiting {
            let _ = writeln!(
                out,
                "rules  {p} {} waits for you: sekimore-vm approve {p}",
                short(w)
            );
        }
        let df = dockerfile::FILE;
        if let Some(d) = &r.trusted_dockerfile {
            let _ = writeln!(out, "rules  trusted from {df} {} approved", short(d));
        }
        match r.trusted_dockerfile_waiting.as_ref().map(|t| &t.sha256) {
            Some(Some(v)) => {
                let _ = writeln!(
                    out,
                    "rules  {df} {} waits for you: sekimore-vm approve {p}",
                    short(v)
                );
            }
            Some(None) => {
                let _ = writeln!(
                    out,
                    "rules  {df} is gone; trusted keeps the approved one until you approve: sekimore-vm approve {p}"
                );
            }
            None => {}
        }
    } else {
        out.push_str("rules  nothing approved\n");
        for z in &r.zones {
            let _ = match z.has {
                InForce::Closed => Ok(()),
                InForce::OwnFile { .. } => writeln!(out, "rules {:<8} {}", z.zone, z.rules),
                InForce::Approved { .. } => writeln!(
                    out,
                    "rules {:<8} {} is still in force, and not approved: sekimore-vm approve --withdraw",
                    z.zone, z.rules
                ),
            };
        }
    }
    if verbose {
        r.versions.iter().for_each(|z| render_versions(&mut out, z));
    }
    if let Some(e) = &r.unknown {
        let _ = writeln!(out, "rules  what is in force is not known: {e}");
    }
    for e in &r.errors {
        let _ = writeln!(out, "rules  {e}");
    }
    out
}

fn render_versions(out: &mut String, z: &ZoneVersions) {
    let counts = |opens: Option<usize>, closes: Option<usize>, changed: &[&str]| {
        let mut s = String::new();
        if let Some(n) = opens {
            let _ = write!(s, " opens {n}");
        }
        if let Some(n) = closes {
            let _ = write!(s, " closes {n}");
        }
        if !changed.is_empty() {
            let _ = write!(s, " changed {}", changed.join(" "));
        }
        s
    };
    let zone = safe(&z.zone);
    let version = |word: &str, v: &Version| {
        let c = counts(v.opens, v.closes, &v.changed);
        let (v, at) = (short(&v.version), &v.approved_at);
        format!("rules {zone:<8} {word:<8} {v} {at}{c}\n")
    };
    out.push_str(&version("approved", &z.approved));
    z.earlier
        .iter()
        .for_each(|v| out.push_str(&version("earlier", v)));
    let Some(w) = &z.waiting else {
        return;
    };
    let c = counts(w.opens, w.closes, &w.changed);
    let _ = writeln!(
        out,
        "rules {zone:<8} {:<8} {}{c}",
        "waiting",
        short(&w.version)
    );
    // the ports of one host together
    let mut i = w.changes.iter().flatten().peekable();
    while let Some(first) = i.next() {
        let mut ports = vec![first.port.to_string()];
        while let Some(n) =
            i.next_if(|n| (n.op, &n.host, &n.range) == (first.op, &first.host, &first.range))
        {
            ports.push(n.port.to_string());
        }
        let range = first
            .range
            .as_deref()
            .map_or(String::new(), |r| format!(" in {r}"));
        let _ = writeln!(
            out,
            "rules {zone:<8}   {} {}{range} {}",
            first.op,
            safe(&first.host),
            ports.join(" ")
        );
    }
    if w.changes_left_out > 0 {
        let _ = writeln!(out, "rules {zone:<8}   and {} more", w.changes_left_out);
    }
}

/// `approve --history`: what each approved version of `project` opened and closed against the one
/// approved before it, newest first, and what waits. From the approval store and the project's
/// file only. A project that is not the one approved now is read from the history, without a
/// waiting version, and its last version is not called approved. Its copies are read without the
/// keys named at the approval, which only `current.json` has: those are always keys of
/// `sekimore_vm_approve::NOT_YET` found in the same bytes, which a copy is read with anyway.
fn history(paths: &Paths, project: &str) -> Result<bool, String> {
    if !valid_project(project) {
        return Err("a project's name is a-z 0-9 -".into());
    }
    let store = Store::new(paths.approvals.clone());
    let now = current(&store)?.filter(|a| a.project == project);
    let in_force = now.is_some();
    let a = match now {
        Some(a) => a,
        None => {
            let Some(last) = store.approvals(project).approvals.pop() else {
                return Err(format!("{project} was never approved"));
            };
            Approval {
                project: project.into(),
                file: PathBuf::new(),
                sha256: last.sha256,
                caller_keys: Vec::new(),
                limits: Vec::new(),
                at_unix: last.at_unix,
                trusted_dockerfile: None,
            }
        }
    };
    let s = host_settings(paths)?;
    let settings =
        versions::Settings::read(&s.document).map_err(|e| format!("the host config: {e}"))?;
    let waiting = match a.file.as_os_str().is_empty() {
        true => None,
        false => match Request::read(&a.file) {
            Ok(q) if q.version() != a.sha256 => Some(q.bytes),
            Ok(_) => None,
            Err(e) => {
                eprintln!("sekimore-vm: approve: {}: {e}", shown(&a.file));
                None
            }
        },
    };
    let zs: Vec<(String, bool)> = zones().into_iter().map(|z| (z.name, z.trusted)).collect();
    let c = versions::Context {
        settings: &settings,
        zones: &zs,
        signing_key: s.signing_key.as_deref(),
        proxy: s.proxy,
        limits_gone: &[],
        // `--history` does not ask the gateway, and gives no warnings
        in_force: true,
        trusted_dockerfile: None,
    };
    print!(
        "{}",
        render_history(
            &versions::of_zones(&store, &a, waiting.as_deref(), &c),
            in_force
        )
    );
    Ok(true)
}

/// Why a version's changes are not known, as a person reads it.
fn unknown_text(why: &str) -> &'static str {
    use versions::unknown::*;
    match why {
        PREVIOUS_MISSING => "not known: the version approved before it is gone",
        PREVIOUS_ALTERED => "not known: the version approved before it was changed",
        PREVIOUS_NOT_IN_HISTORY => "not known: a line of the history before it does not read",
        PREVIOUS_UNREADABLE => "not known: the version approved before it does not read",
        MISSING => "not known: its copy is gone",
        ALTERED => "not known: its copy was changed",
        _ => "not known: it does not read",
    }
}

/// One line for each version, newest first, and under it one for each host and port it opens
/// (`+`) or closes (`-`), zone by zone.
/// `approved`: the newest is the approval of now; else it is only the last one in the history.
fn render_history(zs: &[ZoneVersions], approved: bool) -> String {
    let last = if approved { "approved" } else { "last" };
    let mut out = String::new();
    let Some(first) = zs.first() else {
        return out;
    };
    struct Entry<'a> {
        word: &'static str,
        version: &'a str,
        at: Option<&'a str>,
        changed: &'a [&'static str],
        unknown: Option<&'static str>,
        /// For each zone: its changes, and how many were left out
        of: Vec<(Option<&'a [versions::Item]>, usize)>,
    }
    let mut all = Vec::new();
    if let Some(w) = &first.waiting {
        all.push(Entry {
            word: "waiting",
            version: &w.version,
            at: None,
            changed: &w.changed,
            unknown: w.unknown,
            of: zs
                .iter()
                .filter_map(|z| z.waiting.as_ref())
                .map(|w| (w.changes.as_deref(), w.changes_left_out))
                .collect(),
        });
    }
    let version = |word, i: Option<usize>| {
        fn at(z: &ZoneVersions, i: Option<usize>) -> Option<&Version> {
            match i {
                None => Some(&z.approved),
                Some(i) => z.earlier.get(i),
            }
        }
        let pick = |z| at(z, i);
        let v = pick(first)?;
        Some(Entry {
            word,
            version: &v.version,
            at: Some(&v.approved_at),
            changed: &v.changed,
            unknown: v.unknown,
            of: zs
                .iter()
                .filter_map(pick)
                .map(|v| (v.changes.as_deref(), v.changes_left_out))
                .collect(),
        })
    };
    all.extend(version(last, None));
    all.extend((0..first.earlier.len()).filter_map(|i| version("earlier", Some(i))));
    for e in &all {
        let at = e.at.map_or(String::new(), |t| format!(" {t}"));
        let _ = writeln!(out, "{:<8} {}{at}", e.word, short(e.version));
        if let Some(why) = e.unknown {
            let _ = writeln!(out, "  {}", unknown_text(why));
        }
        for (changes, _) in &e.of {
            for i in changes.iter().copied().flatten() {
                let range = i
                    .range
                    .as_deref()
                    .map_or(String::new(), |r| format!(" {r}"));
                let _ = writeln!(
                    out,
                    "  {} {} {} {}{range}",
                    i.op,
                    safe(&i.host),
                    i.port,
                    safe(&i.zone)
                );
            }
        }
        let left: usize = e.of.iter().map(|(_, n)| n).sum();
        if left > 0 {
            let _ = writeln!(out, "  and {left} more");
        }
        if !e.changed.is_empty() {
            let _ = writeln!(out, "  changed {}", e.changed.join(" "));
        }
    }
    if first.history_unreadable > 0 {
        let _ = writeln!(
            out,
            "{} lines of the history do not read",
            first.history_unreadable
        );
    }
    out
}

/// The key that git in a zone can sign with, as the gateway has it.
fn signing_key(v: &[InForce]) -> Option<&str> {
    v.iter().find_map(InForce::signing)
}

/// What the daemon says of signatures is the host's side only: here is the gateway's, too. It takes
/// a key from the settings with the rules, at `up`.
pub fn signing(st: &mut Status, r: &Rules) {
    let Some(s) = st.daemon.as_mut().map(|d| &mut d.signing) else {
        return;
    };
    // not known, or closed for another reason, which is said elsewhere
    if r.zones.is_empty() || r.unknown.is_some() {
        return;
    }
    let has = r.zones.iter().find_map(|z| z.has.signing());
    let why = match (&r.signing_key, has) {
        (Some(k), Some(h)) if k == h => return,
        (Some(k), Some(h)) => {
            format!("key {k} counts after the next up, the gateway still has {h}")
        }
        (Some(k), None) => {
            format!("no zone has key {k}: the approved rules need git_signing: true, then run up")
        }
        (None, Some(h)) => {
            format!("your settings name no key, the gateway has {h} until the next up")
        }
        (None, None) => return,
    };
    s.on = false;
    // a mistake in the settings is the first thing to mend
    s.why = Some(
        s.why
            .take()
            .filter(|_| r.signing_key.is_none())
            .unwrap_or(why),
    );
}

/// After the gw VM started: the approved version again, and nothing else. The person is not
/// asked, the key signs. `say` gets at once what is to be said when this let git sign, or with
/// another key: it counts as told from here on, also when this fails. In force, but not all is well:
/// `Ok` with what is not.
pub fn again(paths: &Paths, say: impl Fn(&str)) -> Result<Option<String>, String> {
    let store = open_store(paths)?;
    let _lock = store.lock().map_err(|e| e.to_string())?;
    let Some(a) = current(&store)? else {
        return close_leftovers(paths, &store).map(|()| None);
    };
    let not = |e: String| format!("the approved rules were not put in force: {e}");
    let config = store
        .approved(&a)
        .map_err(|e| not(format!("{e}: approve again")))?;
    // the settings first: closing the zones needs no key
    let settings = host_settings(paths).map_err(not)?;
    let gone = limits_gone(&a, &settings);
    if !gone.is_empty() {
        // the gateway may still have them from before, with the settings of then
        let why = format!(
            "the host config no longer keeps {} closed, as it did when you approved. Put it back (sekimore-vm config) and run up, or: sekimore-vm approve {}",
            gone.join(", "),
            a.project
        );
        let (named, closed) = no_secrets_and(paths, || close(&Rest(paths), &zones()));
        let zones = match closed {
            Ok(()) => format!("closed both zones: {why}"),
            Err(e) => format!("the zones are to be closed, and may not be ({e}): {why}"),
        };
        return Err(match named.map_err(not_told) {
            Ok(()) => zones,
            Err(n) => format!("{zones}. And {n}"),
        });
    }
    let key = Key::load(&store.key_file())
        .map_err(|e| not(format!("{}: {e}", store.key_file().display())))?
        .ok_or_else(|| not("the approval key is gone: approve again".into()))?;
    let (gw, zs) = (Rest(paths), zones());
    let has = || in_force(&gw, &zs, &key.public());
    let before = has().unwrap_or_default();
    let named = name_secrets(paths, &a, &config);
    let applied = way_out(&gw, &zs, &key, settings.proxy)
        .and_then(|()| apply(&gw, &zs, &key, &a, &config, &settings.document));
    if let Err(e) = applied {
        return Err(not(match named {
            Ok(()) => e,
            Err(n) => format!("{e}. And the daemon was not told which secrets they have: {n}"),
        }));
    }
    let signs = match has() {
        Ok(after) => {
            let k = signing_key(&after);
            // a gateway that started has forgotten the key, a person has not. In doubt it is new
            // to them
            let new = store.signing_is_new(k).unwrap_or(true);
            k.filter(|k| new || signing_key(&before) != Some(k)).map(|k| {
                let now = if new { "now " } else { "" };
                format!("signing with key {k} is {now}on: git in the sandbox can have any commit or tag signed with it")
            })
        }
        // without a key in the settings the gateway was given none
        Err(e) => settings
            .signing_key
            .map(|k| format!("cannot tell whether signing with key {k} is on: {e}")),
    };
    if let Some(s) = signs {
        say(&s);
    }
    let without = |e| format!("the approved rules are in force, but without their secrets: {e}");
    Ok(named.err().map(without))
}

/// The approved copy, to be put back in force in trusted alone, over a clone's temporary rule
/// (`clone`). Read before the clone opens anything: what cannot be put back is refused first.
pub struct Back {
    pub approval: Approval,
    config: Vec<u8>,
    key: Key,
    /// The instance of trusted's tenant that ran when this was read, whose files its containers
    /// have.
    pub files_of: Option<String>,
}

/// What is approved, if anything, and that it can be put back as `up` would: the copy, the key and
/// the person's limits of then. Under the approval lock.
pub fn approved_back(paths: &Paths, store: &Store) -> Result<Option<Back>, String> {
    let Some(a) = current(store)? else {
        return Ok(None);
    };
    let config = store
        .approved(&a)
        .map_err(|e| format!("{e}: approve again"))?;
    limits_kept(&a, &host_settings(paths)?)?;
    let key = Key::load(&store.key_file())
        .map_err(|e| format!("{}: {e}", store.key_file().display()))?
        .ok_or_else(|| "the approval key is gone: approve again".to_string())?;
    Ok(Some(Back {
        approval: a,
        config,
        key,
        files_of: instance(&Rest(paths), &trusted_zone()),
    }))
}

fn limits_kept(a: &Approval, s: &Settings) -> Result<(), String> {
    let gone = limits_gone(a, s);
    if gone.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the host config no longer keeps {} closed, as it did when you approved {}: put it back (sekimore-vm config), or approve again",
        gone.join(", "),
        a.project
    ))
}

impl Back {
    /// Puts it in force in trusted, over whatever is there, with a new signature and the person's
    /// settings of now, after the upstream proxy of the settings (which a gateway that started
    /// again has forgotten; when it cannot be set, trusted is closed). The sandbox's rules are not
    /// touched.
    pub fn put(&self, paths: &Paths) -> Result<(), String> {
        let settings = host_settings(paths)?;
        limits_kept(&self.approval, &settings)?;
        let (gw, tz) = (Rest(paths), [trusted_zone()]);
        way_out(&gw, &tz, &self.key, settings.proxy)?;
        apply(
            &gw,
            &tz,
            &self.key,
            &self.approval,
            &self.config,
            &settings.document,
        )
    }

    /// Whether the gateway has it in force in trusted now.
    pub fn in_force(&self, paths: &Paths) -> Result<bool, String> {
        let tz = [trusted_zone()];
        let now = in_force(&Rest(paths), &tz, &self.key.public())?;
        Ok(
            matches!(now.first(), Some(InForce::Approved { version, ours: true, .. })
            if *version == self.approval.sha256),
        )
    }
}

pub fn trusted_zone() -> Zone {
    zones()
        .into_iter()
        .find(|z| z.trusted)
        .expect("a trusted wire")
}

/// When trusted's tenant is another instance than `files_of` now, whose files the containers have,
/// the containers get the gateway's files again (those of the sandbox too, the same as they are:
/// the daemon brings them to every zone). The instance they have then.
pub fn trusted_files(paths: &Paths, files_of: Option<&str>) -> Result<Option<String>, String> {
    let now = instance(&Rest(paths), &trusted_zone());
    if now.as_deref() != files_of {
        bring(paths, true)?;
    }
    Ok(now)
}

/// The instance of a zone's tenant that runs, as the gateway says.
fn instance(gw: &Rest, z: &Zone) -> Option<String> {
    let (code, v) = gw.call("GET", "/v1/tenants", None).ok()?;
    let rows = v["tenants"].as_array().filter(|_| code == 200)?;
    let row = rows.iter().find(|r| r["name"] == z.name.as_str())?;
    (row["state"] != "stopped" && row["state"] != "failed")
        .then(|| row["instance"].as_str().map(str::to_string))
        .flatten()
}

/// What the containers get from the gateway: brought there again, as each start of the gateway and
/// each approval can change it. `rules`: how [`again`] ended. With nothing approved they are left
/// with none of it, also when the gateway does not answer or a withdrawal did not reach them.
pub fn files(paths: &Paths, rules: Result<Option<String>, String>) -> Result<(), String> {
    let in_force = rules.is_ok();
    let rules = rules.and_then(|but| but.map_or(Ok(()), Err));
    match open_store(paths).and_then(|s| current(&s)) {
        Ok(None) => both(rules, bring(paths, false)),
        Ok(Some(_)) if in_force => both(rules, bring(paths, true)),
        Ok(Some(_)) => rules,
        Err(e) => rules.and(Err(e)),
    }
}

fn bring(paths: &Paths, approved: bool) -> Result<(), String> {
    // with the gw VM alone (`up --gateway`) no container runs: each up brings them after the rules
    let st = crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30));
    if let Ok(Some(st)) = &st {
        if !st
            .vms
            .iter()
            .any(|v| v.name == "zone" && v.state == VmState::Running)
        {
            return Ok(());
        }
    }
    let not = |e: String| {
        let what = if approved {
            "not every container uses the gateway's files of now"
        } else {
            "nothing is approved, but the gateway's files are not out of every container"
        };
        format!("{what}: {e}. Run up again")
    };
    let all: Vec<ZoneFiles> = Rest(paths)
        .post(PATH_BUNDLES, &Bundles { approved })
        .map_err(not)?;
    // Each failure counts, approved or not: a container that did not take the empty set may still
    // have the files of before, and `up` must not say that nothing reaches it
    let bad: Vec<String> = all
        .iter()
        .filter_map(|z| Some(format!("{}: {}", z.zone, safe(z.error.as_ref()?))))
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(not(bad.join("; ")))
    }
}

/// Nothing is approved: rules that a failed withdrawal left in the gateway go.
fn close_leftovers(paths: &Paths, store: &Store) -> Result<(), String> {
    let (gw, zs) = (Rest(paths), zones());
    let left = |e: String| format!("nothing is approved, but the zones may be open: {e}");
    if host_settings(paths)?.proxy {
        let key = Key::load_or_create(&store.key_file())
            .map_err(|e| format!("{}: {e}", store.key_file().display()))?;
        way_out(&gw, &zs, &key, true)?;
    } else if let Err(e) = gw.way_out() {
        // as below
        if store.used() {
            return Err(e);
        }
    }
    let v = match in_force(&gw, &zs, "") {
        Ok(v) => v,
        // no gateway in this VM, or one without the API: `status` says so. It has no rules from
        // here when nothing was ever approved
        Err(_) if !store.used() => return Ok(()),
        Err(e) => return Err(left(e)),
    };
    if v.iter().any(|f| matches!(f, InForce::Approved { .. })) {
        close(&gw, &zs).map_err(left)?;
    }
    Ok(())
}

/// Nobody approved anything, and the gateway says that both zones are closed: then no network is
/// what a person chose. In doubt it is not so.
pub fn closed(paths: &Paths) -> bool {
    let store = Store::new(paths.approvals.clone());
    matches!(store.current(), Ok(None)) && closed_by_choice(&Rest(paths), &zones()).unwrap_or(false)
}
