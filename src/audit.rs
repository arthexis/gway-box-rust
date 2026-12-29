//! Read-only operational projection of an existing supervisor record.
use crate::{DeviceId, Job, JobId, MediaFingerprint, Phase};
use rustix::{
    fs::{self, AtFlags, Mode, OFlags},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditPlan {
    pub job: JobId,
    pub device: DeviceId,
    pub profile_revision: u64,
    pub plan_digest: [u8; 32],
    pub source: MediaFingerprint,
    pub target: MediaFingerprint,
    pub phase: Phase,
    pub cancel_requested: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    plan: AuditPlan,
    digest: [u8; 32],
}

fn digest(plan: &AuditPlan) -> io::Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(plan)?).into())
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl AuditPlan {
    /// Verify the report content and correlation before using it.
    pub fn decode(bytes: &[u8], job: JobId) -> io::Result<Self> {
        let report: Report = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if report.plan.job != job
            || digest(&report.plan)? != report.digest
            || serde_json::to_vec(&report)? != bytes
        {
            return Err(invalid());
        }
        Ok(report.plan)
    }
}

pub struct AuditDirectory {
    path: PathBuf,
    directory: File,
    group: u32,
}

fn no_acl(file: &File, name: &str) -> io::Result<()> {
    match fs::fgetxattr_query(file, name) {
        Err(Errno::NODATA | Errno::NOTSUP) => Ok(()),
        Ok(_) => Err(invalid()),
        Err(error) => Err(error.into()),
    }
}

impl AuditDirectory {
    /// Installation supplies a root-owned, 2750 directory with the
    /// already-authorized operating group. The report writer uses that GID.
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut parts = path.components();
        if parts.next() != Some(Component::RootDir) {
            return Err(invalid());
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut directory = File::from(fs::open("/", flags, Mode::empty())?);
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(invalid());
            };
            directory = File::from(fs::openat(&directory, name, flags, Mode::empty())?);
            let meta = directory.metadata()?;
            if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(invalid());
            }
        }
        let meta = directory.metadata()?;
        if meta.gid() == 0 || meta.mode() & 0o7777 != 0o2750 {
            return Err(invalid());
        }
        no_acl(&directory, "system.posix_acl_access")?;
        no_acl(&directory, "system.posix_acl_default")?;
        Ok(Self {
            path: path.into(),
            directory,
            group: meta.gid(),
        })
    }

    pub(crate) fn publish(&self, job: &Job) -> io::Result<()> {
        let plan = AuditPlan {
            job: job.intent.receipt.job,
            device: job.intent.device.clone(),
            profile_revision: job.intent.profile_revision,
            plan_digest: job.intent.plan_digest,
            source: job.intent.source,
            target: job.intent.target,
            phase: job.phase,
            cancel_requested: job.cancel_requested,
        };
        let bytes = serde_json::to_vec(&Report {
            digest: digest(&plan)?,
            plan,
        })?;
        let name = format!("{}.json", job.intent.receipt.job.hex());
        let dir = &self.directory;

        // Refuse special files and links at the published name.
        match fs::openat(
            dir,
            name.as_str(),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => self.check_file(&File::from(fd))?,
            Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (temp, mut file) = loop {
            let temp = format!(
                ".pending-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            match fs::openat(
                dir,
                temp.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => break (temp, File::from(fd)),
                Err(Errno::EXIST) => continue,
                Err(error) => return Err(error.into()),
            }
        };
        let result = (|| {
            file.write_all(&bytes)?;
            fs::fchmod(&file, Mode::RUSR | Mode::WUSR | Mode::RGRP)?;
            self.check_file(&file)?;
            no_acl(&file, "system.posix_acl_access")?;
            file.sync_all()?;
            let current = Self::open(&self.path)?;
            let (old, new) = (dir.metadata()?, current.directory.metadata()?);
            if (old.dev(), old.ino(), self.group) != (new.dev(), new.ino(), current.group) {
                return Err(invalid());
            }
            fs::renameat(dir, temp.as_str(), dir, name.as_str())?;
            dir.sync_all()
        })();
        if result.is_err() {
            let _ = fs::unlinkat(dir, temp.as_str(), AtFlags::empty());
        }
        result
    }

    fn check_file(&self, file: &File) -> io::Result<()> {
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != 0
            || meta.gid() != self.group
            || meta.mode() & 0o7777 != 0o640
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_digest_binds_plan_and_job() {
        let plan = AuditPlan {
            job: JobId([1; 16]),
            device: DeviceId::try_from("fixture".to_owned()).unwrap(),
            profile_revision: 7,
            plan_digest: [3; 32],
            source: MediaFingerprint([4; 32]),
            target: MediaFingerprint([5; 32]),
            phase: Phase::Admitted,
            cancel_requested: false,
        };
        let id = plan.job;
        let mut report = Report {
            digest: digest(&plan).unwrap(),
            plan,
        };
        let bytes = serde_json::to_vec(&report).unwrap();
        assert_eq!(AuditPlan::decode(&bytes, id).unwrap(), report.plan);
        assert!(AuditPlan::decode(&bytes, JobId([2; 16])).is_err());
        report.plan.profile_revision += 1;
        assert!(AuditPlan::decode(&serde_json::to_vec(&report).unwrap(), id).is_err());
    }
}
