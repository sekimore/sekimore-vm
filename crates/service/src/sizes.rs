//! How large the zone VM is, and what of it each container gets: from the person's settings, the
//! rest from this computer. Applied when the zone VM starts: memory and CPUs to the VMM, the disk by
//! making its file longer (sparse: it takes space on the host only as it is used), and the
//! containers' part by `image/zone/sizes.sh` in the VM, over the control channel.
//!
//! ```toml
//! [vm]                    # the zone VM
//! memory = "16G"
//! cpus = 8
//! disk = "160G"
//! work = "50G"            # /work
//! [vm.sandbox]            # what of that the container gets; also [vm.trusted]
//! memory = "13G"
//! cpus = 8
//! disk = "80G"            # its root, home and nested containers
//! ```
//!
//! The containers' parts, with a reserve for the VM, never exceed the VM: one container that takes
//! all of its part leaves the others theirs. Disks grow and never shrink.

use std::io;
use std::path::Path;

use sekimore_vm_api::{ContainerSizes, ZoneSizes};
use serde::Deserialize;

use crate::config::Paths;

const GIB: u64 = 1024;
/// The gw VM's memory, which the host has to have as well.
const GW_MEMORY: u64 = 2 * GIB;
/// Of the zone VM's disk: the VM's own system, Incus, its images and logs, and what stays free.
const VM_DISK: u64 = 8 * GIB;
/// What the image makes each container's pool and `/work`.
const PART_MIN: u64 = 4 * GIB;
/// A warning when the host has less left than this.
const HOST_LOW: u64 = 20 * GIB;

const SCRIPT: &str = include_str!("../../../image/zone/sizes.sh");
const READY: &str = include_str!("../../../image/zone/ready.sh");

#[derive(Deserialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Part {
    memory: Option<String>,
    cpus: Option<u32>,
    disk: Option<String>,
}

#[derive(Deserialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Vm {
    memory: Option<String>,
    cpus: Option<u32>,
    disk: Option<String>,
    work: Option<String>,
    #[serde(default)]
    sandbox: Part,
    #[serde(default)]
    trusted: Part,
}

/// The file has other parts too (the ceiling, the projects), which are not this program's to judge.
#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    vm: Vm,
}

/// This computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Computer {
    pub memory: u64,
    pub cpus: u32,
    /// The disk the VMs are on.
    pub disk: u64,
}

/// What the disk already has; nothing of it can become smaller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Have {
    pub disk: u64,
    pub sandbox: u64,
    pub trusted: u64,
    pub work: u64,
}

/// `16G`, `512M`, also with `iB`: in MiB.
fn parse_size(key: &str, s: &str) -> Result<u64, String> {
    let t = s.trim();
    let t = t.strip_suffix("iB").unwrap_or(t);
    let (n, unit) = if let Some(n) = t.strip_suffix('G') {
        (n, GIB)
    } else if let Some(n) = t.strip_suffix('M') {
        (n, 1)
    } else {
        (t, 0)
    };
    match n.trim().parse::<u64>() {
        // more than any disk, and far from an overflow
        Ok(n) if unit > 0 && n > 0 && n <= 1 << 20 => Ok(n * unit),
        _ => Err(format!(
            "{key} = {s:?}: write a size as \"16G\" or \"512M\""
        )),
    }
}

/// A size as a person reads it.
pub fn gib(mib: u64) -> String {
    if mib < GIB {
        format!("{mib} MiB")
    } else if mib % GIB == 0 {
        format!("{} GiB", mib / GIB)
    } else {
        // down, so that parts never look like more than the whole
        format!("{}.{} GiB", mib / GIB, mib % GIB * 10 / GIB)
    }
}

/// The zone VM's own sizes in a few words.
pub fn summary(s: &ZoneSizes) -> String {
    format!(
        "{}, {} CPUs, disk {}",
        gib(s.memory_mib),
        s.cpus,
        gib(s.disk_mib)
    )
}

/// The parts of `whole`: those given as they are, the others their least and a share of what is
/// left by weight, none more than its most. The sum is over `whole` only when the given ones and
/// the leasts are.
fn share<const N: usize>(
    given: [Option<u64>; N],
    whole: u64,
    // weight, least, most
    w: [(u64, u64, u64); N],
) -> [u64; N] {
    let mut out: [u64; N] = std::array::from_fn(|i| given[i].unwrap_or(w[i].1));
    let mut rest = whole.saturating_sub(out.iter().sum());
    let mut open: Vec<usize> = (0..N).filter(|i| given[*i].is_none()).collect();
    let mut weights: u64 = open.iter().map(|i| w[*i].0).sum();
    // the smallest weight first: what its most leaves goes to the larger ones
    open.sort_by_key(|i| w[*i].0);
    for i in open {
        let (weight, least, most) = w[i];
        let more = (rest * weight / weights.max(1)).min(most.saturating_sub(least));
        out[i] += more;
        rest -= more;
        weights -= weight;
    }
    out
}

fn opt(key: &str, s: &Option<String>) -> Result<Option<u64>, String> {
    s.as_deref().map(|s| parse_size(key, s)).transpose()
}

/// The VM's own part of its memory: its kernel, Incus and the two dockerds' shares of the kernel.
fn vm_reserve(memory: u64) -> u64 {
    (memory / 16).clamp(512, GIB)
}

/// Half of the computer's memory, three eighths of a small one's, 32 GiB at most: the host and the gw
/// VM keep the rest.
fn default_memory(c: &Computer) -> u64 {
    let m = if c.memory < 12 * GIB {
        c.memory * 3 / 8
    } else {
        c.memory / 2
    };
    (m / GIB * GIB).clamp(2 * GIB, 32 * GIB)
}

/// Two fifths of the computer's disk, between 40 and 160 GiB. A limit, not what it takes.
fn default_disk(c: &Computer) -> u64 {
    (c.disk * 2 / 5 / GIB * GIB).clamp(40 * GIB, 160 * GIB)
}

fn compute(v: &Vm, c: &Computer, have: &Have) -> Result<ZoneSizes, String> {
    let e = |what: String| Err(what);

    let given = opt("vm.memory", &v.memory)?;
    let (s, t) = (
        opt("vm.sandbox.memory", &v.sandbox.memory)?,
        opt("vm.trusted.memory", &v.trusted.memory)?,
    );
    let memory = given.unwrap_or_else(|| default_memory(c));
    if memory + GW_MEMORY > c.memory {
        return e(format!(
            "vm.memory: {} for the zone VM and {} for the gw VM do not fit in this computer's {}",
            gib(memory),
            gib(GW_MEMORY),
            gib(c.memory)
        ));
    }
    let left = memory.saturating_sub(vm_reserve(memory));
    let [sandbox_mem, trusted_mem] = share([s, t], left, [(15, 512, u64::MAX), (1, 768, 4 * GIB)]);
    if sandbox_mem + trusted_mem > left {
        return e(format!(
            "memory: sandbox {} and trusted {} do not fit in the zone VM's {}, of which it keeps {} for itself",
            gib(sandbox_mem),
            gib(trusted_mem),
            gib(memory),
            gib(vm_reserve(memory))
        ));
    }

    let cpus = v.cpus.unwrap_or_else(|| c.cpus.saturating_sub(2).max(2));
    let part_cpus = |key: &str, n: Option<u32>| match n {
        Some(n) if n == 0 || n > cpus => Err(format!("{key} = {n}: the zone VM has {cpus}")),
        n => Ok(n.unwrap_or(cpus)),
    };
    if v.cpus.is_some_and(|n| n == 0 || n > c.cpus) {
        return e(format!("vm.cpus = {cpus}: this computer has {}", c.cpus));
    }

    let given = opt("vm.disk", &v.disk)?;
    let parts = [
        ("vm.work", opt("vm.work", &v.work)?, have.work),
        (
            "vm.sandbox.disk",
            opt("vm.sandbox.disk", &v.sandbox.disk)?,
            have.sandbox,
        ),
        (
            "vm.trusted.disk",
            opt("vm.trusted.disk", &v.trusted.disk)?,
            have.trusted,
        ),
    ];
    for (key, want, have) in parts.iter().chain([&("vm.disk", given, have.disk)]) {
        if let Some(w) = want.filter(|w| w < have) {
            return e(format!(
                "{key} is {} already, and a disk does not shrink to {}",
                gib(*have),
                gib(w)
            ));
        }
        if want.is_some_and(|w| w < PART_MIN) {
            return e(format!("{key}: at least {}", gib(PART_MIN)));
        }
    }
    let w = [
        (3, PART_MIN.max(have.work), u64::MAX),
        (5, PART_MIN.max(have.sandbox), u64::MAX),
        (1, PART_MIN.max(have.trusted), (16 * GIB).max(have.trusted)),
    ];
    let wants = [parts[0].1, parts[1].1, parts[2].1];
    let least: u64 = wants.iter().zip(&w).map(|(g, w)| g.unwrap_or(w.1)).sum();
    let disk = given.unwrap_or_else(|| default_disk(c).max(have.disk).max(least + VM_DISK));
    let [work, sandbox_disk, trusted_disk] = share(wants, disk.saturating_sub(VM_DISK), w);
    if work + sandbox_disk + trusted_disk + VM_DISK > disk {
        return e(format!(
            "disk: sandbox {}, trusted {} and /work {} do not fit in the zone VM's {}, of which it keeps {} for itself",
            gib(sandbox_disk),
            gib(trusted_disk),
            gib(work),
            gib(disk),
            gib(VM_DISK)
        ));
    }

    // each process costs the VM's kernel memory: by what the container may use
    let processes = |mem: u64| (mem * 1000 / GIB).clamp(2000, 16000) as u32;
    Ok(ZoneSizes {
        memory_mib: memory,
        cpus,
        disk_mib: disk,
        work_mib: work,
        sandbox: ContainerSizes {
            memory_mib: sandbox_mem,
            cpus: part_cpus("vm.sandbox.cpus", v.sandbox.cpus)?,
            processes: processes(sandbox_mem),
            disk_mib: sandbox_disk,
        },
        trusted: ContainerSizes {
            memory_mib: trusted_mem,
            cpus: part_cpus("vm.trusted.cpus", v.trusted.cpus)?,
            processes: processes(trusted_mem),
            disk_mib: trusted_disk,
        },
    })
}

fn read(settings: &Path) -> Result<Vm, String> {
    let text = match std::fs::read_to_string(settings) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    toml::from_str::<File>(&text)
        .map(|f| f.vm)
        .map_err(|e| e.to_string().trim_end().to_string())
}

/// What `sizes.sh` last said the disk has.
fn record(paths: &Paths) -> std::path::PathBuf {
    paths.disk("zone").with_file_name("sizes.json")
}

fn have(paths: &Paths) -> Have {
    let disk = std::fs::metadata(paths.disk("zone")).map_or(0, |m| m.len() / (1 << 20));
    let r: Option<ZoneSizes> = std::fs::read(record(paths))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    match r {
        // of another disk: that one was larger than this one is
        Some(r) if r.disk_mib <= disk => Have {
            disk,
            sandbox: r.sandbox.disk_mib,
            trusted: r.trusted.disk_mib,
            work: r.work_mib,
        },
        _ => Have {
            disk,
            ..Default::default()
        },
    }
}

/// The sizes for the zone VM's next start.
pub fn wanted(paths: &Paths) -> Result<ZoneSizes, String> {
    let c = crate::sys::computer(&paths.disks).map_err(|e| format!("this computer's size: {e}"))?;
    read(&paths.settings)
        .and_then(|v| compute(&v, &c, &have(paths)))
        .map_err(|e| format!("{}: {e}", paths.settings.display()))
}

/// Makes the zone VM's disk as long as it is to be. The VM must not run.
pub fn fit_disk(paths: &Paths, s: &ZoneSizes) -> Result<(), String> {
    let p = paths.disk("zone");
    let r = (|| {
        let f = std::fs::OpenOptions::new().write(true).open(&p)?;
        let want = s.disk_mib << 20;
        if f.metadata()?.len() < want {
            crate::sys::make_sparse(&f)?;
            f.set_len(want)?;
            f.sync_all()?;
        }
        Ok::<_, io::Error>(())
    })();
    r.map_err(|e| format!("making {} {} long: {e}", p.display(), gib(s.disk_mib)))
}

/// What the zone VM is given to run after each start.
pub fn script(s: &ZoneSizes) -> String {
    let c = |c: &ContainerSizes| {
        format!(
            "'{} {} {} {}'",
            c.memory_mib, c.cpus, c.processes, c.disk_mib
        )
    };
    format!(
        "bash -s <<'SEKIVM_SIZES'\nSANDBOX={} TRUSTED={} WORK={}\n{SCRIPT}\nSEKIVM_SIZES\n",
        c(&s.sandbox),
        c(&s.trusted),
        s.work_mib
    )
}

/// What the zone VM is given to run at the end of each `up`.
pub fn ready_script(limit: std::time::Duration) -> String {
    format!(
        "bash -s <<'SEKIVM_READY'\nLIMIT={}\n{READY}\nSEKIVM_READY\n",
        limit.as_secs()
    )
}

/// The containers it waited for in vain, each with why.
pub fn not_ready(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.strip_prefix("waits "))
        .map(|l| l.chars().filter(|c| !c.is_control()).take(300).collect())
        .collect()
}

/// What of the script's output is in force: the disk's parts as they are, and what is to be said.
pub fn applied(want: &ZoneSizes, out: &str) -> (ZoneSizes, Vec<String>) {
    let mut s = want.clone();
    let mut notes = Vec::new();
    for l in out.lines() {
        if let Some(n) = l.strip_prefix("note ") {
            // from inside the VM: no control characters, no long text
            notes.push(n.chars().filter(|c| !c.is_control()).take(300).collect());
        }
        let mut w = l.split_whitespace();
        if let (Some("size"), Some(what), Some(Ok(n))) =
            (w.next(), w.next(), w.next().map(str::parse))
        {
            match what {
                "sandbox" => s.sandbox.disk_mib = n,
                "trusted" => s.trusted.disk_mib = n,
                "work" => s.work_mib = n,
                _ => {}
            }
        }
    }
    (s, notes)
}

/// Remembers what the disk has, for the next start and for `status`.
pub fn remember(paths: &Paths, s: &ZoneSizes) -> Result<(), String> {
    let f = record(paths);
    let b = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    let tmp = f.with_extension("new");
    std::fs::write(&tmp, b)
        .and_then(|()| std::fs::rename(&tmp, &f))
        .map_err(|e| format!("{}: {e}", f.display()))
}

/// What a person has to know about the space on the host.
pub fn host_note(paths: &Paths, disk_mib: u64) -> Option<String> {
    let free = crate::sys::free_mib(&paths.disks).ok()?;
    let takes = crate::sys::allocated_mib(&paths.disk("zone")).unwrap_or(0);
    low(free, disk_mib.saturating_sub(takes))
}

fn low(free: u64, may_grow: u64) -> Option<String> {
    (free < HOST_LOW && free < may_grow).then(|| {
        format!(
            "this computer has only {} left on its disk, and the zone VM may still take {}: make room, a full disk stops the VMs' work",
            gib(free),
            gib(may_grow)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(gib_mem: u64, cpus: u32, gib_disk: u64) -> Computer {
        Computer {
            memory: gib_mem * GIB,
            cpus,
            disk: gib_disk * GIB,
        }
    }

    fn vm(t: &str) -> Vm {
        toml::from_str::<File>(t).unwrap().vm
    }

    fn fits(s: &ZoneSizes) {
        assert!(
            s.sandbox.memory_mib + s.trusted.memory_mib + vm_reserve(s.memory_mib) <= s.memory_mib,
            "{s:?}"
        );
        assert!(
            s.sandbox.disk_mib + s.trusted.disk_mib + s.work_mib + VM_DISK <= s.disk_mib,
            "{s:?}"
        );
    }

    #[test]
    fn without_settings_the_computer_decides_and_sandbox_gets_most() {
        for (mem, cpus, disk, want) in [
            // memory, sandbox, trusted; disk, sandbox, trusted, work (GiB, rounded down)
            (8, 8, 256, [3, 1, 0, 102, 49, 13, 31]),
            (16, 8, 512, [8, 6, 1, 160, 84, 16, 52]),
            (32, 10, 1024, [16, 13, 1, 160, 84, 16, 52]),
            (64, 16, 2048, [32, 28, 2, 160, 84, 16, 52]),
            (128, 16, 4096, [32, 28, 2, 160, 84, 16, 52]),
        ] {
            let s = compute(&Vm::default(), &pc(mem, cpus, disk), &Have::default()).unwrap();
            fits(&s);
            let g = [
                s.memory_mib,
                s.sandbox.memory_mib,
                s.trusted.memory_mib,
                s.disk_mib,
                s.sandbox.disk_mib,
                s.trusted.disk_mib,
                s.work_mib,
            ]
            .map(|m| m / GIB);
            assert_eq!(g, want, "{mem} GiB: {s:?}");
            assert_eq!(s.cpus, cpus - 2);
            // with that on the disk, the next start wants the same
            let have = Have {
                disk: s.disk_mib,
                sandbox: s.sandbox.disk_mib,
                trusted: s.trusted.disk_mib,
                work: s.work_mib,
            };
            assert_eq!(
                compute(&Vm::default(), &pc(mem, cpus, disk), &have).unwrap(),
                s
            );
        }
    }

    /// The acceptance's sizes, which are those of the image.
    #[test]
    fn small_sizes_given_are_taken_as_they_are() {
        let t = "[vm]\nmemory = \"2G\"\ncpus = 2\ndisk = \"20G\"\nwork = \"4G\"\n[vm.sandbox]\nmemory = \"768M\"\ndisk = \"4G\"\n[vm.trusted]\nmemory = \"768M\"\ndisk = \"4GiB\"\n[ceiling]\ndeny_domains = [\"x\"]\n";
        let s = compute(
            &vm(t),
            &pc(16, 8, 512),
            &Have {
                disk: 20 * GIB,
                ..Default::default()
            },
        )
        .unwrap();
        fits(&s);
        assert_eq!((s.memory_mib, s.disk_mib, s.work_mib), (2048, 20480, 4096));
        assert_eq!(
            (
                s.sandbox.memory_mib,
                s.sandbox.disk_mib,
                s.sandbox.processes
            ),
            (768, 4096, 2000)
        );
        assert_eq!(s.trusted.disk_mib, 4096);
    }

    #[test]
    fn one_part_given_moves_the_others() {
        let c = pc(32, 10, 1024);
        let s = compute(
            &vm("[vm.sandbox]\ndisk = \"300G\"\nmemory = \"14G\"\n"),
            &c,
            &Have::default(),
        )
        .unwrap();
        fits(&s);
        assert_eq!(s.sandbox.disk_mib, 300 * GIB);
        assert!(s.disk_mib >= 316 * GIB);
        let s = compute(
            &vm("[vm]\ndisk = \"100G\"\nwork = \"60G\"\n"),
            &c,
            &Have::default(),
        )
        .unwrap();
        fits(&s);
        assert_eq!((s.disk_mib, s.work_mib), (100 * GIB, 60 * GIB));
    }

    #[test]
    fn what_does_not_fit_or_shrinks_is_refused_with_its_numbers() {
        let c = pc(16, 8, 512);
        let have = Have {
            disk: 160 * GIB,
            sandbox: 80 * GIB,
            trusted: 16 * GIB,
            work: 50 * GIB,
        };
        for (t, want) in [
            ("[vm]\nmemory = \"15G\"\n", "15 GiB for the zone VM and 2 GiB for the gw VM do not fit in this computer's 16 GiB"),
            ("[vm]\nmemory = \"8G\"\n[vm.sandbox]\nmemory = \"8G\"\n", "sandbox 8 GiB and trusted 768 MiB do not fit"),
            ("[vm]\ncpus = 9\n", "vm.cpus = 9: this computer has 8"),
            ("[vm]\ncpus = 4\n[vm.sandbox]\ncpus = 5\n", "vm.sandbox.cpus = 5: the zone VM has 4"),
            ("[vm]\ndisk = \"100G\"\n", "vm.disk is 160 GiB already, and a disk does not shrink to 100 GiB"),
            ("[vm.sandbox]\ndisk = \"40G\"\n", "vm.sandbox.disk is 80 GiB already"),
            ("[vm]\nwork = \"40G\"\n", "vm.work is 50 GiB already"),
            ("[vm]\ndisk = \"160G\"\nwork = \"100G\"\n", "do not fit in the zone VM's 160 GiB"),
            ("[vm]\nmemory = \"16\"\n", "vm.memory = \"16\": write a size as"),
            ("[vm]\ndisk = \"99999999G\"\n", "write a size as"),
        ] {
            let e = compute(&vm(t), &c, &have).unwrap_err();
            assert!(e.contains(want), "{t}: {e}");
        }
        assert!(toml::from_str::<File>("[vm]\nmemry = \"1G\"\n").is_err());
    }

    /// A smaller computer, or other defaults in a later version, take nothing away.
    #[test]
    fn defaults_never_shrink_what_is_there() {
        let have = Have {
            disk: 300 * GIB,
            sandbox: 200 * GIB,
            trusted: 40 * GIB,
            work: 20 * GIB,
        };
        let s = compute(&Vm::default(), &pc(16, 8, 256), &have).unwrap();
        fits(&s);
        assert_eq!(s.disk_mib, 300 * GIB);
        assert!(
            s.sandbox.disk_mib >= 200 * GIB
                && s.trusted.disk_mib == 40 * GIB
                && s.work_mib >= 20 * GIB,
            "{s:?}"
        );
    }

    #[test]
    fn what_the_vm_says_is_kept_and_cleaned() {
        let w = compute(&Vm::default(), &pc(16, 8, 512), &Have::default()).unwrap();
        let (s, n) = applied(
            &w,
            "size sandbox 4096\nnote no\u{1b}[2J room\nsize work x\nsize trusted 16384\n",
        );
        assert_eq!((s.sandbox.disk_mib, s.work_mib), (4096, w.work_mib));
        assert_eq!(n, ["no[2J room"]);
        let t = script(&w);
        assert!(
            t.len() < 60 * 1024 && t.starts_with("bash -s <<'SEKIVM_SIZES'\nSANDBOX='"),
            "{t}"
        );
    }

    #[test]
    fn a_host_that_runs_low_is_said() {
        assert_eq!(low(15 * GIB, 10 * GIB), None);
        assert_eq!(low(30 * GIB, 100 * GIB), None);
        assert!(low(12 * GIB, 100 * GIB)
            .unwrap()
            .contains("only 12 GiB left"));
    }
}
