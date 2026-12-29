//! One private directory per node, pre-created by the administrator on a local filesystem.
use crate::{Intent, Job, JobId, Phase, Receipt, RequestId};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

impl RequestId {
    /// Stable lookup without a second request index. Always compare the full intent too.
    pub fn job_id(&self) -> JobId {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&Sha256::digest(self.0.as_bytes())[..16]);
        JobId(bytes)
    }
}

impl JobId {
    pub fn hex(self) -> String {
        format!("{:032x}", u128::from_be_bytes(self.0))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    Queued,
    Existing,
    /// Manager response lost or rejected. Inspect the same ID, never resubmit.
    Unconfirmed,
}

pub trait Manager {
    fn queue(&self, id: JobId) -> io::Result<()>;
}

pub struct Supervisor {
    root: PathBuf,
    boot: [u8; 16],
}

fn invalid() -> io::Error {
    ErrorKind::InvalidData.into()
}

fn validate(intent: &Intent) -> io::Result<()> {
    #[cfg(test)]
    if let Some(plan) = &intent.manifest {
        plan.validate(intent)?;
    }
    let request = &intent.receipt.request;
    if request.0.trim().is_empty()
        || request.0.chars().any(char::is_control)
        || request.job_id() != intent.receipt.job
        || intent.source == intent.target
    {
        return Err(invalid());
    }
    Ok(())
}

impl Supervisor {
    /// Caller owns the trusted, stable parent and supplies the local boot identity.
    pub fn open(root: &Path, boot: [u8; 16]) -> io::Result<Self> {
        let meta = root.symlink_metadata()?;
        if !root.is_absolute() || !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(invalid());
        }
        Ok(Self {
            root: root.to_owned(),
            boot,
        })
    }

    pub fn boot_id(&self) -> [u8; 16] {
        self.boot
    }

    fn lock(&self) -> io::Result<File> {
        let dir = File::open(&self.root)?;
        dir.lock()?;
        // A previous writer may have renamed a synced file but failed to
        // sync its directory. Fence every observer (including duplicates and
        // workers) before trusting the visible namespace under this lock.
        dir.sync_all()?;
        Ok(dir)
    }

    // Lifetime lock independent of the short metadata transaction. Never wait for a worker.
    fn writer(&self) -> io::Result<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.root.join("writer.lock"))?;
        file.try_lock()?;
        Ok(file)
    }

    fn history(&self, id: JobId) -> PathBuf {
        self.root.join(format!("{}.json", id.hex()))
    }

    fn read(&self, path: &Path) -> io::Result<Option<Job>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let job: Job = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        validate(&job.intent)?;
        // Private snapshots are only written by publish, never interpreted positionally.
        if serde_json::to_vec(&job)? != bytes {
            return Err(invalid());
        }
        Ok(Some(job))
    }

    fn active(&self) -> io::Result<Option<Job>> {
        self.read(&self.root.join("active.json"))
    }

    fn archived(&self, id: JobId) -> io::Result<Option<Job>> {
        if let Some(job) = self.read(&self.history(id))? {
            if job.intent.receipt.job != id || !job.phase.terminal() {
                return Err(invalid());
            }
            return Ok(Some(job));
        }
        Ok(None)
    }

    fn lookup(&self, id: JobId) -> io::Result<Option<Job>> {
        match self.archived(id)? {
            None => Ok(self.active()?.filter(|j| j.intent.receipt.job == id)),
            archived => Ok(archived),
        }
    }

    // Only under the directory lock. A crash before archive leaves a complete terminal active file.
    fn publish(&self, dir: &File, job: &Job) -> io::Result<()> {
        let temp = self.root.join(".pending");
        let mut file = File::options()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&serde_json::to_vec(job)?)?;
        file.sync_all()?;
        fs::rename(temp, self.root.join("active.json"))?;
        dir.sync_all()?;
        if job.phase.terminal() {
            self.archive(dir, job)?
        }
        Ok(())
    }

    fn archive(&self, dir: &File, job: &Job) -> io::Result<()> {
        let dest = self.history(job.intent.receipt.job);
        if dest.try_exists()? {
            return Err(invalid());
        }
        fs::rename(self.root.join("active.json"), dest)?;
        dir.sync_all()
    }

    /// Accept an already-authorized operation. The durable reservation is the submission fence.
    pub fn start(&self, intent: Intent, manager: &impl Manager) -> io::Result<(Receipt, Launch)> {
        validate(&intent)?;
        let receipt = intent.receipt.clone();
        let dir = self.lock()?;
        let active = self.active()?;
        let previous = match active.as_ref() {
            Some(job) if job.intent.receipt.job == receipt.job => Some(job.clone()),
            _ => self.archived(receipt.job)?,
        };
        if let Some(mut previous) = previous {
            // Retries after reboot still refer to the original admission.
            previous.intent.boot_id = intent.boot_id;
            if previous.intent != intent {
                return Err(ErrorKind::AlreadyExists.into());
            }
            return Ok((receipt, Launch::Existing));
        }
        if intent.boot_id != self.boot {
            return Err(invalid());
        }
        if let Some(active) = active {
            if !active.phase.terminal() {
                return Err(ErrorKind::ResourceBusy.into());
            }
            self.archive(&dir, &active)?;
        }
        self.publish(
            &dir,
            &Job {
                intent,
                phase: Phase::Admitted,
                cancel_requested: false,
                #[cfg(test)]
                destination: None,
                #[cfg(test)]
                outcome: None,
            },
        )?;
        drop(dir);
        let launch = match manager.queue(receipt.job) {
            Ok(()) => Launch::Queued,
            Err(_) => Launch::Unconfirmed,
        };
        Ok((receipt, launch))
    }

    /// Export an existing admission through the installation's read-only audit directory.
    pub fn export_audit(&self, id: JobId, audit: &crate::audit::AuditDirectory) -> io::Result<()> {
        let _dir = self.lock()?;
        let job = self.lookup(id)?.ok_or(ErrorKind::NotFound)?;
        audit.publish(&job)
    }

    pub fn status(&self, id: JobId) -> io::Result<Job> {
        let _dir = self.lock()?;
        self.lookup(id)?.ok_or_else(|| ErrorKind::NotFound.into())
    }

    pub(crate) fn update(
        &self,
        id: JobId,
        change: impl FnOnce(&mut Job) -> io::Result<()>,
    ) -> io::Result<Job> {
        let dir = self.lock()?;
        let mut job = self.lookup(id)?.ok_or(ErrorKind::NotFound)?;
        if !job.phase.terminal() {
            change(&mut job)?;
            self.publish(&dir, &job)?;
        }
        Ok(job)
    }

    /// Cooperative, scoped to this receipt. Never signal a PID or a recycled unit.
    pub fn cancel(&self, id: JobId) -> io::Result<Job> {
        self.update(id, |job| {
            job.cancel_requested = true;
            if job.intent.boot_id != self.boot {
                job.phase = Phase::Uncertain;
            } else if job.phase == Phase::Admitted {
                job.phase = Phase::Cancelled
            }
            Ok(())
        })
    }

    /// Explicitly fence a missing worker. A late queue delivery cannot claim the job.
    pub fn reconcile(&self, id: JobId) -> io::Result<Job> {
        self.update(id, |job| {
            let _writer = self.writer()?;
            job.phase = match job.phase {
                Phase::Admitted | Phase::Inspecting if job.intent.boot_id == self.boot => {
                    if job.cancel_requested {
                        Phase::Cancelled
                    } else {
                        Phase::Failed
                    }
                }
                _ => Phase::Uncertain,
            };
            Ok(())
        })
    }

    pub fn simulate(&self, id: JobId) -> io::Result<Job> {
        self.simulate_with(id, || {})
    }

    fn simulate_with(&self, id: JobId, fixture: impl FnOnce()) -> io::Result<Job> {
        let (claimed, writer) = self.claim(id, |intent| {
            #[cfg(test)]
            if intent.manifest.is_some() {
                return Err(invalid());
            }
            let _ = intent;
            Ok(())
        })?;
        if claimed.phase.terminal() {
            return Ok(claimed);
        }
        fixture();
        self.update(id, |job| {
            if job.phase != Phase::Inspecting {
                return Err(invalid());
            }
            // Release custody under the record lock before exposing the terminal result.
            drop(writer);
            job.phase = if job.cancel_requested {
                Phase::Cancelled
            } else {
                Phase::Simulated
            };
            Ok(())
        })
    }

    pub(crate) fn claim(
        &self,
        id: JobId,
        check: impl FnOnce(&Intent) -> io::Result<()>,
    ) -> io::Result<(Job, Option<File>)> {
        let mut writer = None;
        let claimed = self.update(id, |job| {
            if job.phase != Phase::Admitted
                || job.intent.boot_id != self.boot
                || job.cancel_requested
            {
                return Err(invalid());
            }
            check(&job.intent)?;
            writer = Some(self.writer()?);
            job.phase = Phase::Inspecting;
            Ok(())
        })?;
        Ok((claimed, writer))
    }
}

impl Phase {
    pub(crate) fn terminal(self) -> bool {
        #[cfg(test)]
        if matches!(
            self,
            Self::LabCopied | Self::LabPublished | Self::LabImageClosed | Self::LabMediaClosed
        ) {
            return true;
        }
        matches!(
            self,
            Self::Simulated | Self::Closed | Self::Failed | Self::Cancelled
        )
    }
}

#[cfg(test)]
mod tests;
