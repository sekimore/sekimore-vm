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
use sekimore_vm_vmm::{boot, console, pin, Verified, VmSpec, Vmm};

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

/// Kills the guard of the VMM process `pid`, and only it; returns the guard's pid.
fn kill_guard(pid: u32) -> String {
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
    guard_pid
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
        console_sock: d.join(format!("run/{vm}-com1.sock")),
        machine_id: None,
        restore: None,
    }
}

fn copies(exe: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(exe)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| boot::is_copy(n))
        .collect();
    v.sort();
    v
}

/// A VM booted directly, restarted, and a restart whose copies cannot be made.
fn direct_boot(vmm: &Vfkit, v: &Verified, gw: &VmSpec, d: &Path) {
    let (dir, exe, log) = (&gw.boot, d.join("exe"), d.join("log/gw-direct.log"));
    std::fs::create_dir_all(dir).unwrap();
    // the marks of an x86 bzImage and of an arm64 Image: a kernel on any host
    let mut k = vec![0u8; 1024];
    k[0x202..0x206].copy_from_slice(b"HdrS");
    k[0x38..0x3c].copy_from_slice(b"ARM\x64");
    std::fs::write(dir.join(boot::KERNEL), &k).unwrap();
    std::fs::write(dir.join(boot::INITRD), b"initrd").unwrap();
    let sha = |b: &[u8]| pin::sha256_hex(&mut &b[..]).unwrap();
    let taken = boot::Taken {
        release: "6.12.1",
        root_partuuid: "fa6159d0-1def-4585-9286-ac4187b0fdcd",
        kernel_sha256: &sha(&k),
        initrd_sha256: &sha(b"initrd"),
    };
    boot::pin_files(dir, &taken, std::env::consts::ARCH).unwrap();

    let first = vmm.prepare_boot(gw).unwrap();
    let mut p = vmm.start(v, gw, first, &log).unwrap();
    assert!(wait_until(Duration::from_secs(10), || gw.vsock.exists()));
    let running = copies(&exe);
    assert_eq!(running.len(), 2, "{running:?}");
    let args = std::fs::read_to_string(log.with_extension("out")).unwrap();
    for n in &running {
        assert!(args.contains(&exe.join(n).display().to_string()), "{args}");
    }
    assert!(
        args.contains("cmdline=console=hvc0 root=PARTUUID=fa6159d0"),
        "{args}"
    );
    // the next start's files are there before this VM ends, and stay when it does
    let next = vmm.prepare_boot(gw).unwrap();
    assert_eq!(copies(&exe).len(), 4);
    p.kill().unwrap();
    drop(p);
    let left = copies(&exe);
    assert!(
        left.len() == 2 && left.iter().all(|n| !running.contains(n)),
        "{running:?} {left:?}"
    );
    let mut p = vmm.start(v, gw, next, &log).unwrap();
    assert_eq!(copies(&exe), left);
    assert!(wait_until(Duration::from_secs(10), || gw.vsock.exists()));
    // copies that cannot be made: an error, and the running VM is not touched
    let mode = |m| std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    let probe = std::fs::write(exe.join("probe"), b"");
    let e = vmm.prepare_boot(gw);
    mode(0o700);
    if probe.is_err() {
        assert!(e.unwrap_err().to_string().contains("-vmlinuz"));
    } else {
        // root writes there all the same
        std::fs::remove_file(exe.join("probe")).unwrap();
    }
    assert!(alive(p.pid()));
    assert_eq!(copies(&exe), left);
    p.quit().unwrap();
    assert!(wait_until(Duration::from_secs(10), || matches!(
        p.try_wait(),
        Ok(Some(_))
    )));
    drop(p);
    assert_eq!(copies(&exe), Vec::<String>::new());
    std::fs::remove_dir_all(dir).unwrap();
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
    let text = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
    std::fs::write(&gw.console, "the last boot's").unwrap();
    let mut p = vmm.start(&v, &gw, None, &log).unwrap();
    let pid = p.pid();
    // the console: this boot's alone, on the disk soon after it is said
    let first = "[    0.000000] Booting\n";
    assert!(
        wait_until(Duration::from_secs(5), || text(&gw.console) == first),
        "{:?}",
        text(&gw.console)
    );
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
    // what the VM said last is there once it has ended
    assert_eq!(text(&gw.console), format!("{first}reboot: Power down\n"));

    // the zone VM: guest poweroff ends vfkit
    let zone = spec(&d, "zone", false);
    let mut p = vmm
        .start(&v, &zone, None, &d.join("log/zone-vfkit.log"))
        .unwrap();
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
    let mut p = vmm
        .start(&v, &zone, None, &d.join("log/zone-vfkit.log"))
        .unwrap();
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

    // a direct boot: vfkit gets private copies, and they go when the VM ends
    direct_boot(&vmm, &v, &gw, &d);

    // the owner lets go (a daemon that dies closes the lifeline the same way): the guard ends
    // vfkit and gvproxy
    let p = vmm.start(&v, &gw, None, &log).unwrap();
    let pid = p.pid();
    assert!(wait_until(Duration::from_secs(10), || gw.vsock.exists()));
    drop(p);
    assert!(
        wait_until(Duration::from_secs(12), || !alive(pid)),
        "vfkit outlived its guard's lifeline"
    );
    // a console written without end: the VM answers, the files stay small, and the owner's end
    // still ends it
    let marker = d.join("zone.raw.flood");
    std::fs::write(&marker, b"").unwrap();
    let p = vmm
        .start(&v, &zone, None, &d.join("log/zone-vfkit.log"))
        .unwrap();
    let pid = p.pid();
    std::thread::sleep(Duration::from_secs(3));
    let (out, _) =
        sekimore_vm_service::host::exec(&zone.vsock, false, "echo hi", Duration::from_secs(5))
            .unwrap();
    assert_eq!(out, "echo hi");
    let size: u64 = console::files(&zone.console)
        .iter()
        .filter_map(|p| p.metadata().ok())
        .map(|m| m.len())
        .sum();
    assert!((100 << 10..5 << 20).contains(&size), "{size}");
    assert!(text(&zone.console).starts_with(first));
    drop(p);
    assert!(wait_until(Duration::from_secs(12), || !alive(pid)));
    // the guard of such a VM killed: the owner ends the vfkit it leaves
    let mut p = vmm
        .start(&v, &zone, None, &d.join("log/zone-vfkit.log"))
        .unwrap();
    let pid = p.pid();
    kill_guard(pid);
    assert!(wait_until(Duration::from_secs(5), || matches!(
        p.try_wait(),
        Ok(Some(-1))
    )));
    assert!(wait_until(Duration::from_secs(12), || !alive(pid)));
    drop(p);
    // also when it lets go before it has seen the guard's end
    let p = vmm
        .start(&v, &zone, None, &d.join("log/zone-vfkit.log"))
        .unwrap();
    let pid = p.pid();
    kill_guard(pid);
    drop(p);
    assert!(wait_until(Duration::from_secs(12), || !alive(pid)));
    std::fs::remove_file(&marker).unwrap();

    // the guard killed outright: the vfkit it leaves keeps the disk locked, so a next start
    // cannot put a second vfkit on the disk; once that vfkit ends, the disk is free
    let p = vmm
        .start(&v, &zone, None, &d.join("log/zone-vfkit.log"))
        .unwrap();
    let pid = p.pid();
    let guard_pid = kill_guard(pid);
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

/// Save and restore through the adapter (vfkit-suspend.patch's REST call and options): the gw VM
/// cannot be saved, a refused save leaves the VM running, a save ends vfkit, and the restore is the
/// same boot.
#[test]
fn a_zone_vm_saved_and_restored() {
    if !have_python() {
        eprintln!("skipped: no python3 for the stand-ins");
        return;
    }
    let d = std::env::temp_dir().join(format!("svs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    for sub in ["run", "net", "log", "bin", "exe", "saved"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
        std::fs::set_permissions(d.join(sub), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(d.join("gw.raw"), b"").unwrap();
    std::fs::write(d.join("zone.raw"), b"").unwrap();
    let (vfkit, vf_sha) = install(&d.join("bin"), "vfkit.py");
    let (gvproxy, gv_sha) = install(&d.join("bin"), "gvproxy.py");
    let guard = PathBuf::from(env!("CARGO_BIN_EXE_sekimore-vm"));
    let vmm = Vfkit::new(vfkit, gvproxy, guard, d.join("exe"), Some(vf_sha))
        .with_vfkit_pin_for_tests(None)
        .with_gvproxy_pin_for_tests(&gv_sha);
    let v = vmm.verify().unwrap();
    let ask = |s: &VmSpec, cmd: &str| {
        sekimore_vm_service::host::exec(&s.vsock, false, cmd, Duration::from_secs(5)).unwrap()
    };

    // the gw VM has no machine identifier: refused before vfkit is asked, and it runs on
    let gw = spec(&d, "gw", false);
    let mut p = vmm.start(&v, &gw, None, &d.join("log/gw.log")).unwrap();
    assert!(wait_until(Duration::from_secs(10), || gw.vsock.exists()));
    let e = p.save(&d.join("saved/gw.state")).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
    assert!(!d.join("saved/gw.state").exists());
    assert_eq!(ask(&gw, "echo hi").0, "echo hi");
    p.kill().unwrap();
    drop(p);

    let mut zone = spec(&d, "zone", false);
    zone.machine_id = Some(d.join("saved/machine-id"));
    let log = d.join("log/zone.log");
    let mut p = vmm.start(&v, &zone, None, &log).unwrap();
    assert!(wait_until(Duration::from_secs(10), || zone.vsock.exists()));
    assert!(d.join("saved/machine-id").exists());
    let boot = ask(&zone, "boot-id").0;
    assert_eq!(boot.len(), 16, "{boot}");
    let args = std::fs::read_to_string(log.with_extension("out")).unwrap();
    assert!(
        args.contains("--machine-id") && !args.contains("virtio-rng"),
        "{args}"
    );

    // vfkit refuses: the error says why, nothing is written, the VM answers as before
    std::fs::write(d.join("zone.raw.nosave"), b"").unwrap();
    let state = d.join("saved/state");
    let e = p.save(&state).unwrap_err().to_string();
    assert!(e.contains("the test refuses it"), "{e}");
    assert!(!e.contains("paused"), "{e}");
    assert!(!state.exists());
    assert_eq!(ask(&zone, "boot-id").0, boot);
    std::fs::remove_file(d.join("zone.raw.nosave")).unwrap();

    // saved: vfkit exits by itself
    p.save(&state).unwrap();
    assert!(state.exists());
    assert!(
        wait_until(Duration::from_secs(10), || matches!(
            p.try_wait(),
            Ok(Some(_))
        )),
        "vfkit did not exit after the save"
    );
    drop(p);

    // restored: the same boot, under the same identifier
    zone.restore = Some(state.clone());
    let mut p = vmm.start(&v, &zone, None, &log).unwrap();
    assert!(wait_until(Duration::from_secs(10), || zone.vsock.exists()));
    assert_eq!(ask(&zone, "boot-id").0, boot);
    p.kill().unwrap();
    drop(p);

    // a file that is not a save: vfkit exits with an error, as a refused restore does
    std::fs::write(&state, b"garbage").unwrap();
    let mut p = vmm.start(&v, &zone, None, &log).unwrap();
    assert!(wait_until(Duration::from_secs(10), || matches!(
        p.try_wait(),
        Ok(Some(c)) if c != 0
    )));
    drop(p);
    std::fs::remove_dir_all(&d).unwrap();
}
