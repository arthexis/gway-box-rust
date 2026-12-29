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
        manifest: None,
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

#[test]
fn cancelled_before_ack_fences_late_delivery_even_after_next_admission() {
    fixture(|s| {
        let (receipt, launch) = s
            .start(intent("one"), &|id| {
                let peer = Supervisor::open(&s.root, BOOT)?;
                assert_eq!(peer.cancel(id)?.phase, Phase::Cancelled);
                peer.start(intent("two"), &|_| Ok(()))?;
                Ok(())
            })
            .unwrap();
        assert_eq!(launch, Launch::Queued);
        let old = s.simulate_with(receipt.job, || panic!()).unwrap();
        assert_eq!(old.phase, Phase::Cancelled);
        let next = intent("two");
        assert_eq!(s.status(next.receipt.job).unwrap().intent, next);
    });
}

#[test]
fn retry_after_reboot_checks_the_whole_archived_intent_except_boot() {
    fixture(|s| {
        let original = intent("one");
        let id = s.start(original.clone(), &|_| Ok(())).unwrap().0.job;
        let result = s.simulate(id).unwrap();
        let peer = Supervisor::open(&s.root, [8; 16]).unwrap();
        let mut retry = original;
        retry.boot_id = peer.boot_id();
        assert_eq!(
            peer.start(retry.clone(), &|_| panic!()).unwrap().1,
            Launch::Existing
        );
        for field in 0..5 {
            let mut changed = retry.clone();
            match field {
                0 => changed.device = DeviceId::try_from("other".to_string()).unwrap(),
                1 => changed.profile_revision += 1,
                2 => changed.plan_digest[0] ^= 1,
                3 => changed.source.0[0] ^= 1,
                _ => changed.target.0[0] ^= 1,
            }
            assert_eq!(
                peer.start(changed, &|_| panic!()).unwrap_err().kind(),
                ErrorKind::AlreadyExists
            );
        }
        assert_eq!(peer.status(id).unwrap(), result);
    });
}

#[test]
fn terminal_active_survives_interrupted_archive_and_stale_pending_file() {
    fixture(|s| {
        let original = intent("one");
        let id = s.start(original.clone(), &|_| Ok(())).unwrap().0.job;
        let terminal = s.cancel(id).unwrap();
        // Recreate the on-disk boundary after committing active but before archival.
        fs::rename(s.history(id), s.root.join("active.json")).unwrap();
        File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(s.root.join(".pending"))
            .unwrap()
            .write_all(b"{")
            .unwrap();
        let peer = Supervisor::open(&s.root, BOOT).unwrap();
        assert_eq!(
            peer.start(original, &|_| panic!()).unwrap().1,
            Launch::Existing
        );
        let (new, _) = peer.start(intent("two"), &|_| Ok(())).unwrap();
        assert_eq!(peer.archived(id).unwrap(), Some(terminal));
        assert_eq!(peer.status(new.job).unwrap().phase, Phase::Admitted);
        for path in [s.history(id), s.root.join("active.json")] {
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
        }
    });
}

#[test]
fn separate_process_cannot_claim_or_reconcile_a_live_worker() {
    const CHILD: &str = "BOX_TEST_LIVE_WORKER_DIRECTORY";
    let id = intent("one").receipt.job;
    if let Some(path) = std::env::var_os(CHILD) {
        let peer = Supervisor::open(Path::new(&path), BOOT).unwrap();
        assert_eq!(peer.status(id).unwrap().phase, Phase::Inspecting);
        assert!(peer.reconcile(id).is_err());
        assert!(peer.simulate(id).is_err());
        assert!(peer.cancel(id).unwrap().cancel_requested);
        return;
    }
    fixture(|s| {
        s.start(intent("one"), &|_| Ok(())).unwrap();
        let result = s.simulate_with(id, || {
            let exit = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "supervisor::tests::separate_process_cannot_claim_or_reconcile_a_live_worker"])
                .env(CHILD, &s.root)
                .status().unwrap();
            assert!(exit.success());
        }).unwrap();
        assert_eq!(result.phase, Phase::Cancelled);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn visible_rename_needs_a_successful_directory_barrier() {
    use std::process::Command;
    const CASE: &str = "BOX_DIRECTORY_FAULT_CASE";
    let request = intent("sync");
    let id = request.receipt.job;
    if let Ok(case) = std::env::var(CASE) {
        let root = std::env::current_dir().unwrap();
        let s = Supervisor::open(&root, BOOT).unwrap();
        let calls = std::cell::Cell::new(0);
        let manager = |_| {
            calls.set(calls.get() + 1);
            Ok(())
        };
        let admission = s.start(request.clone(), &manager);
        let error = match case.as_str() {
            "admit" => admission.unwrap_err(),
            _ => {
                admission.unwrap();
                match case.as_str() {
                    "cancel" | "archive" => s.cancel(id),
                    "claim" | "finish" => s.simulate(id),
                    "reconcile" => s.reconcile(id),
                    _ => unreachable!(),
                }
                .unwrap_err()
            }
        };
        assert_eq!(error.raw_os_error(), Some(5));
        // The rename really happened. No public operation may trust it yet.
        let visible = if case == "archive" {
            s.history(id)
        } else {
            root.join("active.json")
        };
        assert!(visible.exists());
        let reopened = Supervisor::open(&root, BOOT).unwrap();
        for err in [
            reopened.status(id).unwrap_err(),
            reopened.start(request, &manager).unwrap_err(),
            reopened.start(intent("different"), &manager).unwrap_err(),
            reopened.cancel(id).unwrap_err(),
            reopened.simulate(id).unwrap_err(),
            reopened.reconcile(id).unwrap_err(),
        ] {
            assert_eq!(err.raw_os_error(), Some(5));
        }
        assert_eq!(calls.get(), usize::from(case != "admit"));
        return;
    }
    fixture(|build| {
        let shim = build.root.join("fault.so");
        assert!(
            Command::new("cc")
                .args([
                    "-shared",
                    "-fPIC",
                    "-Wall",
                    "-Werror",
                    "src/supervisor/fsync_fault.c",
                    "-o"
                ])
                .arg(&shim)
                .status()
                .unwrap()
                .success()
        );
        for (case, file, dir, expected) in [
            ("admit", 1, 1, Phase::Admitted),
            ("cancel", 2, 1, Phase::Cancelled),
            ("archive", 2, 2, Phase::Cancelled),
            ("claim", 2, 1, Phase::Inspecting),
            ("finish", 3, 1, Phase::Simulated),
            ("reconcile", 2, 1, Phase::Failed),
        ] {
            fixture(|s| {
                let output = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "supervisor::tests::visible_rename_needs_a_successful_directory_barrier",
                    ])
                    .current_dir(&s.root)
                    .env(CASE, case)
                    .env("LD_PRELOAD", &shim)
                    .env("BOX_FILE_NUMBER", file.to_string())
                    .env("BOX_DIR_NUMBER", dir.to_string())
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{case}: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
                // The parent has no fault injection. Confirmation never requeues the job.
                assert_eq!(s.status(id).unwrap().phase, expected);
                assert_eq!(
                    s.start(request.clone(), &|_| panic!()).unwrap().1,
                    Launch::Existing
                );
                if !expected.terminal() {
                    assert_eq!(
                        s.start(intent("different"), &|_| panic!())
                            .unwrap_err()
                            .kind(),
                        ErrorKind::ResourceBusy
                    );
                    assert_eq!(s.reconcile(id).unwrap().phase, Phase::Failed);
                }
            })
        }
    });
}

mod systemd_lab;

#[test]
#[ignore = "requires root and fixture identities on disposable Linux CI"]
fn audit_operating_group() {
    use crate::audit::{AuditDirectory, AuditPlan};
    use std::{env, os::unix::fs::symlink, process::Command};

    let variable = |name| env::var(name).unwrap().parse::<u32>().unwrap();
    let reader = variable("BOX_TEST_READER_UID");
    let group = variable("BOX_TEST_READER_GID");
    let outsider = variable("BOX_TEST_OUTSIDER_UID");
    let outside_group = variable("BOX_TEST_OUTSIDER_GID");
    assert!(reader != 0 && outsider != 0 && reader != outsider);
    assert!(group != 0 && outside_group != 0 && group != outside_group);

    let parent = PathBuf::from(env::var_os("BOX_TEST_AUDIT_PARENT").unwrap());
    let state = parent.join("state");
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let reports = parent.join("reports");
    fs::create_dir(&reports).unwrap();
    rustix::fs::chown(&reports, None, Some(rustix::fs::Gid::from_raw(group))).unwrap();
    fs::set_permissions(&reports, fs::Permissions::from_mode(0o2750)).unwrap();

    let supervisor = Supervisor::open(&state, BOOT).unwrap();
    let intent = intent("audit-fixture");
    let id = intent.receipt.job;
    let audit = AuditDirectory::open(&reports).unwrap();
    supervisor.start(intent.clone(), &|_| Ok(())).unwrap();
    supervisor.export_audit(id, &audit).unwrap();
    let report = reports.join(format!("{}.json", id.hex()));
    let read_as = |uid: u32, gid: u32, command: &str| {
        Command::new("/usr/bin/setpriv")
            .args([
                "--reuid",
                &uid.to_string(),
                "--regid",
                &gid.to_string(),
                "--clear-groups",
            ])
            .arg(command)
            .arg(&report)
            .output()
            .unwrap()
    };
    let allowed = read_as(reader, group, "/usr/bin/cat");
    assert!(allowed.status.success(), "{:?}", allowed.stderr);
    let first = AuditPlan::decode(&allowed.stdout, id).unwrap();
    assert_eq!(first.plan_digest, intent.plan_digest);
    assert_eq!(first.phase, Phase::Admitted);
    assert!(
        !read_as(outsider, outside_group, "/usr/bin/cat")
            .status
            .success()
    );
    assert!(!read_as(reader, group, "/usr/bin/touch").status.success());
    let write_as_reader = |target: &Path| {
        Command::new("/usr/bin/setpriv")
            .args([
                "--reuid",
                &reader.to_string(),
                "--regid",
                &group.to_string(),
                "--clear-groups",
                "/usr/bin/tee",
            ])
            .arg(target)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    assert!(!write_as_reader(&report).status.success());
    let unexpected = reports.join("reader-created.json");
    assert!(!write_as_reader(&unexpected).status.success());
    assert!(!unexpected.exists());
    assert_eq!(fs::read(&report).unwrap(), allowed.stdout);
    let attempt = Command::new("/usr/bin/setpriv")
        .args([
            "--reuid",
            &reader.to_string(),
            "--regid",
            &group.to_string(),
            "--clear-groups",
            "/usr/bin/rm",
        ])
        .arg(&report)
        .output()
        .unwrap();
    assert!(!attempt.status.success());

    supervisor.simulate(id).unwrap();
    supervisor.export_audit(id, &audit).unwrap();
    let final_bytes = fs::read(&report).unwrap();
    assert_eq!(
        AuditPlan::decode(&final_bytes, id).unwrap().phase,
        Phase::Simulated
    );
    let alias = reports.join("extra-link.json");
    fs::hard_link(&report, &alias).unwrap();
    assert!(supervisor.export_audit(id, &audit).is_err());
    assert_eq!(fs::read(&alias).unwrap(), final_bytes);
    fs::remove_file(&alias).unwrap();
    let saved = reports.join("saved.json");
    fs::rename(&report, &saved).unwrap();
    symlink(&saved, &report).unwrap();
    assert!(supervisor.export_audit(id, &audit).is_err());
    assert_eq!(fs::read(&saved).unwrap(), final_bytes);
    fs::remove_file(&report).unwrap();

    let displaced = parent.join("displaced");
    fs::rename(&reports, &displaced).unwrap();
    symlink(&displaced, &reports).unwrap();
    assert!(AuditDirectory::open(&reports).is_err());
    assert!(supervisor.export_audit(id, &audit).is_err());
    assert!(!displaced.join(format!("{}.json", id.hex())).exists());
}
