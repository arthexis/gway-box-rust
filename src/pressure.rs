//! Read-only Linux pressure observations for policy comparison.
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn numbers(fields: impl Iterator<Item = impl AsRef<str>>) -> io::Result<Vec<u64>> {
    fields
        .map(|field| field.as_ref().parse().map_err(|_| invalid()))
        .collect()
}

struct CpuSnapshot {
    ticks: BTreeMap<u32, [u64; 8]>,
    runnable: u64,
    blocked: u64,
}

impl CpuSnapshot {
    fn parse(text: &str) -> io::Result<Self> {
        let (mut ticks, mut runnable, mut blocked) = (BTreeMap::new(), None, None);
        for line in text.lines() {
            let mut fields = line.split_ascii_whitespace();
            match fields.next() {
                Some("procs_running") => runnable = fields.next().and_then(|x| x.parse().ok()),
                Some("procs_blocked") => blocked = fields.next().and_then(|x| x.parse().ok()),
                Some(name) if name.starts_with("cpu") && name.len() > 3 => {
                    let id = name[3..].parse().map_err(|_| invalid())?;
                    let data = numbers(fields.take(8))?;
                    if ticks
                        .insert(id, data.try_into().map_err(|_| invalid())?)
                        .is_some()
                    {
                        return Err(invalid());
                    }
                }
                _ => {}
            }
        }
        if ticks.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            ticks,
            runnable: runnable.ok_or_else(invalid)?,
            blocked: blocked.ok_or_else(invalid)?,
        })
    }
}

#[derive(Serialize)]
struct LogicalCpu {
    id: u32,
    total_ticks: Option<u64>,
    busy_pct: Option<f64>,
    iowait_pct: Option<f64>,
}

fn logical_cpus(first: &CpuSnapshot, last: &CpuSnapshot) -> io::Result<Vec<LogicalCpu>> {
    if first.ticks.keys().ne(last.ticks.keys()) {
        return Err(invalid());
    }
    first
        .ticks
        .iter()
        .map(|(&id, first)| {
            let last = last.ticks[&id];
            let deltas: Option<Vec<u64>> = last
                .iter()
                .zip(first)
                .map(|(end, start)| end.checked_sub(*start))
                .collect();
            let total = deltas
                .as_ref()
                .and_then(|values| values.iter().try_fold(0_u64, |n, v| n.checked_add(*v)));
            let percentages = deltas.zip(total.filter(|v| *v > 0)).map(|(d, t)| {
                (
                    100.0 * (t - d[3] - d[4]) as f64 / t as f64,
                    100.0 * d[4] as f64 / t as f64,
                )
            });
            Ok(LogicalCpu {
                id,
                total_ticks: total,
                busy_pct: percentages.map(|p| p.0),
                iowait_pct: percentages.map(|p| p.1),
            })
        })
        .collect()
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct BlockIdentity {
    path: PathBuf,
    major: u32,
    minor: u32,
    sysfs_device: u64,
    sysfs_inode: u64,
    diskseq: Option<u64>,
}

struct DiskSnapshot {
    id: BlockIdentity,
    stat: [u64; 11],
}

fn optional_counter(path: &Path) -> io::Result<Option<u64>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().parse().map_err(|_| invalid())?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl BlockIdentity {
    fn read(requested: &Path) -> io::Result<(Self, PathBuf)> {
        if !requested.is_absolute() {
            return Err(invalid());
        }
        let path = requested.canonicalize()?;
        let info = path.symlink_metadata()?;
        if !info.file_type().is_block_device() {
            return Err(invalid());
        }
        let (major, minor) = (
            rustix::fs::major(info.rdev()),
            rustix::fs::minor(info.rdev()),
        );
        let sys = PathBuf::from(format!("/sys/dev/block/{major}:{minor}")).canonicalize()?;
        let sys_info = sys.metadata()?;
        let diskseq = if sys.join("partition").try_exists()? {
            optional_counter(&sys.parent().ok_or_else(invalid)?.join("diskseq"))?
        } else {
            optional_counter(&sys.join("diskseq"))?
        };
        Ok((
            Self {
                path,
                major,
                minor,
                sysfs_device: sys_info.dev(),
                sysfs_inode: sys_info.ino(),
                diskseq,
            },
            sys,
        ))
    }
}

impl DiskSnapshot {
    fn read(requested: &Path) -> io::Result<Self> {
        let (id, sys) = BlockIdentity::read(requested)?;
        let stat = numbers(
            fs::read_to_string(sys.join("stat"))?
                .split_ascii_whitespace()
                .take(11),
        )?
        .try_into()
        .map_err(|_| invalid())?;
        if BlockIdentity::read(requested)?.0 != id {
            return Err(invalid());
        }
        Ok(Self { id, stat })
    }
}

#[derive(Serialize)]
struct Disk {
    identity: BlockIdentity,
    window_ms: f64,
    busy_pct: f64,
    queue_mean: f64,
    queue_now: u64,
    read_bytes: u64,
    written_bytes: u64,
}

fn disk_delta(first: DiskSnapshot, last: DiskSnapshot, elapsed: Duration) -> io::Result<Disk> {
    let window_ms = elapsed.as_secs_f64() * 1000.0;
    if first.id != last.id || elapsed.is_zero() {
        return Err(invalid());
    }
    let delta = |i: usize| last.stat[i].checked_sub(first.stat[i]).ok_or_else(invalid);
    let bytes = |i| delta(i)?.checked_mul(512).ok_or_else(invalid);
    Ok(Disk {
        identity: last.id,
        window_ms,
        busy_pct: 100.0 * delta(9)? as f64 / window_ms,
        queue_mean: delta(10)? as f64 / window_ms,
        queue_now: last.stat[8],
        read_bytes: bytes(2)?,
        written_bytes: bytes(6)?,
    })
}

#[derive(Serialize)]
struct Reason {
    metric: &'static str,
    resource: String,
    measured: f64,
    threshold: f64,
}

#[derive(Serialize)]
struct Limits {
    iowait_pct: u32,
    disk_busy_pct: f64,
    disk_queue_mean: f64,
    disk_queue_now: f64,
    runnable_per_cpu: f64,
    blocked: f64,
}

#[derive(Serialize)]
struct Comparison {
    limits: Limits,
    coincident_reasons: Vec<Reason>,
}

fn compare(
    cpus: &[LogicalCpu],
    runnable: u64,
    blocked: u64,
    disks: [Option<&Disk>; 2],
    iowait: u32,
) -> Comparison {
    let limits = Limits {
        iowait_pct: iowait,
        disk_busy_pct: 95.0,
        disk_queue_mean: 8.0,
        disk_queue_now: 8.0,
        runnable_per_cpu: 3.0,
        blocked: 6.0,
    };
    let mut coincident_reasons = Vec::new();
    let mut check = |metric, resource, measured, threshold| {
        if measured > threshold {
            coincident_reasons.push(Reason {
                metric,
                resource,
                measured,
                threshold,
            });
        }
    };
    for cpu in cpus {
        if let Some(value) = cpu.iowait_pct {
            check(
                "iowait_pct",
                format!("cpu{}", cpu.id),
                value,
                f64::from(limits.iowait_pct),
            );
        }
    }
    for (role, disk) in ["source", "destination"].into_iter().zip(disks) {
        if let Some(disk) = disk {
            check("busy_pct", role.into(), disk.busy_pct, limits.disk_busy_pct);
            check(
                "queue_mean",
                role.into(),
                disk.queue_mean,
                limits.disk_queue_mean,
            );
            check(
                "queue_now",
                role.into(),
                disk.queue_now as f64,
                limits.disk_queue_now,
            );
        }
    }
    check(
        "runnable_per_cpu",
        "host".into(),
        runnable as f64 / cpus.len() as f64,
        limits.runnable_per_cpu,
    );
    check("blocked", "host".into(), blocked as f64, limits.blocked);
    Comparison {
        limits,
        coincident_reasons,
    }
}

#[derive(Serialize)]
struct Psi {
    some_stall_pct: Option<f64>,
    full_stall_pct: Option<f64>,
}

fn psi() -> io::Result<Option<[u64; 2]>> {
    let text = match fs::read_to_string("/proc/pressure/io") {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let field = |name| {
        text.lines()
            .find_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                (fields.next() == Some(name))
                    .then(|| fields.find_map(|f| f.strip_prefix("total=")?.parse::<u64>().ok()))
                    .flatten()
            })
            .ok_or_else(invalid)
    };
    Ok(Some([field("some")?, field("full")?]))
}

fn timed<T>(read: impl FnOnce() -> io::Result<T>) -> io::Result<(T, Instant)> {
    let start = Instant::now();
    let value = read()?;
    Ok((value, start + start.elapsed() / 2))
}

#[derive(Serialize)]
pub struct Sample {
    window_ms: f64,
    logical_cpus: Vec<LogicalCpu>,
    runnable: u64,
    blocked: u64,
    source: Option<Disk>,
    destination: Option<Disk>,
    io_psi_requested: bool,
    io_psi: Option<Psi>,
    comparisons: [Comparison; 3],
}

/// Collect two read-only kernel snapshots, without device opens or sample persistence.
pub fn sample(
    window: Duration,
    source: Option<&Path>,
    destination: Option<&Path>,
    include_psi: bool,
) -> io::Result<Sample> {
    if !(Duration::from_millis(10)..=Duration::from_secs(3)).contains(&window) {
        return Err(invalid());
    }
    let cpu = || CpuSnapshot::parse(&fs::read_to_string("/proc/stat")?);
    let disks = || {
        [source, destination].map(|path| path.map(|p| timed(|| DiskSnapshot::read(p))).transpose())
    };
    let (first, cpu_start) = timed(cpu)?;
    let [src_start, dst_start] = disks();
    let (src_start, dst_start) = (src_start?, dst_start?);
    let psi_start = include_psi.then(|| timed(psi)).transpose()?;
    thread::sleep(window);
    let (last, cpu_end) = timed(cpu)?;
    let [src_end, dst_end] = disks();
    let psi_end = include_psi.then(|| timed(psi)).transpose()?;
    let disk = |pair: Option<((DiskSnapshot, Instant), (DiskSnapshot, Instant))>| {
        pair.map(|((start, a), (end, b))| disk_delta(start, end, b.duration_since(a)))
            .transpose()
    };
    let (source, destination) = (
        disk(src_start.zip(src_end?))?,
        disk(dst_start.zip(dst_end?))?,
    );
    let io_psi = match psi_start.zip(psi_end) {
        Some(((Some(a), start), (Some(b), end))) => {
            let micros = end.duration_since(start).as_secs_f64() * 1e6;
            let pct = |index: usize| {
                b[index]
                    .checked_sub(a[index])
                    .map(|d| 100.0 * d as f64 / micros)
            };
            Some(Psi {
                some_stall_pct: pct(0),
                full_stall_pct: pct(1),
            })
        }
        _ => None,
    };
    let cpus = logical_cpus(&first, &last)?;
    let comparisons = [50, 70, 75].map(|n| {
        compare(
            &cpus,
            last.runnable,
            last.blocked,
            [source.as_ref(), destination.as_ref()],
            n,
        )
    });
    Ok(Sample {
        window_ms: cpu_end.duration_since(cpu_start).as_secs_f64() * 1000.0,
        logical_cpus: cpus,
        runnable: last.runnable,
        blocked: last.blocked,
        source,
        destination,
        io_psi_requested: include_psi,
        io_psi,
        comparisons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_window_is_compared_with_all_coincident_reasons() {
        let a = CpuSnapshot::parse("cpu0 10 0 10 30 0 0 0 0 8 0\nprocs_running 2\nprocs_blocked 0")
            .unwrap();
        let b =
            CpuSnapshot::parse("cpu0 20 0 20 38 72 0 0 0 18 0\nprocs_running 4\nprocs_blocked 7")
                .unwrap();
        let cpus = logical_cpus(&a, &b).unwrap();
        assert_eq!(cpus[0].iowait_pct, Some(72.0));
        assert_eq!(cpus[0].busy_pct, Some(20.0));
        let identity = || BlockIdentity {
            path: "/dev/fixture".into(),
            major: 8,
            minor: 0,
            sysfs_device: 1,
            sysfs_inode: 2,
            diskseq: Some(3),
        };
        let disk = disk_delta(
            DiskSnapshot {
                id: identity(),
                stat: [0; 11],
            },
            DiskSnapshot {
                id: identity(),
                stat: [0, 0, 128, 0, 0, 0, 16, 0, 9, 980, 8500],
            },
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!((disk.read_bytes, disk.written_bytes), (65536, 8192));
        for (limit, count) in [(50, 6), (70, 6), (75, 5)] {
            let reasons = compare(&cpus, b.runnable, b.blocked, [Some(&disk), None], limit)
                .coincident_reasons;
            assert_eq!(reasons.len(), count);
            assert!(reasons.iter().any(|r| r.metric == "busy_pct"));
            assert!(reasons.iter().any(|r| r.metric == "queue_mean"));
        }
        let mut replacement = identity();
        replacement.diskseq = Some(4);
        assert!(
            disk_delta(
                DiskSnapshot {
                    id: identity(),
                    stat: [0; 11]
                },
                DiskSnapshot {
                    id: replacement,
                    stat: [0; 11]
                },
                Duration::from_secs(1)
            )
            .is_err()
        );
    }

    #[test]
    fn regressed_cpu_counter_is_unavailable() {
        let a =
            CpuSnapshot::parse("cpu0 1 0 1 1 2 0 0 0\nprocs_running 1\nprocs_blocked 0").unwrap();
        let b =
            CpuSnapshot::parse("cpu0 2 0 1 1 1 0 0 0\nprocs_running 1\nprocs_blocked 0").unwrap();
        assert!(logical_cpus(&a, &b).unwrap()[0].iowait_pct.is_none());
    }
}

#[cfg(test)]
mod controlled;
