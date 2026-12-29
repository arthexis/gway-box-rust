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
            device: DeviceId::try_from("fixture".to_owned()).unwrap(),
            profile_revision: 1,
            plan_digest: [3; 32],
            source: MediaFingerprint([4; 32]),
            target: MediaFingerprint([5; 32]),
            boot_id: boot,
        },
        phase: Phase::Inspecting,
        cancel_requested: false,
    };
    use Recovery::{RecheckReadOnly, Reconcile, ReturnResult};
    let cases = [
        (Phase::Admitted, RecheckReadOnly, Reconcile),
        (Phase::Inspecting, RecheckReadOnly, Reconcile),
        (Phase::Preparing, Reconcile, Reconcile),
        (Phase::Copying, Reconcile, Reconcile),
        (Phase::Closing, Reconcile, Reconcile),
        (Phase::Uncertain, Reconcile, Reconcile),
        (Phase::Closed, ReturnResult, ReturnResult),
        (Phase::Simulated, ReturnResult, ReturnResult),
        (Phase::Failed, ReturnResult, ReturnResult),
        (Phase::Cancelled, ReturnResult, ReturnResult),
    ];
    for (phase, normal, interrupted) in cases {
        job.phase = phase;
        for (current, cancel, expected) in [
            (boot, false, normal),
            (boot, true, interrupted),
            ([0; 16], false, interrupted),
            ([0; 16], true, interrupted),
        ] {
            job.cancel_requested = cancel;
            assert_eq!(
                job.after_worker_loss(current),
                expected,
                "{phase:?}, same boot = {}, cancel = {cancel}",
                current == boot
            );
        }
    }
}

#[test]
fn cli_rejects_extra_arguments_without_echoing_them() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gway-box"))
            .args(args)
            .output()
            .unwrap()
    };
    assert_eq!(run(&["-h"]).stdout, run(&["--help"]).stdout);
    let marker = "private-fixture";
    for args in [
        &[][..],
        &[marker],
        &["--help", marker],
        &["--version", marker],
        &["worker", marker],
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(marker));
    }
}

#[cfg(unix)]
#[test]
fn cli_rejects_non_utf8_without_panicking() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let output = Command::new(env!("CARGO_BIN_EXE_gway-box"))
        .arg(OsStr::from_bytes(b"--help\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn pressure_cli_observes_a_real_window_without_implicit_devices() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gway-box"))
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["pressure-sample", "--window-ms", "20", "--psi"]);
    assert!(output.status.success(), "{:?}", output.stderr);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(value["window_ms"].as_f64().unwrap() >= 20.0);
    assert_eq!(value["io_psi_requested"], true);
    assert!(value["source"].is_null() && value["destination"].is_null());
    assert!(!value["logical_cpus"].as_array().unwrap().is_empty());
    assert_eq!(value["comparisons"][0]["limits"]["iowait_pct"], 50);
    assert_eq!(value["comparisons"][2]["limits"]["iowait_pct"], 75);
    let invalid = run(&["pressure-sample", "--source", "/dev/null"]);
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
}
