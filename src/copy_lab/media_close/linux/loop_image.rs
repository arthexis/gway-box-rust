//! Block-backed counterpart of the private tmpfs fixture.
use super::*;
use crate::{Phase, copy_lab::Outcome, supervisor::Supervisor};
use std::{env, os::unix::fs::FileTypeExt};

pub(super) struct Backing {
    image: PathBuf,
    node: PathBuf,
    sysfs: PathBuf,
    device: u64,
}

impl Backing {
    fn new(image: PathBuf, name: &str) -> io::Result<Self> {
        if !name.strip_prefix("loop").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            return Err(invalid());
        }
        let node = Path::new("/dev").join(name);
        let sysfs = Path::new("/sys/devices/virtual/block").join(name);
        let meta = node.symlink_metadata()?;
        if !meta.file_type().is_block_device() || meta.rdev() != device_number(&sysfs)? {
            return Err(invalid());
        }
        let backing = Self {
            image,
            node,
            sysfs,
            device: meta.rdev(),
        };
        backing.observe()?;
        Ok(backing)
    }

    pub(super) fn observe(&self) -> io::Result<(MediaFingerprint, u64)> {
        let sequence = || {
            fs::read_to_string(self.sysfs.join("diskseq"))?
                .trim()
                .parse::<u64>()
                .map_err(|_| invalid())
        };
        let before = sequence()?;
        let file = self.image.symlink_metadata()?;
        let name = fs::read_to_string(self.sysfs.join("loop/backing_file"))?;
        if !file.is_file()
            || file.nlink() != 1
            || self.image.as_os_str() != name.trim_end_matches('\n')
            || self.node.symlink_metadata()?.rdev() != self.device
            || device_number(&self.sysfs)? != self.device
            || fs::read_to_string(self.sysfs.join("loop/offset"))?.trim() != "0"
            || fs::read_to_string(self.sysfs.join("loop/sizelimit"))?.trim() != "0"
            || sequence()? != before
        {
            return Err(invalid());
        }
        let medium = MediaFingerprint(
            Sha256::digest(serde_json::to_vec(&(file.dev(), file.ino(), file.len()))?).into(),
        );
        Ok((medium, before))
    }

    fn mount(self, dir: &Path) -> io::Result<LinuxFixture> {
        let paths = [dir.join("firmware"), dir.join("root")];
        let disk = self
            .node
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(invalid)?;
        for (index, (path, kind)) in paths.iter().zip(["vfat", "ext4"]).enumerate() {
            let number = (index + 1).to_string();
            let name = format!("{disk}p{number}");
            let part = self.sysfs.join(&name);
            let node = Path::new("/dev").join(name);
            let meta = node.symlink_metadata()?;
            if !meta.file_type().is_block_device()
                || meta.rdev() != device_number(&part)?
                || fs::read_to_string(part.join("partition"))?.trim() != number
            {
                return Err(invalid());
            }
            fs::create_dir(path)?;
            mount(
                &node,
                path,
                kind,
                MountFlags::NODEV | MountFlags::NOSUID | MountFlags::NOEXEC,
                None,
            )?;
            if path.metadata()?.dev() != meta.rdev() {
                return Err(invalid());
            }
        }
        LinuxFixture::from_mounts(paths, Some(self))
    }
}

fn device_number(sysfs: &Path) -> io::Result<u64> {
    let value = fs::read_to_string(sysfs.join("dev"))?;
    let (major, minor) = value.trim().split_once(':').ok_or_else(invalid)?;
    Ok(rustix::fs::makedev(
        major.parse().map_err(|_| invalid())?,
        minor.parse().map_err(|_| invalid())?,
    ))
}

#[test]
#[ignore = "requires the disposable loop image driver in a private mount namespace"]
fn kernel_loop_close() {
    let number = |name| env::var(name).unwrap().parse::<u64>().unwrap();
    assert_ne!(
        fs::metadata("/proc/self/ns/mnt").unwrap().ino(),
        number("BOX_TEST_PARENT_MNT")
    );
    let image = PathBuf::from(env::var_os("BOX_LOOP_IMAGE").unwrap());
    let case = env::var("BOX_LOOP_CASE").unwrap();
    crate::copy_lab::tests::fixture(|src, _| {
        let backing = Backing::new(image.clone(), &env::var("BOX_LOOP_NAME").unwrap()).unwrap();
        let node = backing.node.display().to_string();
        let mut adapter = backing.mount(src).unwrap();
        if case == "success" {
            let source = PathBuf::from(format!("{node}p1"));
            let destination = PathBuf::from(format!("{node}p2"));
            let sample = crate::pressure::sample(
                std::time::Duration::from_millis(20),
                Some(&source),
                Some(&destination),
                false,
            )
            .unwrap();
            let sample = serde_json::to_value(sample).unwrap();
            let seq = adapter.observe().unwrap().attachment;
            assert_eq!(sample["source"]["identity"]["diskseq"], seq);
            assert_eq!(sample["destination"]["identity"]["diskseq"], seq);
            assert_ne!(
                sample["source"]["identity"]["minor"],
                sample["destination"]["identity"]["minor"]
            );
        }
        assert!(
            fs::read_to_string(adapter.paths[0].join("cmdline.txt"))
                .unwrap()
                .contains("root=PARTUUID=43a901ef-02")
        );
        assert!(
            fs::read_to_string(adapter.paths[1].join("etc/fstab"))
                .unwrap()
                .contains("43a901ef-01 /boot/firmware vfat")
        );
        let current = adapter.observe().unwrap();
        let mut target = Target {
            medium: current.medium,
            attachment: current.attachment,
            mounts: current.mounts.map(Option::unwrap),
        };
        if case == "reuse" {
            target.attachment = number("BOX_LOOP_OLD_SEQ");
            assert_ne!(target.attachment, current.attachment);
        }
        let dir = src.parent().unwrap();
        let (s, intent) = supervised::admit(dir, &target);
        let id = intent.receipt.job;
        let before = adapter.observe().unwrap().mounts;
        let busy =
            (case == "busy").then(|| File::open(adapter.paths[0].join("cmdline.txt")).unwrap());
        let saved = image.with_file_name("original.img");
        if case == "replace" {
            fs::rename(&image, &saved).unwrap();
            fs::copy(&saved, &image).unwrap();
        }
        let result = supervised::execute(&s, id, &target, &mut adapter);
        if case == "replace" {
            fs::rename(&saved, &image).unwrap();
        }
        let job = result.unwrap();
        drop(busy);
        match case.as_str() {
            "success" => {
                assert_eq!(job.phase, Phase::LabMediaClosed);
                assert_eq!(
                    job.outcome,
                    Some(Outcome::MediaClosed(Closed(target.clone(), ORDER)))
                );
                assert_eq!(adapter.observe().unwrap().mounts, [None, None]);
            }
            "busy" => {
                assert_eq!(job.phase, Phase::Failed);
                assert_eq!(
                    job.outcome,
                    Some(Outcome::MediaCloseFailed(
                        Stage::Unmount(Volume::Firmware),
                        Some(16)
                    ))
                );
            }
            "replace" | "reuse" => {
                assert_eq!(job.phase, Phase::Failed);
                assert!(matches!(
                    job.outcome,
                    Some(Outcome::MediaCloseFailed(Stage::Inspect, _))
                ));
            }
            _ => panic!("unexpected loop case"),
        }
        let reopened = Supervisor::open(dir, s.boot_id()).unwrap();
        assert_eq!(reopened.status(id).unwrap(), job);
        assert_eq!(
            supervised::execute(&reopened, id, &target, &mut adapter).unwrap(),
            job
        );
        if case != "success" {
            assert_eq!(adapter.observe().unwrap().mounts, before);
            // Teardown of the private fixture, after establishing that replay did nothing.
            for path in &adapter.paths {
                unmount(path, UnmountFlags::empty()).unwrap();
            }
        }
        println!("loop {case}: {:?}", job.phase);
    });
}
