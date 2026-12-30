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
    let mut c = Command::new(program())
        .arg("exec")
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
    let mut t = Terminal::start(home, &["shell", "sandbox"]);
    t.see("$ ", 30)?;
    t.send("stty raw -echo; echo go-$((40+2)); sleep 4274\r");
    t.see("go-42", 20)?;
    t.send(&text);
    std::thread::sleep(Duration::from_secs(1));
    let started = running("sandbox", "sleep 4274") == 1;
    t.close();
    let gone = until(20, || running("sandbox", "sleep 4274") == 0);
    check(
        code == Some(0) && started && gone,
        format!("200000 bytes arrived unchanged; unread by sleep, the window closed: it ran {started}, ended {gone}"),
    )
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

/// What a session shows the sandbox. The same two lists in the VM do show the way in: the control,
/// which the script brings in SVM_VM_SEES.
fn way_in() -> Result<String, String> {
    let sh = "ls /proc/$$/fd | tr '\\n' ' '; echo; env | grep -c -e CANARY -e SSH -e SEKIMORE; \
              grep -cE '[s]ekivm|[i]ncus' /proc/net/unix; ps -eo args | grep -cE '[s]ekivm|[i]ncus'; \
              grep -c /run/ /proc/net/unix; ps -eo args | grep -c '[s]ystemd'";
    let o = exec(&["sandbox", "--root", "--", "sh", "-c", sh], b"");
    let (t, vm) = (o.text(), std::env::var("SVM_VM_SEES").unwrap_or_default());
    let l: Vec<&str> = t.lines().map(str::trim).collect();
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
    println!("DONE");
}
