//! The acceptance rows of `exec` and `shell`, on a machine whose VMs run (SEKIMORE_VM_HOME says
//! where): the same on Windows and macOS. test/accept/enter.ps1 runs it and takes its lines:
//!
//! ```text
//! cargo test -p sekimore-vm --test live -- --ignored --nocapture
//! ROW enter.<step> PASS|FAIL|INFO <detail>
//! ```

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod terminal;
use terminal::{program, Terminal};

struct Out {
    code: Option<i32>,
    out: Vec<u8>,
    err: String,
}

impl Out {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).into_owned()
    }
    fn all(&self) -> String {
        format!(
            "exit {:?}, stdout {:?}, stderr {:?}",
            self.code,
            self.text(),
            self.err
        )
    }
}

fn exec(args: &[&str], stdin: &[u8]) -> Out {
    client("exec", args, stdin)
}

fn client(command: &str, args: &[&str], stdin: &[u8]) -> Out {
    let mut c = Command::new(program())
        .arg(command)
        .args(args)
        .env("SVM_CANARY", "from-the-host")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut i, stdin) = (c.stdin.take().unwrap(), stdin.to_vec());
    std::thread::spawn(move || i.write_all(&stdin));
    let o = c.wait_with_output().unwrap();
    Out {
        code: o.status.code(),
        out: o.stdout,
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn row(step: &str, r: Result<String, String>) {
    let (word, d) = match &r {
        Ok(d) => ("PASS", d),
        Err(d) => ("FAIL", d),
    };
    let d: String = d.replace(char::is_control, " ").chars().take(700).collect();
    println!("ROW enter.{step} {word} {d}");
}

fn check(ok: bool, d: String) -> Result<String, String> {
    if ok {
        Ok(d)
    } else {
        Err(d)
    }
}

/// How many processes of the zone have `tag` in their command line. `[x]` keeps the search from
/// finding itself.
fn running(zone: &str, tag: &str) -> usize {
    let p = format!("[{}]{}", &tag[..1], &tag[1..]);
    let o = exec(&[zone, "--root", "--", "pgrep", "-fc", &p], b"");
    o.text().trim().parse().unwrap_or(usize::MAX)
}

fn until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn streams(zone: &str) -> Result<String, String> {
    let sh = "cat /etc/sekivm-container; id -un; id -nG; pwd; echo $HOME; echo oops >&2; exit 7";
    let o = exec(&[zone, "--", "sh", "-c", sh], b"");
    let t = o.text();
    let l: Vec<&str> = t.lines().collect();
    let ok = l.len() == 5
        && [l[0], l[1], l[3], l[4]] == [zone, "dev", "/work", "/home/dev"]
        && l[2].split(' ').any(|g| g == "docker")
        && o.err == "oops\n"
        && o.code == Some(7);
    check(ok, o.all())
}

fn bytes() -> Result<String, String> {
    // every byte, no pattern a transfer could hide behind; larger than all buffers on the way
    let mut x = 1u32;
    let data: Vec<u8> = (0..8 << 20)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .collect();
    let t = Instant::now();
    let o = exec(&["sandbox", "--", "cat"], &data);
    let s = t.elapsed().as_secs_f32();
    let d = format!(
        "{} of {} bytes back in {s:.1} s, exit {:?} {}",
        o.out.len(),
        data.len(),
        o.code,
        o.err
    );
    check(o.out == data && o.code == Some(0), d)
}

fn arguments() -> Result<String, String> {
    let args = [
        "a b",
        "$HOME",
        "",
        "*",
        "\"q\"",
        "two\nlines",
        "-n",
        "--root",
        "back\\",
    ];
    let o = exec(&[&["sandbox", "printf", "%s|"][..], &args].concat(), b"");
    // and a command that begins with a dash is a command
    let dash = exec(&["sandbox", "--", "--help"], b"");
    check(
        o.text() == args.join("|") + "|" && dash.code == Some(127),
        format!("{}; -- --help: {}", o.all(), dash.all()),
    )
}

/// 200 kB into the terminal at once: to a program that reads, and to one that does not and whose
/// window is then closed. The way in works on.
fn paste(home: &std::path::Path) -> Result<String, String> {
    let text = "0123456789".repeat(20_000);
    let sum = exec(&["sandbox", "--", "sha256sum"], text.as_bytes()).text();
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send("stty raw -echo; echo go-$((40+2)); head -c 200000 | sha256sum; stty sane\r");
    t.see("go-42", 20)?;
    t.send(&text);
    t.see(&sum[..64], 60)?;
    t.send("exit\r");
    let code = t.exit_code(20);
    let (started, gone) = unread(home, &text)?;
    check(
        code == Some(0) && started && gone,
        format!("200000 bytes arrived unchanged; unread by sleep, the window closed: it ran {started}, ended {gone}"),
    )
}

/// Closes the window while its program has not read what was typed: did it run, and end?
fn unread(home: &std::path::Path, text: &str) -> Result<(bool, bool), String> {
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send("stty raw -echo; echo go-$((40+2)); sleep 4274\r");
    t.see("go-42", 20)?;
    t.send(text);
    std::thread::sleep(Duration::from_secs(1));
    let started = running("sandbox", "sleep 4274") == 1;
    t.close();
    let gone = until(20, || running("sandbox", "sleep 4274") == 0);
    Ok((started, gone))
}

fn root() -> Result<String, String> {
    let o = exec(
        &[
            "sandbox",
            "--root",
            "--",
            "sh",
            "-c",
            "id -u; cat /proc/self/uid_map",
        ],
        b"",
    );
    // root of the container only: its uid 0 is another one outside
    let t = o.text();
    let mut w = t.split_whitespace();
    let ok = w.next() == Some("0") && w.next() == Some("0") && w.next().is_some_and(|u| u != "0");
    check(ok, o.all())
}

fn codes() -> Result<String, String> {
    let c = |a: &[&str]| exec(&[&["sandbox", "--"], a].concat(), b"").code;
    let got = [
        c(&["true"]),
        c(&["sh", "-c", "exit 255"]),
        c(&["sh", "-c", "kill -9 $$"]),
        c(&["/no/such"]),
    ];
    check(
        got == [Some(0), Some(255), Some(137), Some(127)],
        format!("exit 0, exit 255, killed by 9, no such program: {got:?}"),
    )
}

/// The command ends with its client, also one that ignores the hang-up. It leaves nothing to
/// clean up: what it starts ends within half a second.
fn killed() -> Result<String, String> {
    let sh = "trap '' HUP TERM INT; while :; do sleep 0.5; done # svm-4271";
    let mut c = Command::new(program())
        .args(["exec", "sandbox", "--", "sh", "-c", sh])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let started = until(20, || running("sandbox", "svm-4271") > 0);
    let _ = c.kill();
    let _ = c.wait();
    let gone = until(20, || running("sandbox", "svm-4271") == 0);
    check(
        started && gone,
        format!("the client killed: its command, which ignores the hang-up, ran {started}, ended {gone}"),
    )
}

/// The shell's own descriptors, one a line, then ".". A simple command: in a pipeline (`ls | tr`) the
/// shell holds the pipe's ends while ls looks, and ls may see 3 and 4 (dash, a busy VM).
const OWN_FDS: &str = "ls /proc/$$/fd; echo .";

/// The output of [`OWN_FDS`] and what follows it: the descriptors on one line, then the other lines.
fn fds_first(t: &str) -> Vec<String> {
    let mut lines = t.lines().map(str::trim);
    let fds: Vec<&str> = lines.by_ref().take_while(|l| *l != ".").collect();
    std::iter::once(fds.join(" "))
        .chain(lines.map(String::from))
        .collect()
}

/// What a session shows the sandbox. The same two lists in the VM do show the way in: the control,
/// which the script brings in SVM_VM_SEES.
fn way_in() -> Result<String, String> {
    let sh = format!(
        "{OWN_FDS}; env | grep -c -e CANARY -e SSH -e SEKIMORE; \
         grep -cE '[s]ekivm|[i]ncus' /proc/net/unix; ps -eo args | grep -cE '[s]ekivm|[i]ncus'; \
         grep -c /run/ /proc/net/unix; ps -eo args | grep -c '[s]ystemd'"
    );
    let o = exec(&["sandbox", "--root", "--", "sh", "-c", &sh], b"");
    let (t, vm) = (o.text(), std::env::var("SVM_VM_SEES").unwrap_or_default());
    let l = fds_first(&t);
    let l: Vec<&str> = l.iter().map(String::as_str).collect();
    let some = |s: &str| s.parse::<u32>().is_ok_and(|n| n > 0);
    let vm: Vec<&str> = vm.split_whitespace().collect();
    let ok = l.len() == 6
        && l[..4] == ["0 1 2", "0", "0", "0"]
        && some(l[4])
        && some(l[5])
        && vm.len() == 2
        && vm.iter().all(|n| some(n));
    check(
        ok,
        format!(
            "in sandbox: descriptors, variables of the host, sockets and processes of the way in \
             (want 0 1 2, 0, 0, 0), then all sockets and systemd's processes (some): {l:?}; the \
             way in's in the VM (some): {vm:?} {}",
            o.err
        ),
    )
}

fn shell(home: &std::path::Path) -> Result<String, String> {
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send("echo at $(stty size) $(id -un) $(tty) $TERM\r");
    t.see("at 33 77 dev /dev/pts/", 20)?;
    t.resize(40, 100);
    std::thread::sleep(Duration::from_secs(1));
    t.send("echo at $(stty size)\r");
    t.see("at 40 100", 20)?;
    t.send("sleep 4272\r");
    std::thread::sleep(Duration::from_secs(1));
    t.send("\x03");
    t.send("echo code-$?-$((40+2))\r");
    t.see("code-130-42", 20)?;
    // the clipboard and the title: what comes out has no trace of them
    t.send("printf 'A\\033]0;svm-%s\\007\\033]52;c;svm-%s\\007B-%s\\n' $((70+7)) $((80+8)) $((90+9))\r");
    t.see("AB-99", 20)?;
    let s = t.seen();
    if s.contains("svm-77") || s.contains("svm-88") {
        return Err(format!("the title or the clipboard went through: {s:?}"));
    }
    // the control: the same bytes uncleaned do show
    let cmd = "printf 'A\\033]0;svm-%s\\007\\033]52;c;svm-%s\\007B-%s\\n' 77 88 99";
    let raw = Terminal::start(home, &["exec", "sandbox", "--raw", "--", "sh", "-c", cmd]);
    raw.see("svm-77", 20)
        .map_err(|e| format!("no title without cleaning either: {e}"))?;
    t.send("yes\r");
    std::thread::sleep(Duration::from_secs(2));
    let t0 = Instant::now();
    t.send("\x03");
    t.send("echo flood-$((1+1))\r");
    t.see("flood-2", 60)?;
    let flood = t0.elapsed().as_secs_f32();
    t.send("exit 9\r");
    let code = t.exit_code(20);
    check(
        code == Some(9) && t.at_rest(),
        format!("a login shell of dev with the window's size, 33x77 then 40x100; Ctrl-C ends sleep (130), and a flood of output in {flood:.1} s; title and clipboard dropped, which --raw lets through; exit 9 comes back as {code:?}"),
    )
}

fn closed(home: &std::path::Path) -> Result<String, String> {
    let mut t = Terminal::start(home, &["shell", "trusted", "--root"]);
    t.see("# ", 30)?;
    t.send("sleep 4273\r");
    let started = until(20, || running("trusted", "sleep 4273") == 1);
    t.close();
    let gone = until(20, || running("trusted", "sleep 4273") == 0);
    check(
        started && gone,
        format!("the window closed while a program ran in trusted's shell: started {started}, ended {gone}"),
    )
}

/// Stands in for ~/.ssh/config, which is not touched here.
fn own_config(home: &std::path::Path) -> std::path::PathBuf {
    home.join("enter-ssh-config")
}

/// Sets SSH up with a person's configuration that says `more` after the Include line.
fn ssh_set_up(home: &std::path::Path, more: &str) -> Result<(), String> {
    let own = own_config(home);
    std::fs::write(&own, "").map_err(|e| e.to_string())?;
    let o = Command::new(program())
        .args(["ssh-config", "--sandbox", "--file"])
        .arg(&own)
        .output()
        .map_err(|e| e.to_string())?;
    let t = String::from_utf8_lossy(&o.stdout).into_owned();
    let Some(line) = t.lines().find(|l| l.starts_with("  Include ")) else {
        let e = String::from_utf8_lossy(&o.stderr).into_owned();
        return Err(format!("no Include line: {t} {e}"));
    };
    std::fs::write(&own, format!("{line}\n{more}\n")).map_err(|e| e.to_string())
}

/// What the check refused, for a public log: the file is of a person's computer, so nothing but the
/// names of options is said, and how many lines there were besides.
fn options(err: &str) -> String {
    let (mut names, mut others, mut in_list) = (Vec::new(), 0, false);
    for l in err.lines().map(str::trim_end) {
        if l.starts_with("sekimore-vm: ") && l.contains(" changes the connection to ") {
            in_list = true;
            continue;
        }
        in_list &= !l.starts_with("Put the Include line");
        let word = l.strip_prefix("  ").and_then(|l| l.split(' ').next());
        match word {
            Some(w)
                if in_list
                    && !w.is_empty()
                    && (w == "Match" || w.bytes().all(|b| b.is_ascii_lowercase())) =>
            {
                names.push(w)
            }
            _ => others += 1,
        }
    }
    format!("refused {names:?}, {others} other lines")
}

#[test]
fn the_descriptors_come_on_one_line() {
    assert_eq!(fds_first("0\n1\n2\n.\n0\n3\n"), ["0 1 2", "0", "3"]);
    assert_eq!(fds_first("0\n1\n2\n3\n4\n.\n"), ["0 1 2 3 4"]);
    assert_eq!(fds_first(""), [""]);
}

/// The way in's probe of descriptors sees the shell's own only, also when the shell is slow to close
/// a pipe's ends (it was "0 1 2 3 4" once on a busy VM with `ls | tr`).
#[cfg(target_os = "linux")]
#[test]
fn the_probe_of_descriptors_sees_no_pipe_of_its_own() {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new("sh");
    c.args(["-c", &format!("for i in $(seq 300); do {OWN_FDS}; done")])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // sh starts with 0 1 2 only, as in sandbox: not with what the test's runner left open
    // SAFETY: close_range is async-signal-safe and touches no memory
    unsafe {
        c.pre_exec(
            || match libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            },
        );
    }
    let o = c.output().unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    let runs: Vec<&str> = t.split(".\n").filter(|r| !r.is_empty()).collect();
    assert_eq!(runs.len(), 300);
    assert!(runs.iter().all(|r| *r == "0\n1\n2\n"), "{runs:?}");
}

#[test]
fn nothing_of_a_persons_files_gets_into_the_row() {
    let refused = "sekimore-vm: ssh-proxy: the ssh configuration changes the connection to sekimore-vm.sandbox:\r\n  \
                   sendenv ALICE_CORP\r\n  Match exec \"corp\"   (/etc/ssh/alice-corp.conf line 3)\r\n\
                   Put the Include line first in /home/alice/c, and keep what changes it from the zones:\r\n  \
                   Host * !sekimore-vm.*                for: Host *\r\n";
    for (err, want) in [
        ("", "refused [], 0 other lines"),
        (
            "/etc/ssh/alice-corp.conf: line 3: Bad configuration option: x\n",
            "refused [], 1 other lines",
        ),
        (
            "alice@db.corp.example is here\n  alice\n",
            "refused [], 2 other lines",
        ),
        (refused, "refused [\"sendenv\", \"Match\"], 2 other lines"),
    ] {
        assert_eq!(options(err), want);
    }
}

/// The configuration that this system has for everybody passes the check of its own ssh.
fn ssh_plain(home: &std::path::Path) -> Result<String, String> {
    let system = match std::env::var("ProgramData") {
        Ok(d) if cfg!(windows) => format!("{}/ssh/ssh_config", d.replace('\\', "/")),
        _ => "/etc/ssh/ssh_config".into(),
    };
    let there = std::path::Path::new(&system).exists();
    ssh_set_up(home, &format!("Include \"{system}\""))?;
    let v = Command::new("ssh").arg("-V").output();
    let v = v.map_or_else(
        |e| e.to_string(),
        |o| String::from_utf8_lossy(&o.stderr).trim().into(),
    );
    let o = ssh(home, &[], "sekimore-vm.sandbox", "echo in");
    ssh_set_up(home, "")?;
    check(
        o.text() == "in\n" && o.code == Some(0),
        format!(
            "{v}, {system} there: {there}, exit {:?}, {}",
            o.code,
            options(&o.err)
        ),
    )
}

/// A person's `Host *` that would open a way back: no connection, and the reason.
fn ssh_person(home: &std::path::Path) -> Result<String, String> {
    let h = "sekimore-vm.sandbox";
    ssh_set_up(
        home,
        "Host *\n  RemoteForward 18272 127.0.0.1:9\n  SendEnv SVM_SECRET",
    )?;
    let bad = ssh(home, &[], h, "echo in");
    ssh_set_up(
        home,
        "Host * !sekimore-vm.*\n  RemoteForward 18272 127.0.0.1:9",
    )?;
    let good = ssh(home, &[], h, "echo in");
    let ok = bad.out.is_empty()
        && bad.err.contains("remoteforward 18272")
        && bad.err.contains("sendenv SVM_SECRET")
        && good.text() == "in\n"
        && good.code == Some(0);
    check(
        ok,
        format!(
            "with Host *: {}; with Host * !sekimore-vm.*: {}",
            bad.all(),
            good.all()
        ),
    )
}

fn ssh(home: &std::path::Path, args: &[&str], host: &str, cmd: &str) -> Out {
    let o = Command::new("ssh")
        .arg("-F")
        .arg(own_config(home))
        .args(args)
        .args([host, cmd])
        .stdin(Stdio::null())
        .output();
    match o {
        Ok(o) => Out {
            code: o.status.code(),
            out: o.stdout,
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        },
        Err(e) => Out {
            code: None,
            out: vec![],
            err: format!("ssh: {e}"),
        },
    }
}

fn ssh_session(home: &std::path::Path, zone: &str) -> Result<String, String> {
    let h = format!("sekimore-vm.{zone}");
    let t = Instant::now();
    let o = ssh(
        home,
        &[],
        &h,
        "cat /etc/sekivm-container; id -un; id -nG; echo oops >&2; exit 7",
    );
    let s = t.elapsed().as_secs_f32();
    let t = o.text();
    let l: Vec<&str> = t.lines().collect();
    let ok = l.len() == 3
        && l[..2] == [zone, "dev"]
        && l[2].split(' ').any(|g| g == "docker")
        && o.err == "oops\n"
        && o.code == Some(7);
    check(ok, format!("without a question, {s:.1} s: {}", o.all()))
}

/// What the gateway sets for git has quotes that git needs: without one of them each command of git
/// stops. `SVM_GIT_SUM` is the value's sum, from its file in the VM.
fn variables(home: &std::path::Path) -> Result<String, String> {
    let sum = std::env::var("SVM_GIT_SUM").unwrap_or_default();
    let sum = sum.trim();
    let cmd = "printf %s \"$GIT_CONFIG_PARAMETERS\" | sha256sum | cut -c1-16; \
               git config --list > /dev/null; echo git-$?";
    let want = format!("{sum}\ngit-0\n");
    let by_exec = exec(&["sandbox", "--", "sh", "-c", cmd], b"");
    let by_ssh = ssh(home, &[], "sekimore-vm.sandbox", cmd);
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send(&format!("{cmd}\r"));
    let by_shell = t.see("git-0", 20).and_then(|_| t.see(sum, 1));
    t.send("exit\r");
    // of nothing: the file has no such line
    let some = sum.len() == 16 && sum != "e3b0c44298fc1c14";
    check(
        some && by_exec.text() == want && by_ssh.text() == want && by_shell.is_ok(),
        format!(
            "want {want:?}; exec: {}; ssh: {}; shell: {by_shell:?}",
            by_exec.all(),
            by_ssh.all()
        ),
    )
}

/// GET / of a port of the zone through ssh's SOCKS port, as VS Code reaches its server.
fn through_socks(socks: u16, port: u16) -> std::io::Result<String> {
    use std::io::Read;
    let mut c = std::net::TcpStream::connect(("127.0.0.1", socks))?;
    c.set_read_timeout(Some(Duration::from_secs(20)))?;
    c.write_all(&[5, 1, 0])?;
    let mut b = [0u8; 2];
    c.read_exact(&mut b)?;
    c.write_all(&[&[5, 1, 0, 1, 127, 0, 0, 1][..], &port.to_be_bytes()].concat())?;
    let mut b = [0u8; 10];
    c.read_exact(&mut b)?;
    if b[1] != 0 {
        return Err(std::io::Error::other(format!("SOCKS answer {}", b[1])));
    }
    c.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
    let mut s = String::new();
    c.read_to_string(&mut s)?;
    Ok(s)
}

/// What VS Code does: starts a server that outlives the connection, and reaches it over another.
fn ssh_editor(home: &std::path::Path) -> Result<String, String> {
    let h = "sekimore-vm.sandbox";
    let start = "d=$(mktemp -d); echo svm-$((40+2)) > $d/index.html; cd $d; \
                 setsid nohup timeout 90 python3 -m http.server 18271 --bind 127.0.0.1 >/dev/null 2>&1 < /dev/null & sleep 1; echo up";
    let o = ssh(home, &[], h, start);
    if o.text() != "up\n" {
        return Err(format!("the server did not start: {}", o.all()));
    }
    let socks = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_err(|e| e.to_string())?
        .port();
    let mut c = Command::new("ssh")
        .arg("-F")
        .arg(own_config(home))
        .args(["-N", "-D", &format!("127.0.0.1:{socks}"), h])
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut got = String::new();
    let ok = until(20, || {
        got = through_socks(socks, 18271).unwrap_or_else(|e| e.to_string());
        got.contains("svm-42")
    });
    let _ = c.kill();
    let _ = c.wait();
    check(
        ok,
        format!(
            "a server started over one connection answers over the SOCKS port of the next: {got:?}"
        ),
    )
}

fn ssh_refused(home: &std::path::Path) -> Result<String, String> {
    let h = "sekimore-vm.sandbox";
    let fail = [
        "-o",
        "ExitOnForwardFailure=yes",
        "-R",
        "127.0.0.1:18272:127.0.0.1:9",
    ];
    let r = ssh(home, &fail, h, "echo in");
    let root = ssh(home, &["-l", "root"], h, "echo in");
    let ok = r.out.is_empty()
        && r.err.contains("forwarding failed")
        && root.out.is_empty()
        && root.err.contains("Permission denied");
    check(
        ok,
        format!(
            "a port of the zone to the host (-R): {}; root: {}",
            r.all(),
            root.all()
        ),
    )
}

/// An image of sandbox's own busybox, so that a build needs nothing from outside.
const BASE: &str = r#"d=$(mktemp -d); mkdir -p "$d/bin" "$d/etc" "$d/tmp"; cp "$(command -v busybox)" "$d/bin/busybox"
for a in sh cat id sleep mkdir chown; do ln -s busybox "$d/bin/$a"; done
tar -C "$d" -c . | docker import - svm-build-base; rm -r "${d:?}""#;

/// When sandbox's init started: another one after a restart.
fn init_of_sandbox() -> String {
    let o = exec(&["sandbox", "--", "cat", "/proc/1/stat"], b"").text();
    let after_name = o.rsplit(')').next().unwrap_or_default();
    after_name
        .split_whitespace()
        .nth(19)
        .unwrap_or("none")
        .into()
}

fn build(file: &str, more: &[&str]) -> Out {
    let args = [&["sandbox", "--file", "-"][..], more].concat();
    client("build", &args, file.as_bytes())
}

/// A failed build and one whose client is killed: sandbox runs on as it was.
fn build_ends_early() -> [Result<String, String>; 2] {
    let base = exec(&["sandbox", "--", "sh", "-ec", BASE], b"");
    let before = init_of_sandbox();
    let o = build(
        "FROM svm-build-base\nRUN echo this-step-fails; exit 7\n",
        &[],
    );
    let log = client("build", &["sandbox", "--log"], b"").text();
    let after = init_of_sandbox();
    let fails = check(
        o.code == Some(1)
            && o.err.contains("[2/2] RUN echo this-step-fails")
            && o.err.contains("the sandbox in use stays as it is")
            && log.contains("this-step-fails")
            && before != "none"
            && before == after,
        format!(
            "the step is named: exit {:?}, {:?}; sandbox's init {before} -> {after}; its base {:?}",
            o.code, o.err, base.err
        ),
    );
    let mut c = Command::new(program())
        .args(["build", "sandbox", "--file", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let file = b"FROM svm-build-base\nRUN sleep 4276\n";
    c.stdin.take().unwrap().write_all(file).unwrap();
    let ran = until(60, || running("sandbox", "sleep 4276") > 0);
    let _ = c.kill();
    let _ = c.wait();
    let mut last = String::new();
    let told = until(60, || {
        let log = client("build", &["sandbox", "--log"], b"").text();
        last = log.lines().last().unwrap_or_default().into();
        last.contains("cancelled after")
    });
    let gone = until(20, || running("sandbox", "sleep 4276") == 0);
    let after = init_of_sandbox();
    let cancelled = check(
        ran && told && gone && before == after,
        format!("the client killed: the step ran {ran}, ended {gone}; the log ends with {last:?}; sandbox's init {before} -> {after}"),
    );
    [fails, cancelled]
}

const DOCKERFILE: &str = "FROM svm-build-base
ARG GREETING
RUN mkdir -p /home/builder && echo \"builder:x:1234:1235::/home/builder:/bin/sh\" > /etc/passwd
RUN echo \"$GREETING\" > /home/builder/greeting && chown -R 1234:1235 /home/builder
ENV COLOUR=\"dark blue\" PATH=\"/opt/svm-tool/bin:/usr/bin:/bin\"
USER builder
";
/// The home of [`DOCKERFILE`]'s user. /home is kept from one container to the next, and a home that
/// is there already is not taken from the image: so not `tester`, which zones-check.sh builds with a
/// home of root's, and none left from an earlier run.
const BUILT_HOME: &str = "/home/builder";
/// The image's own directory on the PATH of [`DOCKERFILE`].
const TOOL_DIR: &str = "/opt/svm-tool/bin";

/// The first half of `enter.build`, whose second is [`rebuilt`] after sandbox's restart.
fn build_works() -> Result<String, String> {
    let work = "echo kept > /work/svm-kept; echo kept > /home/dev/svm-kept";
    let kept = exec(&["sandbox", "--", "sh", "-c", work], b"");
    let gone = exec(&["sandbox", "--root", "--", "rm", "-rf", BUILT_HOME], b"");
    let o = build(DOCKERFILE, &["--build-arg", "GREETING=hello there"]);
    let ok = kept.code == Some(0)
        && gone.code == Some(0)
        && o.code == Some(0)
        && o.text().contains("RUN mkdir")
        && o.err.contains("the new sandbox is ready")
        && exec(&["sandbox", "--", "id", "-un"], b"").text() == "dev\n";
    check(ok, format!("exit {:?}, {:?}", o.code, o.err))
}

/// `exec` and `shell` in the container that [`build_works`] built.
#[test]
#[ignore = "needs running VMs, and sandbox started again after a build"]
fn rebuilt() {
    let home = PathBuf::from(std::env::var_os("SEKIMORE_VM_HOME").expect("SEKIMORE_VM_HOME"));
    println!();
    row("build", in_the_built_one(&home));
    if let Err(e) = ssh_set_up(&home, "") {
        println!("ssh-config: {e}");
    }
    row("build.ssh", ssh_built(&home));
    row("build.path", same_path(&home));
    let _ = Command::new(program())
        .args(["ssh-config", "--remove"])
        .status();
    let _ = std::fs::remove_file(own_config(&home));
}

/// ssh into the container that [`build_works`] built: the client says "dev", the session is the
/// image's user with its home and ENV. That image has no glibc, which the script that starts sshd
/// says on stderr.
fn ssh_built(home: &std::path::Path) -> Result<String, String> {
    let t = Instant::now();
    let o = ssh(
        home,
        &[],
        "sekimore-vm.sandbox",
        "id -u; id -un; pwd; echo $HOME $COLOUR; cat ~/greeting /work/svm-kept; echo oops >&2; exit 7",
    );
    let s = t.elapsed().as_secs_f32();
    let want = "1234\nbuilder\n/home/builder\n/home/builder dark blue\nhello there\nkept\n";
    check(
        o.text() == want && o.code == Some(7) && o.err.ends_with("oops\n"),
        format!("without a question, {s:.1} s: {}", o.all()),
    )
}

/// `exec`, `shell`, ssh and the login shell that VS Code asks for the environment see one PATH in
/// that container: the image's, with its own directory on it.
fn same_path(home: &std::path::Path) -> Result<String, String> {
    let by_exec = exec(&["sandbox", "--", "sh", "-c", "echo \"$PATH\""], b"");
    let path = by_exec.text().trim_end_matches('\n').to_owned();
    let by_ssh = ssh(home, &[], "sekimore-vm.sandbox", "echo \"$PATH\"");
    let by_login = ssh(
        home,
        &[],
        "sekimore-vm.sandbox",
        "\"$SHELL\" -lc 'echo \"$PATH\"'",
    );
    // compared in the shell: a long line comes back from a terminal broken, on Windows re-drawn
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send(&format!(
        "case \"$PATH\" in '{path}') echo pa''th-same ;; *) echo pa''th-not-$((6*7)) ;; esac\r"
    ));
    let by_shell = match (t.see("path-same", 20), t.see("path-not-42", 0)) {
        (Ok(()), _) => "the same".to_owned(),
        (_, Ok(())) => "another".to_owned(),
        (Err(e), _) => e,
    };
    t.send("exit\r");
    check(
        path.split(':').any(|d| d == TOOL_DIR)
            && by_ssh.text() == by_exec.text()
            && by_login.text() == by_exec.text()
            && by_shell == "the same",
        format!(
            "exec: {}; ssh: {}; ssh, $SHELL -lc: {}; shell: {by_shell}",
            by_exec.all(),
            by_ssh.all(),
            by_login.all()
        ),
    )
}

fn in_the_built_one(home: &std::path::Path) -> Result<String, String> {
    let sh = "id -u; id -g; id -un; pwd; echo $HOME $COLOUR; cat ~/greeting /work/svm-kept; echo mine > ~/new && cat ~/new";
    let o = exec(&["sandbox", "--", "sh", "-c", sh], b"");
    let want = "1234\n1235\nbuilder\n/work\n/home/builder dark blue\nhello there\nkept\nmine\n";
    // dev's home is dev's: the image's user may not look into it, root does
    let root = exec(
        &[
            "sandbox",
            "--root",
            "--",
            "sh",
            "-c",
            "id -u; cat /home/dev/svm-kept",
        ],
        b"",
    );
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send("echo $((40+2)) $COLOUR\r");
    t.see("42 dark blue", 20)?;
    t.send("exit\r");
    let code = t.exit_code(20);
    check(
        o.text() == want && root.text() == "0\nkept\n" && code == Some(0),
        format!(
            "exec: {}; as root: {}; shell ended with {code:?}",
            o.all(),
            root.all()
        ),
    )
}

/// For `enter.down`: Incus keeps the operation of such a session until the VM stops (Issue #128).
#[test]
#[ignore = "needs running VMs"]
fn leftover() {
    let home = PathBuf::from(std::env::var_os("SEKIMORE_VM_HOME").expect("SEKIMORE_VM_HOME"));
    assert_eq!(
        unread(&home, &"0123456789".repeat(20_000)),
        Ok((true, true))
    );
}

#[test]
#[ignore = "needs running VMs"]
fn rows() {
    let home = PathBuf::from(std::env::var_os("SEKIMORE_VM_HOME").expect("SEKIMORE_VM_HOME"));
    println!();
    row("exec.sandbox", streams("sandbox"));
    row("exec.trusted", streams("trusted"));
    row("exec.bytes", bytes());
    row("exec.arguments", arguments());
    row("exec.codes", codes());
    row("exec.root", root());
    row("exec.killed", killed());
    row("way-in", way_in());
    row("shell", shell(&home));
    row("shell.closed", closed(&home));
    row("shell.paste", paste(&home));
    if let Err(e) = ssh_set_up(&home, "") {
        println!("ssh-config: {e}");
    }
    row("ssh.sandbox", ssh_session(&home, "sandbox"));
    row("ssh.trusted", ssh_session(&home, "trusted"));
    row("variables", variables(&home));
    row("ssh.editor", ssh_editor(&home));
    row("ssh.refused", ssh_refused(&home));
    row("ssh.plain", ssh_plain(&home));
    row("ssh.person", ssh_person(&home));
    let gone = Command::new(program())
        .args(["ssh-config", "--remove"])
        .status()
        .unwrap();
    let _ = std::fs::remove_file(own_config(&home));
    let left = std::fs::read_dir(home.join("ssh")).map_or(0, |d| d.count());
    row(
        "ssh.removed",
        check(gone.success() && left == 0, format!("files left: {left}")),
    );
    let mut ms: Vec<u128> = (0..7)
        .map(|_| {
            let t = Instant::now();
            exec(&["sandbox", "--", "true"], b"");
            t.elapsed().as_millis()
        })
        .collect();
    ms.sort();
    println!(
        "ROW enter.time INFO exec sandbox -- true: median {} ms of {ms:?}",
        ms[3]
    );
    let [fails, cancelled] = build_ends_early();
    row("build.fails", fails);
    row("build.cancelled", cancelled);
    row("build.made", build_works());
    println!("DONE");
}
