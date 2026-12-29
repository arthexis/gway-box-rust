//! Fixed administrative handoff. No shell, caller-supplied command, or media access.
use crate::{
    Intent, JobId, Receipt,
    supervisor::{Launch, Manager, Supervisor},
};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Command, Stdio},
};

const STATE: &str = "/var/lib/gway-box-rust/simulation";
const WORKER: &str = "/usr/libexec/gway-box";

pub fn local() -> io::Result<Supervisor> {
    let root = Path::new(STATE);
    if root.symlink_metadata()?.uid() != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let boot = u128::from_str_radix(&boot.trim().replace('-', ""), 16)
        .map_err(|_| io::ErrorKind::InvalidData)?
        .to_be_bytes();
    Supervisor::open(root, boot)
}

/// Called only by the existing administrative handler after Remote admission.
pub fn launch(mut intent: Intent) -> io::Result<(Receipt, Launch)> {
    let supervisor = local()?;
    intent.boot_id = supervisor.boot_id();
    supervisor.start(intent, &Systemd)
}

struct Systemd;

pub(crate) fn transient(id: JobId) -> Command {
    let hex = id.hex();
    // Limit the manager client only. The service belongs to the system manager.
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "--kill-after=1s",
            "5s",
            "/usr/bin/systemd-run",
            "--system",
            "--quiet",
            "--no-ask-password",
            "--no-block",
            "--collect",
            "--service-type=exec",
            "--slice=system.slice",
            "--property=Restart=no",
            "--property=KillMode=control-group",
        ])
        .arg(format!("--unit=gway-box-sim-{hex}.service"));
    cmd
}

fn submission(id: JobId) -> Command {
    let mut cmd = transient(id);
    cmd.args(["--", WORKER, "simulate-worker", &id.hex()]);
    cmd
}

impl Manager for Systemd {
    fn queue(&self, id: JobId) -> io::Result<()> {
        if submission(id).status()?.success() {
            Ok(())
        } else {
            Err(io::Error::other("unconfirmed transient unit"))
        }
    }
}

#[cfg(test)]
#[test]
fn only_the_short_submission_has_a_timeout() {
    let cmd = submission(JobId([0xab; 16]));
    let args: Vec<_> = cmd.get_args().map(|x| x.to_str().unwrap()).collect();
    for flag in [
        "--system",
        "--collect",
        "--slice=system.slice",
        "--no-block",
        "--property=Restart=no",
    ] {
        assert!(args.contains(&flag));
    }
    assert!(
        !args
            .iter()
            .any(|s| matches!(*s, "--scope" | "--wait" | "--pipe"))
    );
    assert!(args.ends_with(&["--", WORKER, "simulate-worker", &"ab".repeat(16)]));
}
