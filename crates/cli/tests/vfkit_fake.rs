//! The vfkit adapter end to end against stand-ins (tests/fake/vfkit.py, gvproxy.py), with this
//! binary as the guard: the processes, the sockets, the control channel, quit, kill, and the end
//! of a VM when its owner lets go of the guard (what a daemon's death does).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sekimore_vm_vmm::guard;
use sekimore_vm_vmm::vfkit::{lock_path, Vfkit};
use sekimore_vm_vmm::{pin, VmSpec, Vmm};

fn have_python() -> bool {
    Command::new("python3")
        .arg("-c")
        .arg("1")
        .status()
        .is_ok_and(|s| s.success())
}

fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn wait_until(d: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

fn install(dir: &Path, name: &str) -> (PathBuf, String) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fake")
        .join(name);
    let dst = dir.join(name);
    std::fs::copy(&src, &dst).unwrap();
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sha = pin::sha256_hex(&mut std::fs::File::open(&dst).unwrap()).unwrap();
    (dst, sha)
}

fn spec(d: &Path, vm: &str, nic: bool) -> VmSpec {
    VmSpec {
        name: vm.into(),
        boot: d.join("boot"),
        firmware: d.join(format!("{vm}-efi-vars")),
        disks: vec![d.join(format!("{vm}.raw"))],
        mem: "1G".into(),
        cpus: 1,
        vsock: d.join(format!("run/{vm}.sock")),
        ctl_port: 1025,
        vsock_listen: vec![(1024, d.join(format!("run/{vm}.sock_1024")))],
        nic_mac: nic.then(|| "02:5e:c0:00:00:01".into()),
        nat_dir: d.join("net"),
        api: d.join(format!("run/{vm}-vfkit.sock")),
        console: d.join(format!("log/{vm}-com1.log")),
    }
}

#[test]
fn vfkit_under_the_guard_with_gvproxy() {
    if !have_python() {
        eprintln!("skipped: no python3 for the stand-ins");
        return;
    }
    // short: macOS allows 103 bytes in a socket path
    let d = std::env::temp_dir().join(format!("svf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    for sub in ["run", "net", "log", "bin", "exe"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
        std::fs::set_permissions(d.join(sub), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(d.join("gw.raw"), b"").unwrap();
    std::fs::write(d.join("zone.raw"), b"").unwrap();
    let (vfkit, vf_sha) = install(&d.join("bin"), "vfkit.py");
    let (gvproxy, gv_sha) = install(&d.join("bin"), "gvproxy.py");
    let guard = PathBuf::from(env!("CARGO_BIN_EXE_sekimore-vm"));
    let vmm = Vfkit::new(
        vfkit.clone(),
        gvproxy,
        guard,
        d.join("exe"),
        Some(vf_sha.clone()),
    )
    .with_vfkit_pin_for_tests(None)
    .with_gvproxy_pin_for_tests(&gv_sha);
    let v = vmm.verify().unwrap();
    // what starts is the checked copy: replacing the file named afterwards changes nothing
    assert_eq!(v.path, d.join("exe/vfkit"));
    std::fs::write(&vfkit, b"#!/bin/sh\nexit 99\n").unwrap();
    assert!(
        vmm.describe().contains("SEKIMORE_VM_VFKIT_SHA256"),
        "{}",
        vmm.describe()
    );
    assert!(!vmm.hybrid_vsock());

    // the gw VM: a NIC on gvproxy; the control channel through vfkit's socket; quit by REST
    let gw = spec(&d, "gw", true);
    let log = d.join("log/gw-vfkit.log");
    let mut p = vmm.start(&v, &gw, &log).unwrap();
    let pid = p.pid();
    assert!(alive(pid));
    assert!(
        wait_until(Duration::from_secs(10), || gw.vsock.exists()),
        "no control socket"
    );
    let (out, code) =
        sekimore_vm_service::host::exec(&gw.vsock, false, "echo hi", Duration::from_secs(5))
            .unwrap();
    assert_eq!((out.as_str(), code), ("echo hi", 0));
    let args = std::fs::read_to_string(log.with_extension("out")).unwrap();
    assert!(args.contains("--restful-uri unix://"), "{args}");
    assert!(
        args.contains("efi,variable-store=") && args.contains(",create"),
        "{args}"
    );
    assert!(d.join("net/gw-wan.sock").exists(), "no gvproxy socket");
    let gv_pid = String::from_utf8(
        Command::new("pgrep")
            .args([
                "-f",
                &format!("{}-gvproxy.json", d.join("net/gw").display()),
            ])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let gv_pid: u32 = gv_pid
        .split_whitespace()
        .last()
        .expect("gvproxy runs")
        .parse()
        .unwrap();
    p.quit().unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || matches!(
            p.try_wait(),
            Ok(Some(_))
        )),
        "vfkit did not quit"
    );
    assert!(
        wait_until(Duration::from_secs(5), || !alive(gv_pid)),
        "gvproxy outlived its VM"
    );
    drop(p);

    // the zone VM: guest poweroff ends vfkit
    let zone = spec(&d, "zone", false);
    let mut p = vmm.start(&v, &zone, &d.join("log/zone-vfkit.log")).unwrap();
    assert!(wait_until(Duration::from_secs(10), || zone.vsock.exists()));
    let _ = sekimore_vm_service::host::exec(
        &zone.vsock,
        false,
        "systemctl poweroff",
        Duration::from_secs(5),
    );
    assert!(wait_until(Duration::from_secs(10), || matches!(
        p.try_wait(),
        Ok(Some(_))
    )));
    drop(p);

    // kill: at once; a stale control socket from it does not stop the next start
    let mut p = vmm.start(&v, &zone, &d.join("log/zone-vfkit.log")).unwrap();
    let pid = p.pid();
    assert!(wait_until(Duration::from_secs(10), || zone.vsock.exists()));
    // while it runs its disk is locked, and the lock names it
    let lock = lock_path(&zone).display().to_string();
    let e = guard::lock(&lock, Duration::from_millis(300), false).unwrap_err();
    assert!(e.contains("in use") && e.contains(&pid.to_string()), "{e}");
    let t0 = Instant::now();
    p.kill().unwrap();
    assert!(
        !alive(pid) && t0.elapsed() < Duration::from_secs(5),
        "{:?}",
        t0.elapsed()
    );
    drop(p);

    // the owner lets go (a daemon that dies closes the lifeline the same way): the guard ends
    // vfkit and gvproxy
    let p = vmm.start(&v, &gw, &log).unwrap();
    let pid = p.pid();
    assert!(wait_until(Duration::from_secs(10), || gw.vsock.exists()));
    drop(p);
    assert!(
        wait_until(Duration::from_secs(12), || !alive(pid)),
        "vfkit outlived its guard's lifeline"
    );
    // the guard killed outright: the vfkit it leaves keeps the disk locked, so a next start
    // cannot put a second vfkit on the disk; once that vfkit ends, the disk is free
    let p = vmm.start(&v, &zone, &d.join("log/zone-vfkit.log")).unwrap();
    let pid = p.pid();
    let ppid = Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .unwrap()
        .stdout;
    let guard_pid = String::from_utf8(ppid).unwrap().trim().to_string();
    assert!(Command::new("kill")
        .args(["-9", &guard_pid])
        .status()
        .unwrap()
        .success());
    std::mem::forget(p);
    // the guard is this test's child: once killed it stays a zombie until reaped
    assert!(wait_until(Duration::from_secs(5), || {
        let st = Command::new("ps")
            .args(["-o", "stat=", "-p", &guard_pid])
            .output()
            .unwrap()
            .stdout;
        let st = String::from_utf8_lossy(&st);
        st.trim().is_empty() || st.contains('Z')
    }));
    assert!(alive(pid), "the vfkit went with its guard");
    assert!(guard::lock(&lock, Duration::from_millis(300), false).is_err());
    Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(wait_until(Duration::from_secs(5), || guard::lock(
        &lock,
        Duration::ZERO,
        false
    )
    .is_ok()));
    std::fs::remove_dir_all(&d).unwrap();
}
