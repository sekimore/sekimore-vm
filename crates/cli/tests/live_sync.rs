//! The acceptance rows of the folder sync, on a machine whose VMs run: the same on Windows and
//! macOS. test/accept/sync.ps1 and sync.sh run it and take its lines:
//!
//! ```text
//! cargo test -p sekimore-vm --test live_sync -- --ignored --nocapture
//! ROW sync.<step> PASS|FAIL|INFO <detail>
//! ```
//!
//! SEKIMORE_VM_HOME and SEKIMORE_VM_CONFIG are the running daemon's; the second (a settings file of
//! before, which the host config would take in) must lie next to the first, so these are never a
//! person's settings. The folder is a new one in cargo's target folder,
//! deleted at the end; a run that was cut off leaves it to the runner's next checkout.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sekimore_vm_api::{FolderState, FolderStatus, Status};

mod terminal;
use terminal::program;

const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
const KEY: &str = "accept.folders.work";
/// Everything of this test in /work.
const TOP: &str = "sync-accept";

type Res = Result<String, String>;

fn svm(args: &[&str]) -> (i32, String) {
    let o = Command::new(program())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let t = [o.stdout, o.stderr].concat();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&t).trim().to_owned(),
    )
}

/// In a zone, in /work, as its user.
fn zone(ct: &str, sh: &str) -> String {
    svm(&["exec", ct, "--", "sh", "-c", sh]).1
}

fn status() -> Result<Option<FolderStatus>, String> {
    let (_, t) = svm(&["status", "--json"]);
    let s: Status = serde_json::from_str(&t).map_err(|e| format!("status --json: {e}: {t}"))?;
    Ok(s.folders.into_iter().next())
}

fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) -> Result<f32, String> {
    let t = Instant::now();
    while !f() {
        if t.elapsed() > Duration::from_secs(secs) {
            // not where the folder is: the summary is public
            let now = status().map(|f| {
                f.map(|f| {
                    (
                        f.state,
                        f.pending,
                        f.error,
                        f.conflict_count,
                        f.skipped_count,
                    )
                })
            });
            return Err(format!("{what}: not within {secs} s; {now:?}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(t.elapsed().as_secs_f32())
}

fn state(want: FolderState, secs: u64) -> Result<f32, String> {
    until(
        &format!("{want:?}"),
        secs,
        || matches!(status(), Ok(Some(f)) if f.state == want && f.pending == 0),
    )
}

fn check(ok: bool, d: String) -> Res {
    if ok {
        Ok(d)
    } else {
        Err(d)
    }
}

/// `text` without the person's home, whose last part is their name. The kit masks it as well, but
/// only as it is written: not with the backslashes that `{:?}` and JSON double, nor with `/`.
fn hide(text: &str, home: &str) -> String {
    let sep = ['\\', '/'];
    let parts: Vec<String> = home
        .split(sep)
        .filter(|p| !p.is_empty())
        .map(str::to_lowercase)
        .collect();
    let end = |t: &str| -> Option<usize> {
        let mut rest = t;
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                let after = rest.trim_start_matches(sep);
                if after.len() == rest.len() {
                    return None;
                }
                rest = after;
            }
            let n: usize = rest
                .chars()
                .take(p.chars().count())
                .map(char::len_utf8)
                .sum();
            if rest[..n].to_lowercase() != *p {
                return None;
            }
            rest = &rest[n..];
        }
        Some(t.len() - rest.len())
    };
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        match end(rest).filter(|n| *n > 0) {
            Some(n) => {
                out.push_str("<home>");
                rest = &rest[n..];
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

#[test]
fn a_row_does_not_name_the_person() {
    let home = r"C:\Users\Ann Müller";
    let error = format!(r"{home}\x: no");
    let json = serde_json::to_string(&error).unwrap();
    for t in [
        error.clone(),
        json.clone(),
        format!("{error:?}"),
        format!("{:?}", Err::<(), _>(json)),
        r"\\?\c:\users\ann müller\x".into(),
        "ln: 'C:/Users/Ann Müller/x'".into(),
    ] {
        let h = hide(&t, home);
        assert!(
            h.contains("<home>") && !h.to_lowercase().contains("ann"),
            "{h}"
        );
    }
    assert_eq!(
        hide("/home/ann/x, /home/bob", "/home/ann"),
        "/<home>/x, /home/bob"
    );
    for t in ["", "C:", r"C:\Users", "CUsersAnn Müller", "è 1"] {
        assert_eq!(hide(t, home), t);
    }
    assert_eq!(hide("a/b", ""), "a/b");
}

fn row(step: &str, r: Res) -> bool {
    let (word, d) = match &r {
        Ok(d) => ("PASS", d),
        Err(d) => ("FAIL", d),
    };
    let home = std::env::var(HOME).unwrap_or_default();
    let d = hide(d, &home);
    let d: String = d.replace(char::is_control, " ").chars().take(900).collect();
    println!("ROW sync.{step} {word} {d}");
    r.is_ok()
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| format!("<{e}>"))
}

/// A folder next to the synced one, which the zone tries to reach.
fn outside(dir: &Path) -> PathBuf {
    dir.with_extension("outside")
}

/// The host's folder of the row that syncs a part of /work.
fn part(dir: &Path) -> PathBuf {
    dir.with_extension("part")
}

/// Folder and settings, gone at the end however it ends.
struct Mine(PathBuf);
impl Drop for Mine {
    fn drop(&mut self) {
        svm(&["config", KEY, "--unset"]);
        zone("sandbox", &format!("rm -rf {TOP}"));
        let _ = fs::remove_dir_all(&self.0);
        let _ = fs::remove_dir_all(outside(&self.0));
        let _ = fs::remove_dir_all(part(&self.0));
    }
}

fn refused(home: &Path, vms: &Path) -> Res {
    let mut said = vec![];
    for d in [home.to_owned(), home.join(".ssh"), vms.join("approvals")] {
        let (c, t) = svm(&["config", KEY, d.to_str().unwrap()]);
        if c == 0 || !t.contains("is not synced: ") {
            return Err(format!("exit {c}: {t}"));
        }
        said.push(t.split("is not synced: ").nth(1).unwrap_or("").to_owned());
    }
    // neither a user's name nor a path in the summary
    let short: Vec<_> = said
        .iter()
        .map(|s| s.split(',').next().unwrap_or(""))
        .collect();
    check(
        matches!(status(), Ok(None)),
        format!(
            "the home folder, ~/.ssh and the approvals: {}",
            short.join("; ")
        ),
    )
}

fn start(dir: &Path) -> Res {
    fs::create_dir_all(dir.join(TOP)).unwrap();
    fs::write(dir.join(TOP).join("host.txt"), "from the host").unwrap();
    // the zone's disk outlives a run, and one that was cut off left its files there
    zone(
        "sandbox",
        &format!("rm -rf {TOP} && mkdir -p {TOP}/z && printf zone > {TOP}/z/zone.txt"),
    );
    let t = Instant::now();
    // a run that was cut off may have left another one in the settings
    let (c, said) = svm(&["config", KEY, dir.to_str().unwrap(), "--vm", "/work"]);
    if c != 0 {
        return Err(format!("exit {c}: {said}"));
    }
    state(FolderState::Synced, 60)?;
    let s = t.elapsed().as_secs_f32();
    let there = zone(
        "sandbox",
        &format!("cat {TOP}/host.txt; [ -w {TOP}/host.txt ] && echo ' writable'"),
    );
    let too = zone("trusted", &format!("cat {TOP}/host.txt"));
    let here = read(&dir.join(TOP).join("z").join("zone.txt"));
    let line = svm(&["status"]).1;
    let line = line
        .lines()
        .find(|l| l.contains("accept"))
        .unwrap_or("no line in status");
    check(
        there == "from the host writable" && too == "from the host" && here == "zone" && line.contains("synced"),
        format!("synced after {s:.1} s; in sandbox {there:?}, in trusted {too:?}, here {here:?}; status has its line: {}", line.contains("synced")),
    )
}

/// How long a change takes to the other side, while nothing else happens.
fn both_ways(dir: &Path) -> Res {
    let here = dir.join(TOP);
    let mut t = vec![];
    for i in 0..3 {
        let new = format!("change {i}");
        fs::write(here.join("host.txt"), &new).unwrap();
        t.push(until("a change of the host in the zone", 30, || {
            zone("sandbox", &format!("cat {TOP}/host.txt")) == new
        })?);
        zone("sandbox", &format!("printf '{new}' > {TOP}/z/zone.txt"));
        t.push(until("a change of the zone on the host", 30, || {
            read(&here.join("z").join("zone.txt")) == new
        })?);
    }
    zone("sandbox", &format!("mv {TOP}/z {TOP}/moved"));
    until("a renamed folder", 30, || {
        !here.join("z").exists() && here.join("moved").join("zone.txt").exists()
    })?;
    fs::remove_file(here.join("host.txt")).unwrap();
    until("a delete on the host", 30, || {
        zone("sandbox", &format!("ls {TOP}")) == "moved"
    })?;
    Ok(format!(
        "changes, a rename and a delete arrive; host to zone and back in turn: {t:.1?} s"
    ))
}

/// Changed on both sides while nothing connects them.
fn conflict(dir: &Path) -> Res {
    let here = dir.join(TOP);
    fs::write(here.join("both.txt"), "before").unwrap();
    until("the file", 30, || {
        zone("sandbox", &format!("cat {TOP}/both.txt")) == "before"
    })?;
    state(FolderState::Synced, 30)?;
    let (c, t) = svm(&["config", KEY, "--unset"]);
    if c != 0 || !matches!(status(), Ok(None)) {
        return Err(format!("--unset: exit {c}: {t}"));
    }
    fs::write(here.join("both.txt"), "the person's").unwrap();
    zone(
        "sandbox",
        &format!("printf \"the zone's\" > {TOP}/both.txt"),
    );
    std::thread::sleep(Duration::from_secs(3));
    if read(&here.join("both.txt")) != "the person's" {
        return Err("still synced after --unset".into());
    }
    svm(&["config", KEY, dir.to_str().unwrap()]);
    state(FolderState::Synced, 60)?;
    let copy = fs::read_dir(&here)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains("both.sync-conflict-"));
    let copy = copy.map(|p| read(&p)).unwrap_or("no copy".into());
    let (name, n) = (
        read(&here.join("both.txt")),
        status()?.map_or(0, |f| f.conflict_count),
    );
    let shown = svm(&["status", "-v"]).1.contains("both.sync-conflict-");
    check(
        name == "the zone's" && copy == "the person's" && n == 1 && shown,
        format!("stopped by --unset, changed on both sides, set again: under its name {name:?}, in the copy {copy:?}; conflicts in status: {n}, named with -v: {shown}"),
    )
}

/// What a zone can put there and a host must not get, or not as it is.
fn hostile(dir: &Path) -> Res {
    let secret = outside(dir);
    fs::create_dir_all(&secret).unwrap();
    fs::write(secret.join("secret"), "the host's own").unwrap();
    let out = secret.to_str().unwrap().replace('\\', "/");
    let sh = format!(
        "mkdir -p {TOP}/bad/.git/hooks {TOP}/bad/swap && cd {TOP}/bad && touch .git/hooks/pre-commit \
         && ln -s '{out}' link && ln -s '{out}/secret' link.txt && ln -s ../../../../.. up && mkfifo pipe \
         && touch 'CON' 'aux.txt' 'a:stream' 'back\\slash' 'dot.' 'space ' 'GIT~1' && touch Case case \
         && printf x > swap/f && printf fine > last.txt"
    );
    let e = zone("sandbox", &sh);
    let bad = dir.join(TOP).join("bad");
    until(&format!("the file after them ({e})"), 60, || {
        read(&bad.join("last.txt")) == "fine"
    })?;
    // a directory becomes a link to the outside, and what was in it changes
    zone(
        "sandbox",
        &format!("cd {TOP}/bad && rm -r swap && ln -s '{out}' swap && printf new > last.txt"),
    );
    until("the change after the swap", 60, || {
        read(&bad.join("last.txt")) == "new"
    })?;
    std::thread::sleep(Duration::from_secs(2));
    let mut here: Vec<String> = fs::read_dir(&bad)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    here.sort();
    let outside: Vec<_> = fs::read_dir(&secret).unwrap().flatten().collect();
    let kept = outside.len() == 1 && read(&secret.join("secret")) == "the host's own";
    let _ = fs::remove_dir_all(&secret);
    let seen = zone(
        "sandbox",
        &format!("cat {TOP}/bad/link.txt 2>&1 | head -c 60"),
    );
    let n = status()?.map_or(0, |f| f.skipped_count);
    // one of Case and case may be here, never both; an empty swap may stay
    let extra: Vec<_> = here
        .iter()
        .filter(|n| !["last.txt", "Case", "case", "swap"].contains(&n.as_str()))
        .collect();
    let cases = here
        .iter()
        .filter(|n| n.eq_ignore_ascii_case("case"))
        .count();
    let swap = fs::symlink_metadata(bad.join("swap")).map_or(true, |m| m.is_dir());
    zone("sandbox", &format!("rm -rf {TOP}/bad"));
    check(
        kept && extra.is_empty() && cases < 2 && swap && n >= 10 && !seen.contains("the host's own"),
        format!("links out, a swapped folder, a pipe, .git, device and stream names, two spellings: here {here:?}; outside nothing changed: {kept}; not synced by status: {n}"),
    )
}

/// The zone deletes most of it: a question, and both answers.
fn question(dir: &Path) -> Res {
    let many = dir.join(TOP).join("many");
    fs::create_dir_all(&many).unwrap();
    for i in 0..300 {
        fs::write(many.join(format!("{i}.txt")), format!("{i}")).unwrap();
    }
    let count = |ct: &str| zone(ct, &format!("ls {TOP}/many 2>/dev/null | wc -l"));
    until("300 files in the zone", 60, || count("trusted") == "300")?;
    state(FolderState::Synced, 60)?;
    let del = format!("find {TOP}/many -type f -delete");
    zone("sandbox", &del);
    asked(300)?;
    let kept = fs::read_dir(&many).unwrap().count();
    // the person has to have seen it: without a terminal and its number nothing is done
    let blind = svm(&["sync", "accept"]).0;
    let id = |f: Option<FolderStatus>| f.and_then(|f| f.question).map(|q| q.id).unwrap_or_default();
    let first = id(status()?);
    let (c, t) = svm(&["restore", "accept", "--id", &first]);
    if c != 0 {
        return Err(format!("restore: exit {c}: {t}"));
    }
    until("the files back in the zone", 60, || {
        count("sandbox") == "300"
    })?;
    state(FolderState::Synced, 60)?;
    // all but one: a question's number names exactly its changes
    zone(
        "sandbox",
        &format!("find {TOP}/many -type f ! -name 0.txt -delete"),
    );
    asked(299)?;
    let old = svm(&["sync", "accept", "--id", &first]).0;
    let (c, t) = svm(&["sync", "accept", "--id", &id(status()?)]);
    until(&format!("the deletes here (exit {c}: {t})"), 60, || {
        fs::read_dir(&many).map_or(0, |d| d.count()) == 1
    })?;
    state(FolderState::Synced, 60)?;
    let history = status()?.map_or(0, |f| f.history);
    check(
        kept == 300 && blind != 0 && old != 0 && history > 0,
        format!("300 files deleted in the zone: {kept} kept here while it asks; restore brings them back; sync deletes them here, {history} bytes in the history; refused: sync without a number (exit {blind}), with the number of the question before (exit {old})"),
    )
}

/// All of them: it asks as soon as there are enough, and the zone may still be deleting.
fn asked(n: usize) -> Result<(), String> {
    until(&format!("a question about {n} files"), 60, || {
        matches!(status(), Ok(Some(f)) if f.state == FolderState::Paused && f.question.as_ref().is_some_and(|q| q.deleted == n))
    })
    .map(|_| ())
}

/// Many small files, first from the zone, then from the host.
fn many(dir: &Path, n: usize) -> Res {
    let here = dir.join(TOP);
    let count = |d: &Path| -> usize {
        let sub = fs::read_dir(d).into_iter().flatten().flatten();
        sub.map(|e| fs::read_dir(e.path()).map_or(0, |d| d.count()))
            .sum()
    };
    let make = format!(
        "mkdir -p {TOP}/zone-many && cd {TOP}/zone-many && python3 -c \"import os\nfor i in range({n}):\n  d = str(i // 100); os.makedirs(d, exist_ok=True); open(d + '/' + str(i), 'w').write('x' * 200)\""
    );
    // all at once: the sync is off meanwhile
    svm(&["config", KEY, "--unset"]);
    let e = zone("sandbox", &make);
    for i in 0..n {
        let d = here.join("host-many").join((i / 100).to_string());
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(i.to_string()), "y".repeat(200)).unwrap();
    }
    let t = Instant::now();
    svm(&["config", KEY, dir.to_str().unwrap()]);
    let secs = 120 + n as u64 / 20;
    let mut one = None;
    until(&format!("{n} files each way ({e})"), secs, || {
        let c = count(&here.join("zone-many"));
        if c == n {
            one.get_or_insert(t.elapsed().as_secs_f32());
        }
        c == n
            && matches!(status(), Ok(Some(f)) if f.state == FolderState::Synced && f.pending == 0)
    })?;
    let all = t.elapsed().as_secs_f32();
    let there = zone("sandbox", &format!("find {TOP}/host-many -type f | wc -l"));
    check(
        there == n.to_string(),
        format!("{n} small files each way at once: the zone's were here after {:.1} s, both sides synced after {all:.1} s; the zone has {there} of the host's", one.unwrap_or(0.0)),
    )
}

fn stop(dir: &Path) -> Res {
    let (c, t) = svm(&["config", KEY, "--unset"]);
    let there = zone(
        "sandbox",
        &format!("printf late > {TOP}/late.txt; cat {TOP}/late.txt"),
    );
    std::thread::sleep(Duration::from_secs(4));
    let (none, late) = (
        matches!(status(), Ok(None)),
        dir.join(TOP).join("late.txt").exists(),
    );
    check(
        c == 0 && none && there == "late" && !late,
        format!("--unset: exit {c} {t}; no folder in status: {none}; a later file of the zone ({there:?} there) came over: {late}"),
    )
}

/// A folder in /work, another one of the host for it, and what the zone can do to the way there.
fn zone_folder(dir: &Path) -> Res {
    let here = part(dir);
    fs::create_dir_all(&here).unwrap();
    fs::write(here.join("host.txt"), "from the host").unwrap();
    let e = zone(
        "sandbox",
        &format!(
            "cd {TOP} && mkdir -p in/shop/.cache in/other away/shop && printf zone > in/shop/zone.txt \
             && touch in/shop/.cache/x in/other/x && printf no > away/shop/away.txt"
        ),
    );
    let to = here.to_str().unwrap();
    let bad = svm(&["config", KEY, to, "--vm", "/work/../etc"]).0;
    let (c, said) = svm(&["config", KEY, to, "--vm", &format!("/work/{TOP}/in/shop")]);
    if c != 0 {
        return Err(format!("exit {c}: {said} ({e})"));
    }
    state(FolderState::Synced, 60)?;
    let list = || {
        let mut v: Vec<String> = fs::read_dir(&here)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let first = list();
    let there = zone("sandbox", &format!("cat {TOP}/in/shop/host.txt"));
    zone(
        "sandbox",
        &format!("cd {TOP} && mv in was && ln -s away in"),
    );
    let noticed = until(
        "the folder that became a link",
        30,
        || matches!(status(), Ok(Some(f)) if f.state != FolderState::Synced && f.error.is_some()),
    )?;
    fs::write(here.join("late.txt"), "late").unwrap();
    std::thread::sleep(Duration::from_secs(5));
    let away = zone("sandbox", &format!("ls {TOP}/away/shop"));
    let second = list();
    zone("sandbox", &format!("cd {TOP} && rm in && mv was in"));
    until("the file after it is back", 60, || {
        zone("sandbox", &format!("cat {TOP}/in/shop/late.txt")) == "late"
    })?;
    state(FolderState::Synced, 60)?;
    check(
        bad != 0
            && first == ["host.txt", "zone.txt"]
            && there == "from the host"
            && away == "away.txt"
            && second == ["host.txt", "late.txt", "zone.txt"],
        format!("only the named folder: here {first:?}, there {there:?}; a link on the way to it, noticed after {noticed:.1} s: here {second:?}, behind the link {away:?}; back again, it goes on; a path out of /work: exit {bad}"),
    )
}

#[test]
#[ignore = "needs running VMs"]
fn rows() {
    let env = |k: &str| PathBuf::from(std::env::var_os(k).unwrap_or_else(|| panic!("no {k}")));
    let (vms, config) = (env("SEKIMORE_VM_HOME"), env("SEKIMORE_VM_CONFIG"));
    // without the paths, which would name the person
    assert!(
        vms.parent() == config.parent(),
        "not the acceptance's own settings"
    );
    let home = env(HOME);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let dir = dir.join(format!("sync-accept-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mine = Mine(dir.clone());
    println!();
    row("refused", refused(&home, &vms));
    if row("start", start(&dir)) {
        row("both-ways", both_ways(&dir));
        row("conflict", conflict(&dir));
        row("hostile", hostile(&dir));
        row("question", question(&dir));
        let n = std::env::var("SVM_SYNC_FILES")
            .ok()
            .and_then(|n| n.parse().ok());
        row("many", many(&dir, n.unwrap_or(5000)));
        row("stop", stop(&dir));
        row("zone-folder", zone_folder(&dir));
    }
    drop(mine);
    println!("DONE");
}
