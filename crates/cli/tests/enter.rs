//! `exec` and `shell` from the person's end to a command: the real CLI, the daemon's part and the
//! guest agent. Only `incus` is a script, which runs the command here, and the VM a socket pair.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_api::enter::{build_zone, exec_zone};
use sekimore_vm_api::Status;
use sekimore_vm_guest_agent::Config;
use sekimore_vm_proto::ctl;
use sekimore_vm_proto::enter::ToHost;
use sekimore_vm_service::enter;
use sekimore_vm_service::http::read_request;
use sekimore_vm_service::runtime::{Api, ApiError};

mod terminal;
use terminal::Terminal;

/// Runs what is behind the `--` of setpriv or, for root, of incus.
const INCUS: &str = r#"#!/bin/bash
[ "$*" = "config get --expanded sandbox environment.GIT_CONFIG_PARAMETERS" ] && { [ ! -e "$0.hang" ] || exec sleep 1000; echo "'a.b=c d'"; exit; }
[ "$*" = "config get sandbox user.sekivm.login" ] && { [ ! -e "$0.login" ] || cat "$0.login"; exit; }
[ "$1 $2" = "config get" ] && { echo; exit; }
[ "$1 $2" = "exec sandbox" ] || { echo "Error: Instance is not running" >&2; exit 1; }
root=yes
while [ "$1" != -- ]; do
  case $1 in -t) stty sane ;; --user=*) root=no; export AS_USER=$1 ;; --env) case $2 in PATH=*) ;; *) export "$2" ;; esac ;; esac
  shift
done
shift
if [ "$1" = setpriv ]; then root=no; while [ "$1" != -- ]; do shift; done; shift; fi
export AS_ROOT=$root
[ "$1 $2" = "/bin/bash -l" ] && set -- /bin/bash --norc --noprofile
exec "$@"
"#;

/// In place of the zone VM's ct-build.sh: says what it was given; a Dockerfile `wait` runs until it is
/// cancelled.
const BUILD: &str = r#"#!/bin/bash
d=$0.d; mkdir -p "$d"
if [ "$1" = --cancel ]; then echo "$2 $3" > "$d/cancel"; for _ in {1..100}; do [ -e "$d/ended" ] && exit; sleep 0.05; done; exit 1; fi
if [ "$1" = --log ]; then echo "the log of $2"; exit; fi
if [ "$1" = --image ]; then echo "image $2" >> "$d/image"; echo "the image's own $2 is ready"; exit; fi
echo "arguments: $*"; cat > "$d/input"; sha256sum < "$d/input" | cut -d' ' -f1 > "$d/sum"; echo "sum $(cat "$d/sum")"
printf 'step \033]0;title\007one\n' >&2
! grep -q '^RUN hold' "$d/input" || { touch "$d/held"; while [ ! -e "$d/go" ]; do sleep 0.05; done; }
! grep -q '^RUN fail' "$d/input" || { echo "ERROR: step [2/2] RUN fail: exit code: 1" >&2; exit 1; }
[ "$3" != WAIT=1 ] || { echo $$ > "$d/pid"; while [ ! -e "$d/cancel" ]; do sleep 0.05; done; echo gone > "$d/ended"; exit 1; }
[ "$3" != FAIL=1 ] || { echo "ERROR: step [2/3] RUN false: exit code: 1" >&2; exit 1; }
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
    fn ready(&self, _: sekimore_vm_api::Wait) -> Status {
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
                    match build_zone(&r.path) {
                        Some(z) => enter::serve_build(&*vm, c, &r.method, z, &r.body),
                        None => {
                            enter::serve(&*vm, c, &r.method, exec_zone(&r.path).unwrap(), &r.body)
                        }
                    }
                });
            }
        });
        h
    }

    /// Where the agent looks for the gateway's variables.
    fn env(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("svm-enter-{name}-{}/env", std::process::id()))
    }

    fn incus(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("svm-incus-{name}-{}", std::process::id()))
    }

    /// The stand-in for ct-build.sh; its notes are in `<this>.d`.
    fn build(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("svm-enter-{name}-{}/build", std::process::id()))
    }

    /// A zone VM with the guest agent.
    fn agent(name: &str) -> Home {
        let incus = Home::incus(name);
        std::fs::write(&incus, INCUS).unwrap();
        std::fs::set_permissions(&incus, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = Home::env(name);
        std::fs::create_dir_all(&env).unwrap();
        let build = Home::build(name);
        std::fs::write(&build, BUILD).unwrap();
        std::fs::set_permissions(&build, std::fs::Permissions::from_mode(0o755)).unwrap();
        Home::with(name, move |c| {
            sekimore_vm_guest_agent::serve(
                c,
                &Config {
                    incus: incus.clone(),
                    control: "/nonexistent".into(),
                    build: build.clone(),
                    files: env.clone(),
                    hook: "/nonexistent".into(),
                    sync: Vec::new(),
                    signing: None,
                    api: None,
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

#[test]
fn a_shell_has_its_size_ctrl_c_the_exit_code_and_a_harmless_output() {
    let h = Home::agent("shell");
    let mut t = Terminal::start(&h.0, &["shell", "sandbox"]);
    let see = |t: &Terminal, s: &str| t.see(s, 60).unwrap();
    t.send("echo size $(stty size) $TERM\r");
    see(&t, "size 33 77 xterm-256color");
    t.resize(40, 100);
    // sent once the shell has the new size
    std::thread::sleep(Duration::from_millis(600));
    t.send("echo size $(stty size)\r");
    see(&t, "size 40 100");
    t.send("sh -c 'echo up$((1+1)); exec sleep 100'\r");
    see(&t, "up2");
    let before = t.seen().len();
    t.send("\x03");
    // a shell may drop what is typed before its next prompt
    until("the prompt", 60, || t.seen()[before..].contains("$ "));
    t.send("echo still-$((40+2))\r");
    see(&t, "still-42");
    // the clipboard, the title; and a mode that is left on
    t.send("printf 'A\\033]52;c;aGk=\\007B\\033]0;x\\007C\\033[31mD\\033[?1003h\\n'\r");
    see(&t, "ABC\x1b[31mD\x1b[?1003h");
    assert!(!t.at_rest());
    t.send("exit 9\r");
    assert_eq!(t.exit_code(10), Some(9));
    // whose shell it was is said by the host
    let seen = t.seen();
    assert!(
        seen.contains("sekimore-vm: a shell in sandbox\r\n"),
        "{seen:?}"
    );
    see(&t, "sekimore-vm: the shell in sandbox ended");
    see(&t, "\x1b[?1003l");
    assert!(!t.seen().contains("\x1b]"), "{:?}", t.seen());
    assert!(t.at_rest());
}

#[test]
fn exec_on_a_terminal_is_cleaned_and_raw_is_not() {
    let h = Home::agent("clean");
    let cmd = ["printf", "A\\033]52;c;aGk=\\007\\033[2JB\\n"];
    let t = Terminal::start(&h.0, &[&["exec", "sandbox", "--"][..], &cmd].concat());
    t.see("AB\r\n", 15).unwrap();
    let t = Terminal::start(
        &h.0,
        &[&["exec", "sandbox", "--raw", "--"][..], &cmd].concat(),
    );
    t.see("A\x1b]52;c;aGk=\x07\x1b[2JB\r\n", 15).unwrap();
    // a pipe gets the bytes
    let o = h.run(&[&["exec", "sandbox", "--"][..], &cmd].concat(), b"");
    assert_eq!(o.stdout, b"A\x1b]52;c;aGk=\x07\x1b[2JB\n");
}

#[test]
fn exec_of_a_bare_shell_on_a_terminal_names_shell() {
    const HINT: &str = "no terminal in exec: for a shell use sekimore-vm shell sandbox";
    let h = Home::agent("bare");
    // said before anything is typed, once; and the shell runs
    let mut t = Terminal::start(&h.0, &["exec", "sandbox", "--", "sh", "-l"]);
    t.see(&format!("{HINT}\r\n"), 15).unwrap();
    t.send("echo ran-$((40+2)); exit 3\n");
    t.see("ran-42", 15).unwrap();
    assert_eq!(t.exit_code(10), Some(3));
    assert_eq!(t.seen().matches("no terminal").count(), 1, "{}", t.seen());
    // root's
    let mut t = Terminal::start(&h.0, &["exec", "sandbox", "--root", "/no/such/zsh"]);
    t.see(&format!("{HINT} --root\r\n"), 15).unwrap();
    assert_eq!(t.exit_code(10), Some(127));
    // a shell with something to run
    let mut t = Terminal::start(&h.0, &["exec", "sandbox", "--", "bash", "-c", "echo end"]);
    assert_eq!(t.exit_code(10), Some(0));
    t.see("end\r\n", 15).unwrap();
    assert!(!t.seen().contains("no terminal"), "{}", t.seen());
    // stdin or stdout is no terminal
    for a in [&["bash"][..], &["bash", "-s"]] {
        let o = h.run(&[&["exec", "sandbox", "--"][..], a].concat(), b"echo piped");
        assert_eq!(
            (text(&o.stdout), text(&o.stderr)),
            ("piped\n".into(), "".into())
        );
    }
    // the other end of a terminal is one too
    let terminal = std::fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap();
    let exec = || h.cli(&["exec", "sandbox", "--", "/no/such/bash"]);
    let o = exec()
        .stdin(terminal.try_clone().unwrap())
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(127));
    assert!(
        !text(&o.stderr).contains("no terminal"),
        "{}",
        text(&o.stderr)
    );
    let o = exec()
        .stdin(Stdio::null())
        .stdout(terminal)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(o.status.code(), Some(127));
    assert!(
        !text(&o.stderr).contains("no terminal"),
        "{}",
        text(&o.stderr)
    );
}

/// Sends `answer` once the request is there, then goes.
fn hostile(answer: Vec<u8>) -> impl Fn(UnixStream) + Send + Sync {
    move |mut c| {
        let mut b = [0u8; 4096];
        let _ = c.read(&mut b);
        let _ = c.write_all(&answer);
        // closing with input unread would be a reset, now and then
        let _ = c.shutdown(std::net::Shutdown::Write);
        let _ = std::io::copy(&mut c, &mut std::io::sink());
    }
}

#[test]
fn the_exit_code_arrives_when_the_command_ends_before_its_input() {
    let mut answer = Vec::new();
    for m in [
        ToHost::Started,
        ToHost::Stdout(b"first\n".to_vec()),
        ToHost::Exit(7),
    ] {
        m.write(&mut answer).unwrap();
    }
    // closes at once, with input on its way
    let h = Home::with("early", move |mut c: UnixStream| {
        let mut b = [0u8; 4096];
        let _ = c.read(&mut b);
        let _ = c.write_all(&answer);
    });
    let input = vec![b'x'; 1 << 20];
    for _ in 0..30 {
        let o = h.run(&["exec", "sandbox", "--", "head", "-1"], &input);
        assert_eq!(o.status.code(), Some(7), "{}", text(&o.stderr));
        assert_eq!(text(&o.stdout), "first\n");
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
        // something else than the stream was asked for: the control channel's server takes it for a command
        (
            "old",
            [
                ctl::output_record(b"sh: not found\n"),
                ctl::exit_record(127).to_vec(),
            ]
            .concat(),
            "answered something else than it was asked",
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
    let mut t = Terminal::start(&h.0, &["shell", "sandbox"]);
    t.see(
        "sekimore-vm: shell: the connection to the zone VM ended",
        15,
    )
    .unwrap();
    assert!(t.seen().contains("\x1b[?1049l"));
    assert_eq!(t.exit_code(10), Some(125));
    assert!(t.at_rest());
}

/// One byte a second is not an answer: the end comes after 15 s in all, not 15 s after each byte.
#[test]
fn a_zone_that_answers_slowly_does_not_hold_the_daemon() {
    let h = Home::with("slow", |mut c: UnixStream| {
        let _ = c.write_all(b"f\0\0\x01\0");
        while c.write_all(b"a").is_ok() {
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    let t = Instant::now();
    let o = h.run(&["exec", "sandbox", "--", "true"], b"");
    assert_eq!(o.status.code(), Some(125));
    assert!(
        text(&o.stderr).contains("does not answer"),
        "{}",
        text(&o.stderr)
    );
    let s = t.elapsed().as_secs();
    assert!((14..20).contains(&s), "{s} s");
}

#[test]
fn arguments_arrive_as_given_up_to_a_length_that_is_named() {
    let h = Home::agent("args");
    let long = "x".repeat(100_000);
    let args = ["a\nb", "-n", "--", "", "$HOME *", "\"q\\", &long];
    let o = h.run(
        &[&["exec", "sandbox", "printf", "%s|"][..], &args].concat(),
        b"",
    );
    assert_eq!(text(&o.stdout), args.join("|") + "|");
    // many short ones, each a character that JSON writes as six
    let odd = vec!["\u{1}".repeat(1000); 100];
    let odd: Vec<&str> = odd.iter().map(String::as_str).collect();
    let o = h.run(
        &[&["exec", "sandbox", "printf", "%s"][..], &odd].concat(),
        b"",
    );
    assert_eq!(o.stdout.len(), 100_000, "{}", text(&o.stderr));
    let o = h.run(&["exec", "sandbox", "echo", &long, &long], b"");
    assert_eq!(o.status.code(), Some(125));
    let e = text(&o.stderr);
    assert!(
        e.contains("the command and its arguments are 200") && e.contains("131072 at most"),
        "{e}"
    );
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
        build: "/nonexistent".into(),
        incus: "incus".into(),
        control: Path::new(&control).into(),
        files: "/nonexistent".into(),
        hook: "/nonexistent".into(),
        sync: Vec::new(),
        signing: None,
        api: None,
    };
    let t = std::thread::spawn(move || sekimore_vm_guest_agent::serve(vm, &cfg));
    let mut out = Vec::new();
    let code = ctl::exec_stream(&mut host, "uname -r", 5, &mut out).unwrap();
    assert_eq!((code, out.as_slice()), (3, &b"uname -r"[..]));
    t.join().unwrap();
}

#[test]
fn the_gateways_variables_reach_the_command_and_nothing_of_them_is_run() {
    let h = Home::agent("vars");
    let file = Home::env("vars").join("sandbox.env");
    let show = [
        "exec",
        "sandbox",
        "--",
        "printenv",
        "GIT_CONFIG_PARAMETERS",
        "HOME",
    ];
    // no file: as before, without a word
    let o = h.run(&show, b"");
    assert_eq!(
        (text(&o.stdout), text(&o.stderr)),
        ("/home/dev\n".into(), String::new())
    );
    let odd = "$(id) `id` \"'\\ ";
    std::fs::write(&file, format!("GIT_CONFIG_PARAMETERS={odd}\n")).unwrap();
    let o = h.run(&show, b"");
    assert_eq!(text(&o.stdout), format!("'a.b=c d' {odd}\n/home/dev\n"));
    assert_eq!((o.status.code(), text(&o.stderr)), (Some(0), String::new()));
    // the next session has the new file
    std::fs::write(&file, "GIT_CONFIG_PARAMETERS='e.f=/g h'\n").unwrap();
    let git = "git config a.b; git config e.f; \
               GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=i.j GIT_CONFIG_VALUE_0=k git config i.j";
    let o = h.run(&["exec", "sandbox", "--", "sh", "-c", git], b"");
    assert_eq!(text(&o.stdout), "c d\n/g h\nk\n");
    // byte for byte, also in a shell: git stops when a quote or the space between is lost
    let whole = "'a.b=c d' 'e.f=/g h'";
    let o = h.run(
        &["exec", "sandbox", "--", "printenv", "GIT_CONFIG_PARAMETERS"],
        b"",
    );
    assert_eq!(text(&o.stdout), format!("{whole}\n"));
    let mut t = Terminal::start(&h.0, &["shell", "sandbox"]);
    t.see("$ ", 20).unwrap();
    t.send("printenv GIT_CONFIG_PARAMETERS; echo $(git config a.b)-$(git config e.f)-$?\r");
    t.see(whole, 20).unwrap();
    t.see("c d-/g h-0", 20).unwrap();
    t.send("exit\r");
    // a file that is no good: the command runs without, and it is said
    std::fs::write(&file, "GIT_CONFIG_PARAMETERS=1\nPATH=/secret\n").unwrap();
    let o = h.run(&show, b"");
    assert_eq!(text(&o.stdout), "/home/dev\n");
    assert_eq!(
        text(&o.stderr),
        "sekimore-vm: without the gateway's variables: line 2: not a variable for the \
         gateway to set\n"
    );
    // an incus that does not answer the question keeps nobody out
    std::fs::write(&file, "GIT_CONFIG_PARAMETERS='e.f=/g h'\n").unwrap();
    std::fs::write(Home::incus("vars").with_extension("hang"), "").unwrap();
    let o = h.run(&show, b"");
    assert_eq!(text(&o.stdout), "/home/dev\n");
    assert_eq!(
        text(&o.stderr),
        "sekimore-vm: without the gateway's variables: incus does not answer in 3 s\n"
    );
}

#[test]
fn a_container_from_a_dockerfile_is_entered_as_its_images_user() {
    let h = Home::agent("login");
    let login = std::env::temp_dir().join(format!("svm-incus-login-{}.login", std::process::id()));
    let who = [
        "exec",
        "sandbox",
        "--",
        "sh",
        "-c",
        "echo $AS_ROOT $AS_USER $USER $HOME $SHELL",
    ];
    std::fs::write(&login, "1234:5:vs:/home/vs:/bin/sh\n").unwrap();
    let o = h.run(&who, b"");
    assert_eq!(
        text(&o.stdout),
        "no --user=1234 vs /home/vs /bin/sh\n",
        "{}",
        text(&o.stderr)
    );
    // one that is no good is said, and nobody else's name is taken
    std::fs::write(&login, "root\n").unwrap();
    let o = h.run(&who, b"");
    std::fs::remove_file(&login).unwrap();
    assert!(!o.status.success() && o.stdout.is_empty());
    assert!(
        text(&o.stderr).contains("user.sekivm.login of sandbox does not say who works there"),
        "{}",
        text(&o.stderr)
    );
}

#[test]
fn a_build_gets_the_files_bytes_and_shows_its_progress() {
    let h = Home::agent("build");
    let file = h.0.join("Dockerfile");
    // more than one record, more than the window, and not text
    let bytes: Vec<u8> = (0..700_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(&file, &bytes).unwrap();
    let f = file.to_str().unwrap();
    let o = h.run(
        &["build", "sandbox", "--file", f, "--build-arg", "A=b $c"],
        b"",
    );
    let (out, err) = (text(&o.stdout), text(&o.stderr));
    assert_eq!(o.status.code(), Some(0), "{err}");
    let sum = Command::new("sha256sum").arg(&file).output().unwrap();
    let sum = text(&sum.stdout).split(' ').next().unwrap().to_owned();
    assert_eq!(
        out,
        format!("arguments: --live sandbox A=b $c\nsum {sum}\n")
    );
    // what a terminal could be fooled with is taken out, also into a pipe
    assert!(!err.contains('\x1b') && err.contains("one\n"), "{err:?}");
    let end = err.split_once(
        "the new sandbox is ready. It is taken at the next `sekimore-vm down` and `sekimore-vm up`",
    );
    let end = end.expect(&err).1;
    assert!(end.contains("kept: /work, /home,") && end.contains("lost: everything else"));
    // from stdin; a failed one has no such line, and its exit code
    let args = ["build", "sandbox", "--file", "-", "--build-arg", "FAIL=1"];
    let o = h.run(&args, b"FROM x\n");
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("ERROR: step [2/3] RUN false") && !err.contains("the new sandbox"));
    assert!(
        err.ends_with(
            "sekimore-vm: no new sandbox from this build; the sandbox in use stays as it is\n"
        ),
        "{err}"
    );
    let o = h.run(&["build", "sandbox", "--log"], b"");
    assert_eq!(text(&o.stdout), "the log of sandbox\n");
    // nothing is asked of the VM for these
    for (args, says) in [
        (
            &["build", "sandbox", "--file", "/nonexistent"][..],
            "/nonexistent: ",
        ),
        (&["build", "sandbox", "--file", "-"], "- is empty"),
    ] {
        let o = h.run(args, b"");
        assert_eq!(o.status.code(), Some(125));
        assert!(text(&o.stderr).contains(says), "{}", text(&o.stderr));
    }
    std::fs::write(&file, vec![b'#'; 1024 * 1024 + 1]).unwrap();
    let o = h.run(&["build", "sandbox", "--file", f], b"");
    assert_eq!(o.status.code(), Some(125));
    assert!(text(&o.stderr).contains("larger than 1 MiB"));
    // trusted takes no file and no argument: it is built from what is approved
    std::fs::write(&file, "FROM x\n").unwrap();
    for args in [
        &["build", "trusted", "--file", f][..],
        &["build", "trusted", "--build-arg", "A=b"],
    ] {
        let o = h.run(args, b"");
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(text(&o.stderr).contains("sekimore-vm build trusted\n"));
    }
}

const PINNED: &str =
    "FROM debian@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";

/// A project's `config.yml` and `trusted.Dockerfile`, with `dockerfile` approved (as `approve`
/// keeps it), and the file changed afterwards to `now`.
fn approved(h: &Home, dockerfile: Option<&str>, now: &str) -> PathBuf {
    use sekimore_vm_approve::store::{Request, Store};
    let project = h.0.join("project/.sekimore");
    std::fs::create_dir_all(&project).unwrap();
    let config = project.join("config.yml");
    std::fs::write(&config, "allow_domains: [pypi.org]\n").unwrap();
    std::fs::write(project.join("trusted.Dockerfile"), now).unwrap();
    std::fs::create_dir_all(h.0.join("approvals")).unwrap();
    let store = Store::new(h.0.join("approvals"));
    let req = Request::read(&config).unwrap();
    let d = dockerfile.map(str::as_bytes);
    store
        .approve("shop", &config, &req, d, vec![], vec![])
        .unwrap();
    config
}

fn sha256(b: &[u8]) -> String {
    sekimore_vm_approve::store::sha256_hex(b)
}

/// `build trusted` sends the approved copy, never the project's file as it is now, and the build
/// runs in trusted; one that fails leaves trusted as it is.
#[test]
fn trusted_is_built_in_trusted_from_the_approved_copy() {
    let h = Home::agent("btrusted");
    let d = Home::build("btrusted").with_extension("d");
    // nothing approved, or nothing for trusted: nothing goes to the VM
    let o = h.run(&["build", "trusted"], b"");
    assert_eq!(o.status.code(), Some(125));
    assert!(
        text(&o.stderr).contains("nothing is approved"),
        "{}",
        text(&o.stderr)
    );
    approved(&h, None, PINNED);
    let o = h.run(&["build", "trusted"], b"");
    assert_eq!(o.status.code(), Some(125));
    let err = text(&o.stderr);
    assert!(
        err.contains("no trusted.Dockerfile is approved with shop: write one beside "),
        "{err}"
    );
    assert!(!d.join("sum").exists());

    let v1 = format!("{PINNED}RUN echo one\n");
    approved(&h, Some(&v1), &format!("{PINNED}RUN echo two\n"));
    let o = h.run(&["build", "trusted"], b"ignored");
    let (out, err) = (text(&o.stdout), text(&o.stderr));
    assert_eq!(o.status.code(), Some(0), "{err}");
    let sum = sha256(v1.as_bytes());
    assert_eq!(out, format!("arguments: --live trusted\nsum {sum}\n"));
    assert!(
        err.starts_with(&format!(
            "sekimore-vm: build: trusted from the trusted.Dockerfile approved with shop, {}\n",
            &sum[..12]
        )),
        "{err}"
    );
    assert!(err.contains("the new trusted is ready. It is taken at the next `sekimore-vm down`"));

    let bad = format!("{PINNED}RUN fail\n");
    approved(&h, Some(&bad), &bad);
    let o = h.run(&["build", "trusted"], b"");
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(
        err.ends_with(
            "sekimore-vm: no new trusted from this build; the trusted in use stays as it is\n"
        ),
        "{err}"
    );

    // a copy that is not what was approved is not built
    std::fs::write(
        h.0.join("approvals/trusted")
            .join(sha256(bad.as_bytes()))
            .join("Dockerfile"),
        &v1,
    )
    .unwrap();
    let _ = std::fs::remove_file(d.join("sum"));
    let o = h.run(&["build", "trusted"], b"");
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(125), "{err}");
    assert!(
        err.contains("is not what was approved: approve it again"),
        "{err}"
    );
    assert!(!d.join("sum").exists());
    assert!(h.run(&["build", "trusted", "--log"], b"").status.success());

    // approved anew while it builds: this build is not the approved one any more
    let hold = format!("{PINNED}RUN hold\n");
    approved(&h, Some(&hold), &hold);
    let c = h
        .cli(&["build", "trusted"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if d.join("held").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(d.join("held").exists());
    approved(&h, Some(&v1), &v1);
    std::fs::write(d.join("go"), "").unwrap();
    let o = c.wait_with_output().unwrap();
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(125), "{err}");
    assert!(
        err.contains(&format!(
            "sekimore-vm: build: trusted.Dockerfile {} is not approved any more: trusted does not start from this build",
            &sha256(hold.as_bytes())[..12]
        )),
        "{err}"
    );
}

#[test]
fn a_build_is_cancelled_when_the_client_goes() {
    let h = Home::agent("bcancel");
    let d = Home::build("bcancel").with_extension("d");
    let mut c = h
        .cli(&["build", "sandbox", "--file", "-", "--build-arg", "WAIT=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(b"FROM x\n").unwrap();
    let there = |f: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while !d.join(f).exists() {
            assert!(Instant::now() < end, "no {f}");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(50));
        std::fs::read_to_string(d.join(f)).unwrap()
    };
    let pid = there("pid");
    assert!(!d.join("cancel").exists());
    c.kill().unwrap();
    c.wait().unwrap();
    assert_eq!(there("cancel"), format!("sandbox {pid}"));
    assert_eq!(there("ended"), "gone\n");
}

/// What a build reads: a regular file, never what a link leads to. A project is written by anybody,
/// and a link in it could send a secret of the person's into sandbox.
#[test]
fn a_build_reads_no_link_and_says_where_it_looked() {
    let h = Home::agent("blink");
    let sums = Home::build("blink").with_extension("d").join("sum");
    let project = h.0.join("project");
    let secret = h.0.join("secret");
    std::fs::create_dir_all(project.join(".sekimore")).unwrap();
    std::fs::write(&secret, "FROM the-persons-secret\n").unwrap();
    let build = |dir: &Path, args: &[&str]| {
        let o = h
            .cli(&[&["build", "sandbox"][..], args].concat())
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (o.status.code(), text(&o.stderr))
    };
    // no file: where it was looked for
    let (code, err) = build(&project, &[]);
    assert_eq!(code, Some(125), "{err}");
    let want = format!("no .sekimore/Dockerfile in {}: ", project.display());
    assert!(err.contains(&want), "{err}");
    // the file a link
    let file = project.join(".sekimore/Dockerfile");
    std::os::unix::fs::symlink(&secret, &file).unwrap();
    let (code, err) = build(&project, &[]);
    assert_eq!(code, Some(125), "{err}");
    let want = format!("{}: a link, which build does not follow", file.display());
    assert!(err.contains(&want), "{err}");
    let f = file.to_str().unwrap();
    let (code, err) = build(&h.0, &["--file", f]);
    assert_eq!(code, Some(125), "{err}");
    assert!(err.contains(&want), "{err}");
    // the folder a link, to a folder with a regular file
    let other = h.0.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::copy(&secret, other.join("Dockerfile")).unwrap();
    let second = h.0.join("second");
    std::fs::create_dir_all(&second).unwrap();
    std::os::unix::fs::symlink(&other, second.join(".sekimore")).unwrap();
    let (code, err) = build(&second, &[]);
    assert_eq!(code, Some(125), "{err}");
    let want = format!(
        "{}: a link, which build does not follow",
        second.join(".sekimore").display()
    );
    assert!(err.contains(&want), "{err}");
    // nor a FIFO, which would hang
    let fifo = h.0.join("fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let (code, err) = build(&h.0, &["--file", fifo.to_str().unwrap()]);
    assert_eq!(code, Some(125), "{err}");
    assert!(err.contains("not a regular file"), "{err}");
    // none of it got to the VM
    assert!(!sums.exists());
    // the control: a regular file there is built
    std::fs::remove_file(&file).unwrap();
    std::fs::copy(&secret, &file).unwrap();
    let (code, err) = build(&project, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(sums.exists());
}

/// `ct-build.sh` refusing its arguments, or not there: what it said, with its exit code, and no
/// guess at the image's age.
#[test]
fn a_build_that_is_refused_is_said_as_it_is() {
    let h = Home::agent("bold");
    let script = Home::build("bold");
    let refuses = "#!/bin/bash\necho 'usage: ct-build.sh sandbox' >&2\nexit 2\n";
    std::fs::write(&script, refuses).unwrap();
    let o = h.run(&["build", "sandbox", "--file", "-"], b"FROM x\n");
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{err}");
    assert!(
        err.contains("usage: ct-build.sh sandbox")
            && err.contains("no new sandbox from this build")
            && !err.contains("image again"),
        "{err}"
    );
    std::fs::remove_file(&script).unwrap();
    let o = h.run(&["build", "sandbox", "--file", "-"], b"FROM x\n");
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(125));
    assert!(
        err.contains("sekimore-vm: build: ") && !err.contains("image again"),
        "{err}"
    );
}
