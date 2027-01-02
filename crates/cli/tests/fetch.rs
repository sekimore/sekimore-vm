//! `sekimore-vm fetch` as a person runs it, against a mock registry on 127.0.0.1 (Issue #240).
//! The mock follows the OCI distribution spec and ghcr as far as known from memory: see its
//! header.

use std::path::PathBuf;
use std::process::Command;

use sekimore_vm_sync::testdir::TestDir;

#[allow(dead_code)]
#[path = "../../service/src/images/mock.rs"]
mod mock;

fn target() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

struct Home {
    d: TestDir,
}

impl Home {
    fn new(pin: &str) -> Home {
        let d = TestDir::new();
        std::fs::create_dir_all(d.join("u")).unwrap();
        std::fs::write(d.join("pin.json"), pin).unwrap();
        Home { d }
    }

    fn disks(&self) -> PathBuf {
        self.d.join("u/state/vm")
    }

    /// Exit code, stdout, stderr.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .env("HOME", self.d.join("u"))
            .env("SEKIMORE_VM_HOME", self.d.join("u/state"))
            .env("SEKIMORE_VM_CONFIG", self.d.join("none.toml"))
            .env("SEKIMORE_VM_IMAGES_PIN", self.d.join("pin.json"))
            .env_remove("SEKIMORE_VM_DISKS")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("https_proxy")
            .env_remove("HTTPS_PROXY")
            .env_remove("http_proxy")
            .env_remove("ALL_PROXY")
            .current_dir(self.d.join("u"))
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    }
}

#[test]
fn fetch_places_the_disks_then_finds_them_there() {
    let i = mock::images();
    let s = i.serve(mock::Opts::default());
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, out, err) = h.cli(&["fetch"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert_eq!(
        out,
        format!("images 0.0.1 ({}): placed 3 of 3 disks\n", target())
    );
    for f in [
        "gw/disk.raw",
        "gw/boot/vmlinuz",
        "gw/boot/initrd.img",
        "zone/disk.raw",
        "image/zone/disk.raw",
    ] {
        assert!(h.disks().join(f).is_file(), "{f}");
    }
    let (code, out, err) = h.cli(&["fetch", "-v"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        format!("images 0.0.1 ({}): the disks are there\n", target())
    );
    assert_eq!(
        err.lines().filter(|l| l.starts_with("had ")).count(),
        6,
        "{err}"
    );
    assert_eq!(
        err.lines().filter(|l| l.starts_with("kept ")).count(),
        3,
        "{err}"
    );
}

#[test]
fn no_pinned_images_for_this_computer() {
    let i = mock::images();
    // a pin with no target at all, and one with another computer's
    let empty = r#"{"registry":"ghcr.io","repository":"sekimore/vm-images","version":"","made_from":"","targets":[]}"#;
    for pin in [empty.to_string(), i.pin("ghcr.io", "other-os")] {
        let h = Home::new(&pin);
        let (code, out, err) = h.cli(&["fetch"]);
        assert_eq!(code, 1, "{out}");
        assert_eq!(
            err,
            format!("sekimore-vm: fetch: this build pins no images for {}: the acceptance kit builds them (test/accept)\n", target())
        );
        assert!(!h.disks().exists());
    }
}

#[test]
fn a_blob_with_another_digest_is_one_line_and_nothing_is_placed() {
    let i = mock::images();
    let s = i.serve(mock::Opts {
        corrupt: true,
        ..Default::default()
    });
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, out, err) = h.cli(&["fetch"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(
        err.starts_with("sekimore-vm: fetch: ") && err.contains("not the pinned sha256:"),
        "{err}"
    );
    assert!(!h.disks().join("gw/disk.raw").exists());
}

#[test]
fn a_fetch_cut_short_is_taken_up_by_the_next() {
    let i = mock::images();
    let s = i.serve(mock::Opts {
        cut_each: Some(1000),
        ..Default::default()
    });
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, _, err) = h.cli(&["fetch"]);
    assert_eq!(code, 1);
    assert!(err.contains("cut short at 3000 of"), "{err}");
    let mut n = 0;
    let out = loop {
        n += 1;
        let (code, out, err) = h.cli(&["fetch"]);
        if code == 0 {
            break out;
        }
        assert!(err.contains("cut short"), "{err}");
        assert!(n < 40, "{err}");
    };
    assert!(out.ends_with("placed 3 of 3 disks\n"), "{out}");
    assert!(s.lines().iter().any(|l| l.ends_with("range=bytes=3000-")));
}

#[test]
fn through_the_upstream_proxy_of_the_host_config() {
    let i = mock::images();
    let s = i.serve(mock::Opts::default());
    let px = mock::proxy_at(&mock::outside_ip(), None);
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, _, err) = h.cli(&["config", "proxy.url", &px.url]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = h.cli(&["fetch"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.ends_with("placed 3 of 3 disks\n"), "{out}");
    let log = px.lines();
    assert!(
        log.iter().any(|l| l.contains("/manifests/sha256:")),
        "{log:?}"
    );
    assert_eq!(
        log.iter().filter(|l| l.contains("/blob/")).count(),
        6,
        "{log:?}"
    );
}

// `fetch --json` and `fetch --check --json`, for a client without a terminal (Issue #247)

fn lines(out: &str) -> Vec<serde_json::Value> {
    out.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

fn total(i: &mock::Images) -> u64 {
    i.blobs.iter().map(|(_, b)| b.len() as u64).sum()
}

/// The progress lines are in order, of the whole, and end at it.
fn assert_progress(ev: &[serde_json::Value], from: u64, all: u64) {
    let bytes: Vec<u64> = ev
        .iter()
        .filter(|e| e["event"] == "progress")
        .map(|e| {
            assert_eq!(e["total"], all, "{e}");
            assert!(e["title"].is_string(), "{e}");
            e["bytes"].as_u64().unwrap()
        })
        .collect();
    assert!(!bytes.is_empty(), "{ev:?}");
    assert!(bytes[0] >= from, "{bytes:?}");
    assert!(bytes.windows(2).all(|w| w[0] <= w[1]), "{bytes:?}");
    assert_eq!(*bytes.last().unwrap(), all, "{bytes:?}");
}

#[test]
fn fetch_json_tells_each_step_and_then_that_all_is_there() {
    let i = mock::images();
    let s = i.serve(mock::Opts::default());
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, out, err) = h.cli(&["fetch", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    println!("fetch --json:\n{out}");
    let ev = lines(&out);
    let all = total(&i);
    assert_eq!(
        ev[0],
        serde_json::json!({"event": "start", "version": "0.0.1", "target": target(), "total": all, "have": 0})
    );
    assert_progress(&ev, 0, all);
    let placing: Vec<PathBuf> = ev
        .iter()
        .filter(|e| e["event"] == "placing")
        .map(|e| PathBuf::from(e["dir"].as_str().unwrap()))
        .collect();
    assert_eq!(
        placing,
        [
            h.disks().join("gw"),
            h.disks().join("zone"),
            h.disks().join("image").join("zone")
        ]
    );
    // the placing comes after the last byte
    let first_placing = ev.iter().position(|e| e["event"] == "placing").unwrap();
    assert!(ev[first_placing..].iter().all(|e| e["event"] != "progress"));
    assert_eq!(
        ev.last().unwrap(),
        &serde_json::json!({"event": "done", "version": "0.0.1", "target": target(), "placed": 3})
    );
    assert!(h.disks().join("gw/disk.raw").is_file());

    let (code, out, err) = h.cli(&["fetch", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert_eq!(
        lines(&out),
        [
            serde_json::json!({"event": "start", "version": "0.0.1", "target": target(), "total": all, "have": all}),
            serde_json::json!({"event": "done", "version": "0.0.1", "target": target(), "placed": 0}),
        ]
    );
}

#[test]
fn fetch_json_ends_with_an_error_line() {
    let i = mock::images();
    let s = i.serve(mock::Opts {
        corrupt: true,
        ..Default::default()
    });
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, out, err) = h.cli(&["fetch", "--json"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    println!("fetch --json, a bad blob:\n{out}");
    let ev = lines(&out);
    assert_eq!(ev[0]["event"], "start");
    let last = ev.last().unwrap();
    assert_eq!(last["event"], "error", "{out}");
    assert_eq!(last.as_object().unwrap().len(), 2, "{last}");
    assert!(
        last["error"]
            .as_str()
            .unwrap()
            .contains("not the pinned sha256:"),
        "{last}"
    );
    assert!(!ev.iter().any(|e| e["event"] == "placing"), "{out}");
    assert!(!h.disks().join("gw/disk.raw").exists());
}

#[test]
fn fetch_json_and_check_without_pinned_images() {
    let i = mock::images();
    let h = Home::new(&i.pin("ghcr.io", "other-os"));
    let (code, out, err) = h.cli(&["fetch", "--json"]);
    assert_eq!((code, err.as_str()), (1, ""), "{out}");
    assert_eq!(
        lines(&out),
        [serde_json::json!({"event": "none", "target": target()})]
    );
    let (code, out, err) = h.cli(&["fetch", "--check", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert_eq!(
        lines(&out),
        [serde_json::json!({"state": "none", "target": target(), "total": 0, "have": 0})]
    );
    let (code, out, _) = h.cli(&["fetch", "--check"]);
    assert_eq!((code, out.as_str()), (0, "none\n"));
    assert!(!h.d.join("u/state/images").exists(), "nothing written");
}

#[test]
fn a_stopped_fetch_goes_on_from_where_it_was_and_check_tells_the_states() {
    let i = mock::images();
    let all = total(&i);
    let check = |h: &Home| {
        let (code, out, err) = h.cli(&["fetch", "--check", "--json"]);
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        let v = lines(&out);
        assert_eq!(v.len(), 1, "{out}");
        assert_eq!(v[0]["version"], "0.0.1");
        assert_eq!(v[0]["target"], target());
        assert_eq!(v[0]["total"], all);
        v[0].clone()
    };
    // a CDN that sends 1000 bytes of a blob and then nothing
    let stalls = i.serve(mock::Opts {
        stall: Some(1000),
        ..Default::default()
    });
    let h = Home::new(&i.pin(&stalls.url, &target()));
    let c = check(&h);
    assert_eq!((&c["state"], &c["have"]), (&"missing".into(), &0.into()));
    assert!(!h.d.join("u/state/images").exists(), "check writes nothing");

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
        .args(["fetch", "--json"])
        .env("HOME", h.d.join("u"))
        .env("SEKIMORE_VM_HOME", h.d.join("u/state"))
        .env("SEKIMORE_VM_CONFIG", h.d.join("none.toml"))
        .env("SEKIMORE_VM_IMAGES_PIN", h.d.join("pin.json"))
        .env_remove("SEKIMORE_VM_DISKS")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("https_proxy")
        .env_remove("HTTPS_PROXY")
        .env_remove("http_proxy")
        .env_remove("ALL_PROXY")
        .current_dir(h.d.join("u"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut r = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    std::io::BufRead::read_line(&mut r, &mut first).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&first).unwrap()["event"],
        "start"
    );
    // the first bytes are in the partial blob
    let partial = h.d.join("u/state/images/partial");
    let t0 = std::time::Instant::now();
    loop {
        let some = std::fs::read_dir(&partial)
            .map(|rd| {
                rd.flatten()
                    .any(|e| std::fs::metadata(e.path()).is_ok_and(|m| m.len() > 0))
            })
            .unwrap_or(false);
        if some {
            break;
        }
        assert!(t0.elapsed().as_secs() < 30, "no partial blob");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(check(&h)["state"], "busy");
    child.kill().unwrap();
    child.wait().unwrap();
    let c = check(&h);
    assert_eq!(c["state"], "missing");
    assert!(c["have"].as_u64().unwrap() > 0, "{c}");

    // the next fetch, from a registry that answers, starts with what is there
    let s = i.serve(mock::Opts::default());
    std::fs::write(h.d.join("pin.json"), i.pin(&s.url, &target())).unwrap();
    let (code, out, err) = h.cli(&["fetch", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    let ev = lines(&out);
    let have = ev[0]["have"].as_u64().unwrap();
    assert!(ev[0]["event"] == "start" && have > 0, "{out}");
    assert_progress(&ev, have, all);
    assert_eq!(ev.last().unwrap()["placed"], 3, "{out}");
    assert!(
        s.lines().iter().any(|l| l.contains("range=bytes=")),
        "{:?}",
        s.lines()
    );
    let c = check(&h);
    assert_eq!((&c["state"], &c["have"]), (&"ready".into(), &all.into()));
}

#[test]
fn check_is_busy_while_another_holds_the_lock() {
    let i = mock::images();
    let h = Home::new(&i.pin("ghcr.io", &target()));
    let dir = h.d.join("u/state/images");
    std::fs::create_dir_all(&dir).unwrap();
    let f = std::fs::File::create(dir.join("lock")).unwrap();
    f.lock().unwrap();
    let (code, out, err) = h.cli(&["fetch", "--check", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    let v = lines(&out);
    assert_eq!(v[0]["state"], "busy", "{out}");
    let (code, out, _) = h.cli(&["fetch", "--json"]);
    assert_eq!(code, 1);
    let ev = lines(&out);
    assert_eq!(ev.len(), 1, "{out}");
    assert_eq!(ev[0]["event"], "error");
    f.unlock().unwrap();
    let (_, out, _) = h.cli(&["fetch", "--check"]);
    assert_eq!(out, "missing\n");
}

#[test]
fn fetch_check_takes_no_other_words() {
    let h = Home::new("{}");
    for args in [&["fetch", "--check", "-v"][..], &["fetch", "--jsn"][..]] {
        let (code, out, err) = h.cli(args);
        assert_eq!((code, out.as_str()), (2, ""), "{args:?}");
        assert!(err.starts_with("usage: sekimore-vm fetch"), "{err}");
    }
}

#[test]
fn a_lock_held_for_a_moment_as_check_does_is_waited_for() {
    let i = mock::images();
    let s = i.serve(mock::Opts::default());
    let h = Home::new(&i.pin(&s.url, &target()));
    let dir = h.d.join("u/state/images");
    std::fs::create_dir_all(&dir).unwrap();
    let f = std::fs::File::create(dir.join("lock")).unwrap();
    f.lock_shared().unwrap();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        f.unlock().unwrap();
    });
    let (code, out, err) = h.cli(&["fetch", "--json"]);
    t.join().unwrap();
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert_eq!(lines(&out).last().unwrap()["placed"], 3, "{out}");
}
