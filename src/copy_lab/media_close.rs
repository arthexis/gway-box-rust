//! Adapter contract for closing a synthetic two-volume medium.
mod linux;
mod supervised;

use crate::MediaFingerprint;
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Mount(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Volume {
    Firmware,
    Root,
}

impl Volume {
    fn index(self) -> usize {
        match self {
            Self::Firmware => 0,
            Self::Root => 1,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Target {
    medium: MediaFingerprint,
    attachment: u64,
    mounts: [Mount; 2],
}

#[derive(Debug, Eq, PartialEq)]
struct Observed {
    medium: MediaFingerprint,
    attachment: u64,
    mounts: [Option<Mount>; 2],
    other_use: bool,
}

/// Each operation applies to an identity-bound mount. An implementation
/// must reject stale bindings itself, without reusing a pathname obtained
/// from an earlier observation. Observation must fail on incomplete data.
trait Adapter {
    fn observe(&mut self) -> io::Result<Observed>;
    fn sync(&mut self, target: &Target, volume: Volume) -> io::Result<()>;
    fn unmount(&mut self, target: &Target, volume: Volume) -> io::Result<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Stage {
    Inspect,
    Sync(Volume),
    Unmount(Volume),
    Confirm,
}

#[derive(Debug)]
struct Failure {
    stage: Stage,
    error: io::Error,
}

impl Stage {
    fn run<T>(self, result: io::Result<T>) -> Result<T, Failure> {
        result.map_err(|error| Failure { stage: self, error })
    }

    fn reject(self) -> Failure {
        Failure {
            stage: self,
            error: io::ErrorKind::InvalidData.into(),
        }
    }
}

/// Evidence for the caller's existing terminal receipt, scoped to this
/// observed attachment and the two mounts in the admitted plan.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Closed(Target, [Stage; 6]);

fn close(adapter: &mut impl Adapter, target: &Target) -> Result<Closed, Failure> {
    perform(adapter, target)?;
    confirm(adapter, target)
}

fn perform(adapter: &mut impl Adapter, target: &Target) -> Result<(), Failure> {
    let initial = Stage::Inspect.run(adapter.observe())?;
    if initial.medium != target.medium
        || initial.attachment != target.attachment
        || initial.mounts != target.mounts.map(Some)
        || target.mounts[0] == target.mounts[1]
        || initial.other_use
    {
        return Err(Stage::Inspect.reject());
    }

    for volume in [Firmware, Root] {
        Stage::Sync(volume).run(adapter.sync(target, volume))?;
    }
    for volume in [Firmware, Root] {
        Stage::Unmount(volume).run(adapter.unmount(target, volume))?;
    }

    Ok(())
}

fn confirm(adapter: &mut impl Adapter, target: &Target) -> Result<Closed, Failure> {
    let final_state = Stage::Confirm.run(adapter.observe())?;
    if final_state.medium != target.medium
        || final_state.attachment != target.attachment
        || final_state.mounts != [None, None]
        || final_state.other_use
    {
        return Err(Stage::Confirm.reject());
    }
    Ok(Closed(target.clone(), ORDER))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    None,
    Operation(Stage),
    Interrupted(Stage),
    ReplaceBeforeUnmount,
    ReattachBeforeConfirm,
    MountRemains,
    OtherUseAfterUnmount,
}

struct Fixture {
    state: Observed,
    fault: Fault,
    calls: Vec<Stage>,
}

impl Fixture {
    fn new(target: &Target, fault: Fault) -> Self {
        Self {
            state: Observed {
                medium: target.medium,
                attachment: target.attachment,
                mounts: target.mounts.map(Some),
                other_use: false,
            },
            fault,
            calls: Vec::new(),
        }
    }

    fn step(&mut self, stage: Stage) -> io::Result<()> {
        self.calls.push(stage);
        if self.fault == Fault::Operation(stage) {
            return Err(io::Error::from_raw_os_error(5));
        }
        if self.fault == Fault::Interrupted(stage) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    fn bound(&self, target: &Target, volume: Volume) -> io::Result<()> {
        let index = volume.index();
        if self.state.medium != target.medium
            || self.state.attachment != target.attachment
            || self.state.other_use
            || self.state.mounts[index] != Some(target.mounts[index])
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

impl Adapter for Fixture {
    fn observe(&mut self) -> io::Result<Observed> {
        let stage = if self.calls.is_empty() {
            Stage::Inspect
        } else {
            Stage::Confirm
        };
        self.step(stage)?;
        if stage == Stage::Confirm {
            if self.fault == Fault::ReattachBeforeConfirm {
                self.state.attachment += 1;
            }
            if self.fault == Fault::OtherUseAfterUnmount {
                self.state.other_use = true;
            }
        }
        Ok(Observed {
            medium: self.state.medium,
            attachment: self.state.attachment,
            mounts: self.state.mounts,
            other_use: self.state.other_use,
        })
    }

    fn sync(&mut self, target: &Target, volume: Volume) -> io::Result<()> {
        self.step(Stage::Sync(volume))?;
        self.bound(target, volume)
    }

    fn unmount(&mut self, target: &Target, volume: Volume) -> io::Result<()> {
        self.step(Stage::Unmount(volume))?;
        if self.fault == Fault::ReplaceBeforeUnmount {
            self.state.medium = MediaFingerprint([9; 32]);
        }
        self.bound(target, volume)?;
        if self.fault != Fault::MountRemains {
            self.state.mounts[volume.index()] = None;
        }
        Ok(())
    }
}

const TARGET: Target = Target {
    medium: MediaFingerprint([3; 32]),
    attachment: 7,
    mounts: [Mount(11), Mount(12)],
};

use Stage::{Confirm, Inspect, Sync, Unmount};
use Volume::{Firmware, Root};

const ORDER: [Stage; 6] = [
    Inspect,
    Sync(Firmware),
    Sync(Root),
    Unmount(Firmware),
    Unmount(Root),
    Confirm,
];

#[test]
fn exact_attachment_requires_ordered_sync_unmount_and_confirmation() {
    let mut fixture = Fixture::new(&TARGET, Fault::None);
    assert_eq!(close(&mut fixture, &TARGET).unwrap(), Closed(TARGET, ORDER));
    assert_eq!(fixture.calls, ORDER);
}

#[test]
fn every_operation_error_stops_without_closure_evidence() {
    for (index, stage) in ORDER.into_iter().enumerate() {
        let mut fixture = Fixture::new(&TARGET, Fault::Operation(stage));
        let failure = close(&mut fixture, &TARGET).unwrap_err();
        assert_eq!(failure.stage, stage);
        assert_eq!(failure.error.raw_os_error(), Some(5));
        assert_eq!(fixture.calls, ORDER[..=index]);
    }
}

#[test]
fn wrong_initial_identity_or_mount_topology_prevents_mutation() {
    for case in 0..6 {
        let mut fixture = Fixture::new(&TARGET, Fault::None);
        match case {
            0 => fixture.state.medium = MediaFingerprint([9; 32]),
            1 => fixture.state.mounts.swap(0, 1),
            2 => fixture.state.attachment += 1,
            3 => fixture.state.other_use = true,
            4 => fixture.state.mounts[Root.index()] = None,
            _ => fixture.state.mounts[Root.index()] = Some(TARGET.mounts[0]),
        }
        assert_eq!(close(&mut fixture, &TARGET).unwrap_err().stage, Inspect);
        assert_eq!(fixture.calls, [Inspect]);
    }
}

#[test]
fn replacement_and_unconfirmed_unmount_withhold_closure_evidence() {
    for (fault, expected) in [
        (Fault::ReplaceBeforeUnmount, Unmount(Firmware)),
        (Fault::ReattachBeforeConfirm, Confirm),
        (Fault::MountRemains, Confirm),
        (Fault::OtherUseAfterUnmount, Confirm),
    ] {
        let mut fixture = Fixture::new(&TARGET, fault);
        assert_eq!(close(&mut fixture, &TARGET).unwrap_err().stage, expected);
        if expected == Unmount(Firmware) {
            assert_eq!(fixture.state.mounts, TARGET.mounts.map(Some));
        }
    }
}

#[test]
fn adapter_interruption_preserves_partial_unmount_for_reconciliation() {
    let before_root = Unmount(Root);
    let mut fixture = Fixture::new(&TARGET, Fault::Interrupted(before_root));
    let failure = close(&mut fixture, &TARGET).unwrap_err();
    assert_eq!(failure.stage, before_root);
    assert_eq!(failure.error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fixture.calls, ORDER[..5]);
    assert_eq!(fixture.state.mounts, [None, Some(TARGET.mounts[1])]);
}
