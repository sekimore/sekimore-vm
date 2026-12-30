//! `exec` and `shell` from the person's end to a command: the real CLI, the daemon's part and the
//! guest agent. Only `incus` is a script, which runs the command here, and the VM a socket pair.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_api::enter::exec_zone;
use sekimore_vm_api::Status;
use sekimore_vm_guest_agent::Config;
use sekimore_vm_proto::ctl;
use sekimore_vm_proto::enter::ToHost;
use sekimore_vm_service::enter;
use sekimore_vm_service::http::read_request;
use sekimore_vm_service::runtime::{Api, ApiError};

/// Runs what is behind the `--` of setpriv or, for root, of incus.
const INCUS: &str = r#"#!/bin/bash
[ "$1 $2" = "exec sandbox" ] || { echo "Error: Instance is not running" >&2; exit 1; }
root=yes
while [ "$1" != -- ]; do
  case $1 in -t) stty sane ;; --env) case $2 in PATH=*) ;; *) export "$2" ;; esac ;; esac
  shift
done
shift
if [ "$1" = setpriv ]; then root=no; while [ "$1" != -- ]; do shift; done; shift; fi
export AS_ROOT=$root
[ "$1 $2" = "/bin/bash -l" ] && set -- /bin/bash --norc --noprofile
exec "$@"
"#;

type Guest = dyn Fn(UnixStream) + Send + Sync;

struct Vm(Arc<Guest>);

impl Api for Vm {
    fn status(&self) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn open_zone(&self) -> Result<UnixStream, ApiError> {
        let (host, vm) = UnixStream::pair().unwrap();
        let g = self.0.clone();
        std::thread::spawn(move || g(vm));
        Ok(host)
    }
}

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new(name: &str) -> Home {
        let d = std::env::temp_dir().join(format!("svm-enter-{name}-{}", std::process::id()));
        std::fs::create_dir_all(d.join("api")).unwrap();
        Home(d)
    }

    /// A daemon whose zone VM is `guest`.
    fn with(name: &str, guest: impl Fn(UnixStream) + Send + Sync + 'static) -> Home {
        let h = Home::new(name);
        let l = UnixListener::bind(h.0.join("api/api.sock")).unwrap();
        let vm = Arc::new(Vm(Arc::new(guest)));
        std::thread::spawn(move || {
            for c in l.incoming() {
                let (mut c, vm) = (c.unwrap(), vm.clone());
                std::thread::spawn(move || {
                    let r = read_request(&mut c).unwrap();
                    enter::serve(&*vm, c, &r.method, exec_zone(&r.path).unwrap(), &r.body);
                });
            }
        });
        h
    }

    /// A zone VM with the guest agent.
    fn agent(name: &str) -> Home {
        let incus = std::env::temp_dir().join(format!("svm-incus-{name}-{}", std::process::id()));
        std::fs::write(&incus, INCUS).unwrap();
        std::fs::set_permissions(&incus, std::fs::Permissions::from_mode(0o755)).unwrap();
        Home::with(name, move |c| {
            sekimore_vm_guest_agent::serve(
                c,
                &Config {
                    incus: incus.clone(),
                    control: "/nonexistent".into(),
                },
            )
        })
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args).env("SEKIMORE_VM_HOME", &self.0);
        c
    }

    fn run(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut c = self
            .cli(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (mut i, stdin) = (c.stdin.take().unwrap(), stdin.to_vec());
        std::thread::spawn(move || i.write_all(&stdin));
        c.wait_with_output().unwrap()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < end, "not in {secs} s: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn exec_passes_stdin_stdout_stderr_and_the_exit_code() {
    let h = Home::agent("streams");
    // more than the window, and no text
    let data: Vec<u8> = (0..1_500_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let o = h.run(
        &[
            "exec",
            "sandbox",
            "--",
            "sh",
            "-c",
            "cat; echo oops >&2; exit 7",
        ],
        &data,
    );
    assert_eq!(o.status.code(), Some(7), "{}", text(&o.stderr));
    assert!(o.stdout == data, "{} bytes", o.stdout.len());
    assert_eq!(text(&o.stderr), "oops\n");
    // the arguments as they are, no shell; the user, and root when asked
    let o = h.run(
        &["exec", "sandbox", "printf", "%s|", "a b", "$HOME", "", "*"],
        b"",
    );
    assert_eq!(text(&o.stdout), "a b|$HOME||*|");
    let who = ["sh", "-c", "echo $AS_ROOT $USER $HOME $LANG"];
    let o = h.run(&[&["exec", "sandbox", "--"][..], &who].concat(), b"");
    assert_eq!(text(&o.stdout), "no dev /home/dev C.UTF-8\n");
    let o = h.run(
        &[&["exec", "sandbox", "--root", "--"][..], &who].concat(),
        b"",
    );
    assert_eq!(text(&o.stdout), "yes root /root C.UTF-8\n");
    // ended by a signal; a command that is not there; a container that does not run
    let o = h.run(&["exec", "sandbox", "--", "sh", "-c", "kill -9 $$"], b"");
    assert_eq!(o.status.code(), Some(137));
    let o = h.run(&["exec", "sandbox", "--", "/no/such"], b"");
    assert_eq!(o.status.code(), Some(127));
    let o = h.run(&["exec", "trusted", "--", "true"], b"");
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o.stderr).contains("not running"));
}

#[test]
fn neither_side_waits_for_one_that_is_gone() {
    let h = Home::agent("gone");
    // a command that does not read its stdin
    let zero = std::fs::File::open("/dev/zero").unwrap();
    let mut c = h
        .cli(&["exec", "sandbox", "--", "sleep", "0.3"])
        .stdin(zero)
        .spawn()
        .unwrap();
    until("exec ends with its command", 10, || {
        c.try_wait().unwrap().is_some_and(|s| s.success())
    });
    // a reader that has enough
    let mut c = h
        .cli(&["exec", "sandbox", "--", "yes"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut b = [0u8; 4];
    c.stdout.take().unwrap().read_exact(&mut b).unwrap();
    assert_eq!(&b, b"y\ny\n");
    until("exec ends without a reader", 10, || {
        c.try_wait().unwrap().is_some_and(|s| s.code() == Some(141))
    });
    // a client that is killed takes the command with it, also one that ignores the hang-up and
    // one whose stdin is full
    for (i, trap) in ["", "trap '' HUP;"].iter().enumerate() {
        let f = h.0.join(format!("pid{i}"));
        let zero = std::fs::File::open("/dev/zero").unwrap();
        let mut c = h
            .cli(&["exec", "sandbox", "--", "sh", "-c"])
            .arg(format!(
                "{trap} echo $$ > {}; while :; do sleep 0.1; done",
                f.display()
            ))
            .stdin(zero)
            .spawn()
            .unwrap();
        let mut pid = String::new();
        until("the command starts", 10, || {
            pid = std::fs::read_to_string(&f).unwrap_or_default();
            pid.ends_with('\n')
        });
        let p = PathBuf::from(format!("/proc/{}", pid.trim()));
        assert!(p.exists());
        c.kill().unwrap();
        c.wait().unwrap();
        until("the command ends", 10, || !p.exists());
    }
}

/// The CLI on a terminal of its own.
struct Terminal {
    ours: std::fs::File,
    theirs: OwnedFd,
    child: Child,
    seen: String,
}

fn set_size(fd: &impl AsRawFd, rows: u16, cols: u16) {
    let w = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(
        unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &w) },
        0
    );
}

impl Terminal {
    fn start(mut c: Command) -> Terminal {
        let (mut m, mut s) = (-1, -1);
        let null = std::ptr::null_mut();
        assert_eq!(
            unsafe { libc::openpty(&mut m, &mut s, null, null.cast(), null.cast()) },
            0
        );
        let (m, s) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        set_size(&m, 33, 77);
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY, 0);
                Ok(())
            });
        }
        let child = c
            .env("TERM", "xterm-ghostty")
            .stdin(s.try_clone().unwrap())
            .stdout(s.try_clone().unwrap())
            .stderr(s.try_clone().unwrap())
            .spawn()
            .unwrap();
        Terminal {
            ours: m.into(),
            theirs: s,
            child,
            seen: String::new(),
        }
    }

    fn send(&mut self, s: &str) {
        self.ours.write_all(s.as_bytes()).unwrap();
    }

    /// Reads until `want` shows.
    fn see(&mut self, want: &str) {
        let end = Instant::now() + Duration::from_secs(15);
        while !self.seen.contains(want) {
            assert!(Instant::now() < end, "no {want:?} in {:?}", self.seen);
            let mut p = libc::pollfd {
                fd: self.ours.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut p, 1, 100) } == 1 {
                let mut b = [0u8; 4096];
                let n = self.ours.read(&mut b).unwrap();
                self.seen.push_str(&text(&b[..n]));
            }
        }
    }

    fn lflag(&self) -> libc::tcflag_t {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(self.theirs.as_raw_fd(), &mut t), 0);
            t.c_lflag
        }
    }
}

#[test]
fn a_shell_has_its_size_ctrl_c_the_exit_code_and_a_harmless_output() {
    let h = Home::agent("shell");
    let mut t = Terminal::start(h.cli(&["shell", "sandbox"]));
    t.send("echo size $(stty size) $TERM\r");
    t.see("size 33 77 xterm-256color");
    set_size(&t.ours, 40, 100);
    // sent once the shell has the new size
    std::thread::sleep(Duration::from_millis(600));
    t.send("echo size $(stty size)\r");
    t.see("size 40 100");
    t.send("sleep 100\r");
    std::thread::sleep(Duration::from_millis(300));
    t.send("\x03");
    t.send("echo still-$((40+2))\r");
    t.see("still-42");
    // the clipboard, the title; and a mode that is left on
    t.send("printf 'A\\033]52;c;aGk=\\007B\\033]0;x\\007C\\033[31mD\\033[?1003h\\n'\r");
    t.see("ABC\x1b[31mD\x1b[?1003h");
    t.send("exit 9\r");
    t.see("\x1b[?1003l");
    until("the shell ends", 10, || {
        t.child.try_wait().unwrap().is_some()
    });
    assert_eq!(t.child.wait().unwrap().code(), Some(9));
    assert!(!t.seen.contains("\x1b]"), "{:?}", t.seen);
    let on = libc::ICANON | libc::ECHO | libc::ISIG;
    assert_eq!(t.lflag() & on, on, "the terminal is back as it was");
}

#[test]
fn exec_on_a_terminal_is_cleaned_and_raw_is_not() {
    let h = Home::agent("clean");
    let cmd = ["printf", "A\\033]52;c;aGk=\\007\\033[2JB\\n"];
    let mut t = Terminal::start(h.cli(&[&["exec", "sandbox", "--"][..], &cmd].concat()));
    t.see("AB\r\n");
    let mut t = Terminal::start(h.cli(&[&["exec", "sandbox", "--raw", "--"][..], &cmd].concat()));
    t.see("A\x1b]52;c;aGk=\x07\x1b[2JB\r\n");
    // a pipe gets the bytes
    let o = h.run(&[&["exec", "sandbox", "--"][..], &cmd].concat(), b"");
    assert_eq!(o.stdout, b"A\x1b]52;c;aGk=\x07\x1b[2JB\n");
}

/// Sends `answer` once the request is there, then goes.
fn hostile(answer: Vec<u8>) -> impl Fn(UnixStream) + Send + Sync {
    move |mut c| {
        let mut b = [0u8; 4096];
        let _ = c.read(&mut b);
        let _ = c.write_all(&answer);
    }
}

#[test]
fn a_zone_that_lies_gets_an_error_and_nothing_of_it_on_the_terminal() {
    let rec = |m: ToHost| {
        let mut b = Vec::new();
        m.write(&mut b).unwrap();
        b
    };
    let started = rec(ToHost::Started);
    let cases: [(&str, Vec<u8>, &str); 7] = [
        ("closed", vec![], "does not answer"),
        ("garbage", b"HTTP/1.1 200 OK".to_vec(), "does not answer"),
        (
            "failed",
            rec(ToHost::Failed("no \x1b]0;x\x07\nway".into())),
            "no ]0;x way",
        ),
        (
            "huge",
            [&started[..], b"o\xff\xff\xff\xff"].concat(),
            "too many",
        ),
        (
            "cut",
            [&started[..], b"o\0\0\0\x09ab"].concat(),
            "the zone VM",
        ),
        ("ends", started.clone(), "ended"),
        // an image without the agent: the control channel's server takes it for a command
        (
            "old",
            [
                ctl::output_record(b"sh: not found\n"),
                ctl::exit_record(127).to_vec(),
            ]
            .concat(),
            "build it again",
        ),
    ];
    for (name, answer, want) in cases {
        let h = Home::with(name, hostile(answer));
        let o = h.run(&["exec", "sandbox", "--", "true"], b"");
        let e = text(&o.stderr);
        assert_eq!(o.status.code(), Some(125), "{name}: {e}");
        assert!(
            e.starts_with("sekimore-vm: exec: ") && e.contains(want),
            "{name}: {e}"
        );
        assert!(
            !e.trim_end().contains(|c: char| c.is_control()),
            "{name}: {e:?}"
        );
        assert!(o.stdout.is_empty());
    }
    // exit codes no command can have
    for (code, want) in [(-1, 255), (256, 255), (i32::MIN, 255), (255, 255), (0, 0)] {
        let h = Home::with(
            "codes",
            hostile([&started[..], &rec(ToHost::Exit(code))].concat()),
        );
        let o = h.run(&["exec", "sandbox", "--", "true"], b"");
        assert_eq!(o.status.code(), Some(want), "{code}");
    }
}

#[test]
fn a_shell_cut_off_leaves_the_terminal_as_it_was() {
    let mut answer = Vec::new();
    ToHost::Started.write(&mut answer).unwrap();
    ToHost::Stdout(b"\x1b[?1049hhello".to_vec())
        .write(&mut answer)
        .unwrap();
    let h = Home::with("cut-off", hostile(answer));
    let mut t = Terminal::start(h.cli(&["shell", "sandbox"]));
    t.see("sekimore-vm: shell: the connection to the zone VM ended");
    assert!(t.seen.contains("\x1b[?1049l"));
    assert_eq!(t.child.wait().unwrap().code(), Some(125));
    assert!(t.lflag() & libc::ICANON != 0);
}

#[test]
fn without_a_daemon_or_a_terminal_it_says_what_to_do() {
    let h = Home::new("none");
    let o = h.run(&["exec", "sandbox", "--", "true"], b"");
    assert_eq!(o.status.code(), Some(125));
    assert!(text(&o.stderr).contains("sekimore-vm up"));
    let o = h.run(&["shell", "sandbox"], b"");
    assert_eq!(o.status.code(), Some(125));
    assert!(text(&o.stderr).contains("not a terminal"));
    let o = h.run(&["exec", "gw", "--", "true"], b"");
    assert_eq!(o.status.code(), Some(2));
}

/// The control channel's own requests, `up`'s and the acceptance's, go through the agent.
#[test]
fn the_agent_passes_the_control_channel_on() {
    let h = Home::new("ctl");
    let control = h.0.join("ctl.sock");
    let l = UnixListener::bind(&control).unwrap();
    std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let (_, cmd) = ctl::read_request(&mut c).unwrap();
        c.write_all(&ctl::output_record(&cmd)).unwrap();
        c.write_all(&ctl::exit_record(3)).unwrap();
    });
    let (mut host, vm) = UnixStream::pair().unwrap();
    let cfg = Config {
        incus: "incus".into(),
        control: Path::new(&control).into(),
    };
    let t = std::thread::spawn(move || sekimore_vm_guest_agent::serve(vm, &cfg));
    let mut out = Vec::new();
    let code = ctl::exec_stream(&mut host, "uname -r", 5, &mut out).unwrap();
    assert_eq!((code, out.as_slice()), (3, &b"uname -r"[..]));
    t.join().unwrap();
}
