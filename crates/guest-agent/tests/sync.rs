//! What the guest agent does with a request for the folder sync: the program gets the connection.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

use sekimore_vm_guest_agent::{serve, sync, Config};
use sekimore_vm_proto::enter::{ToHost, ASK_SYNC};

fn ask(command: &[&str]) -> UnixStream {
    ask_on(UnixStream::pair().unwrap(), command)
}

fn ask_on((mut host, guest): (UnixStream, UnixStream), command: &[&str]) -> UnixStream {
    let cfg = Config {
        files: "/nonexistent".into(),
        hook: "/nonexistent".into(),
        incus: "/nonexistent".into(),
        control: "/nonexistent".into(),
        build: "/nonexistent".into(),
        sync: command.iter().map(|s| s.to_string()).collect(),
        signing: None,
        api: None,
    };
    std::thread::spawn(move || serve(guest, &cfg));
    host.write_all(&ASK_SYNC).unwrap();
    host
}

#[test]
fn the_program_has_the_connection_as_stdin_and_stdout() {
    let mut c = ask(&["sh", "-c", "read x; echo \"got $x\"; cat"]);
    assert_eq!(ToHost::read(&mut c).unwrap(), Some(ToHost::Started));
    c.write_all(b"one\ntwo\n").unwrap();
    c.shutdown(std::net::Shutdown::Write).unwrap();
    let mut s = String::new();
    // to the end: the agent closes its own copies when the program ends
    c.read_to_string(&mut s).unwrap();
    assert_eq!(s, "got one\ntwo\n");
}

/// A folder in which nothing changes is silent for hours.
#[test]
fn the_program_may_wait_for_the_host_without_a_limit() {
    let (host, guest) = UnixStream::pair().unwrap();
    // the same socket: a limit belongs to it, not to the one who set it
    let same = guest.try_clone().unwrap();
    let mut c = ask_on((host, guest), &["cat"]);
    assert_eq!(ToHost::read(&mut c).unwrap(), Some(ToHost::Started));
    assert_eq!(same.read_timeout().unwrap(), None);
}

#[test]
fn what_does_not_start_is_said() {
    for (command, why) in [
        (vec!["/nonexistent/sync"], "does not start"),
        (vec![], "no folder sync"),
    ] {
        match ToHost::read(&mut ask(&command)).unwrap() {
            Some(ToHost::Failed(m)) => assert!(m.contains(why), "{m}"),
            o => panic!("{o:?}"),
        }
    }
    let real = sync::command();
    let real: Vec<&str> = real.iter().map(String::as_str).collect();
    match ToHost::read(&mut ask(&real)).unwrap() {
        Some(ToHost::Failed(m)) => assert!(m.contains("build it again"), "{m}"),
        o => panic!("{o:?}"),
    }
}
