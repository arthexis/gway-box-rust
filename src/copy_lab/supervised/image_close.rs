//! Close a fixed regular-file fixture under the existing supervisor writer.
use super::*;
use std::io::Read;

pub(super) const NAME: &str = "candidate.img";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    header: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Stage {
    Identity,
    ImageSync,
    DirectorySync,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn regular(meta: &fs::Metadata) -> io::Result<()> {
    if !meta.is_file() || meta.nlink() != 1 || meta.len() < 512 {
        return Err(invalid());
    }
    Ok(())
}

fn read(file: &mut File) -> io::Result<Identity> {
    let meta = file.metadata()?;
    regular(&meta)?;
    let mut sector = [0; 512];
    file.read_exact(&mut sector)?;
    Ok(Identity {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        header: Sha256::digest(sector).into(),
    })
}

fn open(path: &Path) -> io::Result<(File, Identity)> {
    let meta = path.symlink_metadata()?;
    regular(&meta)?;
    let mut file = File::open(path)?;
    let actual = read(&mut file)?;
    if (meta.dev(), meta.ino()) != (actual.device, actual.inode) {
        return Err(invalid());
    }
    Ok((file, actual))
}

fn verify(dir: &Path, plan: &Manifest, expected: &Identity) -> io::Result<()> {
    if dir != plan.directory
        || root(dir).ok() != Some(plan.parent)
        || open(&dir.join(NAME))?.1 != *expected
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn execute(
    s: &Supervisor,
    id: JobId,
    dir: &Path,
    plan: &Manifest,
    expected: &Identity,
    writer: Option<File>,
    mut sync: impl FnMut(Stage, &File) -> io::Result<()>,
) -> io::Result<Job> {
    let job = s.update(id, |job| {
        if job.phase != Phase::Inspecting || writer.is_none() {
            return Err(invalid());
        }
        if !job.cancel_requested {
            job.phase = Phase::Closing;
        }
        Ok(())
    })?;
    let closed = (|| {
        if job.cancel_requested {
            return Ok(());
        }
        plan.check(dir).map_err(|_| (Stage::Identity, invalid()))?;
        let (file, actual) = open(&dir.join(NAME)).map_err(|e| (Stage::Identity, e))?;
        if actual != *expected {
            return Err((Stage::Identity, invalid()));
        }
        sync(Stage::ImageSync, &file).map_err(|e| (Stage::ImageSync, e))?;
        drop(file);
        let parent = File::open(dir).map_err(|e| (Stage::DirectorySync, e))?;
        sync(Stage::DirectorySync, &parent).map_err(|e| (Stage::DirectorySync, e))?;
        Ok(())
    })();
    s.update(id, |job| {
        if job.phase != Phase::Closing && !(job.phase == Phase::Inspecting && job.cancel_requested)
        {
            return Err(invalid());
        }
        let (phase, outcome) = if let Err((stage, error)) = closed {
            (
                Phase::Failed,
                Outcome::ImageClose(stage, error.raw_os_error()),
            )
        } else if job.cancel_requested {
            (Phase::Cancelled, Outcome::Cancelled(None))
        } else if let Err(error) = verify(dir, plan, expected) {
            (
                Phase::Failed,
                Outcome::ImageClose(Stage::Identity, error.raw_os_error()),
            )
        } else {
            job.destination = Some((expected.device, expected.inode));
            (Phase::LabImageClosed, Outcome::Exit(Some(0)))
        };
        job.phase = phase;
        job.outcome = Some(outcome);
        drop(writer);
        Ok(())
    })
}

fn prepare(src: &Path) -> (Supervisor, Intent, PathBuf) {
    let (s, mut intent) = setup(src, Scenario::Normal);
    let mut plan = intent.manifest.take().unwrap();
    let path = plan.directory.join(NAME);
    fs::write(&path, [0xa5; 1024]).unwrap();
    plan.image = Some(open(&path).unwrap().1);
    // Bind the already-composed image as the target of this admitted job.
    let intent = plan.bind(intent.receipt.request, BOOT).unwrap();
    (s, intent, path)
}

#[test]
fn close_archives_identity_and_never_replays() {
    fixture(|src, _| {
        let (s, intent, path) = prepare(src);
        let dir = path.parent().unwrap();
        let id = intent.receipt.job;
        assert_eq!(
            s.start(intent.clone(), &|_| Err(io::ErrorKind::TimedOut.into()))
                .unwrap()
                .1,
            Launch::Unconfirmed
        );
        let job = super::execute(&s, id, dir).unwrap();
        assert_eq!(job.phase, Phase::LabImageClosed);
        let plan = job.intent.manifest.as_ref().unwrap();
        let identity = plan.image.as_ref().unwrap();
        assert_eq!(job.destination, Some((identity.device, identity.inode)));
        let restarted = Supervisor::open(dir, [42; 16]).unwrap();
        assert_eq!(restarted.status(id).unwrap(), job);
        fs::rename(&path, dir.join("old.img")).unwrap();
        fs::write(&path, [0xa5; 1024]).unwrap();
        assert!(verify(dir, plan, identity).is_err());
        assert_eq!(
            restarted
                .start(intent, &|_| panic!("must not queue again"))
                .unwrap()
                .1,
            Launch::Existing
        );
        assert_eq!(super::execute(&restarted, id, dir).unwrap(), job);
    });
}

#[test]
fn closure_failures_and_cancellation_withhold_success() {
    for case in [
        "image sync",
        "directory sync",
        "replacement",
        "link",
        "cancel",
    ] {
        fixture(|src, _| {
            let (s, intent, path) = prepare(src);
            let dir = path.parent().unwrap();
            let plan = intent.manifest.clone().unwrap();
            let id = intent.receipt.job;
            s.start(intent, &|_| Ok(())).unwrap();
            let (_, writer) = s.claim(id, |_| Ok(())).unwrap();
            if case == "link" {
                fs::hard_link(&path, dir.join("alias")).unwrap();
            }
            let result = execute(
                &s,
                id,
                dir,
                &plan,
                plan.image.as_ref().unwrap(),
                writer,
                |stage, file| {
                    assert_eq!(s.status(id).unwrap().phase, Phase::Closing);
                    assert!(s.reconcile(id).is_err());
                    match (case, stage) {
                        ("image sync", Stage::ImageSync)
                        | ("directory sync", Stage::DirectorySync) => {
                            return Err(io::Error::from_raw_os_error(5));
                        }
                        ("replacement", Stage::ImageSync) => {
                            fs::rename(&path, dir.join("old.img")).unwrap();
                            fs::write(&path, [0xa5; 1024]).unwrap();
                        }
                        ("cancel", Stage::DirectorySync) => {
                            s.cancel(id).unwrap();
                        }
                        _ => {}
                    }
                    file.sync_all()
                },
            )
            .unwrap();
            let expected = match case {
                "image sync" => Outcome::ImageClose(Stage::ImageSync, Some(5)),
                "directory sync" => Outcome::ImageClose(Stage::DirectorySync, Some(5)),
                "cancel" => Outcome::Cancelled(None),
                _ => Outcome::ImageClose(Stage::Identity, None),
            };
            assert_eq!(
                result.phase,
                if case == "cancel" {
                    Phase::Cancelled
                } else {
                    Phase::Failed
                }
            );
            assert_eq!(result.outcome, Some(expected));
            assert!(result.destination.is_none());
            assert_eq!(
                Supervisor::open(dir, BOOT).unwrap().status(id).unwrap(),
                result
            );
        });
    }
}

#[test]
fn lost_closure_requires_reconciliation_and_cannot_replay() {
    fixture(|src, _| {
        let (s, intent, path) = prepare(src);
        let dir = path.parent().unwrap();
        let plan = intent.manifest.clone().unwrap();
        let id = intent.receipt.job;
        s.start(intent.clone(), &|_| Ok(())).unwrap();
        let (_, writer) = s.claim(id, |_| Ok(())).unwrap();
        let lost = std::panic::catch_unwind(|| {
            execute(
                &s,
                id,
                dir,
                &plan,
                plan.image.as_ref().unwrap(),
                writer,
                |stage, file| {
                    file.sync_all()?;
                    if stage == Stage::DirectorySync {
                        panic!("fixture worker loss before terminal publication");
                    }
                    Ok(())
                },
            )
        });
        assert!(lost.is_err());
        let reopened = Supervisor::open(dir, BOOT).unwrap();
        assert_eq!(reopened.status(id).unwrap().phase, Phase::Closing);
        assert!(super::execute(&reopened, id, dir).is_err());
        assert_eq!(reopened.reconcile(id).unwrap().phase, Phase::Uncertain);
        assert_eq!(
            reopened
                .start(intent, &|_| panic!("must not queue again"))
                .unwrap()
                .1,
            Launch::Existing
        );
        assert!(super::execute(&reopened, id, dir).is_err());
    });
}

#[test]
fn receipt_write_failure_leaves_closing_and_reconcile_without_image() {
    fixture(|src, _| {
        let (s, intent, path) = prepare(src);
        let dir = path.parent().unwrap();
        let plan = intent.manifest.clone().unwrap();
        let id = intent.receipt.job;
        s.start(intent.clone(), &|_| Ok(())).unwrap();
        let (_, writer) = s.claim(id, |_| Ok(())).unwrap();
        let pending = dir.join(".pending");
        let error = execute(
            &s,
            id,
            dir,
            &plan,
            plan.image.as_ref().unwrap(),
            writer,
            |stage, file| {
                file.sync_all()?;
                if stage == Stage::DirectorySync {
                    // Both payload barriers have passed. Block the first write
                    // of the terminal receipt without changing either input.
                    fs::create_dir(&pending)?;
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        let peer = Supervisor::open(dir, BOOT).unwrap();
        let closing = peer.status(id).unwrap();
        assert_eq!(closing.phase, Phase::Closing);
        assert!(closing.outcome.is_none());
        assert!(closing.destination.is_none());
        fs::remove_dir(&pending).unwrap();
        fs::rename(&path, dir.join("offline.img")).unwrap();
        assert!(super::execute(&peer, id, dir).is_err());
        assert_eq!(
            peer.start(intent, &|_| panic!("must not queue again"))
                .unwrap()
                .1,
            Launch::Existing
        );
        let uncertain = peer.reconcile(id).unwrap();
        assert_eq!(uncertain.phase, Phase::Uncertain);
        assert_eq!(peer.status(id).unwrap(), uncertain);
        assert!(super::execute(&peer, id, dir).is_err());
        assert!(!path.exists());
    });
}
