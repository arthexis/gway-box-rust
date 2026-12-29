//! Local recovery contracts. The only worker is a simulation without media access.
use serde::{Deserialize, Serialize};

pub mod profile;
pub mod supervisor;
pub mod systemd;
pub use profile::{DeviceId, Override, Profile, Rule, Selection, Template};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RequestId(pub String);

/// Local identifier, independent of the syntax of Remote request IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct JobId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MediaFingerprint(pub [u8; 32]);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub request: RequestId,
    pub job: JobId,
}

/// Bind the accepted operation to one plan and one medium across process loss.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub receipt: Receipt,
    pub device: DeviceId,
    pub profile_revision: u64,
    pub plan_digest: [u8; 32],
    pub source: MediaFingerprint,
    pub target: MediaFingerprint,
    pub boot_id: [u8; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    Admitted,
    Inspecting,
    /// Durable before the first possible write.
    Preparing,
    Copying,
    Closing,
    /// Both filesystems closed and unmounted, independently of physical acceptance.
    Closed,
    /// Fixture completed without copying anything. Never evidence of safe removal.
    Simulated,
    Failed,
    Cancelled,
    Uncertain,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub intent: Intent,
    pub phase: Phase,
    pub cancel_requested: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Recovery {
    RecheckReadOnly,
    Reconcile,
    ReturnResult,
}

impl Job {
    /// Only after proving there is no live worker. This never authorizes a write.
    pub fn after_worker_loss(&self, current_boot: [u8; 16]) -> Recovery {
        match self.phase {
            phase if phase.terminal() => Recovery::ReturnResult,
            Phase::Admitted | Phase::Inspecting
                if self.intent.boot_id == current_boot && !self.cancel_requested =>
            {
                Recovery::RecheckReadOnly
            }
            _ => Recovery::Reconcile,
        }
    }
}

// P2 is deliberately absent from installed binaries and the supervisor.
#[cfg(test)]
mod copy_lab;
