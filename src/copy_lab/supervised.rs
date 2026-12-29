//! Only the test harness can construct or execute this fixed directory layout.
mod candidate;
mod image_close;
use super::*;
use crate::{
    Intent, Job, JobId, MediaFingerprint, Phase, Receipt, RequestId, supervisor::Supervisor,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Scenario {
    Normal,
    Slow,
    BadOption,
    SyncError,
    DamageOutput,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    // Fixed children "source" and "new". Only the parent exists for the target at admission.
    directory: PathBuf,
    source: (u64, u64),
    parent: (u64, u64),
    profile: Profile,
    homes: Vec<PathBuf>,
    databases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate: Option<candidate::Layout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<image_close::Identity>,
    expires: u64,
    scenario: Scenario,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    Sqlite(sqlite::Issue),
    ImageClose(image_close::Stage, Option<i32>),
    MediaClosed(super::media_close::Closed),
    MediaCloseFailed(super::media_close::Stage, Option<i32>),
    Exit(Option<i32>),
    Io(Option<i32>),
    Invalid,
    Cancelled(Option<i32>),
}

fn digest(value: &impl Serialize) -> io::Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(value)?).into())
}

impl Manifest {
    fn bind(self, request: RequestId, boot_id: [u8; 16]) -> io::Result<Intent> {
        Ok(Intent {
            receipt: Receipt {
                job: request.job_id(),
                request: request.clone(),
            },
            device: self.profile.device.clone(),
            profile_revision: self.profile.revision,
            plan_digest: digest(&(&self, &request))?,
            source: MediaFingerprint(digest(&self.source)?),
            target: MediaFingerprint(match &self.image {
                Some(image) => digest(&(self.parent, image_close::NAME, image))?,
                None => digest(&(self.parent, "new"))?,
            }),
            boot_id,
            manifest: Some(self),
        })
    }

    pub(crate) fn validate(&self, intent: &Intent) -> io::Result<()> {
        if self
            .clone()
            .bind(intent.receipt.request.clone(), intent.boot_id)?
            != *intent
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn check(&self, dir: &Path) -> Result<(), Failure> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Invalid)?;
        if now.as_secs() >= self.expires
            || dir != self.directory
            || root(dir)? != self.parent
            || root(&dir.join("source"))? != self.source
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

struct Worker<'a> {
    s: &'a Supervisor,
    id: JobId,
    plan: &'a Manifest,
    next_poll: Instant,
    observation_error: Option<io::Error>,
}

impl Control for Worker<'_> {
    fn before_reopen(&self) -> fn(&Path) -> io::Result<()> {
        if self.plan.scenario == Scenario::DamageOutput {
            |path| {
                use std::os::unix::fs::FileExt;
                File::options()
                    .write(true)
                    .open(path)?
                    .write_all_at(&[0xff], 100)
            }
        } else {
            |_| Ok(())
        }
    }
    fn databases(&self) -> &[String] {
        &self.plan.databases
    }
    fn cancelled(&mut self) -> bool {
        if Instant::now() < self.next_poll {
            return false;
        }
        self.next_poll = Instant::now() + Duration::from_millis(200);
        match self.s.status(self.id) {
            Ok(job) => {
                job.cancel_requested
                    || !matches!(
                        job.phase,
                        Phase::Preparing | Phase::Copying | Phase::Closing
                    )
            }
            Err(e) => {
                self.observation_error = Some(e);
                true
            }
        }
    }

    fn stage(&mut self, phase: Phase, target: Option<(u64, u64)>) -> Result<(), Failure> {
        if phase == Phase::Preparing {
            self.plan.check(&self.plan.directory)?;
        }
        let job = self
            .s
            .update(self.id, |j| {
                if !matches!(
                    (j.phase, phase),
                    (Phase::Inspecting, Phase::Preparing)
                        | (Phase::Preparing, Phase::Copying)
                        | (Phase::Copying, Phase::Closing)
                ) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if target.is_some() {
                    j.destination = target;
                }
                j.phase = phase;
                Ok(())
            })
            .inspect_err(|e| {
                self.observation_error = Some(io::Error::new(e.kind(), e.to_string()))
            })?;
        if job.phase != phase {
            return Err(Failure::Invalid);
        }
        if job.cancel_requested {
            return Err(Failure::Cancelled(None));
        }
        Ok(())
    }

    fn configure(&self, cmd: &mut Command) {
        match self.plan.scenario {
            Scenario::Slow => {
                cmd.arg("--bwlimit=128");
            }
            Scenario::BadOption => {
                cmd.arg("--invalid-box-fixture-option");
            }
            _ => {}
        }
    }

    fn sync(&self, dir: &File) -> io::Result<()> {
        if self.plan.scenario == Scenario::SyncError {
            return Err(io::Error::from_raw_os_error(5));
        }
        dir.sync_all()
    }
}

fn execute(s: &Supervisor, id: JobId, dir: &Path) -> io::Result<Job> {
    let (job, writer) = s.claim(id, |i| {
        i.manifest
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    })?;
    if job.phase.terminal() {
        return Ok(job);
    }
    let plan = job.intent.manifest.as_ref().unwrap();
    if let Some(image) = &plan.image {
        return image_close::execute(s, id, dir, plan, image, writer, |_, file| file.sync_all());
    }
    let mut worker = Worker {
        s,
        id,
        plan,
        next_poll: Instant::now(),
        observation_error: None,
    };
    let result = plan.check(dir).and_then(|_| {
        transfer(
            &dir.join("source"),
            &dir.join("new"),
            &plan.profile,
            &plan.homes.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
            &mut worker,
        )
    });
    let result = result.and_then(|copy| {
        if let Some(layout) = &plan.candidate {
            layout.check(&dir.join("new"), copy.destination, true)?;
        }
        Ok(copy)
    });
    if let Some(e) = worker.observation_error {
        return Err(e);
    }
    s.update(id, |j| {
        if j.phase == Phase::Uncertain {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (phase, outcome) = match result {
            Ok(c)
                if j.phase == Phase::Closing
                    && j.destination == Some(c.destination)
                    && c.source == plan.source
                    && !j.cancel_requested =>
            {
                let phase = if plan.candidate.is_some() {
                    Phase::LabPublished
                } else {
                    Phase::LabCopied
                };
                (phase, Outcome::Exit(c.status.code()))
            }
            Ok(_) if j.cancel_requested => (Phase::Cancelled, Outcome::Cancelled(Some(0))),
            Err(Failure::Cancelled(status)) if j.cancel_requested => (
                Phase::Cancelled,
                Outcome::Cancelled(status.and_then(|s| s.code())),
            ),
            Err(Failure::Sqlite(issue)) => (Phase::Failed, Outcome::Sqlite(issue)),
            Err(Failure::Rsync(status)) => (Phase::Failed, Outcome::Exit(status.code())),
            Err(Failure::Io(e)) => (Phase::Failed, Outcome::Io(e.raw_os_error())),
            _ => (Phase::Failed, Outcome::Invalid),
        };
        j.phase = phase;
        j.outcome = Some(outcome);
        drop(writer);
        Ok(())
    })
}

use super::tests::{fixture, profile};
use crate::supervisor::Launch;
const BOOT: [u8; 16] = [7; 16];

fn setup(src: &Path, scenario: Scenario) -> (Supervisor, Intent) {
    let dir = src.parent().unwrap();
    let s = Supervisor::open(dir, BOOT).unwrap();
    fs::write(src.join("data"), vec![42; 512 * 1024]).unwrap();
    fs::create_dir(src.join("custom-home")).unwrap();
    fs::write(src.join("custom-home/history"), b"synthetic").unwrap();
    let plan = Manifest {
        directory: dir.to_owned(),
        source: root(src).unwrap(),
        parent: root(dir).unwrap(),
        databases: vec![],
        candidate: None,
        image: None,
        homes: vec!["/custom-home".into()],
        profile: profile(&[("/", Selection::Include)]),
        expires: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 60,
        scenario,
    };
    (
        s,
        plan.bind(RequestId(dir.to_str().unwrap().into()), BOOT)
            .unwrap(),
    )
}

#[test]
fn failures_are_archived_without_replaying() {
    for scenario in [Scenario::BadOption, Scenario::SyncError, Scenario::Normal] {
        fixture(|src, dst| {
            let dir = src.parent().unwrap();
            let (s, i) = setup(src, scenario);
            let id = i.receipt.job;
            s.start(i.clone(), &|_| Ok(())).unwrap();
            if scenario == Scenario::Normal {
                fs::write(dst, b"occupied").unwrap();
            }
            let job = execute(&s, id, dir).unwrap();
            assert_eq!(job.phase, Phase::Failed);
            match scenario {
                Scenario::BadOption => {
                    assert!(matches!(job.outcome,Some(Outcome::Exit(Some(n))) if n!=0))
                }
                Scenario::SyncError => assert_eq!(job.outcome, Some(Outcome::Io(Some(5)))),
                _ => assert_eq!(fs::read(dst).unwrap(), b"occupied"),
            }
            let reopened = Supervisor::open(dir, BOOT).unwrap();
            assert_eq!(
                reopened.start(i, &|_| panic!()).unwrap().1,
                Launch::Existing
            );
            assert_eq!(execute(&reopened, id, dir).unwrap(), job);
        });
    }
}

#[test]
fn stale_or_uncertain_admissions_cannot_write() {
    for case in ["expired", "reboot", "lost", "replaced"] {
        fixture(|src, dst| {
            let dir = src.parent().unwrap();
            let (s, mut i) = setup(src, Scenario::Normal);
            if case == "expired" {
                let mut m = i.manifest.take().unwrap();
                m.expires = 0;
                i = m.bind(i.receipt.request, BOOT).unwrap();
            }
            let id = i.receipt.job;
            s.start(i.clone(), &|_| Err(io::ErrorKind::TimedOut.into()))
                .unwrap();
            let mut changed = i.clone();
            changed.manifest.as_mut().unwrap().expires += 1;
            assert!(s.start(changed, &|_| panic!()).is_err());
            assert!(s.simulate(id).is_err());
            match case {
                "reboot" => {
                    let other = Supervisor::open(dir, [8; 16]).unwrap();
                    assert!(execute(&other, id, dir).is_err());
                    assert_eq!(other.reconcile(id).unwrap().phase, Phase::Uncertain);
                }
                "lost" => {
                    s.claim(id, |_| Ok(())).unwrap();
                    s.update(id, |j| {
                        j.phase = Phase::Copying;
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(s.reconcile(id).unwrap().phase, Phase::Uncertain);
                }
                "replaced" => {
                    fs::rename(src, dir.join("old")).unwrap();
                    fs::create_dir(src).unwrap();
                }
                _ => {}
            }
            if matches!(case, "lost" | "reboot") {
                assert!(execute(&s, id, dir).is_err());
            } else {
                assert_eq!(execute(&s, id, dir).unwrap().phase, Phase::Failed);
            }
            assert_eq!(s.start(i, &|_| panic!()).unwrap().1, Launch::Existing);
            assert!(!dst.exists());
        });
    }
}

#[test]
#[ignore = "disposable systemd CI only, run as the ordinary runner user"]
fn transient_copy() {
    if std::env::var_os("BOX_COPY_PARTICIPANT").is_some() {
        let dir = std::env::current_dir().unwrap();
        let owner = dir.metadata().unwrap().uid();
        assert_ne!(owner, 0);
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let uids = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .unwrap();
        let ids: Vec<u32> = uids
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(ids, [owner; 4]);
        let id = RequestId(dir.to_str().unwrap().into()).job_id();
        execute(&Supervisor::open(&dir, BOOT).unwrap(), id, &dir).unwrap();
        return;
    }
    for cancel in [false, true] {
        fixture(|src, dst| {
            let dir = src.parent().unwrap();
            let (s, i) = setup(src, Scenario::Slow);
            let id = i.receipt.job;
            let uid = dir.metadata().unwrap().uid();
            assert_ne!(uid, 0);
            let unit = format!("gway-box-sim-{}.service", id.hex());
            let start = Instant::now();
            let (_, launch) = s
                .start(i.clone(), &|key| {
                    assert_eq!(s.status(key)?.intent, i);
                    let cmd = crate::systemd::transient(key);
                    let status = Command::new("sudo")
                        .arg("-n")
                        .arg(cmd.get_program())
                        .args(cmd.get_args())
                        .arg("--property=RuntimeMaxSec=30s")
                        .arg(format!("--uid={uid}"))
                        .arg(format!("--working-directory={}", dir.display()))
                        .args(["--setenv=BOX_COPY_PARTICIPANT=1", "--"])
                        .arg(std::env::current_exe()?)
                        .args([
                            "--ignored",
                            "--exact",
                            "copy_lab::supervised::transient_copy",
                            "--nocapture",
                        ])
                        .status()?;
                    assert!(status.success());
                    Ok(())
                })
                .unwrap();
            let elapsed = start.elapsed();
            assert_eq!(launch, Launch::Queued);
            let wait = |ready: &dyn Fn() -> bool| {
                while !ready() {
                    assert!(
                        start.elapsed() < Duration::from_secs(25),
                        "{:?}",
                        s.status(id)
                    );
                    thread::sleep(Duration::from_millis(50));
                }
            };
            wait(&|| {
                dst.read_dir()
                    .is_ok_and(|mut entries| entries.next().is_some())
            });
            let running = s.status(id).unwrap();
            assert_eq!(running.phase, Phase::Copying);
            assert_eq!(running.intent, i);
            assert_eq!(running.destination, Some(root(dst).unwrap()));
            assert_eq!(dst.metadata().unwrap().uid(), uid);
            println!("worker uid {uid} verified, destination bound while copying");
            assert!(elapsed < Duration::from_secs(3));
            assert!(s.reconcile(id).is_err());
            assert_eq!(
                s.start(i.clone(), &|_| panic!()).unwrap().1,
                Launch::Existing
            );
            if cancel {
                s.cancel(id).unwrap();
            }
            wait(&|| s.status(id).unwrap().phase.terminal());
            wait(&|| {
                let out = Command::new("systemctl")
                    .args(["show", "--value", "-p", "LoadState", &unit])
                    .output()
                    .unwrap();
                out.stdout == b"not-found\n"
                    && !Path::new("/sys/fs/cgroup/system.slice")
                        .join(&unit)
                        .try_exists()
                        .unwrap()
            });
            let job = Supervisor::open(dir, BOOT).unwrap().status(id).unwrap();
            assert_eq!(job.intent, i);
            assert_eq!(job.destination, Some(root(dst).unwrap()));
            assert!(dir.join(format!("{}.json", id.hex())).is_file());
            if cancel {
                assert_eq!(job.phase, Phase::Cancelled);
                assert!(matches!(job.outcome,Some(Outcome::Cancelled(Some(n))) if n!=0));
            } else {
                assert_eq!(job.phase, Phase::LabCopied);
                assert!(!dst.join("custom-home").try_exists().unwrap());
                assert_eq!(job.outcome, Some(Outcome::Exit(Some(0))));
                assert_eq!(
                    fs::read(dst.join("data")).unwrap(),
                    fs::read(src.join("data")).unwrap()
                );
            }
            println!(
                "launch {elapsed:?}, collected, {:?} {:?}",
                job.phase, job.outcome
            );
        });
    }
}

#[test]
fn same_revision_pin_change_cannot_replace_a_reserved_plan() {
    fixture(|src, dst| {
        let dir = src.parent().unwrap();
        let (s, original) = setup(src, Scenario::Normal);
        let id = original.receipt.job;
        let (_, launch) = s
            .start(original.clone(), &|_| Err(io::ErrorKind::TimedOut.into()))
            .unwrap();
        assert_eq!(launch, Launch::Unconfirmed);
        let mut changed = original.manifest.clone().unwrap();
        let effective = changed.profile.effective().unwrap();
        changed.profile.overrides.insert(
            "/".into(),
            crate::Override {
                path: None,
                selection: Some(Selection::Include),
            },
        );
        assert_eq!(changed.profile.effective().unwrap(), effective);
        let rebound = changed
            .bind(original.receipt.request.clone(), BOOT)
            .unwrap();
        assert_eq!(rebound.profile_revision, original.profile_revision);
        assert_ne!(rebound.plan_digest, original.plan_digest);
        assert_eq!(
            s.start(rebound, &|_| panic!()).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(s.status(id).unwrap().intent, original);
        let cancelled = s.cancel(id).unwrap();
        assert_eq!(cancelled.phase, Phase::Cancelled);
        assert_eq!(execute(&s, id, dir).unwrap(), cancelled);
        assert!(!dst.exists());
    });
}

#[test]
fn completed_copy_survives_lost_ack_and_late_cancel_without_replay() {
    fixture(|src, dst| {
        let dir = src.parent().unwrap();
        let (s, request) = setup(src, Scenario::Normal);
        let (receipt, launch) = s
            .start(request.clone(), &|id| {
                let result = execute(&s, id, dir)?;
                assert_eq!(result.phase, Phase::LabCopied);
                assert_eq!(result.outcome, Some(Outcome::Exit(Some(0))));
                Err(io::ErrorKind::TimedOut.into())
            })
            .unwrap();
        assert_eq!(launch, Launch::Unconfirmed);
        let reopened = Supervisor::open(dir, BOOT).unwrap();
        let old = reopened.status(receipt.job).unwrap();
        assert_eq!(old.intent, request);
        assert_eq!(old.destination, Some(root(dst).unwrap()));
        assert_eq!(
            reopened.start(request, &|_| panic!()).unwrap().1,
            Launch::Existing
        );
        assert_eq!(reopened.cancel(receipt.job).unwrap(), old);
        fs::rename(dst, dir.join("saved")).unwrap();
        assert_eq!(execute(&reopened, receipt.job, dir).unwrap(), old);
        assert!(!dst.exists());
        assert_eq!(
            fs::read(dir.join("saved/data")).unwrap(),
            fs::read(src.join("data")).unwrap()
        );
    });
}

#[test]
fn sqlite_selection_skips_raw_wal_and_withholds_incomplete_results() {
    for case in ["success", "source", "destination"] {
        fixture(|src, dst| {
            let (s, mut i) = setup(
                src,
                if case == "destination" {
                    Scenario::DamageOutput
                } else {
                    Scenario::Normal
                },
            );
            let mut plan = i.manifest.take().unwrap();
            plan.profile = profile(&[("/", Selection::Include)]);
            let mut writers = Vec::new();
            for id in ["first", "second"] {
                let path = format!("/store/{id}.db");
                let file = src.join(&path[1..]);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                let db = rusqlite::Connection::open(&file).unwrap();
                db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x CHECK(json_valid(x))); INSERT INTO t VALUES ('{}')").unwrap();
                if case == "source" && id == "second" {
                    db.close().unwrap();
                    use std::os::unix::fs::FileExt;
                    File::options()
                        .write(true)
                        .open(&file)
                        .unwrap()
                        .write_all_at(&[0xff], 100)
                        .unwrap();
                } else {
                    writers.push(db)
                }
                plan.profile.base.rules.insert(
                    id.into(),
                    crate::Rule {
                        path: path.into(),
                        selection: Selection::Include,
                        required: true,
                    },
                );
                plan.databases.push(id.into());
            }
            let intent = plan.bind(i.receipt.request, BOOT).unwrap();
            let id = intent.receipt.job;
            s.start(intent, &|_| Ok(())).unwrap();
            let dir = src.parent().unwrap();
            fs::write(dir.join("last-good"), b"prior").unwrap();
            let job = execute(&s, id, dir).unwrap();
            assert_eq!(
                Supervisor::open(dir, BOOT).unwrap().status(id).unwrap(),
                job
            );
            let store = dst.join("store");
            assert!(!store.join("first.db-wal").exists());
            assert!(!store.join("first.db-shm").exists());
            assert!(store.join("first.db").is_file());
            assert_eq!(fs::read(dir.join("last-good")).unwrap(), b"prior");
            assert!(!dir.join("boot-ready").exists());
            if case != "success" {
                assert_eq!(job.phase, Phase::Failed);
                let Some(Outcome::Sqlite(issue)) = job.outcome else {
                    panic!("missing SQLite evidence")
                };
                let (resource, stage) = if case == "source" {
                    ("second", sqlite::Stage::Snapshot)
                } else {
                    ("first", sqlite::Stage::Reopen)
                };
                assert_eq!(issue.resource, resource);
                assert_eq!(issue.stage, stage);
                assert_eq!(issue.version, rusqlite::version());
                assert_eq!(issue.primary, Some(11));
                assert_eq!(issue.extended, Some(11));
                assert_eq!(issue.reason, sqlite::Reason::StructuralSignal);
                let detail = serde_json::to_string(&issue).unwrap();
                for private in [
                    "store",
                    "json_valid",
                    "malformed",
                    "SELECT",
                    dir.to_str().unwrap(),
                ] {
                    assert!(!detail.contains(private));
                }
                assert!(!store.join("second.db").exists());
            } else {
                assert_eq!(job.phase, Phase::LabCopied);
                assert!(store.join("second.db").is_file());
            }
        });
    }
}

#[test]
fn r09_missing_required_database() {
    rejected_database(|_| {});
}

#[test]
fn required_database_wrong_type() {
    rejected_database(|path| fs::create_dir(path).unwrap());
    rejected_database(|path| std::os::unix::fs::symlink("data", path).unwrap());
}

fn rejected_database(prepare: impl FnOnce(&Path)) {
    fixture(|src, dst| {
        let (s, mut i) = setup(src, Scenario::Normal);
        prepare(&src.join("private-input.db"));
        let mut plan = i.manifest.take().unwrap();
        plan.profile.base.rules.insert(
            "missing".into(),
            crate::Rule {
                path: "/private-input.db".into(),
                selection: Selection::Include,
                required: true,
            },
        );
        plan.databases.push("missing".into());
        let intent = plan.bind(i.receipt.request, BOOT).unwrap();
        let id = intent.receipt.job;
        s.start(intent, &|_| Ok(())).unwrap();
        let dir = src.parent().unwrap();
        let job = execute(&s, id, dir).unwrap();
        assert_eq!(
            Supervisor::open(dir, BOOT).unwrap().status(id).unwrap(),
            job
        );
        assert!(!dst.exists());
        assert_eq!(job.phase, Phase::Failed);
        assert!(job.destination.is_none());
        let Some(Outcome::Sqlite(ref issue)) = job.outcome else {
            panic!("missing inspection issue")
        };
        assert_eq!(issue.stage, sqlite::Stage::Inspect);
        assert_eq!(issue.reason, sqlite::Reason::Invalid);
        assert_eq!(issue.primary, None);
        assert!(
            !serde_json::to_string(issue)
                .unwrap()
                .contains("private-input")
        );
        assert!(matches!(job.outcome, Some(Outcome::Sqlite(issue)) if issue.resource == "missing"));
    });
}
