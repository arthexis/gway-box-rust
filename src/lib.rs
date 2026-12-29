//! In-memory contracts only. No authority, storage, service or media access.
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection {
    Include,
    Exclude,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rule {
    pub path: PathBuf,
    pub selection: Selection,
    pub required: bool,
}

/// Keys are stable resource IDs. The full previous template is the merge base.
pub struct Template {
    pub version: String,
    pub rules: BTreeMap<String, Rule>,
}

/// Missing fields inherit. Explicit decisions survive equality with the default.
#[derive(Default)]
pub struct Override {
    pub path: Option<PathBuf>,
    pub selection: Option<Selection>,
}

pub struct Profile {
    pub device: DeviceId,
    pub revision: u64,
    pub base: Template,
    pub overrides: BTreeMap<String, Override>,
    pub local: BTreeMap<String, Rule>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceId(pub String);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestId(pub String);

/// Local identifier, independent of the syntax of Remote request IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MediaFingerprint(pub [u8; 32]);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Receipt {
    pub request: RequestId,
    pub job: JobId,
}

/// Bind the accepted operation to one plan and one medium across process loss.
pub struct Intent {
    pub receipt: Receipt,
    pub device: DeviceId,
    pub profile_revision: u64,
    pub plan_digest: [u8; 32],
    pub source: MediaFingerprint,
    pub target: MediaFingerprint,
    pub boot_id: [u8; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Admitted,
    Inspecting,
    /// Durable before the first possible write.
    Preparing,
    Copying,
    Closing,
    /// Both filesystems closed and unmounted, independently of physical acceptance.
    Closed,
    Failed,
    Cancelled,
    Uncertain,
}

pub struct Job {
    pub intent: Intent,
    pub phase: Phase,
    pub cancel_requested: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recovery {
    RecheckReadOnly,
    Reconcile,
    ReturnResult,
}

impl Job {
    /// Only after proving there is no live worker. This never authorizes a write.
    pub fn after_worker_loss(&self, current_boot: [u8; 16]) -> Recovery {
        match self.phase {
            Phase::Closed | Phase::Failed | Phase::Cancelled => Recovery::ReturnResult,
            Phase::Admitted | Phase::Inspecting
                if self.intent.boot_id == current_boot && !self.cancel_requested =>
            {
                Recovery::RecheckReadOnly
            }
            _ => Recovery::Reconcile,
        }
    }
}
