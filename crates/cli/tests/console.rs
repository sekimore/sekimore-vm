//! `shell` on the terminal of each system (a pseudo terminal, Windows' pseudo console), with a
//! zone that only says what it gets: keys, the size, the end. Not the Linux tests' agent, so that
//! it runs everywhere. One test in this file: it sets the process's environment.

use std::io::{Read, Write};
use std::path::PathBuf;

use sekimore_vm_api::enter::exec_zone;
use sekimore_vm_api::Status;
use sekimore_vm_proto::enter::{Ask, ToGuest, ToHost, MAGIC};
use sekimore_vm_service::enter;
use sekimore_vm_service::http::read_request;
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_service::sock::{Listener, Stream};

mod terminal;
use terminal::Terminal;

struct Vm(PathBuf);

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
    fn open_zone(&self) -> Result<Stream, ApiError> {
        Stream::connect(&self.0).map_err(|e| ApiError::Failed(e.to_string()))
    }
}

/// Answers each key with its bytes; `q` ends with 9.
fn zone(mut c: Stream) {
    let mut m = [0u8; 4];
    c.read_exact(&mut m).unwrap();
    assert_eq!(m, MAGIC);
    let Ask::Exec(s) = Ask::read_after_magic(&mut c).unwrap() else {
        panic!("no session")
    };
    let t = s.tty.unwrap();
    let say = |mut c: &Stream, s: String| ToHost::Stdout(s.into_bytes()).write(&mut c).unwrap();
    ToHost::Started.write(&mut c).unwrap();
    say(
        &c,
        format!("size {} {} \u{65e5}\r\n", t.size.rows, t.size.cols),
    );
    while let Ok(Some(m)) = ToGuest::read(&mut c) {
        match m {
            ToGuest::Stdin(b) => {
                ToHost::Taken(b.len() as u32).write(&mut c).unwrap();
                for k in &b {
                    say(&c, format!("key {k};\r\n"));
                }
                if b.contains(&b'q') {
                    ToHost::Exit(9).write(&mut c).unwrap();
                    let _ = c.flush();
                }
            }
            ToGuest::Resize(s) => say(&c, format!("size {} {}\r\n", s.rows, s.cols)),
            ToGuest::StdinEnd => return,
        }
    }
}

fn listen(at: PathBuf, f: impl Fn(Stream) + Send + Copy + 'static) {
    let l = Listener::bind(at).unwrap();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let c = c.unwrap();
            std::thread::spawn(move || f(c));
        }
    });
}

#[test]
fn keys_the_size_and_the_end() {
    let d = std::env::temp_dir().join(format!("svm-con-{}", std::process::id()));
    std::fs::create_dir_all(d.join("api")).unwrap();
    let vm: &'static Vm = Box::leak(Box::new(Vm(d.join("zone.sock"))));
    listen(vm.0.clone(), zone);
    listen(d.join("api").join("api.sock"), move |mut c| {
        let r = read_request(&mut c).unwrap();
        enter::serve(vm, c, &r.method, exec_zone(&r.path).unwrap(), &r.body);
    });
    let mut t = Terminal::start(&d, &["shell", "sandbox"]);
    let see = |t: &Terminal, s: &str| t.see(s, 30).unwrap();
    see(&t, "size 33 77 \u{65e5}");
    // as the person types them: Ctrl-C, Ctrl-Z, Ctrl-D, Enter, and a letter outside ASCII
    for (send, want) in [
        ("a", "key 97;"),
        ("\x03", "key 3;"),
        ("\x1a", "key 26;"),
        ("\x04", "key 4;"),
        ("\r", "key 13;"),
        ("\u{e9}", "key 195;"),
    ] {
        t.send(send);
        see(&t, want);
    }
    see(&t, "key 169;");
    t.resize(40, 100);
    see(&t, "size 40 100");
    t.send("q");
    assert_eq!(t.exit_code(20), Some(9), "{:?}", t.seen());
    assert!(t.at_rest());
    std::fs::remove_dir_all(&d).unwrap();
}
