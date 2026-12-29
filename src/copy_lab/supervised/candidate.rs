//! Two small synthetic components in a fresh, private directory tree.
use super::*;
use std::{io::Read, os::unix::fs::PermissionsExt};

const PARTS: [(&str, &str); 2] = [("system", "start"), ("firmware", "settings")];

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Component {
    uid: u32,
    gid: u32,
    mode: u32,
    contents: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Layout([Component; 2]);

fn component(base: &Path, index: usize, sync: bool) -> Result<Component, Failure> {
    let (folder, name) = PARTS[index];
    let dir = base.join(folder);
    root(&dir)?;
    let path = dir.join(name);
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() == 0 || meta.len() > 4096 {
        return Err(Failure::Invalid);
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    (&file).take(4097).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(Failure::Invalid);
    }
    if sync {
        // rsync already used --fsync for the file itself.
        File::open(dir)?.sync_all()?;
    }
    Ok(Component {
        uid: meta.uid(),
        gid: meta.gid(),
        mode: meta.mode() & 0o7777,
        contents: Sha256::digest(bytes).into(),
    })
}

impl Layout {
    fn pin(src: &Path) -> Result<Self, Failure> {
        root(src)?;
        let system = component(src, 0, false)?;
        if system.mode & 0o100 == 0 {
            return Err(Failure::Invalid);
        }
        Ok(Self([system, component(src, 1, false)?]))
    }

    pub(super) fn check(
        &self,
        dst: &Path,
        identity: (u64, u64),
        sync: bool,
    ) -> Result<(), Failure> {
        if root(dst)? != identity {
            return Err(Failure::Invalid);
        }
        for (index, expected) in self.0.iter().enumerate() {
            if component(dst, index, sync)? != *expected {
                return Err(Failure::Invalid);
            }
        }

        Ok(())
    }
}

// Historical publication stays immutable even when the candidate later changes.
fn verify(s: &Supervisor, id: JobId) -> Result<(), Failure> {
    let job = s.status(id)?;
    if job.phase != Phase::LabPublished
        || job.outcome != Some(Outcome::Exit(Some(0)))
        || job.cancel_requested
    {
        return Err(Failure::Invalid);
    }
    let plan = job.intent.manifest.ok_or(Failure::Invalid)?;
    if root(&plan.directory)? != plan.parent {
        return Err(Failure::Invalid);
    }
    plan.candidate.ok_or(Failure::Invalid)?.check(
        &plan.directory.join("new"),
        job.destination.ok_or(Failure::Invalid)?,
        false,
    )
}

fn prepare(src: &Path, scenario: Scenario) -> (Supervisor, Intent) {
    let (s, mut intent) = setup(src, scenario);
    for (folder, name) in PARTS {
        let dir = src.join(folder);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(name), name).unwrap();
    }
    fs::set_permissions(src.join("system/start"), fs::Permissions::from_mode(0o750)).unwrap();
    let mut plan = intent.manifest.take().unwrap();
    plan.profile = profile(&[
        ("/system", Selection::Include),
        ("/firmware", Selection::Include),
    ]);
    plan.candidate = Some(Layout::pin(src).unwrap());
    (s, plan.bind(intent.receipt.request, BOOT).unwrap())
}

#[test]
fn published_pair_requires_current_identity_metadata_and_contents() {
    fixture(|src, dst| {
        let dir = src.parent().unwrap();
        let (s, intent) = prepare(src, Scenario::Normal);
        let id = intent.receipt.job;
        s.start(intent.clone(), &|_| Ok(())).unwrap();
        assert!(verify(&s, id).is_err());
        let job = execute(&s, id, dir).unwrap();
        assert_eq!(job.phase, Phase::LabPublished);
        let reopened = Supervisor::open(dir, BOOT).unwrap();
        verify(&reopened, id).unwrap();
        assert_eq!(
            reopened.start(intent, &|_| panic!()).unwrap().1,
            Launch::Existing
        );
        let next = job
            .intent
            .manifest
            .clone()
            .unwrap()
            .bind(RequestId("next".into()), BOOT)
            .unwrap();
        let other = next.receipt.job;
        reopened.start(next, &|_| Ok(())).unwrap();
        assert_eq!(execute(&reopened, other, dir).unwrap().phase, Phase::Failed);
        assert!(verify(&reopened, other).is_err());
        verify(&reopened, id).unwrap();

        let firmware = dst.join("firmware/settings");
        fs::write(&firmware, b"SETTINGS").unwrap();
        assert!(verify(&reopened, id).is_err());
        fs::write(&firmware, b"settings").unwrap();
        let start = dst.join("system/start");
        fs::set_permissions(&start, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(verify(&reopened, id).is_err());
        fs::set_permissions(&start, fs::Permissions::from_mode(0o750)).unwrap();
        verify(&reopened, id).unwrap();
        let prior = dir.join("prior");
        fs::rename(dst, &prior).unwrap();
        fs::create_dir(dst).unwrap();
        for (folder, _) in PARTS {
            fs::rename(prior.join(folder), dst.join(folder)).unwrap();
        }
        assert!(verify(&reopened, id).is_err());
        assert_eq!(reopened.status(id).unwrap(), job);
    });
}

#[test]
fn incomplete_or_cancelled_candidates_never_publish() {
    for case in [
        "missing", "changed", "mode", "link", "sync", "cancel", "plain",
    ] {
        fixture(|src, _| {
            let dir = src.parent().unwrap();
            let scenario = if case == "sync" {
                Scenario::SyncError
            } else {
                Scenario::Normal
            };
            let (s, intent) = if case == "plain" {
                setup(src, scenario)
            } else {
                prepare(src, scenario)
            };
            let id = intent.receipt.job;
            s.start(intent, &|_| Ok(())).unwrap();
            let firmware = src.join("firmware/settings");
            match case {
                "changed" => fs::write(&firmware, b"SETTINGS").unwrap(),
                "mode" => {
                    fs::set_permissions(src.join("system/start"), fs::Permissions::from_mode(0o640))
                        .unwrap()
                }
                "missing" => fs::rename(&firmware, src.join("excluded")).unwrap(),
                "link" => {
                    fs::rename(&firmware, src.join("excluded")).unwrap();
                    std::os::unix::fs::symlink("../../source/excluded", &firmware).unwrap();
                }
                "cancel" => {
                    s.cancel(id).unwrap();
                }
                _ => {}
            }
            let result = execute(&s, id, dir).unwrap();
            assert_eq!(
                result.phase,
                match case {
                    "plain" => Phase::LabCopied,
                    "cancel" => Phase::Cancelled,
                    _ => Phase::Failed,
                }
            );
            if case == "sync" {
                assert_eq!(result.outcome, Some(Outcome::Io(Some(5))));
            }
            let reopened = Supervisor::open(dir, BOOT).unwrap();
            assert!(verify(&reopened, id).is_err());
            assert_eq!(reopened.status(id).unwrap(), result);
        })
    }
}

#[test]
fn mismatched_owner_or_group_prevents_publication() {
    for owner in [true, false] {
        fixture(|src, _| {
            let dir = src.parent().unwrap();
            let (s, intent) = prepare(src, Scenario::Normal);
            let mut plan = intent.manifest.unwrap();
            // Change only the expected value. No chown or elevated privileges.
            let parts = &mut plan.candidate.as_mut().unwrap().0;
            if owner {
                parts[0].uid ^= 1;
            } else {
                parts[1].gid ^= 1;
            }
            let changed = plan.bind(intent.receipt.request, BOOT).unwrap();
            assert_ne!(changed.plan_digest, intent.plan_digest);
            let id = changed.receipt.job;
            s.start(changed, &|_| Ok(())).unwrap();
            let job = execute(&s, id, dir).unwrap();
            assert!(job.destination.is_some());
            assert_eq!(job.phase, Phase::Failed);
            assert_eq!(job.outcome, Some(Outcome::Invalid));
            let peer = Supervisor::open(dir, BOOT).unwrap();
            assert_eq!(peer.status(id).unwrap(), job);
            assert!(verify(&peer, id).is_err());
        });
    }
}

#[test]
fn verification_needs_no_source_and_rejects_extra_links() {
    fixture(|src, dst| {
        let dir = src.parent().unwrap();
        let (s, intent) = prepare(src, Scenario::Normal);
        let id = intent.receipt.job;
        s.start(intent, &|_| Ok(())).unwrap();
        let published = execute(&s, id, dir).unwrap();
        assert_eq!(published.phase, Phase::LabPublished);
        fs::rename(src, dir.join("offline")).unwrap();
        let peer = Supervisor::open(dir, BOOT).unwrap();
        verify(&peer, id).unwrap();
        let alias = dir.join("alias");
        fs::hard_link(dst.join("firmware/settings"), &alias).unwrap();
        assert!(verify(&peer, id).is_err());
        assert_eq!(peer.cancel(id).unwrap(), published);
        fs::remove_file(alias).unwrap();
        verify(&peer, id).unwrap();
        assert_eq!(peer.status(id).unwrap(), published);
    });
}
