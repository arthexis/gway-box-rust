//! The fixture closure worker uses the existing admission and archive.
use super::*;
use crate::{Intent, Job, JobId, Phase, copy_lab::Outcome, supervisor::Supervisor};
use sha2::{Digest, Sha256};

fn binding(target: &Target) -> io::Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(target)?).into())
}

pub(super) fn execute(
    supervisor: &Supervisor,
    id: JobId,
    target: &Target,
    adapter: &mut impl Adapter,
) -> io::Result<Job> {
    let check = |intent: &Intent| {
        if intent.target != target.medium || intent.plan_digest != binding(target)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    };
    let (job, writer) = supervisor.claim(id, check)?;
    if job.phase.terminal() {
        check(&job.intent)?;
        return Ok(job);
    }

    let job = supervisor.update(id, |job| {
        if job.phase != Phase::Inspecting {
            return Err(io::ErrorKind::InvalidData.into());
        }
        job.phase = Phase::Closing;
        Ok(())
    })?;
    let operations = if job.cancel_requested {
        Ok(())
    } else {
        perform(adapter, target)
    };
    supervisor.update(id, |job| {
        if job.phase != Phase::Closing {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (phase, outcome) = match operations {
            Err(failure) => failed(failure),
            Ok(()) if job.cancel_requested => (Phase::Cancelled, Outcome::Cancelled(None)),
            Ok(()) => match confirm(adapter, target) {
                Ok(evidence) => (Phase::LabMediaClosed, Outcome::MediaClosed(evidence)),
                Err(failure) => failed(failure),
            },
        };
        job.phase = phase;
        job.outcome = Some(outcome);
        drop(writer);
        Ok(())
    })
}

fn failed(failure: Failure) -> (Phase, Outcome) {
    (
        Phase::Failed,
        Outcome::MediaCloseFailed(failure.stage, failure.error.raw_os_error()),
    )
}

pub(super) fn admit(path: &std::path::Path, target: &Target) -> (Supervisor, Intent) {
    use crate::{DeviceId, Receipt, RequestId};
    let s = Supervisor::open(path, [1; 16]).unwrap();
    let request = RequestId("media-close-fixture".into());
    let intent = Intent {
        receipt: Receipt {
            job: request.job_id(),
            request,
        },
        device: DeviceId::try_from("fixture".to_owned()).unwrap(),
        profile_revision: 1,
        plan_digest: binding(target).unwrap(),
        source: MediaFingerprint([99; 32]),
        target: target.medium,
        manifest: None,
        boot_id: s.boot_id(),
    };
    s.start(intent.clone(), &|_| Ok(())).unwrap();
    (s, intent)
}

#[test]
fn receipt_archives_exact_evidence_and_duplicate_never_runs() {
    crate::copy_lab::tests::fixture(|src, _| {
        let (s, intent) = admit(src.parent().unwrap(), &TARGET);
        let id = intent.receipt.job;
        let mut adapter = Fixture::new(&TARGET, Fault::None);
        let job = execute(&s, id, &TARGET, &mut adapter).unwrap();
        assert_eq!(job.phase, Phase::LabMediaClosed);
        assert_eq!(
            job.outcome,
            Some(Outcome::MediaClosed(Closed(TARGET, ORDER)))
        );
        let restarted = Supervisor::open(src.parent().unwrap(), [2; 16]).unwrap();
        assert_eq!(restarted.status(id).unwrap(), job);
        let mut fresh = Fixture::new(&TARGET, Fault::None);
        assert_eq!(execute(&restarted, id, &TARGET, &mut fresh).unwrap(), job);
        assert!(fresh.calls.is_empty());
        let wrong = Target {
            attachment: 8,
            ..TARGET
        };
        assert!(execute(&restarted, id, &wrong, &mut fresh).is_err());
        assert!(fresh.calls.is_empty());
    });
}

#[test]
fn failure_receipts_never_contain_closure_evidence() {
    for fault in ORDER.map(Fault::Operation).into_iter().chain([
        Fault::ReplaceBeforeUnmount,
        Fault::ReattachBeforeConfirm,
        Fault::MountRemains,
        Fault::OtherUseAfterUnmount,
    ]) {
        crate::copy_lab::tests::fixture(|src, _| {
            let dir = src.parent().unwrap();
            let (s, intent) = admit(dir, &TARGET);
            let id = intent.receipt.job;
            let job = execute(&s, id, &TARGET, &mut Fixture::new(&TARGET, fault)).unwrap();
            assert_eq!(job.phase, Phase::Failed);
            assert!(matches!(job.outcome, Some(Outcome::MediaCloseFailed(..))));
            assert_eq!(
                Supervisor::open(dir, [2; 16]).unwrap().status(id).unwrap(),
                job
            );
        });
    }
}

struct DuringClose<'a> {
    fixture: Fixture,
    before_sync: &'a dyn Fn(),
}
impl Adapter for DuringClose<'_> {
    fn observe(&mut self) -> io::Result<Observed> {
        self.fixture.observe()
    }
    fn sync(&mut self, target: &Target, volume: Volume) -> io::Result<()> {
        if volume == Volume::Firmware {
            (self.before_sync)();
        }
        self.fixture.sync(target, volume)
    }
    fn unmount(&mut self, target: &Target, volume: Volume) -> io::Result<()> {
        self.fixture.unmount(target, volume)
    }
}

#[test]
fn cancellation_and_duplicate_during_closing_cannot_publish_success() {
    crate::copy_lab::tests::fixture(|src, _| {
        let dir = src.parent().unwrap();
        let (s, intent) = admit(dir, &TARGET);
        let id = intent.receipt.job;
        let second = Supervisor::open(dir, s.boot_id()).unwrap();
        let before_sync = || {
            assert_eq!(second.status(id).unwrap().phase, Phase::Closing);
            let mut other = Fixture::new(&TARGET, Fault::None);
            assert!(execute(&second, id, &TARGET, &mut other).is_err());
            assert!(other.calls.is_empty());
            assert!(second.reconcile(id).is_err());
            second.cancel(id).unwrap();
        };
        let mut adapter = DuringClose {
            fixture: Fixture::new(&TARGET, Fault::None),
            before_sync: &before_sync,
        };
        let job = execute(&s, id, &TARGET, &mut adapter).unwrap();
        assert_eq!(job.phase, Phase::Cancelled);
        assert_eq!(adapter.fixture.calls, ORDER[..5]);
        assert_eq!(second.status(id).unwrap(), job);
    });
}

#[test]
fn worker_loss_requires_reconciliation_without_replaying() {
    crate::copy_lab::tests::fixture(|src, _| {
        let dir = src.parent().unwrap();
        let (s, intent) = admit(dir, &TARGET);
        let id = intent.receipt.job;
        let mut adapter = DuringClose {
            fixture: Fixture::new(&TARGET, Fault::None),
            before_sync: &|| panic!("fixture worker loss"),
        };
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(
                &s,
                id,
                &TARGET,
                &mut adapter
            )))
            .is_err()
        );
        let reopened = Supervisor::open(dir, [2; 16]).unwrap();
        assert_eq!(reopened.status(id).unwrap().phase, Phase::Closing);
        assert_eq!(reopened.reconcile(id).unwrap().phase, Phase::Uncertain);
        let mut other = Fixture::new(&TARGET, Fault::None);
        assert!(execute(&reopened, id, &TARGET, &mut other).is_err());
        assert!(other.calls.is_empty());
    });
}
