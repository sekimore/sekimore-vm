//! How large the zone VM is, and what of it each container gets: from the host config, the rest
//! from this computer. Applied when the zone VM starts: memory and CPUs to the VMM, the disk by
//! making its file longer (sparse: it takes space on the host only as it is used), and the
//! containers' part by `image/zone/sizes.sh` in the VM, over the control channel.
//!
//! ```text
//! sekimore-vm config vm.memory 16G          # the zone VM; also vm.cpus, vm.disk
//! sekimore-vm config vm.work 50G            # /work
//! sekimore-vm config vm.sandbox.memory 13G  # what of that the container gets; also vm.trusted.*
//! sekimore-vm config vm.sandbox.disk 80G    # its root, home and nested containers
//! ```
//!
//! The containers' parts, with a reserve for the VM, never exceed the VM: one container that takes
//! all of its part leaves the others theirs. Disks grow and never shrink, so only a number in the
//! host config makes one grow: without one it keeps what it was made with.

use std::io::{self, Write};
use std::path::Path;

use sekimore_vm_api::{ContainerSizes, ZoneSizes};
use serde::Deserialize;

use crate::config::Paths;

const GIB: u64 = 1024;
/// The gw VM's memory, which the host has to have as well.
const GW_MEMORY: u64 = 2 * GIB;
/// What the image makes each container's pool and `/work`.
const PART_MIN: u64 = 4 * GIB;
/// A warning when the host has less left than this.
const HOST_LOW: u64 = 20 * GIB;
/// No start when it has less than this: a full disk damages what the VMs write.
const HOST_FULL: u64 = 5 * GIB;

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
pub(crate) struct Vm {
    memory: Option<String>,
    cpus: Option<u32>,
    disk: Option<String>,
    work: Option<String>,
    #[serde(default)]
    sandbox: Part,
    #[serde(default)]
    trusted: Part,
    #[serde(default)]
    zones: Zones,
}

/// `[vm.zones]`: the named zone VMs.
#[derive(Deserialize, Default, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Zones {
    /// How many can run at once: the gw VM is started with their wires' ports.
    max: Option<u32>,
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
    /// What is free on it, with what the zone VM's disk takes already.
    pub free: u64,
}

/// What the disk already has; nothing of it can become smaller. A part of 0 is not known: no record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Have {
    pub disk: u64,
    pub sandbox: u64,
    pub trusted: u64,
    pub work: u64,
    /// The image build marked it as new: its sizes are still to be decided.
    pub new: bool,
    /// What was asked for at the last start. The parts may have got less (a full disk).
    pub asked: Option<Asked>,
}

/// The disk sizes of a start: what a disk keeps while the settings have no number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct Asked {
    disk: u64,
    work: u64,
    sandbox: u64,
    trusted: u64,
}

/// `16G`, `512M`, also with `iB`: in MiB.
pub fn parse_size(key: &str, s: &str) -> Result<u64, String> {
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
    match (mib / GIB, mib % GIB) {
        (0, _) => format!("{mib} MiB"),
        (whole, 0) => format!("{whole} GiB"),
        // down, so that parts never look like more than the whole
        (whole, rest) => format!("{whole}.{} GiB", rest * 10 / GIB),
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

/// The VM's own part of its memory, so that both containers can be at their limits and the VM still
/// works: what its kernel takes at the start (measured: 0.3 GiB of 8, 0.8 of 32, 1.4 of 64), then
/// Incus, the forwarders and what the kernel uses for the containers without counting it to them.
fn vm_reserve(memory: u64) -> u64 {
    192 + memory / 48 + 640
}

/// Half of the computer's memory, three eighths of one with less than 24 GiB, 32 GiB at most: the
/// host and the gw VM keep the rest, and a VM gives back nothing before it stops.
fn default_memory(c: &Computer) -> u64 {
    let m = if c.memory < 24 * GIB {
        c.memory * 3 / 8
    } else {
        c.memory / 2
    };
    (m / GIB * GIB).clamp(2 * GIB, 32 * GIB)
}

/// 160 GiB, less on a small disk: two fifths of it and half of what is free at most, but the image's
/// 20 GiB. A limit, not what it takes.
fn default_disk(c: &Computer) -> u64 {
    let most = (c.disk * 2 / 5).min(c.free / 2);
    (most / GIB * GIB).clamp(20 * GIB, 160 * GIB)
}

/// Of the zone VM's disk: the VM's own system, Incus, its images and logs, what stays free, and what
/// the file system takes for itself, which grows with the disk.
fn vm_disk(disk: u64) -> u64 {
    (6 * GIB + disk / 50).max(8 * GIB)
}

/// `/work`, sandbox and trusted: weight, least, most.
const DISK_PARTS: [(u64, u64, u64); 3] = [
    (3, PART_MIN, u64::MAX),
    (5, PART_MIN, u64::MAX),
    (1, PART_MIN, 16 * GIB),
];

/// The smallest disk with room for these parts.
fn disk_for(parts: u64) -> u64 {
    let d = (parts + 8 * GIB).max((parts + 6 * GIB) * 50 / 49 + 1);
    d.div_ceil(GIB) * GIB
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
    for (key, m) in [
        ("vm.sandbox.memory", sandbox_mem),
        ("vm.trusted.memory", trusted_mem),
    ] {
        if m < 512 {
            return e(format!("{key}: at least 512 MiB"));
        }
    }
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
    // Growth is for good, so it takes a number: without a new one for the disk each part keeps what it
    // was asked to have or has. 0, not known: nothing is asked of that part
    let new = have.new || have.disk == 0;
    let keep = !new && given.is_none_or(|d| d == have.asked.map_or(have.disk, |a| a.disk));
    let kept = match have.asked {
        Some(a) => [
            a.work.max(have.work),
            a.sandbox.max(have.sandbox),
            a.trusted.max(have.trusted),
        ],
        None => [have.work, have.sandbox, have.trusted],
    };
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
                "{key} is {} already, and a disk does not shrink to {}: write {}G or more, or take the line out",
                gib(*have),
                gib(w),
                have.div_ceil(GIB)
            ));
        }
        if want.is_some_and(|w| w < PART_MIN) {
            return e(format!("{key}: at least {}", gib(PART_MIN)));
        }
    }
    // a number for a part of which nobody knows what it has could be the smaller one, and be recorded
    if !new {
        let first = |key: &str| {
            e(format!(
                "{key}: nothing is recorded of the zone VM's disk, so what its parts have is not known yet. Take the line out and run up once: it asks the VM. Then write the number again"
            ))
        };
        for (i, (key, want, have_part)) in parts.iter().enumerate() {
            if *have_part == 0 && want.is_some() && *want != have.asked.map(|_| kept[i]) {
                return first(key);
            }
        }
        let known = have.asked.is_some() || parts.iter().all(|p| p.2 > 0);
        if !known && given.is_some_and(|d| d > have.disk) {
            return first("vm.disk");
        }
    }
    let mut wants: [Option<u64>; 3] =
        std::array::from_fn(|i| parts[i].1.or(keep.then_some(kept[i])));
    let least = |wants: &[Option<u64>; 3]| -> u64 {
        (0..parts.len())
            .map(|i| match wants[i] {
                Some(n) if n > 0 => n,
                _ => PART_MIN.max(parts[i].2),
            })
            .sum()
    };
    let need = least(&wants);
    let asks = (0..parts.len()).any(|i| parts[i].1.is_some_and(|w| w > kept[i]));
    let disk = given.unwrap_or_else(|| {
        let d = if new {
            default_disk(c).max(have.disk)
        } else {
            have.disk
        };
        if (new || asks) && need + vm_disk(d) > d {
            disk_for(need)
        } else {
            d
        }
    });
    if disk > have.disk && disk > c.disk {
        return e(format!(
            "disk: {} for the zone VM is more than this computer's whole disk, {}",
            gib(disk),
            gib(c.disk)
        ));
    }
    let own = vm_disk(disk);
    // Shared out as on an empty disk, so that a start which reached less wants the same again. A
    // part that has more already keeps that, and the others share the rest
    let [work, sandbox_disk, trusted_disk] = loop {
        let out = share(wants, disk.saturating_sub(own), DISK_PARTS);
        match (0..parts.len()).find(|i| wants[*i].is_none() && out[*i] < parts[*i].2) {
            Some(i) => wants[i] = Some(parts[i].2),
            None => break out,
        }
    };
    // a disk that stays as it is holds what it holds
    let grows = new || asks || given.is_some_and(|d| d > have.disk);
    if grows && least(&[Some(work), Some(sandbox_disk), Some(trusted_disk)]) + own > disk {
        return e(format!(
            "disk: sandbox {}, trusted {} and /work {} do not fit in the zone VM's {}, of which it keeps {} for itself",
            gib(sandbox_disk),
            gib(trusted_disk),
            gib(work),
            gib(disk),
            gib(own)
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

fn read(paths: &Paths) -> Result<Vm, String> {
    match crate::hostconfig::text(paths)? {
        Some(t) => parse(&t),
        None => Ok(Vm::default()),
    }
}

/// The `[vm]` of a settings document.
pub(crate) fn parse(text: &str) -> Result<Vm, String> {
    let vm = toml::from_str::<File>(text)
        .map(|f| f.vm)
        .map_err(|e| crate::settings::mistake(text, &e))?;
    let most = crate::config::SLOTS_MOST;
    match vm.zones.max {
        Some(n) if !(1..=most).contains(&n) => {
            Err(format!("vm.zones.max = {n}: a number from 1 to {most}"))
        }
        _ => Ok(vm),
    }
}

/// How many named zone VMs can run at once ([`crate::config::slot_wires`]): `vm.zones.max`, or
/// [`crate::config::SLOTS_DEFAULT`]. An error when the host config cannot be read.
pub fn slots(paths: &Paths) -> Result<u32, String> {
    Ok(read(paths)?
        .zones
        .max
        .unwrap_or(crate::config::SLOTS_DEFAULT))
}

/// The memory a named zone VM is given when it was created without one.
pub const NAMED_MEMORY: u64 = 4 * GIB;
/// And its CPUs.
pub const NAMED_CPUS: u32 = 2;

/// What the host keeps for itself of its memory: a quarter, 4 GiB at least.
pub fn host_keeps(memory: u64) -> u64 {
    (memory / 4).max(4 * GIB)
}

/// Whether a zone VM of `want` MiB fits beside what runs (each a name and its MiB, the gw VM among
/// them) on a computer of `memory` MiB. The refusal gives the numbers; nothing is stopped for it.
pub fn admit(name: &str, want: u64, running: &[(String, u64)], memory: u64) -> Result<(), String> {
    let keep = host_keeps(memory);
    let used: u64 = running.iter().map(|(_, m)| m).sum();
    let free = memory.saturating_sub(keep).saturating_sub(used);
    if want <= free {
        return Ok(());
    }
    let list: Vec<String> = running
        .iter()
        .map(|(n, m)| format!("{n} {}", gib(*m)))
        .collect();
    Err(format!(
        "{name} needs {} of memory and {} is free: this computer has {}, keeps {} for itself, and {} run ({}). Nothing was stopped; stop one (down <name>) or give {name} less (destroy and create it again with --memory)",
        gib(want),
        gib(free),
        gib(memory),
        gib(keep),
        gib(used),
        list.join(", ")
    ))
}

/// What `sizes.sh` last said the disk has.
fn record(paths: &Paths) -> std::path::PathBuf {
    paths.disk("zone").with_file_name("sizes.json")
}

/// The record: what the disk has, and what was asked for.
#[derive(serde::Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    is: ZoneSizes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked: Option<Asked>,
}

/// The image build writes `{"new": true, "disk_mib": 20480}` in the record's place: of a disk of this
/// length and no other, so that one put back beside it is not taken for new.
#[derive(Deserialize)]
struct Mark {
    new: bool,
    disk_mib: u64,
}

fn have(paths: &Paths) -> Have {
    let disk = std::fs::metadata(paths.disk("zone")).map_or(0, |m| m.len() / (1 << 20));
    let b = std::fs::read(record(paths)).unwrap_or_default();
    match serde_json::from_slice::<Record>(&b) {
        // of another disk: that one was larger than this one is
        Ok(r) if r.is.disk_mib <= disk => Have {
            disk,
            sandbox: r.is.sandbox.disk_mib,
            trusted: r.is.trusted.disk_mib,
            work: r.is.work_mib,
            new: false,
            asked: r.asked,
        },
        _ => Have {
            disk,
            new: serde_json::from_slice::<Mark>(&b).is_ok_and(|m| m.new && m.disk_mib == disk),
            ..Default::default()
        },
    }
}

/// The sizes for the zone VM's next start.
pub fn wanted(paths: &Paths) -> Result<ZoneSizes, String> {
    let mut c =
        crate::sys::computer(&paths.disks).map_err(|e| format!("this computer's size: {e}"))?;
    c.free += crate::sys::allocated_mib(&paths.disk("zone")).unwrap_or(0);
    read(paths).and_then(|v| compute(&v, &c, &have(paths)))
}

/// Whether sizes given for a new zone VM can be had on this computer: as `[vm]` would be checked for
/// a disk not made yet. Said with the CLI's words (`memory`, not `vm.memory`).
pub fn check_new(
    c: &Computer,
    memory_mib: Option<u64>,
    cpus: Option<u32>,
    disk_mib: Option<u64>,
) -> Result<(), String> {
    // as a person would write it: in G when it is whole, which takes the larger numbers
    let written = |m: u64| match m % GIB {
        0 => format!("{}G", m / GIB),
        _ => format!("{m}M"),
    };
    let v = Vm {
        memory: memory_mib.map(written),
        cpus,
        disk: disk_mib.map(written),
        ..Default::default()
    };
    compute(&v, c, &Have::default()).map(|_| ()).map_err(|e| {
        e.replace("vm.memory", "memory")
            .replace("vm.cpus", "cpus")
            .replace("vm.disk", "disk")
    })
}

/// What is to be said of a disk whose record does not tell all. Before `fit_disk`, which changes it.
pub fn disk_note(paths: &Paths) -> Option<String> {
    let v = read(paths).ok()?;
    odd_disk(&v, &have(paths))
}

fn odd_disk(v: &Vm, have: &Have) -> Option<String> {
    if v.disk.is_some() || have.asked.is_some() || have.new || have.disk == 0 {
        return None;
    }
    if have.work == 0 {
        return Some(format!(
            "nothing is recorded of the zone VM's disk, so it stays at {} and its parts as they are. To make it larger, for good: sekimore-vm config vm.disk {}G",
            gib(have.disk),
            have.disk.div_ceil(GIB) + 40
        ));
    }
    // an early build gave one part what was the others'
    let fair = share(
        [None; 3],
        have.disk.saturating_sub(vm_disk(have.disk)),
        DISK_PARTS,
    );
    let given = v.work.is_some() || v.sandbox.disk.is_some() || v.trusted.disk.is_some();
    let uneven = have.work > fair[0] || have.sandbox > fair[1] || have.trusted > fair[2];
    (uneven && !given).then(|| {
        "the parts of the zone VM's disk are not as they should be, from an early build: better build its image again, which makes a new disk (what is in the zones is lost)".into()
    })
}

/// Makes the zone VM's disk as long as it is to be. The VM must not run. The image build's mark goes
/// here, before the VM writes anything: a disk with data must never count as new.
pub fn fit_disk(paths: &Paths, s: &ZoneSizes) -> Result<(), String> {
    let p = paths.disk("zone");
    if let Some((free, may_grow)) = space(paths, s.disk_mib) {
        if let Some(e) = full(free, may_grow) {
            return Err(e);
        }
    }
    // what the parts have is not known until the VM says it; written before the disk grows, as that
    // is where a full or read-only folder shows
    let first = if have(paths).new {
        let mut is = s.clone();
        (is.work_mib, is.sandbox.disk_mib, is.trusted.disk_mib) = (0, 0, 0);
        Some(write_aside(paths, s, &is)?)
    } else {
        None
    };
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
    r.map_err(|e| format!("making {} {} long: {e}", p.display(), gib(s.disk_mib)))?;
    first.map_or(Ok(()), |tmp| put_in_place(paths, &tmp))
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
        if l == "none" {
            notes.push(
                "this zone VM's image has no containers with limits: only the VM's own sizes count"
                    .into(),
            );
        }
        if let Some(n) = l.strip_prefix("note ") {
            // from inside the VM: no control characters, no long text
            notes.push(n.chars().filter(|c| !c.is_control()).take(300).collect());
        }
        let mut w = l.split_whitespace();
        if let (Some("size"), Some(what), Some(Ok(n))) =
            (w.next(), w.next(), w.next().map(str::parse::<u64>))
        {
            // the VM's word: less than was asked it may be, more it cannot be
            let part = match what {
                "sandbox" => &mut s.sandbox.disk_mib,
                "trusted" => &mut s.trusted.disk_mib,
                "work" => &mut s.work_mib,
                _ => continue,
            };
            *part = if *part == 0 {
                n.min(s.disk_mib)
            } else {
                n.min(*part)
            };
        }
    }
    (s, notes)
}

/// `want`, with what the parts have for those of which nothing was asked.
pub fn settled(want: &ZoneSizes, is: &ZoneSizes) -> ZoneSizes {
    let mut w = want.clone();
    for (w, is) in [
        (&mut w.work_mib, is.work_mib),
        (&mut w.sandbox.disk_mib, is.sandbox.disk_mib),
        (&mut w.trusted.disk_mib, is.trusted.disk_mib),
    ] {
        if *w == 0 {
            *w = is;
        }
    }
    w
}

/// Remembers what the disk has, for the next start and for `status`.
pub fn remember(paths: &Paths, asked: &ZoneSizes, is: &ZoneSizes) -> Result<(), String> {
    put_in_place(paths, &write_aside(paths, asked, is)?)
}

/// The record in a file next to its place.
fn write_aside(
    paths: &Paths,
    asked: &ZoneSizes,
    is: &ZoneSizes,
) -> Result<std::path::PathBuf, String> {
    let r = Record {
        is: is.clone(),
        asked: Some(Asked {
            disk: asked.disk_mib,
            work: asked.work_mib,
            sandbox: asked.sandbox.disk_mib,
            trusted: asked.trusted.disk_mib,
        }),
    };
    let b = serde_json::to_vec_pretty(&r).map_err(|e| e.to_string())?;
    let tmp = record(paths).with_extension("new");
    std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(&b)?;
            f.sync_all()
        })
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    Ok(tmp)
}

fn put_in_place(paths: &Paths, tmp: &Path) -> Result<(), String> {
    let f = record(paths);
    std::fs::rename(tmp, &f).map_err(|e| format!("{}: {e}", f.display()))
}

/// What a person has to know about the space on the host.
pub fn host_note(paths: &Paths, disk_mib: u64) -> Option<String> {
    let (free, may_grow) = space(paths, disk_mib)?;
    low(free, may_grow)
}

/// What is free on the host, and what the zone VM's disk may still take of it.
fn space(paths: &Paths, disk_mib: u64) -> Option<(u64, u64)> {
    let free = crate::sys::free_mib(&paths.disks).ok()?;
    let takes = crate::sys::allocated_mib(&paths.disk("zone")).unwrap_or(0);
    Some((free, disk_mib.saturating_sub(takes)))
}

fn full(free: u64, may_grow: u64) -> Option<String> {
    (free < HOST_FULL && free < may_grow).then(|| {
        format!(
            "this computer has only {} left on its disk: no start below {}, as a full disk damages what the VMs write. Make room, then up",
            gib(free),
            gib(HOST_FULL)
        )
    })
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
            free: gib_disk * GIB,
        }
    }

    fn vm(t: &str) -> Vm {
        toml::from_str::<File>(t).unwrap().vm
    }

    fn asked(s: &ZoneSizes) -> Option<Asked> {
        Some(Asked {
            disk: s.disk_mib,
            work: s.work_mib,
            sandbox: s.sandbox.disk_mib,
            trusted: s.trusted.disk_mib,
        })
    }

    /// The disk after a start with `s` that reached everything.
    fn after(s: &ZoneSizes) -> Have {
        Have {
            disk: s.disk_mib,
            work: s.work_mib,
            sandbox: s.sandbox.disk_mib,
            trusted: s.trusted.disk_mib,
            new: false,
            asked: asked(s),
        }
    }

    fn disk_of(s: &ZoneSizes) -> [u64; 4] {
        [
            s.disk_mib,
            s.work_mib,
            s.sandbox.disk_mib,
            s.trusted.disk_mib,
        ]
        .map(|m| m / GIB)
    }

    fn fits(s: &ZoneSizes) {
        assert!(
            s.sandbox.memory_mib + s.trusted.memory_mib + vm_reserve(s.memory_mib) <= s.memory_mib,
            "{s:?}"
        );
        assert!(
            s.sandbox.disk_mib + s.trusted.disk_mib + s.work_mib + vm_disk(s.disk_mib)
                <= s.disk_mib,
            "{s:?}"
        );
    }

    #[test]
    fn without_settings_the_computer_decides_and_sandbox_gets_most() {
        for (mem, cpus, disk, want) in [
            // memory, sandbox, trusted; disk, sandbox, trusted, work (GiB, rounded down)
            (8, 8, 256, [3, 1, 0, 102, 49, 13, 31]),
            (16, 8, 512, [6, 4, 0, 160, 83, 16, 51]),
            (24, 8, 512, [12, 9, 1, 160, 83, 16, 51]),
            (32, 10, 1024, [16, 13, 1, 160, 83, 16, 51]),
            (64, 16, 2048, [32, 27, 2, 160, 83, 16, 51]),
            (128, 16, 4096, [32, 27, 2, 160, 83, 16, 51]),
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
            // with that on the disk the next start wants the same, also when a part was not reached
            for (work, trusted) in [
                (s.work_mib, s.trusted.disk_mib),
                (4 * GIB, s.trusted.disk_mib),
                (s.work_mib, 4 * GIB),
            ] {
                let have = Have {
                    disk: s.disk_mib,
                    sandbox: s.sandbox.disk_mib,
                    trusted,
                    work,
                    new: false,
                    asked: asked(&s),
                };
                assert_eq!(
                    compute(&Vm::default(), &pc(mem, cpus, disk), &have).unwrap(),
                    s
                );
            }
        }
    }

    /// The acceptance's sizes, which are those of the image.
    #[test]
    fn small_sizes_given_are_taken_as_they_are() {
        let t = "[vm]\nmemory = \"2560M\"\ncpus = 2\ndisk = \"20G\"\nwork = \"4G\"\n[vm.sandbox]\nmemory = \"768M\"\ndisk = \"4G\"\n[vm.trusted]\nmemory = \"768M\"\ndisk = \"4GiB\"\n[ceiling]\ndeny_domains = [\"x\"]\n";
        let s = compute(
            &vm(t),
            &pc(16, 8, 512),
            &Have {
                disk: 20 * GIB,
                new: true,
                ..Default::default()
            },
        )
        .unwrap();
        fits(&s);
        assert_eq!((s.memory_mib, s.disk_mib, s.work_mib), (2560, 20480, 4096));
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
            ..Default::default()
        };
        for (t, want) in [
            ("[vm]\nmemory = \"15G\"\n", "15 GiB for the zone VM and 2 GiB for the gw VM do not fit in this computer's 16 GiB"),
            ("[vm]\nmemory = \"8G\"\n[vm.sandbox]\nmemory = \"8G\"\n", "sandbox 8 GiB and trusted 768 MiB do not fit"),
            ("[vm]\ncpus = 9\n", "vm.cpus = 9: this computer has 8"),
            ("[vm]\ncpus = 4\n[vm.sandbox]\ncpus = 5\n", "vm.sandbox.cpus = 5: the zone VM has 4"),
            ("[vm]\ndisk = \"100G\"\n", "vm.disk is 160 GiB already, and a disk does not shrink to 100 GiB: write 160G or more, or take the line out"),
            ("[vm.sandbox]\ndisk = \"40G\"\n", "vm.sandbox.disk is 80 GiB already"),
            ("[vm]\nwork = \"40G\"\n", "vm.work is 50 GiB already"),
            ("[vm]\ndisk = \"160G\"\nwork = \"100G\"\n", "do not fit in the zone VM's 160 GiB"),
            ("[vm.sandbox]\nmemory = \"1M\"\n", "vm.sandbox.memory: at least 512 MiB"),
            ("[vm]\nmemory = \"2G\"\n", "do not fit in the zone VM's 2 GiB"),
            ("[vm]\nmemory = \"16\"\n", "vm.memory = \"16\": write a size as"),
            ("[vm]\ndisk = \"99999999G\"\n", "write a size as"),
        ] {
            let e = compute(&vm(t), &c, &have).unwrap_err();
            assert!(e.contains(want), "{t}: {e}");
        }
        assert!(toml::from_str::<File>("[vm]\nmemry = \"1G\"\n").is_err());
    }

    /// The computer's free space counts once, when the disk is made.
    #[test]
    fn a_disk_takes_no_more_than_half_of_what_is_free() {
        let mut c = pc(32, 10, 1024);
        c.free = 120 * GIB;
        let of = |c: &Computer, have: &Have| compute(&Vm::default(), c, have).unwrap();
        let s = of(&c, &Have::default());
        fits(&s);
        assert_eq!(s.disk_mib, 60 * GIB);
        c.free = 700 * GIB;
        let have = Have {
            disk: s.disk_mib,
            asked: asked(&s),
            ..Default::default()
        };
        assert_eq!(of(&c, &have), s);
        c.free = 10 * GIB;
        assert_eq!(of(&c, &have), s);
        let s = of(&c, &Have::default());
        fits(&s);
        assert_eq!(s.disk_mib, 20 * GIB);
    }

    /// A smaller computer, or other defaults in a later version, take nothing away.
    #[test]
    fn defaults_never_shrink_what_is_there() {
        let have = Have {
            disk: 300 * GIB,
            sandbox: 200 * GIB,
            trusted: 40 * GIB,
            work: 20 * GIB,
            ..Default::default()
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

    /// Growth is for good: settings or a record that are gone do not cause it, a number does.
    #[test]
    fn a_disk_grows_only_by_a_number() {
        let c = pc(32, 10, 1024);
        let small = "[vm]\ndisk = \"20G\"\nwork = \"4G\"\n[vm.sandbox]\ndisk = \"4G\"\n[vm.trusted]\ndisk = \"4G\"\n";
        let image = Have {
            disk: 20 * GIB,
            new: true,
            ..Default::default()
        };
        let made = after(&compute(&vm(small), &c, &image).unwrap());
        let of = |t: &str, h: &Have| disk_of(&compute(&vm(t), &c, h).unwrap());
        assert_eq!(of("", &made), [20, 4, 4, 4]);
        // only the disk's: memory follows the settings
        assert_eq!(compute(&vm(""), &c, &made).unwrap().memory_mib, 16 * GIB);
        // the disk's number shares it out anew, a part's number is for that part
        assert_eq!(of("[vm]\ndisk = \"160G\"\n", &made), [160, 51, 83, 16]);
        assert_eq!(of("[vm]\nwork = \"50G\"\n", &made), [66, 50, 4, 4]);
        // the number stays, or goes again: the same
        let grown = after(&compute(&vm("[vm]\ndisk = \"160G\"\n"), &c, &made).unwrap());
        assert_eq!(of("[vm]\ndisk = \"160G\"\n", &grown), [160, 51, 83, 16]);
        assert_eq!(of("", &grown), [160, 51, 83, 16]);
        // the file grew and the VM did not come up: the parts are still to follow
        let cut = Have {
            disk: 160 * GIB,
            ..made
        };
        assert_eq!(of("[vm]\ndisk = \"160G\"\n", &cut), [160, 51, 83, 16]);
        // only the image build's own disk gets the defaults
        assert_eq!(of("", &image), [160, 51, 83, 16]);
        for gib in [20, 160] {
            let lost = Have {
                disk: gib * GIB,
                ..Default::default()
            };
            assert_eq!(of("", &lost), [gib, 0, 0, 0]);
            let t = format!("[vm]\ndisk = \"{gib}G\"\n");
            assert_eq!(of(&t, &lost), [gib, 0, 0, 0]);
            // the parts may be larger than a number says: first `up` asks the VM
            for t in ["[vm]\ndisk = \"200G\"\n", "[vm.sandbox]\ndisk = \"10G\"\n"] {
                let e = compute(&vm(t), &c, &lost).unwrap_err();
                assert!(e.contains("run up once: it asks the VM"), "{e}");
            }
        }
        // a record without what was asked: the parts it has, also when they are uneven
        let early = Have {
            disk: 160 * GIB,
            work: 100 * GIB,
            sandbox: 12 * GIB,
            trusted: 4 * GIB,
            ..Default::default()
        };
        assert_eq!(of("", &early), [160, 100, 12, 4]);
        // sandbox alone makes the whole disk larger
        assert_eq!(
            of("[vm.sandbox]\ndisk = \"60G\"\n", &early),
            [174, 100, 60, 4]
        );
    }

    #[test]
    fn a_disk_larger_than_the_computers_is_refused() {
        let c = pc(32, 10, 1024);
        for t in [
            "[vm]\ndisk = \"16000G\"\n",
            "[vm.sandbox]\ndisk = \"1020G\"\n",
        ] {
            let e = compute(&vm(t), &c, &Have::default()).unwrap_err();
            assert!(e.contains("this computer's whole disk, 1024 GiB"), "{e}");
        }
    }

    #[test]
    fn a_part_nothing_was_asked_of_is_what_the_vm_says() {
        let lost = Have {
            disk: 160 * GIB,
            ..Default::default()
        };
        let w = compute(&Vm::default(), &pc(32, 10, 1024), &lost).unwrap();
        let (is, _) = applied(
            &w,
            "size sandbox 12288\nsize trusted 4096\nsize work 99999999\n",
        );
        assert_eq!(disk_of(&is), [160, 160, 12, 4]);
        assert_eq!(settled(&w, &is), is);
    }

    #[test]
    fn a_disk_without_a_whole_record_is_said() {
        let say = |t: &str, h: &Have| odd_disk(&vm(t), h);
        let mut h = Have {
            disk: 20 * GIB,
            new: true,
            ..Default::default()
        };
        assert_eq!(say("", &h), None);
        h.new = false;
        let n = say("", &h).unwrap();
        assert!(
            n.contains("stays at 20 GiB")
                && n.ends_with("for good: sekimore-vm config vm.disk 60G"),
            "{n}"
        );
        assert_eq!(say("[vm]\ndisk = \"100G\"\n", &h), None);
        // a record of an early build: right, then with trusted's part too large
        let mut h = Have {
            asked: None,
            ..after(&compute(&Vm::default(), &pc(32, 10, 1024), &Have::default()).unwrap())
        };
        assert_eq!(say("", &h), None);
        h.trusted = 40 * GIB;
        assert!(say("", &h).unwrap().contains("build its image again"));
        assert_eq!(say("[vm.trusted]\ndisk = \"40G\"\n", &h), None);
    }

    #[test]
    fn the_image_builds_mark_and_both_records_are_read() {
        let d = std::env::temp_dir().join(format!("sekivm-mark-{}", std::process::id()));
        std::fs::create_dir_all(d.join("zone")).unwrap();
        let paths = Paths::from_lookup(|k| {
            ["SEKIMORE_VM_HOME", "SEKIMORE_VM_DISKS"]
                .contains(&k)
                .then(|| d.clone())
        })
        .unwrap();
        let disk = std::fs::File::create(paths.disk("zone")).unwrap();
        crate::sys::make_sparse(&disk).unwrap();
        disk.set_len(20 << 30).unwrap();
        assert!(!have(&paths).new);
        // of a disk of another length, or of one it does not name: put back beside a fresh mark
        for m in ["{\"new\": true}", "{\"new\": true, \"disk_mib\": 40960}"] {
            std::fs::write(record(&paths), m).unwrap();
            assert!(!have(&paths).new, "{m}");
        }
        let mark = "{\"new\": true, \"disk_mib\": 20480}\r\n";
        std::fs::write(record(&paths), mark).unwrap();
        assert!(have(&paths).new);
        // the first start takes the mark away before the VM runs, and one that failed then wants the same
        let c = pc(16, 8, 512);
        let grown = compute(
            &vm("[vm]\ndisk = \"30G\"\nwork = \"6G\"\n"),
            &c,
            &have(&paths),
        )
        .unwrap();
        fit_disk(&paths, &grown).unwrap();
        let h = have(&paths);
        assert_eq!(
            (h.new, h.disk, h.work, h.asked),
            (false, 30 * GIB, 0, asked(&grown))
        );
        for t in ["", "[vm]\ndisk = \"30G\"\nwork = \"6G\"\n"] {
            assert_eq!(disk_of(&compute(&vm(t), &c, &h).unwrap()), disk_of(&grown));
        }
        assert!(compute(&vm("[vm]\nwork = \"5G\"\n"), &c, &h).is_err());
        // where the record cannot be written, the disk does not grow
        disk.set_len(20 << 30).unwrap();
        std::fs::write(record(&paths), mark).unwrap();
        std::fs::create_dir(record(&paths).with_extension("new")).unwrap();
        assert!(fit_disk(&paths, &grown).unwrap_err().contains("sizes.new"));
        assert_eq!((have(&paths).new, have(&paths).disk), (true, 20 * GIB));
        std::fs::remove_dir(record(&paths).with_extension("new")).unwrap();
        let c = pc(16, 8, 512);
        let mut s = compute(&vm("[vm]\ndisk = \"20G\"\n"), &c, &have(&paths)).unwrap();
        remember(&paths, &s, &s).unwrap();
        assert_eq!(have(&paths), after(&s));
        // the form of before: what it has, and no word of what was asked
        let mut v = serde_json::to_value(&s).unwrap();
        v["default_disk"] = 20480.into();
        std::fs::write(record(&paths), v.to_string()).unwrap();
        assert_eq!((have(&paths).work, have(&paths).asked), (s.work_mib, None));
        // of a larger disk: not this one's
        s.disk_mib += 1;
        remember(&paths, &s, &s).unwrap();
        assert_eq!((have(&paths).work, have(&paths).new), (0, false));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The daemon's own look, whatever the command line checked before: a settings file of before
    /// that cannot be moved in starts nothing; moved in, its sizes count.
    #[test]
    fn the_daemon_starts_nothing_with_a_settings_file_it_cannot_take() {
        let d = std::env::temp_dir().join(format!("sekivm-named-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("c.toml");
        let paths = Paths::from_lookup(|k| match k {
            "SEKIMORE_VM_HOME" => Some(d.clone()),
            "SEKIMORE_VM_CONFIG" => Some(f.clone()),
            _ => None,
        })
        .unwrap();
        std::fs::write(&f, "[vm]\ncpus = 1\nmemory = 3\n").unwrap();
        let e = wanted(&paths).unwrap_err();
        assert!(e.contains("c.toml: line 3: vm.memory: a size"), "{e}");
        std::fs::write(&f, "[vm]\ncpus = 1\nmemory = \"3G\"\n").unwrap();
        assert_eq!(wanted(&paths).unwrap().cpus, 1);
        assert!(!f.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_the_vm_says_is_kept_and_cleaned() {
        let w = compute(&Vm::default(), &pc(16, 8, 512), &Have::default()).unwrap();
        // more than was asked is not what the disk has
        let (s, _) = applied(&w, "size work 900000\nsize sandbox 900000\n");
        assert_eq!(
            (s.work_mib, s.sandbox.disk_mib),
            (w.work_mib, w.sandbox.disk_mib)
        );
        assert_eq!(applied(&w, "none\n").1.len(), 1);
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
        assert_eq!(full(5 * GIB, 100 * GIB), None);
        assert_eq!(full(3 * GIB, 2 * GIB), None);
        assert!(full(3 * GIB, 100 * GIB)
            .unwrap()
            .contains("only 3 GiB left on its disk: no start"));
    }

    #[test]
    fn a_start_that_does_not_fit_is_refused_with_the_numbers() {
        let run = vec![("gw".to_string(), 2 * GIB), ("zone".to_string(), 16 * GIB)];
        // 64 GiB keeps 16: 30 are free
        assert!(admit("a", 30 * GIB, &run, 64 * GIB).is_ok());
        let e = admit("a", 31 * GIB, &run, 64 * GIB).unwrap_err();
        assert!(
            e.starts_with("a needs 31 GiB of memory and 30 GiB is free: this computer has 64 GiB, keeps 16 GiB for itself, and 18 GiB run (gw 2 GiB, zone 16 GiB)"),
            "{e}"
        );
        // a small one keeps 4 GiB
        assert!(admit("a", 2 * GIB, &[], 6 * GIB).is_ok());
        assert!(admit("a", 3 * GIB, &[], 6 * GIB).is_err());
        assert!(admit("a", 1, &run, 8 * GIB).is_err());
    }

    #[test]
    fn the_slots_are_from_1_to_the_most() {
        assert_eq!(parse("[vm.zones]\nmax = 8\n").unwrap().zones.max, Some(8));
        for bad in ["0", "32"] {
            let e = parse(&format!("[vm.zones]\nmax = {bad}\n")).unwrap_err();
            assert!(e.contains("vm.zones.max"), "{e}");
        }
        assert!(parse("[vm.zones]\nmin = 1\n").is_err());
    }
}
