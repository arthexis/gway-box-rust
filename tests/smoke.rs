use gway_box::{
    DeviceId, Intent, Job, JobId, MediaFingerprint, Phase, Receipt, Recovery, RequestId,
};
use std::process::Command;

#[test]
fn cli_is_inert() {
    let run = |arg| {
        Command::new(env!("CARGO_BIN_EXE_gway-box"))
            .arg(arg)
            .output()
            .unwrap()
    };
    assert!(run("--help").status.success());
    assert!(run("--version").status.success());
    for command in ["start", "status", "cancel", "backup"] {
        assert_eq!(run(command).status.code(), Some(2));
    }
}

#[test]
fn loss_does_not_replay_writes() {
    let boot = [1; 16];
    let mut job = Job {
        intent: Intent {
            receipt: Receipt {
                request: RequestId("synthetic".into()),
                job: JobId([2; 16]),
            },
            device: DeviceId("fixture".into()),
            profile_revision: 1,
            plan_digest: [3; 32],
            source: MediaFingerprint([4; 32]),
            target: MediaFingerprint([5; 32]),
            boot_id: boot,
        },
        phase: Phase::Inspecting,
        cancel_requested: false,
    };
    assert_eq!(job.after_worker_loss(boot), Recovery::RecheckReadOnly);
    assert_eq!(job.after_worker_loss([0; 16]), Recovery::Reconcile);
    job.cancel_requested = true;
    assert_eq!(job.after_worker_loss(boot), Recovery::Reconcile);
    job.cancel_requested = false;
    for phase in [
        Phase::Preparing,
        Phase::Copying,
        Phase::Closing,
        Phase::Uncertain,
    ] {
        job.phase = phase;
        assert_eq!(job.after_worker_loss(boot), Recovery::Reconcile);
    }
    job.phase = Phase::Closed;
    assert_eq!(job.after_worker_loss([0; 16]), Recovery::ReturnResult);
}
