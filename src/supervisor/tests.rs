use super::*;
use crate::{DeviceId, MediaFingerprint};
use std::{
    os::unix::fs::DirBuilderExt,
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

const BOOT: [u8; 16] = [1; 16];

fn intent(name: &str) -> Intent {
    let request = RequestId(name.into());
    Intent {
        receipt: Receipt {
            job: request.job_id(),
            request,
        },
        device: DeviceId::try_from("fixture".to_string()).unwrap(),
        profile_revision: 3,
        plan_digest: [2; 32],
        source: MediaFingerprint([3; 32]),
        target: MediaFingerprint([4; 32]),
        boot_id: BOOT,
    }
}

fn fixture(test: impl FnOnce(&Supervisor)) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "box-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    test(&Supervisor::open(&path, BOOT).unwrap());
    fs::remove_dir_all(path).unwrap();
}

impl<F: Fn(JobId) -> io::Result<()>> Manager for F {
    fn queue(&self, id: JobId) -> io::Result<()> {
        self(id)
    }
}

#[test]
fn simultaneous_duplicate_submissions_queue_once_after_reservation() {
    fixture(|s| {
        let start = Barrier::new(8);
        let count = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let other = Supervisor::open(&s.root, BOOT).unwrap();
                    start.wait();
                    other
                        .start(intent("one"), &|id| {
                            assert_eq!(s.status(id)?.phase, Phase::Admitted);
                            count.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .unwrap();
                });
            }
        });
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let mut changed = intent("one");
        changed.profile_revision += 1;
        assert_eq!(
            s.start(changed, &|_| panic!()).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(
            s.start(intent("two"), &|_| panic!()).unwrap_err().kind(),
            ErrorKind::ResourceBusy
        );
    });
}

#[test]
fn lost_reply_and_late_delivery_do_not_override_history() {
    fixture(|s| {
        let (r, outcome) = s
            .start(intent("one"), &|id| {
                assert_eq!(s.simulate(id)?.phase, Phase::Simulated);
                Err(ErrorKind::TimedOut.into())
            })
            .unwrap();
        assert_eq!(outcome, Launch::Unconfirmed);
        let old = s.status(r.job).unwrap();
        let (new, _) = s.start(intent("two"), &|_| Ok(())).unwrap();
        assert_eq!(
            s.start(intent("one"), &|_| panic!()).unwrap(),
            (r.clone(), Launch::Existing)
        );
        assert_eq!(s.cancel(r.job).unwrap(), old);
        assert_eq!(s.simulate_with(r.job, || panic!()).unwrap(), old);
        assert_eq!(s.status(new.job).unwrap().phase, Phase::Admitted);
        assert_eq!(s.cancel(new.job).unwrap().phase, Phase::Cancelled);
        assert_eq!(
            s.simulate_with(new.job, || panic!()).unwrap().phase,
            Phase::Cancelled
        );
    })
}

#[test]
fn cancellation_does_not_wait_for_worker_or_steal_its_lock() {
    fixture(|s| {
        let id = s.start(intent("one"), &|_| Ok(())).unwrap().0.job;
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                s.simulate_with(id, || {
                    barrier.wait();
                    barrier.wait();
                })
                .unwrap()
            });
            barrier.wait();
            let phase = s.status(id).unwrap().phase;
            let blocked = s.reconcile(id).is_err() && s.simulate(id).is_err();
            let cancel = s.cancel(id).unwrap();
            barrier.wait();
            assert_eq!(phase, Phase::Inspecting);
            assert!(blocked && cancel.cancel_requested);
            assert_eq!(worker.join().unwrap().phase, Phase::Cancelled);
        });
    });
}

#[test]
fn process_exit_leaves_a_fenced_job() {
    const CHILD: &str = "BOX_TEST_CHILD_DIRECTORY";
    let original = intent("one");
    let id = original.receipt.job;
    if let Some(path) = std::env::var_os(CHILD) {
        let s = Supervisor::open(Path::new(&path), BOOT).unwrap();
        s.simulate_with(id, || std::process::exit(41)).unwrap();
        panic!("fixture did not run")
    }
    fixture(|s| {
        s.start(original.clone(), &|_| Ok(())).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "supervisor::tests::process_exit_leaves_a_fenced_job",
            ])
            .env(CHILD, &s.root)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(41));
        assert_eq!(s.status(id).unwrap().phase, Phase::Inspecting);
        assert!(s.simulate(id).is_err());
        assert_eq!(s.reconcile(id).unwrap().phase, Phase::Failed);
        assert_eq!(
            s.start(original, &|_| panic!()).unwrap().1,
            Launch::Existing
        );
    })
}

#[test]
fn reboot_or_possible_write_requires_manual_reconciliation() {
    for phase in [
        Phase::Admitted,
        Phase::Preparing,
        Phase::Copying,
        Phase::Closing,
    ] {
        fixture(|s| {
            let id = s
                .start(intent("one"), &|_| Err(ErrorKind::TimedOut.into()))
                .unwrap()
                .0
                .job;
            s.update(id, |job| {
                job.phase = phase;
                Ok(())
            })
            .unwrap();
            let boot = if phase == Phase::Admitted {
                [7; 16]
            } else {
                BOOT
            };
            let other = Supervisor::open(&s.root, boot).unwrap();
            assert!(other.simulate(id).is_err());
            assert_eq!(other.reconcile(id).unwrap().phase, Phase::Uncertain);
            assert_eq!(other.cancel(id).unwrap().phase, Phase::Uncertain);
            let mut second = intent("two");
            second.boot_id = boot;
            assert!(other.start(second, &|_| panic!()).is_err());
        });
    }
}

#[test]
fn malformed_state_or_failed_publication_never_submits() {
    fixture(|s| {
        fs::create_dir(s.root.join(".pending")).unwrap();
        assert!(s.start(intent("one"), &|_| panic!()).is_err());
        fs::write(s.root.join("active.json"), b"{").unwrap();
        assert_eq!(
            s.start(intent("one"), &|_| panic!()).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    });
}
