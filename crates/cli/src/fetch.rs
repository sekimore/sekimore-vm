//! `sekimore-vm fetch`: the pinned gw and zone VM images, from the registry, placed where a disk
//! is missing (sekimore_vm_service::images). `up` does the same first when a disk is missing.
//!
//! `--json`, for a client without a terminal: one JSON object on a line for each step, on stdout,
//! and nothing else.
//!
//! - `{"event":"start","version","target","total","have"}` first: the bytes of all blobs, and
//!   those there already (checked in the cache, or the start of a partial blob).
//! - `{"event":"progress","title","bytes","total"}`: the bytes of all blobs so far, at most four
//!   times a second and at the end of each blob (the last has `bytes == total`). It can fall back when a server sends a blob
//!   from its start again.
//! - `{"event":"placing","dir"}`: before a VM's files are decompressed into that folder.
//! - last: `{"event":"done","version","target","placed"}` (exit 0),
//!   `{"event":"none","target"}` when this build pins no images for this computer (exit 1), or
//!   `{"event":"error","error"}` (exit 1).
//!
//! Stopping the process is the cancel: the next fetch goes on from the partial blobs.
//!
//! `--check [--json]` fetches nothing, uses no network and writes nothing:
//! `{"state":"none"|"busy"|"ready"|"missing","version","target","total","have"}`, decided in
//! that order (`busy`: another fetch holds the lock; `ready`: no disk that `up` needs is missing).
//! `have` is by the files' sizes, not hashed. Without `--json`, the state alone.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde::Serialize;

use sekimore_vm_approve::review::safe;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::images::{self, Event, State};

pub const USAGE: &str = "       sekimore-vm fetch [-v] [--json] | --check [--json]";

/// How often `--json` tells the progress, at most.
const EVERY: Duration = Duration::from_millis(250);

/// Fetches and places; the progress on a terminal, the files with `verbose`.
pub fn run(paths: &Paths, verbose: bool) -> Result<Option<images::Done>, String> {
    let tty = std::io::stderr().is_terminal();
    let mut last = (String::new(), u64::MAX);
    let mut on = |e: Event| match e {
        Event::Start { .. } => {}
        Event::Progress(t, n, size, _) if tty => {
            let pct = n * 100 / size.max(1);
            if last.0 != t || last.1 != pct {
                eprint!("\r\x1b[K{t} {pct}%");
                let _ = std::io::stderr().flush();
                last = (t.to_string(), pct);
            }
        }
        Event::Progress(..) => {}
        Event::Blob(t, size, now) => {
            if tty && now {
                eprint!("\r\x1b[K");
            }
            if verbose {
                let how = if now { "fetched" } else { "had" };
                eprintln!("{how} {t} ({} MiB)", size.div_ceil(1 << 20));
            }
        }
        Event::Placing(d) if verbose => eprintln!("placing {}", d.display()),
        Event::Placed(d) if verbose => eprintln!("placed {}", d.display()),
        Event::Kept(d) if verbose => eprintln!("kept {}: it is there", d.display()),
        Event::Placing(_) | Event::Placed(_) | Event::Kept(_) => {}
    };
    images::run(paths, verbose, &mut on)
}

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    let (mut verbose, mut json, mut check) = (false, false, false);
    for a in args {
        match a.as_str() {
            "-v" | "--verbose" => verbose = true,
            "--json" => json = true,
            "--check" => check = true,
            _ => return usage(),
        }
    }
    if check && verbose {
        return usage();
    }
    if check {
        return check_main(paths, json);
    }
    if json {
        return json_main(paths, verbose);
    }
    match run(paths, verbose) {
        Ok(Some(d)) => {
            match d.placed {
                0 => println!("images {} ({}): the disks are there", d.version, d.target),
                n => println!("images {} ({}): placed {n} of 3 disks", d.version, d.target),
            }
            ExitCode::SUCCESS
        }
        Ok(None) => crate::fail(
            "fetch",
            format!(
                "this build pins no images for {}: the acceptance kit builds them (test/accept)",
                images::pin::this_target()
            ),
        ),
        Err(e) => crate::fail("fetch", e),
    }
}

/// For `up`: when the pin has images for this computer and a disk is missing, fetch first.
pub fn before_up(paths: &Paths, need: images::Need, verbose: bool) -> Result<(), String> {
    if !images::missing(paths, need) || images::pinned()?.is_none() {
        return Ok(());
    }
    if let Some(d) = run(paths, verbose)? {
        if d.placed > 0 {
            eprintln!(
                "images {} ({}): placed {} of 3 disks",
                d.version, d.target, d.placed
            );
        }
    }
    Ok(())
}

fn usage() -> ExitCode {
    eprintln!("usage: sekimore-vm fetch [-v] [--json] | --check [--json]");
    ExitCode::from(2)
}

/// Stdout, a line at a time. Once it cannot be written to, nothing more is tried.
#[derive(Default)]
struct Out {
    gone: bool,
}

impl Out {
    fn line(&mut self, v: &impl Serialize) {
        if self.gone {
            return;
        }
        let Ok(v) = serde_json::to_string(v) else {
            return;
        };
        let mut o = std::io::stdout().lock();
        self.gone = writeln!(o, "{v}").and_then(|()| o.flush()).is_err();
    }
}

/// A line of `fetch --json`; `event` comes first.
#[derive(Serialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Line<'a> {
    Start {
        version: &'a str,
        target: &'a str,
        total: u64,
        have: u64,
    },
    Progress {
        title: &'a str,
        bytes: u64,
        total: u64,
    },
    Placing {
        dir: &'a str,
    },
    Done {
        version: &'a str,
        target: &'a str,
        placed: usize,
    },
    None {
        target: &'a str,
    },
    Error {
        error: &'a str,
    },
}

fn json_main(paths: &Paths, verbose: bool) -> ExitCode {
    let mut out = Out::default();
    let mut total = 0;
    let mut last: Option<(Instant, u64)> = None;
    let mut on = |e: Event| match e {
        Event::Start {
            version,
            target,
            total: all,
            have,
        } => {
            total = all;
            out.line(&Line::Start {
                version: &safe(version),
                target: &safe(target),
                total,
                have,
            });
        }
        Event::Progress(t, n, size, bytes) => {
            // the end of a blob always, else at most every EVERY; never the same twice
            let early = last.is_some_and(|(at, _)| at.elapsed() < EVERY);
            if last.is_some_and(|(_, b)| b == bytes) || (n < size && early) {
                return;
            }
            last = Some((Instant::now(), bytes));
            out.line(&Line::Progress {
                title: &safe(t),
                bytes,
                total,
            });
        }
        Event::Placing(d) => out.line(&Line::Placing {
            dir: &safe(&d.display().to_string()),
        }),
        Event::Blob(..) | Event::Placed(_) | Event::Kept(_) => {}
    };
    // with -v, what the registry client says goes to stderr
    let r = images::run(paths, verbose, &mut on);
    match r {
        Ok(Some(d)) => {
            out.line(&Line::Done {
                version: &safe(&d.version),
                target: &safe(&d.target),
                placed: d.placed,
            });
            ExitCode::SUCCESS
        }
        Ok(None) => {
            out.line(&Line::None {
                target: &safe(&images::pin::this_target()),
            });
            ExitCode::FAILURE
        }
        Err(e) => {
            out.line(&Line::Error { error: &safe(&e) });
            ExitCode::FAILURE
        }
    }
}

/// What `fetch --check --json` prints.
#[derive(Serialize)]
struct CheckLine<'a> {
    state: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'a str>,
    target: &'a str,
    total: u64,
    have: u64,
}

fn check_main(paths: &Paths, json: bool) -> ExitCode {
    let c = match images::check(paths) {
        Ok(c) => c,
        Err(e) => return crate::fail("fetch", safe(&e)),
    };
    let state = match c.state {
        State::None => "none",
        State::Busy => "busy",
        State::Ready => "ready",
        State::Missing => "missing",
    };
    if !json {
        println!("{state}");
        return ExitCode::SUCCESS;
    }
    let version = c.version.as_deref().map(safe);
    let target = safe(&c.target);
    Out::default().line(&CheckLine {
        state,
        version: version.as_deref(),
        target: &target,
        total: c.total,
        have: c.have,
    });
    ExitCode::SUCCESS
}
