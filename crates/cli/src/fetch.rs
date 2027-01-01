//! `sekimore-vm fetch`: the pinned gw and zone VM images, from the registry, placed where a disk
//! is missing (sekimore_vm_service::images). `up` does the same first when a disk is missing.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use sekimore_vm_service::config::Paths;
use sekimore_vm_service::images::{self, Event};

pub const USAGE: &str = "       sekimore-vm fetch [-v]";

/// Fetches and places; the progress on a terminal, the files with `verbose`.
pub fn run(paths: &Paths, verbose: bool) -> Result<Option<images::Done>, String> {
    let tty = std::io::stderr().is_terminal();
    let mut last = (String::new(), u64::MAX);
    let mut on = |e: Event| match e {
        Event::Progress(t, n, size) if tty => {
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
        Event::Placed(d) if verbose => eprintln!("placed {}", d.display()),
        Event::Kept(d) if verbose => eprintln!("kept {}: it is there", d.display()),
        Event::Placed(_) | Event::Kept(_) => {}
    };
    images::run(paths, verbose, &mut on)
}

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    let mut verbose = false;
    for a in args {
        match a.as_str() {
            "-v" | "--verbose" => verbose = true,
            _ => {
                eprintln!("usage: sekimore-vm fetch [-v]");
                return ExitCode::from(2);
            }
        }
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
