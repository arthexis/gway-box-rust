//! Real kernel operations for two tmpfs mounts in a private test namespace.
mod loop_image;
use super::*;
use rustix::{
    fs::syncfs,
    mount::{MountFlags, UnmountFlags, mount, unmount},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

struct LinuxFixture {
    paths: [PathBuf; 2],
    devices: [u64; 2],
    parent: (u64, u64),
    namespace: u64,
    backing: Option<loop_image::Backing>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl LinuxFixture {
    fn new(dir: &Path) -> io::Result<Self> {
        let paths = [dir.join("firmware"), dir.join("root")];
        for path in &paths {
            fs::create_dir(path)?;
            mount(
                "tmpfs",
                path,
                "tmpfs",
                MountFlags::NODEV | MountFlags::NOSUID | MountFlags::NOEXEC,
                c"size=1m",
            )?;
        }
        Self::from_mounts(paths, None)
    }

    fn from_mounts(paths: [PathBuf; 2], backing: Option<loop_image::Backing>) -> io::Result<Self> {
        let parent = paths[0].parent().ok_or_else(invalid)?.metadata()?;
        Ok(Self {
            devices: [paths[0].metadata()?.dev(), paths[1].metadata()?.dev()],
            paths,
            parent: (parent.dev(), parent.ino()),
            namespace: fs::metadata("/proc/self/ns/mnt")?.ino(),
            backing,
        })
    }

    fn bound(&mut self, target: &Target, volume: Volume) -> io::Result<&Path> {
        let state = self.observe()?;
        if state.medium != target.medium
            || state.attachment != target.attachment
            || state.mounts[volume.index()] != Some(target.mounts[volume.index()])
            || state.other_use
        {
            return Err(invalid());
        }
        Ok(&self.paths[volume.index()])
    }
}

impl Adapter for LinuxFixture {
    fn observe(&mut self) -> io::Result<Observed> {
        let namespace = fs::metadata("/proc/self/ns/mnt")?.ino();
        let parent = self.paths[0]
            .parent()
            .ok_or_else(invalid)?
            .symlink_metadata()?;
        if namespace != self.namespace || (parent.dev(), parent.ino()) != self.parent {
            return Err(invalid());
        }
        let mut mounts = [None; 2];
        let mut other_use = false;
        let keys = self
            .devices
            .map(|dev| format!("{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev)));
        for line in fs::read_to_string("/proc/self/mountinfo")?.lines() {
            let mut fields = line.split_ascii_whitespace();
            let id: u64 = fields
                .next()
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            let dev = fields.nth(1).ok_or_else(invalid)?;
            let path = fields.nth(1).ok_or_else(invalid)?;
            for index in 0..2 {
                if self.paths[index].as_os_str() == path {
                    if dev != keys[index] || mounts[index].replace(Mount(id)).is_some() {
                        return Err(invalid());
                    }
                } else if dev == keys[index] {
                    other_use = true;
                }
            }
        }
        let (medium, attachment) = match &self.backing {
            Some(backing) => backing.observe()?,
            None => (
                MediaFingerprint(
                    Sha256::digest(serde_json::to_vec(&(self.parent, self.devices))?).into(),
                ),
                namespace,
            ),
        };
        Ok(Observed {
            medium,
            attachment,
            mounts,
            other_use,
        })
    }

    fn sync(&mut self, target: &Target, volume: Volume) -> io::Result<()> {
        let file = File::open(self.bound(target, volume)?)?;
        if file.metadata()?.dev() != self.devices[volume.index()] {
            return Err(invalid());
        }
        Ok(syncfs(file)?)
    }

    fn unmount(&mut self, target: &Target, volume: Volume) -> io::Result<()> {
        Ok(unmount(self.bound(target, volume)?, UnmountFlags::empty())?)
    }
}

#[test]
#[ignore = "requires a dedicated private Linux mount namespace"]
fn kernel_sync_and_unmount() {
    assert_ne!(
        fs::metadata("/proc/self/ns/mnt").unwrap().ino(),
        std::env::var("BOX_TEST_PARENT_MNT")
            .unwrap()
            .parse::<u64>()
            .unwrap()
    );
    for busy in [false, true] {
        crate::copy_lab::tests::fixture(|src, _| {
            let mut adapter = LinuxFixture::new(src).unwrap();
            let initial = adapter.observe().unwrap();
            let target = Target {
                medium: initial.medium,
                attachment: initial.attachment,
                mounts: initial.mounts.map(Option::unwrap),
            };
            let file = adapter.paths[0].join("payload");
            fs::write(&file, b"synthetic").unwrap();
            let held = busy.then(|| File::open(&file).unwrap());
            let dir = src.parent().unwrap();
            let (s, intent) = supervised::admit(dir, &target);
            let id = intent.receipt.job;
            let job = supervised::execute(&s, id, &target, &mut adapter).unwrap();
            if busy {
                assert_eq!(job.phase, crate::Phase::Failed);
                assert_eq!(
                    job.outcome,
                    Some(crate::copy_lab::Outcome::MediaCloseFailed(
                        Stage::Unmount(Volume::Firmware),
                        Some(16)
                    ))
                );
                drop(held);
                // Test teardown only, after the failed receipt is fenced.
                for path in &adapter.paths {
                    unmount(path, UnmountFlags::empty()).unwrap();
                }
            } else {
                assert_eq!(job.phase, crate::Phase::LabMediaClosed);
                assert_eq!(adapter.observe().unwrap().mounts, [None, None]);
            }
            assert_eq!(s.status(id).unwrap(), job);
        });
    }
}
