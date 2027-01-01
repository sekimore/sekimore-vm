//! `sekimore-vm login` and `logout`: the person's token for a forge. The daemon keeps it and has
//! sekimore-gw run the sign-in; here the person sees what they agree to, the page and the code.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

use sekimore_vm_api::{ErrorBody, LoggedOut, Login, LoginEvent, SecretId, PATH_LOGIN, PATH_LOGOUT};
use sekimore_vm_approve::review::safe;
use sekimore_vm_approve::settings::Settings;
use sekimore_vm_approve::store::Store;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::secrets;
use sekimore_vm_service::secrets::login::{left, revoke_page};
use sekimore_vm_service::{http, sock};

use crate::approve::Rest;
use crate::fail;

pub const USAGE: &str = "       sekimore-vm login <name> [--host <forge>] [--json]
       sekimore-vm logout <name> [--host <forge>] [--json]";

/// The OAuth app that signs in to github.com unless the settings name another: the GitHub CLI's,
/// which is public and is what `sgw login` uses too. GitHub keeps 10 tokens for one user,
/// app and set of scopes, and one more ends one of them, so no test may sign in with it.
pub(crate) const GITHUB_CLIENT_ID: &str = "178c6fc778ccc68e1d6a";
const SCOPES: [&str; 3] = ["repo", "project", "security_events"];

/// The name, the host if given, and whether the output is JSON.
fn parse(args: &[String]) -> Option<(String, Option<String>, bool)> {
    let (mut name, mut host, mut json) = (None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--host" => host = Some(it.next()?.clone()),
            "--json" => json = true,
            n if !n.starts_with('-') && name.is_none() => name = Some(n.to_string()),
            _ => return None,
        }
    }
    Some((name?, host, json))
}

/// `paths` is `None` without a home folder. A usage error is told before anything else, also with
/// `--json`: nothing on stdout, exit 2, as a version without `--json` does.
pub fn main(paths: Option<Paths>, cmd: &str, args: &[String]) -> ExitCode {
    let Some((name, host, json)) = parse(args) else {
        eprintln!("usage:\n{USAGE}");
        return ExitCode::from(2);
    };
    if json {
        return crate::login_json::main(paths.as_ref(), cmd, &name, host);
    }
    let Some(paths) = paths else {
        return fail(cmd, "no home folder: set SEKIMORE_VM_HOME");
    };
    let paths = &paths;
    let r = forge_of(paths, &name, host).and_then(|id| match cmd {
        "login" => login(paths, id),
        _ => logout(paths, id),
    });
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(cmd, e),
    }
}

/// The forge the name is for: as given, or as the approved rules have it.
pub(crate) fn forge_of(
    paths: &Paths,
    name: &str,
    host: Option<String>,
) -> Result<SecretId, String> {
    let host = match host {
        Some(h) => h,
        None => {
            let store = Store::new(paths.approvals.clone());
            let a = store.current().map_err(|e| e.to_string())?;
            let of = match &a {
                Some(a) => {
                    let b = store.approved(a).map_err(|e| e.to_string())?;
                    sekimore_vm_approve::secrets(&b, &a.caller_keys)?
                }
                None => vec![],
            };
            match of.iter().find(|s| s.name == name) {
                Some(s) => s.forge.clone().ok_or(format!(
                    "the approved rules have {name} for something that is no forge, or for more than one"
                ))?,
                None if name == "github" => "github.com".into(),
                None => {
                    return Err(format!(
                        "no approved rules have a secret {}: sekimore-vm login {0} --host <forge>",
                        safe(name)
                    ))
                }
            }
        }
    };
    let id = SecretId {
        name: name.into(),
        host,
    };
    match secrets::is_id(&id) {
        true => Ok(id),
        false => Err("not the name of a secret and a host in lower case".into()),
    }
}

/// Which app signs in and what it asks for: from the person's settings, never from a project.
pub(crate) fn request(id: SecretId, s: &Settings) -> Result<Login, String> {
    let f = s.forges.get(&id.host);
    let client_id = match f.and_then(|f| f.oauth_client_id.clone()) {
        Some(c) => c,
        None if id.host == "github.com" => GITHUB_CLIENT_ID.into(),
        None => {
            return Err(format!(
                "{0} needs an OAuth app of its own. An administrator of {0} registers one there with the device flow switched on, and gives you its client ID. It goes into the host config:\n\n  sekimore-vm config 'forges.\"{0}\".oauth_client_id' <client ID>",
                id.host
            ))
        }
    };
    let scopes = f.and_then(|f| f.scopes.clone());
    Ok(Login {
        id,
        client_id,
        scopes: scopes.unwrap_or_else(|| SCOPES.map(String::from).to_vec()),
    })
}

/// What the person agrees to, before the page.
fn terms(l: &Login) -> String {
    let app = match l.client_id == GITHUB_CLIENT_ID {
        true => "the GitHub CLI".into(),
        false => format!("the OAuth app {}", safe(&l.client_id)),
    };
    format!(
        "{0}: signs in as {app}, for {1}\nBy itself this token reaches every repository and project you can reach on {0}.\nThe gateway holds the zones to the approved rules.\nCompare the page with this: {2}, and nothing more than {1}. If it shows anything else, stop.\n",
        l.id.host,
        l.scopes.iter().map(|s| safe(s)).collect::<Vec<_>>().join(", "),
        match l.client_id == GITHUB_CLIENT_ID {
            true => "the app is \"GitHub CLI\" by GitHub",
            false => "the app is the one your administrator or you registered",
        }
    )
}

fn login(paths: &Paths, id: SecretId) -> Result<(), String> {
    let l = request(id, &crate::approve::host_settings(paths)?)?;
    let text = |e: std::io::Error| e.to_string();
    let mut s = sock::Stream::connect(paths.api_socket())
        .map_err(|_| "no daemon runs: sekimore-vm up".to_string())?;
    // a line comes every 15 s, and the gateway may need as long to begin
    s.set_read_timeout(Some(Duration::from_secs(90)))
        .map_err(text)?;
    let body = serde_json::to_vec(&l).map_err(|e| e.to_string())?;
    let (code, len, rest) =
        http::ask(&mut s, "POST", PATH_LOGIN, &body).map_err(|e| format!("the daemon: {e}"))?;
    let r = BufReader::new(rest.as_slice().chain(s));
    if code != 200 {
        let mut b = Vec::new();
        let _ = r.take(len.min(1 << 16) as u64).read_to_end(&mut b);
        return Err(match serde_json::from_slice::<ErrorBody>(&b) {
            Ok(e) => safe(&e.error),
            Err(_) => format!("the daemon answered {code}"),
        });
    }
    follow(&l, r, &mut std::io::stdout())
}

fn follow(l: &Login, r: impl BufRead, out: &mut impl Write) -> Result<(), String> {
    let id = &l.id;
    let (mut place, mut shown) = (None, false);
    let mut say = |t: String| {
        write!(out, "{t}")
            .and_then(|()| out.flush())
            .map_err(|e| e.to_string())
    };
    for line in r.lines() {
        let line = line.map_err(|e| format!("the daemon: {e}"))?;
        match serde_json::from_str(&line).map_err(|e| format!("bad answer from the daemon: {e}"))? {
            LoginEvent::Device {
                url,
                code,
                expires_secs,
            } => {
                shown = true;
                say(format!(
                    "{}open  {}\ncode  {}\nwaiting for you, {} minutes at most (Ctrl-C stops)\n",
                    terms(l),
                    safe(&url),
                    safe(&code),
                    expires_secs.div_ceil(60)
                ))?
            }
            LoginEvent::Alive => {}
            LoginEvent::Stored {
                place: p,
                missing_scopes,
                extra_scopes,
                note,
            } => {
                let list =
                    |v: Vec<String>| v.iter().map(|s| safe(s)).collect::<Vec<_>>().join(", ");
                if !missing_scopes.is_empty() {
                    say(format!(
                        "without {}: some operations will be refused\n",
                        list(missing_scopes)
                    ))?;
                }
                if !extra_scopes.is_empty() {
                    say(format!(
                        "with more than asked for: {}\n",
                        list(extra_scopes)
                    ))?;
                }
                if let Some(n) = note {
                    say(format!("the gateway may still use the earlier token ({}): sekimore-vm restart gw\n", safe(&n)))?;
                }
                place = Some(p);
            }
            LoginEvent::Who { login, note } => {
                let as_ = login.map_or(String::new(), |l| format!(" as {}", safe(&l)));
                say(format!(
                    "signed in to {}{as_}, kept in {}\n",
                    id.host,
                    safe(&place.unwrap_or_default())
                ))?;
                if let Some(n) = note {
                    say(format!(
                        "whose token it is could not be asked: {}\n",
                        safe(&n)
                    ))?;
                }
                return Ok(());
            }
            LoginEvent::Failed { why } => return Err(safe(&why)),
        }
    }
    match place {
        Some(p) => say(format!("signed in to {}, kept in {}\n", id.host, safe(&p))),
        None if shown => Err(format!("the daemon went away. {}", left(&id.host))),
        None => Err("the daemon went away".into()),
    }
}

fn logout(paths: &Paths, id: SecretId) -> Result<(), String> {
    let r: LoggedOut = Rest(paths).post(PATH_LOGOUT, &id)?;
    print!("{}", logged_out(&id, &r));
    match r.store {
        Some(e) => Err(format!(
            "it could not be deleted ({}). Nobody gets it from sekimore-vm any more; delete the entry {}@{} by hand",
            safe(&e),
            id.name,
            id.host
        )),
        None => Ok(()),
    }
}

fn logged_out(id: &SecretId, r: &LoggedOut) -> String {
    let mut t = match r.kept {
        _ if r.store.is_some() => format!("logged out of {}\n", id.host),
        true => format!(
            "logged out of {}: no token is kept here any more\n",
            id.host
        ),
        false => format!("no token was kept for {} on {}\n", id.name, id.host),
    };
    if let Some(e) = &r.gateway {
        t += &format!(
            "the gateway may still have it ({}): sekimore-vm restart gw\n",
            safe(e)
        );
    }
    t + &format!(
        "It is still valid on {}. To end it, revoke the app at {}\n",
        id.host,
        revoke_page(&id.host)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str, host: &str) -> SecretId {
        SecretId {
            name: name.into(),
            host: host.into(),
        }
    }

    fn settings(text: &str) -> Settings {
        sekimore_vm_approve::settings::from_text(Some(text)).unwrap()
    }

    #[test]
    fn the_default_app_is_for_github_com_alone() {
        let none = settings("");
        let l = request(id("github", "github.com"), &none).unwrap();
        assert_eq!(
            (l.client_id.as_str(), l.scopes.join(" ")),
            (GITHUB_CLIENT_ID, "repo project security_events".into())
        );
        let e = request(id("work", "ghes.example"), &none).unwrap_err();
        assert!(
            e.contains("An administrator of ghes.example registers one"),
            "{e}"
        );
        assert!(
            e.contains("sekimore-vm config 'forges.\"ghes.example\".oauth_client_id' <client ID>"),
            "{e}"
        );
        let own = settings(
            "[forges.\"ghes.example\"]\noauth_client_id = \"own-1\"\nscopes = [\"repo\"]\n",
        );
        let l = request(id("work", "ghes.example"), &own).unwrap();
        assert_eq!(
            (l.client_id.as_str(), l.scopes),
            ("own-1", vec!["repo".to_string()])
        );
    }

    fn told(lines: &str) -> (Result<(), String>, String) {
        let l = Login {
            id: id("github", "github.com"),
            client_id: "own-1".into(),
            scopes: vec!["repo".into()],
        };
        let mut out = Vec::new();
        let r = follow(&l, lines.as_bytes(), &mut out);
        (r, String::from_utf8(out).unwrap())
    }

    const DEVICE: &str = "{\"event\":\"device\",\"url\":\"https://github.com/login/device\",\"code\":\"AB-12\",\"expires_secs\":900}\n";
    const STORED: &str = "{\"event\":\"stored\",\"place\":\"the Keychain\",\"missing_scopes\":[],\"extra_scopes\":[],\"note\":null}\n";

    #[test]
    fn the_person_reads_what_the_token_can_do_before_the_page() {
        let (r, out) = told(&format!(
            "{DEVICE}{{\"event\":\"alive\"}}\n{STORED}{{\"event\":\"who\",\"login\":\"octocat\",\"note\":null}}\n"
        ));
        r.unwrap();
        assert_eq!(
            out,
            "github.com: signs in as the OAuth app own-1, for repo\n\
             By itself this token reaches every repository and project you can reach on github.com.\n\
             The gateway holds the zones to the approved rules.\n\
             Compare the page with this: the app is the one your administrator or you registered, and nothing more than repo. If it shows anything else, stop.\n\
             open  https://github.com/login/device\n\
             code  AB-12\n\
             waiting for you, 15 minutes at most (Ctrl-C stops)\n\
             signed in to github.com as octocat, kept in the Keychain\n"
        );
    }

    #[test]
    fn how_it_can_end() {
        // kept, though nobody said whose it is
        let (r, out) = told(&format!("{DEVICE}{STORED}"));
        assert!(
            r.is_ok() && out.ends_with("signed in to github.com, kept in the Keychain\n"),
            "{out}"
        );
        assert_eq!(told("").0.unwrap_err(), "the daemon went away");
        let e = told(DEVICE).0.unwrap_err();
        assert!(e.contains("token may be left: see the applications at https://github.com/settings/applications"), "{e}");
        let (r, _) = told("{\"event\":\"failed\",\"why\":\"no\\u001b[31m\"}\n");
        assert_eq!(r.unwrap_err(), "no\\u{1b}[31m");
    }

    #[test]
    fn logout_says_that_the_token_lives_on() {
        let r = LoggedOut {
            kept: true,
            gateway: None,
            store: None,
        };
        let t = logged_out(&id("github", "github.com"), &r);
        assert_eq!(
            t,
            "logged out of github.com: no token is kept here any more\nIt is still valid on github.com. To end it, revoke the app at https://github.com/settings/applications\n"
        );
    }
}
