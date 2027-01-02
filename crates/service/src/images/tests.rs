use super::mock::{self, Images, Opts};
use super::*;
use sekimore_vm_sync::testdir::TestDir;

fn paths(d: &TestDir) -> Paths {
    let h = d.join("home");
    Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(h.clone()),
        _ => None,
    })
    .unwrap()
}

fn pin_of(i: &Images, url: &str) -> (Pin, Target) {
    let p = pin::parse(&i.pin(url, "any-os")).unwrap();
    let t = p.targets[0].clone();
    (p, t)
}

/// fetch and place, as `run` does, with the pin and proxy given; the events as lines
fn go(
    paths: &Paths,
    p: &Pin,
    t: &Target,
    proxy: Option<&ProxyConf>,
) -> (Result<usize, String>, Vec<String>) {
    let mut ev = Vec::new();
    let mut on = |e: Event| {
        ev.push(match e {
            Event::Progress(..) | Event::Start { .. } | Event::Placing(_) => return,
            Event::Blob(t, _, now) => format!("blob {t} {}", if now { "fetched" } else { "had" }),
            Event::Placed(d) => format!("placed {}", d.display()),
            Event::Kept(d) => format!("kept {}", d.display()),
        })
    };
    let r = fetch_and_place(paths, p, t, proxy, false, &mut on);
    (r, ev)
}

fn file(i: &Images, path: &str) -> Vec<u8> {
    i.files.iter().find(|(p, _)| p == path).unwrap().1.clone()
}

fn assert_placed(paths: &Paths, i: &Images) {
    let d = &paths.disks;
    assert!(fs::read(d.join("gw/disk.raw")).unwrap() == file(i, "gw/disk.raw"));
    assert_eq!(
        fs::read(d.join("gw/boot/vmlinuz")).unwrap(),
        file(i, "gw/boot/vmlinuz")
    );
    assert_eq!(
        fs::read(d.join("gw/boot/boot.json")).unwrap(),
        file(i, "gw/boot/boot.json")
    );
    assert!(fs::read(d.join("zone/disk.raw")).unwrap() == file(i, "zone/disk.raw"));
    assert!(fs::read(d.join("image/zone/disk.raw")).unwrap() == file(i, "zone/disk.raw"));
    let mark: serde_json::Value =
        serde_json::from_slice(&fs::read(d.join("zone/sizes.json")).unwrap()).unwrap();
    assert_eq!(mark, json!({"new": true, "disk_mib": 4}));
    assert!(!d.join("image/zone/sizes.json").exists());
    assert!(!d.join("gw/disk.raw.new").exists() && !d.join("gw/boot.new").exists());
}

#[test]
fn fetches_with_a_token_follows_the_redirect_without_it_and_places_everything() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, t) = pin_of(&i, &s.url);
    let (r, ev) = go(&p, &pin, &t, None);
    assert_eq!(r.unwrap(), 3, "{ev:?}");
    assert_placed(&p, &i);
    assert_eq!(
        ev.iter().filter(|e| e.ends_with("fetched")).count(),
        6,
        "{ev:?}"
    );
    let log = s.lines();
    assert!(
        log[0].starts_with("registry GET /v2/sekimore/vm-images/manifests/sha256:")
            && log[0].ends_with("auth=-"),
        "{log:?}"
    );
    assert!(
        log[1].starts_with("registry GET /token?service=127.0.0.1%3A")
            && log[1].contains("scope=repository%3Asekimore%2Fvm-images%3Apull"),
        "{log:?}"
    );
    assert!(log[2].ends_with("auth=Bearer mock-token-1"), "{log:?}");
    // every blob from the CDN, none with the registry's token
    let cdn: Vec<&String> = log.iter().filter(|l| l.starts_with("cdn ")).collect();
    assert_eq!(cdn.len(), 6, "{log:?}");
    assert!(
        cdn.iter().all(|l| l.contains("auth=false range=-")),
        "{log:?}"
    );
    // the disk is sparse where it is zeros. Linux only: on the macOS runner a 4 MiB file with holes
    // of 3.6 MiB showed all 4 allocated; APFS on a real disk is a real-machine check
    #[cfg(target_os = "linux")]
    {
        let a = crate::sys::allocated_mib(&p.disks.join("zone/disk.raw")).unwrap();
        assert!(a < 4, "{a} MiB allocated of 4");
    }
}

#[test]
fn a_second_fetch_needs_no_network_and_keeps_the_disks() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, t) = pin_of(&i, &s.url);
    go(&p, &pin, &t, None).0.unwrap();
    fs::write(p.disks.join("zone/disk.raw"), b"my work").unwrap();
    let n = s.lines().len();
    let (r, ev) = go(&p, &pin, &t, None);
    assert_eq!(r.unwrap(), 0);
    assert_eq!(s.lines().len(), n, "no request");
    assert_eq!(
        ev.iter().filter(|e| e.ends_with(" had")).count(),
        6,
        "{ev:?}"
    );
    assert_eq!(
        ev.iter().filter(|e| e.starts_with("kept ")).count(),
        3,
        "{ev:?}"
    );
    assert_eq!(fs::read(p.disks.join("zone/disk.raw")).unwrap(), b"my work");
}

#[test]
fn a_missing_disk_alone_is_placed_and_the_others_stay() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, t) = pin_of(&i, &s.url);
    fs::create_dir_all(p.disks.join("zone")).unwrap();
    fs::write(p.disks.join("zone/disk.raw"), b"my work").unwrap();
    fs::write(p.disks.join("zone/sizes.json"), b"{}").unwrap();
    let (r, ev) = go(&p, &pin, &t, None);
    assert_eq!(r.unwrap(), 2, "{ev:?}");
    assert_eq!(fs::read(p.disks.join("zone/disk.raw")).unwrap(), b"my work");
    assert_eq!(fs::read(p.disks.join("zone/sizes.json")).unwrap(), b"{}");
    assert!(fs::read(p.disks.join("image/zone/disk.raw")).unwrap() == file(&i, "zone/disk.raw"));
    assert!(
        ev.contains(&format!(
            "kept {}",
            p.disks.join("zone").join("disk.raw").display()
        )),
        "{ev:?}"
    );
}

#[test]
fn a_blob_cut_short_goes_on_where_it_stopped() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    // 1000 bytes per answer: the kernel (6000) takes more answers than one fetch tries
    let s = i.serve(Opts {
        cut_each: Some(1000),
        ..Default::default()
    });
    let (pin, t) = pin_of(&i, &s.url);
    let (r, _) = go(&p, &pin, &t, None);
    let e = r.unwrap_err();
    assert!(e.contains("cut short at 3000 of"), "{e}");
    assert!(!p.disks.join("gw/disk.raw").exists(), "nothing placed");
    let mut n = 0;
    let r = loop {
        n += 1;
        let (r, _) = go(&p, &pin, &t, None);
        if r.is_ok() || n > 60 {
            break r;
        }
    };
    r.unwrap();
    assert_placed(&p, &i);
    let log = s.lines();
    assert!(
        log.iter()
            .any(|l| l.starts_with("cdn ") && l.ends_with("range=bytes=3000-")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.starts_with("cdn ") && l.ends_with("range=bytes=5000-")),
        "{log:?}"
    );
    assert!(
        fs::read_dir(p.home.join("images/partial"))
            .unwrap()
            .next()
            .is_none(),
        "no partial blob left"
    );
}

#[test]
fn a_server_that_ignores_the_range_gets_the_blob_from_the_start() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts {
        no_range: true,
        ..Default::default()
    });
    let (pin, t) = pin_of(&i, &s.url);
    // a part left by an earlier fetch
    let part = p.home.join("images/partial");
    fs::create_dir_all(&part).unwrap();
    let k = t
        .files
        .iter()
        .find(|f| f.title == "gw/boot/vmlinuz")
        .unwrap();
    fs::write(part.join(&k.blob[7..]), &file(&i, "gw/boot/vmlinuz")[..100]).unwrap();
    go(&p, &pin, &t, None).0.unwrap();
    assert_placed(&p, &i);
    assert!(s.lines().iter().any(|l| l.ends_with("range=bytes=100-")));
}

#[test]
fn a_blob_with_another_digest_is_refused_and_nothing_is_placed() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts {
        corrupt: true,
        ..Default::default()
    });
    let (pin, t) = pin_of(&i, &s.url);
    let e = go(&p, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("not the pinned sha256:"), "{e}");
    assert!(!p.disks.exists() || !p.disks.join("gw").exists());
    assert!(
        fs::read_dir(p.home.join("images/partial"))
            .unwrap()
            .next()
            .is_none(),
        "the bad part is gone"
    );
}

#[test]
fn a_file_that_decompresses_to_other_bytes_is_refused() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let mut text = i.pin(&s.url, "any-os");
    let good = t_sha(&file(&i, "gw/disk.raw"));
    text = text.replace(&good, &"0".repeat(64));
    let pin = pin::parse(&text).unwrap();
    let t = pin.targets[0].clone();
    let e = go(&p, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("gw/disk.raw: after decompression sha256"), "{e}");
    assert!(!p.disks.join("gw/disk.raw").exists());
    assert!(!p.disks.join("gw/disk.raw.new").exists());
}

#[test]
fn a_file_longer_than_pinned_leaves_nothing_half_written() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, mut t) = pin_of(&i, &s.url);
    let f = t
        .files
        .iter_mut()
        .find(|f| f.title == "gw/disk.raw.zst")
        .unwrap();
    f.raw_size = 2 << 20;
    let e = go(&p, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("gw/disk.raw: longer than its"), "{e}");
    assert!(!p.disks.join("gw/disk.raw.new").exists());
    assert!(!p.disks.join("gw/disk.raw").exists());
}

#[test]
fn a_cached_blob_that_changed_is_taken_again() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, t) = pin_of(&i, &s.url);
    go(&p, &pin, &t, None).0.unwrap();
    // the cache keeps done.json; a blob in it changes, the same size; the disks go
    let hexd = pin::digest_hex(&t.manifest).unwrap();
    let blob = p.home.join("images").join(hexd).join("zone/disk.raw.zst");
    let mut b = fs::read(&blob).unwrap();
    b[10] ^= 0xff;
    fs::write(&blob, &b).unwrap();
    for v in ["gw", "zone", "image/zone"] {
        fs::remove_file(p.disks.join(v).join("disk.raw")).unwrap();
    }
    let (r, ev) = go(&p, &pin, &t, None);
    assert_eq!(r.unwrap(), 3, "{ev:?}");
    assert!(
        ev.contains(&"blob zone/disk.raw.zst fetched".to_string()),
        "{ev:?}"
    );
    assert!(
        ev.contains(&"blob gw/disk.raw.zst had".to_string()),
        "{ev:?}"
    );
    assert!(fs::read(p.disks.join("zone/disk.raw")).unwrap() == file(&i, "zone/disk.raw"));
}

#[cfg(unix)]
#[test]
fn a_link_at_the_temporary_name_is_not_written_through() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, t) = pin_of(&i, &s.url);
    let outside = d.join("outside");
    fs::write(&outside, b"keep me").unwrap();
    fs::create_dir_all(p.disks.join("gw")).unwrap();
    std::os::unix::fs::symlink(&outside, p.disks.join("gw/disk.raw.new")).unwrap();
    go(&p, &pin, &t, None).0.unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"keep me");
    assert!(fs::read(p.disks.join("gw/disk.raw")).unwrap() == file(&i, "gw/disk.raw"));
}

fn t_sha(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

#[test]
fn an_unknown_manifest_and_one_with_other_layers_are_refused() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, mut t) = pin_of(&i, &s.url);
    let good = t.manifest.clone();
    t.manifest = format!("sha256:{}", "1".repeat(64));
    let e = go(&p, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("HTTP 404 for manifest sha256:111"), "{e}");
    // the pin names a file the manifest does not have
    t.manifest = good;
    t.files.pop();
    let e = go(&p, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("its layers are not the pinned files"), "{e}");
    assert!(
        s.lines().iter().all(|l| !l.starts_with("cdn ")),
        "no blob fetched"
    );
}

#[test]
fn through_a_proxy_with_a_password() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let px = mock::proxy(Some("gateway:s3cret"));
    let (pin, t) = pin_of(&i, &s.url);
    let mut conf = ProxyConf {
        url: px.url.clone(),
        user: Some("gateway".into()),
        password: Some("wrong".into()),
        ca_pem: None,
    };
    let e = go(&p, &pin, &t, Some(&conf)).0.unwrap_err();
    assert!(e.contains("407"), "{e}");
    conf.password = Some("s3cret".into());
    go(&p, &pin, &t, Some(&conf)).0.unwrap();
    assert_placed(&p, &i);
    let log = px.lines();
    // Basic Z2F0ZXdheTpzM2NyZXQ= is gateway:s3cret
    let ok: Vec<&String> = log
        .iter()
        .filter(|l| l.ends_with("proxy-auth=Basic Z2F0ZXdheTpzM2NyZXQ="))
        .collect();
    assert!(ok.iter().any(|l| l.contains("/manifests/")), "{log:?}");
    assert!(ok.iter().any(|l| l.contains("/token?")), "{log:?}");
    assert_eq!(
        ok.iter().filter(|l| l.contains("/blob/")).count(),
        6,
        "the CDN through it too: {log:?}"
    );
}

#[test]
fn up_and_a_named_zone_need_their_own_disks() {
    let d = TestDir::new();
    let p = paths(&d);
    assert!(missing(&p, Need::Up) && missing(&p, Need::Named) && missing(&p, Need::Gw));
    // the gw VM's alone is enough for the gw VM alone
    fs::create_dir_all(p.disks.join("gw")).unwrap();
    fs::write(p.disks.join("gw").join("disk.raw"), b"").unwrap();
    assert!(!missing(&p, Need::Gw));
    assert!(missing(&p, Need::Up));
    for dir in [p.disks.join("gw"), p.disks.join("zone")] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("disk.raw"), b"").unwrap();
    }
    // disks built here: `up` has what it needs, though the zone image is not there
    assert!(!missing(&p, Need::Up));
    assert!(missing(&p, Need::Named));
}

#[test]
fn too_little_room_is_said_before_anything_is_fetched() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, mut t) = pin_of(&i, &s.url);
    // a disk that would take 200 TiB
    let f = t
        .files
        .iter_mut()
        .find(|f| f.title == "zone/disk.raw.zst")
        .unwrap();
    f.data_size = 200 << 40;
    let e = go(&p, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("MiB free, the images need"), "{e}");
    assert!(!p.disks.join("gw/disk.raw").exists());
    let log = s.log.lock().unwrap().clone();
    assert!(
        !log.iter()
            .any(|l| l.contains("/blobs/") || l.contains("/blob/")),
        "no blob was asked for: {log:?}"
    );

    // the disks elsewhere: said for them, still before any blob
    let elsewhere = TestDir::new();
    let mut q = paths(&d);
    q.disks = elsewhere.join("disks");
    let e = go(&q, &pin, &t, None).0.unwrap_err();
    assert!(e.contains("MiB free, the disks need"), "{e}");
    let log = s.log.lock().unwrap().clone();
    assert!(
        !log.iter()
            .any(|l| l.contains("/blobs/") || l.contains("/blob/")),
        "no blob was asked for: {log:?}"
    );
}

#[test]
fn old_versions_and_partial_blobs_of_them_are_swept() {
    let d = TestDir::new();
    let p = paths(&d);
    let i = mock::images();
    let s = i.serve(Opts::default());
    let (pin, t) = pin_of(&i, &s.url);
    let root = p.home.join("images");
    let old = root.join("a".repeat(64));
    fs::create_dir_all(&old).unwrap();
    fs::create_dir_all(root.join("partial")).unwrap();
    fs::write(root.join("partial").join("b".repeat(64)), b"x").unwrap();
    fs::write(root.join("notes.txt"), b"not ours to judge").unwrap();
    go(&p, &pin, &t, None).0.unwrap();
    assert!(!old.exists());
    assert!(!root.join("partial").join("b".repeat(64)).exists());
    assert!(root.join("notes.txt").exists());
    assert!(root.join(&t.manifest[7..]).join("done.json").is_file());
}

#[test]
fn pins_that_are_refused() {
    let i = mock::images();
    let good = i.pin("ghcr.io", "x");
    assert!(pin::parse(&good).is_ok());
    for (from, to, why) in [
        ("\"gw/disk.raw.zst\"", "\"../disk.raw.zst\"", "not a path"),
        (
            "\"zone/disk.raw.zst\"",
            "\"zone/other.raw.zst\"",
            "no zone/disk.raw",
        ),
        (
            "\"compression\": \"zstd\"",
            "\"compression\": \"xz\"",
            "only zstd",
        ),
        ("\"ghcr.io\"", "\"http://example.com\"", "plain http only"),
    ] {
        let e = pin::parse(&good.replacen(from, to, 1)).unwrap_err();
        assert!(e.contains(why), "{from}: {e}");
    }
    let empty = r#"{"registry":"ghcr.io","repository":"sekimore/vm-images","version":"","made_from":"","targets":[]}"#;
    assert!(pin::parse(empty).unwrap().targets.is_empty());
}

/// A frame made by the reference zstd (libzstd through Python 3.14's `compression.zstd`, level 10,
/// with the content checksum and size, as the build's `zstd -10`), not by ruzstd's own encoder.
#[test]
fn a_frame_of_the_reference_zstd_is_read() {
    let d = TestDir::new();
    let src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/images/testdata/python-zstd-10.raw.zst");
    let f = File {
        title: "gw/disk.raw.zst".into(),
        media_type: "application/vnd.sekimore.vm-image.disk.v1+zstd".into(),
        blob: "sha256:51e46fd71c77f7b4e05041f1403d48b40d9c4c9f80705cabecf60a88be63c141".into(),
        size: 17732,
        compression: Some("zstd".into()),
        sha256: "767acff7db87b63169c32892985cc25ddfef92608abfc58b940557ed27b24cf7".into(),
        raw_size: 3162112,
        data_size: 3 << 20,
    };
    let to = d.join("disk.raw");
    unpack(&src, &f, &to).unwrap();
    assert_eq!(fs::metadata(&to).unwrap().len(), 3162112);
}
