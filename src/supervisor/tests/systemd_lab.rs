//! Opt-in Linux VM test. Only the synthetic launcher receives artificial limits.
use super::*;
use std::{
    env,
    process::Command,
    time::{Duration, Instant},
};

const TEST: &str = "supervisor::tests::systemd_lab::handoff";
const ARGS: [&str; 4] = ["--ignored", "--exact", TEST, "--nocapture"];

fn wait_for(label: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout waiting for {label}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn property(unit: &str, key: &str) -> String {
    let out = Command::new("systemctl")
        .args(["show", "--value", "-p", key, unit])
        .output()
        .unwrap();
    let value = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    assert!(
        out.status.success() || (key == "LoadState" && value == "not-found"),
        "{unit} {key}: {:?}",
        out.stderr
    );
    value
}

fn collected(unit: &str) {
    let path = Path::new("/sys/fs/cgroup/system.slice").join(unit);
    wait_for(unit, || {
        property(unit, "LoadState") == "not-found" && !path.try_exists().unwrap()
    });
}

// Verify the actual process location and kernel limits, not only the requested properties.
fn budgets(unit: &str, pid: u32, launcher: bool) {
    let group = format!("/system.slice/{unit}");
    assert_eq!(
        fs::read_to_string(format!("/proc/{pid}/cgroup"))
            .unwrap()
            .trim(),
        format!("0::{group}")
    );
    let read = |key: &str| {
        fs::read_to_string(format!("/sys/fs/cgroup{group}/{key}"))
            .unwrap()
            .trim()
            .to_owned()
    };
    let cpu = read("cpu.max");
    let memory = read("memory.max");
    let runtime = property(unit, "RuntimeMaxUSec");
    println!("{group} cpu.max={cpu} memory.max={memory} RuntimeMaxUSec={runtime}");
    if launcher {
        let (quota, period) = cpu.split_once(' ').unwrap();
        assert_eq!(
            quota.parse::<u64>().unwrap() * 4,
            period.parse::<u64>().unwrap()
        );
        assert_eq!(memory, "134217728");
        assert_eq!(runtime, "15s");
    } else {
        assert_eq!(cpu.split_whitespace().next(), Some("max"));
        assert_eq!(memory, "max");
        assert_eq!(runtime, "infinity");
        assert_eq!(property(unit, "Transient"), "yes");
    }
}

// The two unit paths are direct children of system.slice. Check the shared
// parent too, so an identical or tighter inherited cap cannot mask the result.
fn shared_limits() {
    let read = |key: &str| {
        fs::read_to_string(Path::new("/sys/fs/cgroup/system.slice").join(key))
            .unwrap()
            .trim()
            .to_owned()
    };
    let cpu = read("cpu.max");
    let memory = read("memory.max");
    println!("/system.slice cpu.max={cpu} memory.max={memory}");
    let (quota, period) = cpu.split_once(' ').unwrap();
    if quota != "max" {
        assert!(quota.parse::<u128>().unwrap() * 4 > period.parse::<u128>().unwrap());
    }
    if memory != "max" {
        assert!(memory.parse::<u64>().unwrap() > 134217728);
    }
}

// Best effort on controller panic. Normal collection is always checked first.
struct Cleanup<'a> {
    launcher: &'a str,
    worker: &'a str,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            for unit in [self.launcher, self.worker] {
                let _ = Command::new("/usr/bin/timeout")
                    .args(["--kill-after=1s", "5s", "/usr/bin/systemctl", "stop", unit])
                    .status();
            }
        }
    }
}

fn participant(role: &str) {
    let root = env::current_dir().unwrap();
    let s = Supervisor::open(&root, BOOT).unwrap();
    let request = intent(root.to_str().unwrap());
    let id = request.receipt.job;
    if role == "worker" {
        s.simulate_with(id, || {
            wait_for("release or cooperative cancellation", || {
                root.join("release").exists() || s.status(id).unwrap().cancel_requested
            });
        })
        .unwrap();
        return;
    }
    assert!(matches!(role, "success" | "lost"));
    budgets(
        &format!("box-launch-{}.service", id.hex()),
        std::process::id(),
        true,
    );
    let started = Instant::now();
    let (receipt, launch) = s
        .start(request, &|job| {
            assert_eq!(s.status(job)?.phase, Phase::Admitted);
            let status = crate::systemd::transient(job)
                .arg(format!("--working-directory={}", root.display()))
                .args(["--setenv=BOX_LAB_ROLE=worker", "--"])
                .arg(env::current_exe()?)
                .args(ARGS)
                .status()?;
            assert!(status.success(), "systemd rejected the worker");
            if role == "lost" {
                return Err(ErrorKind::TimedOut.into());
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(receipt.job, id);
    assert_eq!(
        launch,
        if role == "lost" {
            Launch::Unconfirmed
        } else {
            Launch::Queued
        }
    );
    println!(
        "launcher returned {launch:?} for {} in {:?}",
        id.hex(),
        started.elapsed()
    );
    // Only the test participant waits, after start has already returned.
    wait_for("overlapping worker", || {
        s.status(id).unwrap().phase == Phase::Inspecting
    });
    let worker = format!("gway-box-sim-{}.service", id.hex());
    let pid = property(&worker, "MainPID").parse::<u32>().unwrap();
    assert!(pid > 1);
    fs::write(root.join("worker-pid"), pid.to_string()).unwrap();
    println!("worker PID {pid} before launcher exit");
}

#[test]
#[ignore = "requires a disposable systemd VM and cgroup v2"]
fn handoff() {
    if let Ok(role) = env::var("BOX_LAB_ROLE") {
        return participant(&role);
    }
    assert_eq!(
        fs::read_to_string("/proc/1/comm").unwrap().trim(),
        "systemd"
    );
    assert!(Path::new("/sys/fs/cgroup/cgroup.controllers").is_file());
    for role in ["success", "lost"] {
        fixture(|s| {
            let request = intent(s.root.to_str().unwrap());
            let id = request.receipt.job;
            let launcher = format!("box-launch-{}.service", id.hex());
            let worker = format!("gway-box-sim-{}.service", id.hex());
            let _cleanup = Cleanup {
                launcher: &launcher,
                worker: &worker,
            };
            // The controller waits for the synthetic launcher, never for a backup.
            let result = Command::new("systemd-run")
                .args([
                    "--system",
                    "--collect",
                    "--wait",
                    "--pipe",
                    "--slice=system.slice",
                    "--property=CPUQuota=25%",
                    "--property=MemoryMax=128M",
                    "--property=RuntimeMaxSec=15s",
                ])
                .arg(format!("--unit={launcher}"))
                .arg(format!("--working-directory={}", s.root.display()))
                .arg(format!("--setenv=BOX_LAB_ROLE={role}"))
                .arg("--")
                .arg(env::current_exe().unwrap())
                .args(ARGS)
                .status()
                .unwrap();
            assert!(result.success());
            collected(&launcher);
            wait_for("worker claim", || {
                s.status(id).unwrap().phase == Phase::Inspecting
            });
            let pid = property(&worker, "MainPID").parse::<u32>().unwrap();
            assert!(pid > 1);
            assert_eq!(
                fs::read_to_string(s.root.join("worker-pid")).unwrap(),
                pid.to_string()
            );
            println!("worker PID {pid} after launcher collection");
            shared_limits();
            budgets(&worker, pid, false);
            let (duplicate, launch) = s
                .start(request, &|_| panic!("duplicate submission"))
                .unwrap();
            assert_eq!(duplicate.job, id);
            assert_eq!(launch, Launch::Existing);
            let expected = if role == "lost" {
                assert!(s.cancel(id).unwrap().cancel_requested);
                Phase::Cancelled
            } else {
                fs::write(s.root.join("release"), []).unwrap();
                Phase::Simulated
            };
            collected(&worker);
            let reopened = Supervisor::open(&s.root, BOOT).unwrap();
            let job = reopened.status(id).unwrap();
            assert_eq!(job.phase, expected);
            assert_eq!(reopened.archived(id).unwrap(), Some(job));
            println!(
                "{role}: launcher gone, duplicate fenced, worker collected, archived {expected:?}"
            );
        });
    }
}
