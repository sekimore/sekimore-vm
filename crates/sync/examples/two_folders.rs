//! Syncs a folder with one behind a command, and tells what changes: for trying and measuring.
//!
//! ```text
//! two_folders <folder> <state> <command> [<argument>...]
//! two_folders /tmp/a /tmp/state sekimore-sync-agent /tmp/b /tmp/private
//! ```

use std::io::{self, BufRead};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sekimore_vm_sync::host::{Answer, Folder, Options, State};
use sekimore_vm_sync::wire::Link;

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [folder, state, command, rest @ ..] = args.as_slice() else {
        eprintln!("usage: two_folders <folder> <state> <command> [<argument>...]");
        std::process::exit(2);
    };
    let mut f = Folder::open(Path::new(folder), Path::new(state), Options::default())?;
    let handle = f.handle();
    let (command, rest) = (command.clone(), rest.to_vec());
    let run = std::thread::spawn(move || {
        f.run(&mut || {
            let mut c = Command::new(&command)
                .args(&rest)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let (r, w) = (c.stdout.take(), c.stdin.take());
            let (Some(r), Some(w)) = (r, w) else {
                return Err(io::Error::other("no pipes"));
            };
            Ok(Link {
                reader: Box::new(r),
                writer: Box::new(w),
                close: Box::new(move || {
                    let _ = c.kill();
                    let _ = c.wait();
                }),
            })
        })
    });
    // "apply" or "restore" answers a question; the end of the input stops it
    let h = handle.clone();
    std::thread::spawn(move || {
        for l in io::stdin().lock().lines().map_while(Result::ok) {
            let id = h.status().question.map(|q| q.id).unwrap_or_default();
            let r = match l.trim() {
                "apply" => h.answer(&id, Answer::Apply),
                "restore" => h.answer(&id, Answer::Restore),
                _ => Err("apply or restore".into()),
            };
            if let Err(e) = r {
                eprintln!("{e}");
            }
        }
        h.stop();
    });
    let t = Instant::now();
    let mut last = None;
    while !run.is_finished() {
        let mut s = handle.status();
        s.last_sync = None;
        if last.as_ref() != Some(&s) {
            println!(
                "{:8.2} {}",
                t.elapsed().as_secs_f64(),
                serde_json::to_string(&s)?
            );
            last = Some(s);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(handle.status().state, State::Stopped);
    Ok(())
}
