//! Deterministic pressure inputs and separate, bounded scratch copy trials.
use super::*;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
};

const CHUNK: usize = 32 * 1024;
const WINDOW: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
struct Frame {
    iowait: f64,
    busy: f64,
    queue: f64,
    inflight: u64,
}

const CLEAR: Frame = Frame {
    iowait: 10.0,
    busy: 40.0,
    queue: 1.0,
    inflight: 1,
};
const TRACE: [Frame; 12] = [
    CLEAR,
    Frame {
        iowait: 55.0,
        ..CLEAR
    },
    Frame {
        iowait: 72.0,
        ..CLEAR
    },
    Frame {
        iowait: 78.0,
        ..CLEAR
    },
    Frame {
        busy: 98.0,
        ..CLEAR
    },
    Frame {
        iowait: 72.0,
        busy: 97.0,
        queue: 10.0,
        inflight: 12,
    },
    CLEAR,
    Frame {
        queue: 9.0,
        ..CLEAR
    },
    CLEAR,
    CLEAR,
    CLEAR,
    CLEAR,
];

impl Frame {
    fn compare(self, threshold: u32) -> Comparison {
        let cpu = LogicalCpu {
            id: 0,
            total_ticks: Some(100),
            busy_pct: Some(10.0),
            iowait_pct: Some(self.iowait),
        };
        let disk = Disk {
            identity: BlockIdentity {
                path: "/dev/fixture".into(),
                major: 8,
                minor: 1,
                sysfs_device: 1,
                sysfs_inode: 2,
                diskseq: Some(3),
            },
            window_ms: WINDOW.as_secs_f64() * 1000.0,
            busy_pct: self.busy,
            queue_mean: self.queue,
            queue_now: self.inflight,
            read_bytes: 0,
            written_bytes: 0,
        };
        compare(&[cpu], 1, 0, [None, Some(&disk)], threshold)
    }
}

#[test]
fn same_trace_distinguishes_iowait_only_from_coincident_disk_pressure() {
    for (threshold, any, wait_only) in [(50, 6, 3), (70, 5, 2), (75, 4, 1)] {
        let mut observed = (0, 0);
        for frame in TRACE {
            let comparison = frame.compare(threshold);
            let reasons = comparison.coincident_reasons;
            if !reasons.is_empty() {
                observed.0 += 1;
            }
            if reasons.len() == 1 && reasons[0].metric == "iowait_pct" {
                observed.1 += 1;
            }
        }
        assert_eq!(observed, (any, wait_only));
        println!(
            "{threshold}%: {any}/{} windows with a reason; {wait_only} iowait-only",
            TRACE.len()
        );
    }
    let overlap = TRACE[5];
    let metrics = |n| {
        overlap
            .compare(n)
            .coincident_reasons
            .into_iter()
            .map(|r| r.metric)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        metrics(50),
        BTreeSet::from(["iowait_pct", "busy_pct", "queue_mean", "queue_now"])
    );
    assert_eq!(
        metrics(75),
        BTreeSet::from(["busy_pct", "queue_mean", "queue_now"])
    );
}

#[derive(Clone, Copy, Debug)]
enum Trial {
    StopResume,
    Hysteresis,
    AdaptiveHysteresis,
}

struct Controller {
    trial: Trial,
    quiet_required: u8,
    budget: usize,
}

impl Controller {
    fn new(trial: Trial) -> Self {
        Self {
            trial,
            quiet_required: 0,
            budget: 4,
        }
    }

    fn permit(&mut self, frame: Frame) -> usize {
        let sample = frame.compare(50);
        let reasons = sample.coincident_reasons;
        if !reasons.is_empty() {
            let soft =
                reasons.len() == 1 && reasons[0].metric == "iowait_pct" && frame.iowait <= 75.0;
            if matches!(self.trial, Trial::AdaptiveHysteresis) && soft && self.quiet_required == 0 {
                self.budget = (self.budget / 2).max(1);
                return self.budget;
            }
            self.quiet_required = if matches!(self.trial, Trial::StopResume) {
                0
            } else {
                2
            };
            if matches!(self.trial, Trial::AdaptiveHysteresis) {
                self.budget = 1;
            }
            return 0;
        }
        if self.quiet_required > 0 {
            self.quiet_required -= 1;
            if self.quiet_required > 0 {
                return 0;
            }
        }
        let permit = self.budget;
        self.budget = (self.budget + 1).min(4);
        permit
    }
}

#[test]
fn disk_guard_stops_all_candidates_even_when_wait_is_low() {
    for trial in [
        Trial::StopResume,
        Trial::Hysteresis,
        Trial::AdaptiveHysteresis,
    ] {
        let mut controller = Controller::new(trial);
        assert_eq!(controller.permit(TRACE[4]), 0);
        assert_eq!(controller.permit(TRACE[5]), 0);
        assert_eq!(controller.permit(TRACE[7]), 0);
        if !matches!(trial, Trial::StopResume) {
            assert_eq!(controller.permit(CLEAR), 0);
        }
        assert!(controller.permit(CLEAR) > 0);
    }
}

#[test]
fn controlled_rates_copy_identical_bytes_in_separate_runs() {
    crate::copy_lab::fixture(|dir, _| {
        let payload: Vec<_> = (0..(CHUNK * 80))
            .map(|index| (index.wrapping_mul(37) % 251) as u8)
            .collect();
        let source = dir.join("source.bin");
        fs::write(&source, &payload).unwrap();
        let probe = dir.join("probe.bin");
        fs::write(&probe, [42; 4096]).unwrap();
        for trial in [
            Trial::StopResume,
            Trial::Hysteresis,
            Trial::AdaptiveHysteresis,
        ] {
            let path = dir.join(format!("{trial:?}.bin"));
            let mut output = File::options()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            let mut input = File::open(&source).unwrap();
            let mut controller = Controller::new(trial);
            let mut buffer = [0; CHUNK];
            let (mut copied, mut paused, mut windows) = (0, 0, 0);
            let mut probe_micros = Vec::new();
            let start = Instant::now();
            for frame in TRACE.into_iter().cycle().take(240) {
                let mark = Instant::now();
                let budget = controller.permit(frame);
                paused += usize::from(budget == 0);
                windows += 1;
                for _ in 0..budget {
                    if copied == payload.len() {
                        break;
                    }
                    input.read_exact(&mut buffer).unwrap();
                    output.write_all(&buffer).unwrap();
                    copied += buffer.len();
                }
                let probe_start = Instant::now();
                File::open(&probe)
                    .unwrap()
                    .read_exact(&mut [0; 4096])
                    .unwrap();
                probe_micros.push(probe_start.elapsed().as_micros());
                if copied == payload.len() {
                    break;
                }
                thread::sleep(WINDOW.saturating_sub(mark.elapsed()));
            }
            output.sync_all().unwrap();
            let elapsed = start.elapsed();
            assert_eq!(copied, payload.len());
            assert_eq!(fs::read(&path).unwrap(), payload);
            probe_micros.sort_unstable();
            println!(
                "{trial:?}: {copied} useful bytes, {windows} windows, {paused} paused, {:.3} s including sync, {:.2} MiB/s, probe median {} us",
                elapsed.as_secs_f64(),
                copied as f64 / (1024.0 * 1024.0 * elapsed.as_secs_f64()),
                probe_micros[probe_micros.len() / 2]
            );
        }
    });
}
