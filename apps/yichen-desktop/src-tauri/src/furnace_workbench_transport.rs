//! The protected Workbench-to-Furnace transport. Not a desktop command.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::SidecarHostRequest;
use yichen_managed_sidecar::{
    MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE, MANAGED_SIDECAR_FURNACE_HOST_ROUTE,
    ManagedSidecarFurnaceError as TransportError, ManagedSidecarFurnaceOperation as Action,
    ManagedSidecarFurnacePort, ManagedSidecarRuntimeWitness,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::channel_state::ChannelOwner;
use super::DesktopLlmWorkbenchState;

const DENIED: &str = "furnace.authority_revoked";
const INVALID: &str = "furnace.request_invalid";
const UNAVAILABLE: &str = "furnace.unavailable";
const UNKNOWN: &str = "furnace.outcome_unknown";
const STALE_GENERATION: &str = "furnace.generation_changed";
const OBSOLETE_SNAPSHOT: &str = "furnace.snapshot_obsolete";
const MAX_SNAPSHOTS: usize = 256;
const CLI_IMAGE_PROMPT_BYTES: usize = 4 * 1024;
const CLI_IMAGE_PNG_BYTES: u64 = 10 * 1024 * 1024;
const FURNACE_ASSET_CHUNK_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CheckpointRejection {
    SessionStateUnavailable,
    SessionMissing,
    RouteMismatch,
    PayloadInvalid,
    WorkbenchWitnessStale,
    IdentityReadFailed,
    IdentityOwnerMismatch,
    IdentityEpochChanged,
    SnapshotStateUnavailable,
    SnapshotMissing,
    BindingInvalid,
    BindingMismatch,
    FurnaceOwnerMismatch,
    WorkbenchGenerationChanged,
    FurnaceGenerationChanged,
    FurnacePortStale,
    FurnacePortMismatch,
    EncodingFailed,
    GateUnavailable,
    GateBusy,
    GateRequestInvalid,
    GateOutcomeUnknown,
    GateRejected,
    IdentityRecheckFailed,
    FurnacePortStaleAfterGate,
    WorkbenchDenied,
    WorkbenchCheckUnavailable,
    GateReplyInvalid,
}

impl CheckpointRejection {
    fn with_error(self, error: impl Into<String>) -> CheckpointFailure {
        CheckpointFailure { reason: self, public_error: error.into() }
    }

    fn denied(self) -> CheckpointFailure {
        self.with_error(DENIED)
    }

    fn code(self) -> &'static str {
        match self {
            Self::SessionStateUnavailable => "furnace.checkpoint.session_state_unavailable",
            Self::SessionMissing => "furnace.checkpoint.session_missing",
            Self::RouteMismatch => "furnace.checkpoint.route_mismatch",
            Self::PayloadInvalid => "furnace.checkpoint.payload_invalid",
            Self::WorkbenchWitnessStale => "furnace.checkpoint.workbench_witness_stale",
            Self::IdentityReadFailed => "furnace.checkpoint.identity_read_failed",
            Self::IdentityOwnerMismatch => "furnace.checkpoint.identity_owner_mismatch",
            Self::IdentityEpochChanged => "furnace.checkpoint.identity_epoch_changed",
            Self::SnapshotStateUnavailable => "furnace.checkpoint.snapshot_state_unavailable",
            Self::SnapshotMissing => "furnace.checkpoint.snapshot_missing",
            Self::BindingInvalid => "furnace.checkpoint.binding_invalid",
            Self::BindingMismatch => "furnace.checkpoint.binding_mismatch",
            Self::FurnaceOwnerMismatch => "furnace.checkpoint.furnace_owner_mismatch",
            Self::WorkbenchGenerationChanged => "furnace.checkpoint.workbench_generation_changed",
            Self::FurnaceGenerationChanged => "furnace.checkpoint.furnace_generation_changed",
            Self::FurnacePortStale => "furnace.checkpoint.furnace_port_stale",
            Self::FurnacePortMismatch => "furnace.checkpoint.furnace_port_mismatch",
            Self::EncodingFailed => "furnace.checkpoint.encoding_failed",
            Self::GateUnavailable => "furnace.checkpoint.gate_unavailable",
            Self::GateBusy => "furnace.checkpoint.gate_busy",
            Self::GateRequestInvalid => "furnace.checkpoint.gate_request_invalid",
            Self::GateOutcomeUnknown => "furnace.checkpoint.gate_outcome_unknown",
            Self::GateRejected => "furnace.checkpoint.gate_rejected",
            Self::IdentityRecheckFailed => "furnace.checkpoint.identity_recheck_failed",
            Self::FurnacePortStaleAfterGate => "furnace.checkpoint.furnace_port_stale_after_gate",
            Self::WorkbenchDenied => "furnace.checkpoint.workbench_denied",
            Self::WorkbenchCheckUnavailable => "furnace.checkpoint.workbench_check_unavailable",
            Self::GateReplyInvalid => "furnace.checkpoint.gate_reply_invalid",
        }
    }
}

struct CheckpointFailure {
    reason: CheckpointRejection,
    public_error: String,
}

impl CheckpointFailure {
    fn gate(error: TransportError) -> Self {
        let reason = match &error {
            TransportError::Unavailable => CheckpointRejection::GateUnavailable,
            TransportError::Busy => CheckpointRejection::GateBusy,
            TransportError::InvalidRequest => CheckpointRejection::GateRequestInvalid,
            TransportError::OutcomeUnknown => CheckpointRejection::GateOutcomeUnknown,
            TransportError::Rejected(_) => CheckpointRejection::GateRejected,
        };
        reason.with_error(map_error(error))
    }

    fn into_error(self) -> String {
        self.public_error
    }

    fn record(self, elapsed: Duration) -> String {
        // Diagnostic codes come only from local branches, never from callback payloads or replies.
        crate::interconnect_debug::record("workbench.furnace.checkpoint_rejected", Some(self.reason.code()),
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX), None, None);
        self.into_error()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum ScopeKind { Catalog, Task, Interactive, InteractiveCli, InteractiveCliImage, Approval, Ocr }

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    kind: ScopeKind,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
}

impl Scope {
    fn is_valid(&self) -> bool {
        valid_id(&self.id) && self.parent_id.as_ref().is_none_or(|id| {
            matches!(self.kind, ScopeKind::Approval | ScopeKind::Interactive | ScopeKind::InteractiveCli
                | ScopeKind::InteractiveCliImage) && valid_id(id)
        }) && (self.kind != ScopeKind::Catalog || matches!(self.id.as_str(), "model-catalog" | "ocr-catalog"))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    person_id: String,
    identity_epoch: String,
    workbench_generation: u64,
    furnace_generation: u64,
    scope: Scope,
}

#[derive(Clone, Debug, Deserialize)]
struct WorkbenchCommand {
    version: u32,
    scope: Scope,
    #[serde(flatten)]
    body: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EffectCheckpoint {
    version: u32,
    binding: Binding,
    snapshot_id: String,
    attempt_id: String,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.')
    })
}

fn bind_digest(body: &Map<String, Value>) -> Result<[u8; 32], &'static str> {
    Ok(Sha256::digest(serde_json::to_vec(body).map_err(|_| INVALID)?).into())
}

fn review_bind_is_valid(kind: ScopeKind, body: &Map<String, Value>) -> bool {
    if kind == ScopeKind::Approval {
        body.get("review_proof").is_some_and(Value::is_object)
            && body.get("review_deadline_ns").and_then(Value::as_i64).is_some_and(|deadline| deadline > 0)
    } else {
        !body.contains_key("review_proof") && !body.contains_key("review_deadline_ns")
    }
}

fn image_research_bind_is_valid(kind: ScopeKind, body: &Map<String, Value>) -> bool {
    body.get("tool_image_research").is_none_or(|value| {
        kind == ScopeKind::Task && value.as_bool() == Some(true)
    })
}

impl WorkbenchCommand {
    fn validate(&self, action: Action) -> Result<(), &'static str> {
        let abandoned = action == Action::Release && self.body.contains_key("abandoned_bind");
        let drawing = self.scope.kind == ScopeKind::InteractiveCliImage;
        let cli = self.scope.kind == ScopeKind::InteractiveCli || drawing;
        let cli_options = action == Action::CliOptions;
        if (cli_options != (self.scope.kind == ScopeKind::InteractiveCli && self.scope.id == "cli-options"))
            || (cli && (self.scope.parent_id.is_some() == cli_options
                || !(matches!(action, Action::CliOptions | Action::Bind | Action::Release | Action::Submit | Action::Read | Action::Cancel)
                    || drawing && action == Action::Asset)))
        {
            return Err(INVALID);
        }
        let fields: &[&str] = match action {
            Action::Catalog => &["cursor", "catalog_generation", "furnace_generation"],
            Action::CliOptions => &[],
            Action::Bind if cli => &["furnace_generation", "cli_id"],
            Action::Bind => &["catalog_generation", "furnace_generation", "routes", "review_proof",
                "review_deadline_ns", "tool_image_research"],
            Action::Release if abandoned => &["furnace_generation", "abandoned_bind"],
            Action::Release => &["snapshot_id"],
            Action::Submit if cli => &["snapshot_id", "attempt_id", "prompt"],
            Action::Submit => &["snapshot_id", "attempt_id", "route", "operation", "input",
                "parameters", "tools", "tool_choice", "stream", "observe_commentary", "timeout_ms",
                "request_timeout_ms", "continuation", "continuations", "request_asset_id", "tool_image_research"],
            Action::Read if cli => &["snapshot_id", "attempt_id", "wait_ms"],
            Action::Read => &["snapshot_id", "attempt_id", "cursor", "wait_ms"],
            Action::Cancel => &["snapshot_id", "attempt_id"],
            Action::Ack => &["snapshot_id", "attempt_id", "terminal_receipt"],
            Action::Asset if drawing => &["snapshot_id", "attempt_id", "asset_id", "direction", "offset"],
            Action::Asset => &["snapshot_id", "attempt_id", "asset_id", "direction", "offset", "header", "data_b64"],
            Action::Check => return Err(DENIED),
        };
        if self.version != 1 || !self.scope.is_valid()
            || (action == Action::Catalog) != (self.scope.kind == ScopeKind::Catalog)
            || self.body.keys().any(|key| !fields.contains(&key.as_str()))
            || action == Action::Bind && (!review_bind_is_valid(self.scope.kind, &self.body)
                || !image_research_bind_is_valid(self.scope.kind, &self.body))
            || (action == Action::Bind || abandoned || self.body.contains_key("furnace_generation")
                || (action == Action::Catalog && self.body.contains_key("cursor")))
                && !self.body.get("furnace_generation").and_then(Value::as_u64).is_some_and(|generation| generation > 0)
            || fields.iter().filter(|key| matches!(**key, "snapshot_id" | "attempt_id" | "asset_id"))
                .any(|key| !self.body.get(*key).and_then(Value::as_str).is_some_and(valid_id))
        {
            return Err(INVALID);
        }
        let cli_id_is_valid = |value: Option<&Value>| {
            match value.and_then(Value::as_str) {
                Some("codex") => true,
                Some("antigravity" | "claude_code") => !drawing,
                _ => false,
            }
        };
        if cli {
            if action == Action::Bind && !cli_id_is_valid(self.body.get("cli_id"))
                || action == Action::Submit && !self.body.get("prompt").and_then(Value::as_str).is_some_and(|prompt| {
                    let limit = if drawing { CLI_IMAGE_PROMPT_BYTES } else { 64 * 1024 };
                    !prompt.trim().is_empty() && prompt.len() <= limit && !prompt.contains('\0')
                })
                || action == Action::Asset && (self.body.get("direction").and_then(Value::as_str) != Some("download")
                    || self.body.get("asset_id").and_then(Value::as_str) != Some("codex-image")
                    || !self.body.get("offset").and_then(Value::as_u64).is_some_and(|offset| {
                        offset < CLI_IMAGE_PNG_BYTES && offset % FURNACE_ASSET_CHUNK_BYTES == 0
                    }))
                || abandoned && !self.body.get("abandoned_bind").and_then(Value::as_object).is_some_and(|original| {
                    original.len() == 1 && cli_id_is_valid(original.get("cli_id"))
                })
            {
                return Err(INVALID);
            }
            return Ok(());
        }
        if action == Action::Submit {
            let as_bool = |field| self.body.get(field).map_or(Ok(false), |value| value.as_bool().ok_or(INVALID));
            let stream = as_bool("stream")?;
            let observe = as_bool("observe_commentary")?;
            if observe && (self.scope.kind != ScopeKind::Interactive
                || self.body.get("operation").and_then(Value::as_str) != Some("chat") || !stream)
            {
                return Err(INVALID);
            }
            if self.body.get("tool_image_research").is_some_and(|value| {
                self.scope.kind != ScopeKind::Task
                    || self.body.get("operation").and_then(Value::as_str) != Some("chat")
                    || self.body.contains_key("request_asset_id")
                    || !value.as_object().is_some_and(|image| {
                        image.len() == 2
                            && image.get("asset_id").and_then(Value::as_str).is_some_and(valid_id)
                            && image.get("prompt").and_then(Value::as_str).is_some_and(|prompt| {
                                !prompt.is_empty() && prompt.len() <= 16_384
                            })
                    })
            }) {
                return Err(INVALID);
            }
        }
        if abandoned && !self.body.get("abandoned_bind").and_then(Value::as_object).is_some_and(|original| {
            original.keys().all(|field| matches!(field.as_str(),
                "catalog_generation" | "routes" | "review_proof" | "review_deadline_ns" | "tool_image_research"))
                && original.get("catalog_generation").and_then(Value::as_u64).is_some_and(|revision| revision > 0)
                && original.get("routes").and_then(Value::as_array).is_some_and(|rows| (1..=2048).contains(&rows.len()))
                && review_bind_is_valid(self.scope.kind, original)
                && image_research_bind_is_valid(self.scope.kind, original)
        }) {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Clone)]
struct FrozenOwner {
    binding: Binding,
    owner: ChannelOwner,
    port: ManagedSidecarFurnacePort,
    pin_identity: Arc<()>,
}

impl FrozenOwner {
    fn matches_owner(&self, other: &Self) -> bool {
        self.binding == other.binding && self.owner == other.owner && self.port.is_same_worker(&other.port)
    }
}

impl EffectCheckpoint {
    fn verify_binding(&self, frozen: &FrozenOwner, owner: &ChannelOwner, identity_epoch: &str,
        workbench_generation: u64, port: &ManagedSidecarFurnacePort) -> Result<(), CheckpointFailure> {
        use CheckpointRejection::*;
        let binding = &frozen.binding;
        if self.version != 1 || !valid_id(&self.attempt_id) {
            return Err(BindingInvalid.denied());
        }
        if binding != &self.binding {
            return Err(BindingMismatch.denied());
        }
        if binding.identity_epoch != identity_epoch || frozen.owner.identity_epoch != owner.identity_epoch {
            return Err(IdentityEpochChanged.denied());
        }
        if binding.furnace_generation != owner.worker_generation || frozen.owner.worker_generation != owner.worker_generation {
            return Err(FurnaceGenerationChanged.denied());
        }
        if binding.person_id != owner.person_id || &frozen.owner != owner {
            return Err(FurnaceOwnerMismatch.denied());
        }
        if binding.workbench_generation != workbench_generation {
            return Err(WorkbenchGenerationChanged.denied());
        }
        if !port.is_current() {
            return Err(FurnacePortStale.denied());
        }
        if !port.is_same_worker(&frozen.port) {
            return Err(FurnacePortMismatch.denied());
        }
        Ok(())
    }
}

#[derive(Default)]
struct BoundSnapshots {
    binds: BTreeMap<Scope, ([u8; 32], FrozenOwner)>,
    values: BTreeMap<String, FrozenOwner>,
    released: BTreeMap<String, Scope>,
}

impl BoundSnapshots {
    fn prune_invalid_ports(&mut self) {
        // This drops only native delivery authority, not a physical attempt or
        // its budget. Revoked generation ports can never become current again.
        self.binds.retain(|_, (_, pinned)| pinned.port.is_current());
        self.values.retain(|_, pinned| pinned.port.is_current());
    }

    fn pin(&mut self, scope: Scope, digest: [u8; 32], expected: u64,
        select: impl FnOnce() -> Result<FrozenOwner, &'static str>) -> Result<(FrozenOwner, bool), &'static str> {
        self.prune_invalid_ports();
        if let Some((original, pinned)) = self.binds.get(&scope) {
            if digest != *original || pinned.binding.furnace_generation != expected {
                return Err("furnace.idempotency_conflict");
            }
            return Ok((pinned.clone(), false));
        }
        let owner = select()?;
        if owner.binding.furnace_generation != expected {
            return Err(STALE_GENERATION);
        }
        if self.binds.len() >= MAX_SNAPSHOTS {
            return Err("furnace.busy");
        }
        self.binds.insert(scope, (digest, owner.clone()));
        Ok((owner, true))
    }

    fn owner_to_abandon(&mut self, scope: &Scope, digest: [u8; 32], expected: u64,
        select: impl FnOnce() -> Result<FrozenOwner, &'static str>) -> Result<FrozenOwner, &'static str> {
        self.prune_invalid_ports();
        if let Some((original, pinned)) = self.binds.get(scope) {
            if digest != *original || pinned.binding.furnace_generation != expected {
                return Err("furnace.idempotency_conflict");
            }
            return Ok(pinned.clone());
        }
        // A lost request need not have reached this mailbox at all. Its
        // original generation can tombstone it, but not acquire a new pin.
        let owner = select()?;
        if owner.binding.furnace_generation != expected {
            return Err(STALE_GENERATION);
        }
        Ok(owner)
    }

    fn same_pin(&self, frozen: &FrozenOwner) -> bool {
        self.binds.get(&frozen.binding.scope).is_some_and(|(_, original)| {
            Arc::ptr_eq(&original.pin_identity, &frozen.pin_identity)
        })
    }

    fn remember_snapshot(&mut self, id: &str, frozen: &FrozenOwner) -> Result<(), &'static str> {
        if !self.same_pin(frozen) || !frozen.port.is_current() || self.released.contains_key(id)
            || self.values.get(id).is_some_and(|original| !original.matches_owner(frozen))
        {
            return Err(UNKNOWN);
        }
        self.values.insert(id.to_owned(), frozen.clone());
        Ok(())
    }

    fn finish_release(&mut self, frozen: &FrozenOwner, digest: Option<[u8; 32]>, id: Option<&str>) -> Result<(), &'static str> {
        let scope = &frozen.binding.scope;
        if self.binds.get(scope).is_some_and(|(original, pinned)| !pinned.matches_owner(frozen)
            || digest.is_some_and(|digest| digest != *original))
            || self.values.iter().any(|(current, owner)| owner.binding.scope == *scope
                && (!owner.matches_owner(frozen) || id != Some(current.as_str())))
            || id.is_some_and(|id| self.values.get(id).is_some_and(|owner| !owner.matches_owner(frozen)))
        {
            return Err(UNKNOWN);
        }
        self.binds.remove(scope);
        if let Some(id) = id {
            self.values.remove(id);
            if self.released.len() >= MAX_SNAPSHOTS && let Some(oldest) = self.released.keys().next().cloned() {
                self.released.remove(&oldest);
            }
            self.released.insert(id.to_owned(), scope.clone());
        }
        Ok(())
    }
}

pub(super) struct WorkbenchFurnaceSession {
    person_id: String,
    identity_epoch: OnceLock<String>,
    witness: ManagedSidecarRuntimeWitness,
    gate: ManagedSidecarFurnacePort,
    snapshots: Mutex<BoundSnapshots>,
}

impl WorkbenchFurnaceSession {
    pub(super) fn new(person_id: String, witness: ManagedSidecarRuntimeWitness, gate: ManagedSidecarFurnacePort) -> Self {
        Self { person_id, identity_epoch: OnceLock::new(), witness, gate, snapshots: Mutex::default() }
    }

    pub(super) fn matches(&self, gate: &ManagedSidecarFurnacePort) -> bool {
        self.gate.is_same_worker(gate)
    }

    fn authenticate(&self, app: &AppHandle) -> Result<AuthenticatedInterconnectScope, CheckpointFailure> {
        if !self.witness.is_current() {
            return Err(CheckpointRejection::WorkbenchWitnessStale.denied());
        }
        let identity = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()
            .map_err(|code| CheckpointRejection::IdentityReadFailed.with_error(code))?
            .filter(|identity| identity.native.owner_person_id == self.person_id)
            .ok_or_else(|| CheckpointRejection::IdentityOwnerMismatch.denied())?;
        if self.identity_epoch.get_or_init(|| identity.epoch.clone()) != &identity.epoch {
            return Err(CheckpointRejection::IdentityEpochChanged.denied());
        }
        Ok(identity)
    }

    fn check_identity(&self, app: &AppHandle, identity: &AuthenticatedInterconnectScope) -> Result<(), CheckpointFailure> {
        if !self.witness.is_current() {
            return Err(CheckpointRejection::WorkbenchWitnessStale.denied());
        }
        app.state::<DesktopIdentityState>().check_interconnect_scope(identity)
            .map_err(|code| CheckpointRejection::IdentityRecheckFailed.with_error(code))
    }

    pub(super) fn workbench_callback(&self, app: &AppHandle, request: &SidecarHostRequest) -> Result<Value, String> {
        if request.parent_request_id != MANAGED_SIDECAR_FURNACE_HOST_ROUTE {
            return Err(DENIED.to_owned());
        }
        let action = Action::from_callback(&request.operation).ok_or(INVALID)?;
        let mut command: WorkbenchCommand = serde_json::from_value(request.payload.clone()).map_err(|_| INVALID)?;
        command.validate(action)?;
        let identity = self.authenticate(app).map_err(CheckpointFailure::into_error)?;
        let expected_generation = command.body.remove("furnace_generation").and_then(|value| value.as_u64());
        let abandoned = command.body.get("abandoned_bind").map(|body| body.as_object().ok_or(INVALID)
            .and_then(bind_digest)).transpose()?;
        let snapshot_id = command.body.get("snapshot_id").and_then(Value::as_str).map(str::to_owned);
        if action == Action::Release && let Some(id) = &snapshot_id
            && self.snapshots.lock().map_err(|_| UNAVAILABLE)?.released.get(id) == Some(&command.scope)
        {
            return Ok(serde_json::json!({"released": true}));
        }
        let create = action == Action::Bind;
        let (frozen, initial_bind) = if let Some(snapshot_id) = &snapshot_id {
            let frozen = self.snapshots.lock().map_err(|_| UNAVAILABLE)?.values.get(snapshot_id).cloned();
            let frozen = frozen.ok_or(if action == Action::Release { OBSOLETE_SNAPSHOT } else { "furnace.snapshot_unavailable" })?;
            if frozen.binding.scope != command.scope || frozen.binding.identity_epoch != identity.epoch {
                return Err(DENIED.to_owned());
            }
            if !frozen.port.is_current() {
                self.snapshots.lock().map_err(|_| UNAVAILABLE)?.prune_invalid_ports();
                return Err(if action == Action::Release { OBSOLETE_SNAPSHOT } else { "furnace.snapshot_unavailable" }.to_owned());
            }
            (frozen, false)
        } else {
            let scope = command.scope.clone();
            let select = || {
                let (owner, port) = app.state::<crate::beichen::DesktopBeichenState>()
                    .workbench_furnace_port(&self.person_id, &identity.epoch).ok_or(UNAVAILABLE)?;
                let binding = Binding { person_id: self.person_id.clone(), identity_epoch: identity.epoch.clone(),
                    workbench_generation: self.witness.worker_generation(), furnace_generation: owner.worker_generation,
                    scope: scope.clone() };
                Ok(FrozenOwner { binding, owner, port, pin_identity: Arc::new(()) })
            };
            if create {
                self.snapshots.lock().map_err(|_| UNAVAILABLE)?.pin(scope.clone(), bind_digest(&command.body)?,
                    expected_generation.ok_or(INVALID)?, select)?
            } else if let Some(digest) = abandoned {
                (self.snapshots.lock().map_err(|_| UNAVAILABLE)?.owner_to_abandon(&scope, digest,
                    expected_generation.ok_or(INVALID)?, select)?, false)
            } else {
                let selected = select()?;
                if expected_generation.is_some_and(|expected| selected.binding.furnace_generation != expected) {
                    return Err(STALE_GENERATION.to_owned());
                }
                (selected, false)
            }
        };
        let FrozenOwner { binding, port, .. } = &frozen;
        let mut result = (|| {
            self.check_identity(app, &identity).map_err(CheckpointFailure::into_error)?;
            if !port.is_current() {
                return Err(UNAVAILABLE.to_owned());
            }
            command.body.insert("version".to_owned(), Value::from(1));
            command.body.insert("binding".to_owned(), serde_json::to_value(binding).map_err(|_| INVALID)?);
            let mut result = port.request(action, Value::Object(command.body), Duration::from_millis(1200)).map_err(map_error)?;
            self.check_identity(app, &identity).map_err(|_| UNKNOWN.to_owned())?;
            if !port.is_current() {
                return Err(UNKNOWN.to_owned());
            }
            if matches!(action, Action::Catalog | Action::CliOptions) {
                result.as_object_mut().ok_or(UNKNOWN)?.insert("furnace_generation".to_owned(), Value::from(binding.furnace_generation));
            }
            Ok(result)
        })();
        if create {
            let mut state = self.snapshots.lock().map_err(|_| UNKNOWN)?;
            if let Ok(reply) = &mut result {
                let id = reply.get("snapshot_id").and_then(Value::as_str).filter(|id| valid_id(id)).ok_or(UNKNOWN)?;
                state.remember_snapshot(id, &frozen)?;
                reply.as_object_mut().ok_or(UNKNOWN)?.insert("furnace_generation".to_owned(), Value::from(binding.furnace_generation));
            } else if initial_bind && result.as_ref().is_err_and(|code| code != UNKNOWN) && port.is_current()
                && state.same_pin(&frozen) && !state.values.values().any(|currently_bound| &currently_bound.binding == binding)
            {
                // Only an exact, known rejection frees the original pin.
                state.binds.remove(&binding.scope);
            }
        } else if action == Action::Release && let Ok(reply) = &result {
            if abandoned.is_some() {
                let fields = reply.as_object().ok_or(UNKNOWN)?;
                if fields.len() != 2 || fields.get("released").and_then(Value::as_bool) != Some(true) {
                    return Err(UNKNOWN.to_owned());
                }
                let id = match fields.get("snapshot_id") {
                    Some(Value::Null) => None,
                    Some(Value::String(id)) if valid_id(id) => Some(id.as_str()),
                    _ => return Err(UNKNOWN.to_owned()),
                };
                self.snapshots.lock().map_err(|_| UNKNOWN)?.finish_release(&frozen, abandoned, id)?;
            } else if reply == &serde_json::json!({"released": true}) {
                let id = snapshot_id.as_deref().ok_or(UNKNOWN)?;
                self.snapshots.lock().map_err(|_| UNKNOWN)?.finish_release(&frozen, None, Some(id))?;
            }
        }
        result
    }

    fn effect_checkpoint(&self, app: &AppHandle, owner: &ChannelOwner,
        port: &ManagedSidecarFurnacePort, request: &SidecarHostRequest) -> Result<Value, CheckpointFailure> {
        use CheckpointRejection::*;
        if request.parent_request_id != MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE || request.operation != "host.furnace.check" {
            return Err(RouteMismatch.denied());
        }
        let checkpoint: EffectCheckpoint = serde_json::from_value(request.payload.clone())
            .map_err(|_| PayloadInvalid.with_error(INVALID))?;
        let identity = self.authenticate(app)?;
        let frozen = self.snapshots.lock().map_err(|_| SnapshotStateUnavailable.with_error(UNAVAILABLE))?
            .values.get(&checkpoint.snapshot_id).cloned().ok_or_else(|| SnapshotMissing.denied())?;
        checkpoint.verify_binding(&frozen, owner, &identity.epoch, self.witness.worker_generation(), port)?;
        let payload = serde_json::to_value(checkpoint).map_err(|_| EncodingFailed.with_error(INVALID))?;
        let result = self.gate.request(Action::Check, payload, Duration::from_millis(1100))
            .map_err(CheckpointFailure::gate)?;
        self.check_identity(app, &identity)?;
        if !port.is_current() {
            return Err(FurnacePortStaleAfterGate.denied());
        }
        validate_workbench_checkpoint(result)
    }
}

fn validate_workbench_checkpoint(result: Value) -> Result<Value, CheckpointFailure> {
    use CheckpointRejection::*;
    if result == serde_json::json!({"allowed": true}) {
        return Ok(result);
    }
    if result == serde_json::json!({"allowed": false}) {
        return Err(WorkbenchDenied.denied());
    }
    let reason = if result == serde_json::json!({"allowed": false, "unavailable": true}) {
        WorkbenchCheckUnavailable
    } else {
        GateReplyInvalid
    };
    Err(reason.with_error("furnace.checkpoint_unavailable"))
}

pub(crate) fn beichen_effect_checkpoint(app: &AppHandle, owner: &ChannelOwner,
    port: &ManagedSidecarFurnacePort, request: &SidecarHostRequest) -> Result<Value, String> {
    use CheckpointRejection::*;
    let started = Instant::now();
    let result = (|| {
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let session = workbench.furnace_session.lock().map_err(|_| SessionStateUnavailable.with_error(UNAVAILABLE))?
            .as_ref().map(Arc::clone).ok_or_else(|| SessionMissing.denied())?;
        session.effect_checkpoint(app, owner, port, request)
    })();
    result.map_err(|failure| failure.record(started.elapsed()))
}

fn map_error(error: TransportError) -> String {
    match error {
        TransportError::Unavailable => UNAVAILABLE.to_owned(),
        TransportError::Busy => "furnace.busy".to_owned(),
        TransportError::InvalidRequest => INVALID.to_owned(),
        TransportError::OutcomeUnknown => UNKNOWN.to_owned(),
        TransportError::Rejected(code) => code,
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use serde_json::json;

    fn validate(action: Action, body: Value) -> Result<(), &'static str> {
        serde_json::from_value::<WorkbenchCommand>(body).map_err(|_| INVALID)?.validate(action)
    }

    #[test]
    fn only_a_positive_checkpoint_permits_dispatch() {
        assert!(validate_workbench_checkpoint(json!({"allowed": true})).is_ok());
        for (reply, reason, code) in [
            (json!({"allowed": false}), CheckpointRejection::WorkbenchDenied, DENIED),
            (json!({"allowed": false, "unavailable": true}),
                CheckpointRejection::WorkbenchCheckUnavailable, "furnace.checkpoint_unavailable"),
            (json!({"allowed": true, "unavailable": true}),
                CheckpointRejection::GateReplyInvalid, "furnace.checkpoint_unavailable"),
        ] {
            let failure = validate_workbench_checkpoint(reply).unwrap_err();
            assert_eq!(failure.reason, reason);
            assert_eq!(failure.into_error(), code);
        }
    }

    #[test]
    fn read_cursor_uses_the_snapshot_while_catalog_cursor_requires_a_generation() {
        for cursor in [0, 17] {
            let mut read = json!({"version": 1, "scope": {"kind": "task", "id": "task-a"},
                "snapshot_id": "snapshot-a", "attempt_id": "attempt-a", "cursor": cursor, "wait_ms": 100});
            assert_eq!(validate(Action::Read, read.clone()), Ok(()));
            read["furnace_generation"] = json!(2);
            assert_eq!(validate(Action::Read, read), Err(INVALID));
        }

        let mut catalog = json!({"version": 1, "scope": {"kind": "catalog", "id": "model-catalog"}});
        assert_eq!(validate(Action::Catalog, catalog.clone()), Ok(()));
        catalog["cursor"] = json!(17);
        catalog["catalog_generation"] = json!(1);
        assert_eq!(validate(Action::Catalog, catalog.clone()), Err(INVALID));
        for bad in [json!(0), json!("2")] {
            catalog["furnace_generation"] = bad;
            assert_eq!(validate(Action::Catalog, catalog.clone()), Err(INVALID));
        }
        catalog["furnace_generation"] = json!(2);
        assert_eq!(validate(Action::Catalog, catalog), Ok(()));
    }

    #[test]
    fn official_text_only_admits_prompt_and_receipt_actions() {
        let catalog = json!({"version": 1, "scope": {"kind": "interactive_cli", "id": "cli-options"}});
        assert_eq!(validate(Action::CliOptions, catalog.clone()), Ok(()));
        assert_eq!(validate(Action::Catalog, catalog), Err(INVALID));
        let scope = json!({"kind": "interactive_cli", "id": "cli-turn-a", "parent_id": "conversation-a"});
        for name in ["codex", "antigravity", "claude_code"] {
            assert_eq!(validate(Action::Bind, json!({"version": 1, "scope": scope.clone(),
                "furnace_generation": 3, "cli_id": name})), Ok(()));
        }
        assert_eq!(validate(Action::Bind, json!({"version": 1, "scope": scope.clone(),
            "furnace_generation": 3, "cli_id": "codex", "routes": []})), Err(INVALID));
        let mut submit = json!({"version": 1, "scope": scope.clone(), "snapshot_id": "snapshot-a",
            "attempt_id": "attempt-a", "prompt": "authorized text"});
        assert_eq!(validate(Action::Submit, submit.clone()), Ok(()));
        submit["scope"] = json!({"kind": "task", "id": "task-a"});
        assert_eq!(validate(Action::Submit, submit), Err(INVALID));
        let receipt = json!({"version": 1, "scope": scope, "snapshot_id": "snapshot-a", "attempt_id": "attempt-a"});
        assert_eq!(validate(Action::Read, receipt.clone()), Ok(()));
        assert_eq!(validate(Action::Cancel, receipt.clone()), Ok(()));
        assert_eq!(validate(Action::Asset, receipt.clone()), Err(INVALID));
        assert_eq!(validate(Action::Ack, receipt), Err(INVALID));
    }

    #[test]
    fn review_deadline_belongs_to_the_original_approval_bind_and_its_abandonment() {
        let approval_id = "a".repeat(32);
        let ordinary = json!({"catalog_generation": 1, "routes": [
            {"channel_id": "channel-a", "model_id": "model-a", "operation": "chat"}
        ]});
        let mut review = ordinary.clone();
        review["review_proof"] = json!({"approval_id": approval_id, "action_sha256": "b".repeat(64),
            "permission_revision": "c".repeat(64)});
        let without_deadline = review.clone();
        review["review_deadline_ns"] = json!(i64::MAX);

        let envelopes = |kind, declaration: &Value| {
            let scope = json!({"kind": kind, "id": approval_id});
            let mut bind = declaration.clone();
            bind["version"] = json!(1);
            bind["scope"] = scope.clone();
            bind["furnace_generation"] = json!(2);
            let abandoned = json!({"version": 1, "scope": scope, "furnace_generation": 2,
                "abandoned_bind": declaration});
            (bind, abandoned)
        };
        let check = |kind, declaration: &Value, expected| {
            let (bind, abandoned) = envelopes(kind, declaration);
            assert_eq!(validate(Action::Bind, bind), expected);
            assert_eq!(validate(Action::Release, abandoned), expected);
        };
        check("approval", &review, Ok(()));
        check("approval", &without_deadline, Err(INVALID));
        let mut without_proof = ordinary.clone();
        without_proof["review_deadline_ns"] = json!(1);
        check("approval", &without_proof, Err(INVALID));
        for bad in [Value::Null, json!(false), json!(0), json!(-1), json!(1.0), json!("1"), json!(1_u64 << 63)] {
            let mut invalid = review.clone();
            invalid["review_deadline_ns"] = bad;
            check("approval", &invalid, Err(INVALID));
        }
        for kind in ["task", "interactive", "ocr"] {
            check(kind, &ordinary, Ok(()));
            check(kind, &without_proof, Err(INVALID));
            check(kind, &review, Err(INVALID));
        }

        let (bind, abandoned) = envelopes("approval", &review);
        let mut command: WorkbenchCommand = serde_json::from_value(bind).unwrap();
        command.body.remove("furnace_generation");
        let digest = bind_digest(&command.body).unwrap();
        assert_eq!(digest, bind_digest(abandoned["abandoned_bind"].as_object().unwrap()).unwrap());
        command.body.insert("review_deadline_ns".to_owned(), json!(1));
        assert_ne!(digest, bind_digest(&command.body).unwrap());
        assert_eq!(validate(Action::Submit, json!({"version": 1, "scope": {"kind": "approval", "id": approval_id},
            "snapshot_id": "snapshot-a", "attempt_id": "attempt-a", "review_deadline_ns": 1})), Err(INVALID));
    }

    #[test]
    fn submit_commentary_matches_the_receiver_mode_and_boolean_contract() {
        let legacy = json!({"version": 1, "scope": {"kind": "interactive", "id": "session-a"},
            "snapshot_id": "snapshot-a", "attempt_id": "attempt-a",
            "route": {"channel_id": "channel-a", "model_id": "model-a"}, "operation": "chat",
            "input": {"messages": []}, "stream": true, "timeout_ms": 120_000});
        assert_eq!(validate(Action::Submit, legacy.clone()), Ok(()));
        let mut interactive = legacy.clone();
        interactive["observe_commentary"] = json!(true);
        assert_eq!(validate(Action::Submit, interactive.clone()), Ok(()));

        for (field, value) in [("scope", json!({"kind": "task", "id": "task-a"})),
            ("operation", json!("tts")), ("stream", json!(false)), ("stream", json!("true")),
            ("unexpected_value", json!(true))]
        {
            let mut invalid = interactive.clone();
            invalid[field] = value;
            assert_eq!(validate(Action::Submit, invalid), Err(INVALID), "{field}");
        }
        let mut missing_stream = interactive.clone();
        missing_stream.as_object_mut().unwrap().remove("stream");
        assert_eq!(validate(Action::Submit, missing_stream), Err(INVALID));
        for bad in [Value::Null, json!(1), json!("true")] {
            let mut invalid = legacy.clone();
            invalid["observe_commentary"] = bad;
            assert_eq!(validate(Action::Submit, invalid), Err(INVALID));
        }
        let mut task = legacy;
        task["scope"]["kind"] = json!("task");
        task["operation"] = json!("tts");
        task["input"] = json!({"text": "synthetic"});
        task["observe_commentary"] = json!(false);
        task.as_object_mut().unwrap().remove("stream");
        assert_eq!(validate(Action::Submit, task), Ok(()));

        // Beichen validates commentary after decoding the uploaded request, not in this envelope.
        assert_eq!(validate(Action::Submit, json!({"version": 1, "scope": {"kind": "interactive", "id": "session-a"},
            "snapshot_id": "snapshot-a", "attempt_id": "attempt-a", "request_asset_id": "request-a"})), Ok(()));
    }

    #[test]
    fn tool_image_research_only_crosses_the_private_task_bridge_as_bounded_metadata() {
        let bind = json!({"version": 1, "scope": {"kind": "task", "id": "task-a"},
            "furnace_generation": 1, "catalog_generation": 1,
            "routes": [{"channel_id": "channel-a", "model_id": "model-a", "operation": "chat"}],
            "tool_image_research": true});
        assert_eq!(validate(Action::Bind, bind.clone()), Ok(()));
        let mut unqualified = bind.clone();
        unqualified["scope"]["kind"] = json!("interactive");
        assert_eq!(validate(Action::Bind, unqualified), Err(INVALID));
        let mut absent = bind;
        absent["tool_image_research"] = json!(false);
        assert_eq!(validate(Action::Bind, absent), Err(INVALID));
        let submit = json!({"version": 1, "scope": {"kind": "task", "id": "task-a"},
            "snapshot_id": "snapshot-a", "attempt_id": "attempt-a", "operation": "chat",
            "tool_image_research": {"asset_id": "owned-copy", "prompt": "Investigate the measurement table."}});
        assert_eq!(validate(Action::Submit, submit.clone()), Ok(()));
        for (field, value) in [("asset_id", json!("../path")), ("prompt", json!("")), ("sha256", json!("not-a-wire-field"))] {
            let mut invalid = submit.clone();
            invalid["tool_image_research"][field] = value;
            assert_eq!(validate(Action::Submit, invalid), Err(INVALID), "{field}");
        }
    }

    #[test]
    fn official_drawing_only_admits_codex_prompts_and_read_only_image_chunks() {
        let scope = json!({"kind": "interactive_cli_image", "id": "drawing-a", "parent_id": "conversation-a"});
        let mut bind = json!({"version": 1, "scope": scope.clone(), "furnace_generation": 1, "cli_id": "codex"});
        assert_eq!(validate(Action::Bind, bind.clone()), Ok(()));
        bind["cli_id"] = json!("claude_code");
        assert_eq!(validate(Action::Bind, bind), Err(INVALID));
        let submit = json!({"version": 1, "scope": scope.clone(), "snapshot_id": "snapshot-a", "attempt_id": "attempt-a",
            "prompt": "Draw a bicycle"});
        assert_eq!(validate(Action::Submit, submit.clone()), Ok(()));
        for (key, value) in [("prompt", json!("\u{96ea}".repeat(1366))), ("input", json!({"path": "secret.png"})),
            ("scope", json!({"kind": "interactive_cli_image", "id": "drawing-a"}))]
        {
            let mut invalid = submit.clone();
            invalid[key] = value;
            assert_eq!(validate(Action::Submit, invalid), Err(INVALID), "{key}");
        }
        let asset = json!({"version": 1, "scope": scope, "snapshot_id": "snapshot-a", "attempt_id": "attempt-a",
            "asset_id": "codex-image", "direction": "download", "offset": FURNACE_ASSET_CHUNK_BYTES});
        assert_eq!(validate(Action::Asset, asset.clone()), Ok(()));
        for (key, value) in [("asset_id", json!("another-image")), ("direction", json!("upload")), ("offset", json!(1)),
            ("offset", json!(CLI_IMAGE_PNG_BYTES)), ("data_b64", json!("YQ==")),
            ("scope", json!({"kind": "interactive_cli", "id": "drawing-a", "parent_id": "conversation-a"}))]
        {
            let mut invalid = asset.clone();
            invalid[key] = value;
            assert_eq!(validate(Action::Asset, invalid), Err(INVALID), "{key}");
        }
    }

    #[test]
    fn checkpoint_diagnostic_distinguishes_rejections_without_recording_wire_errors() {
        let private_error = "synthetic.private_gate_error_should_not_appear";
        let (errors, exported) = crate::interconnect_debug::capture_records(|| [
            CheckpointRejection::SnapshotMissing.denied().record(Duration::ZERO),
            CheckpointRejection::WorkbenchDenied.denied().record(Duration::ZERO),
            CheckpointFailure::gate(TransportError::Rejected(private_error.into())).record(Duration::ZERO),
        ]);
        assert_eq!(errors, [DENIED, DENIED, private_error]);
        assert!(!exported.contains(private_error));
        let report: Value = serde_json::from_str(&exported).unwrap();
        let records = report["records"].as_array().unwrap();
        assert_eq!(records.len(), 3);
        for (record, code) in records.iter().zip(["furnace.checkpoint.snapshot_missing",
            "furnace.checkpoint.workbench_denied", "furnace.checkpoint.gate_rejected"])
        {
            assert_eq!(record["stage"], "workbench.furnace.checkpoint_rejected");
            assert_eq!(record["code"], code);
            assert!(record["correlation_id"].is_null() && record["endpoint"].is_null());
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{fs, path::{Path, PathBuf}, process::Command};
    use yichen_managed_sidecar::{ManagedSidecarConfig, ManagedSidecarManager, ManagedSidecarProfile,
        ManagedSidecarStartOutcome, ManagedSidecarSupervisionPolicy};
    use yichen_runtime::StopReason;

    struct FixtureRoot(PathBuf);

    impl Drop for FixtureRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn replacement_reclaims_full_native_capacity_without_rebinding_an_original_scope() {
        let root = FixtureRoot(std::env::temp_dir().join(format!("furnace-native-pin-{}", crate::ipc::random_hex(8).unwrap())));
        fs::create_dir(&root.0).unwrap();
        let program = root.0.join("runtime");
        let resources = program.join("_internal");
        fs::create_dir_all(&resources).unwrap();
        let fixture = program.join("beichen-fixture.exe");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../crates/yichen-managed-sidecar/tests/fixtures/managed_sidecar_protocol_fixture.rs");
        assert!(Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition=2021", "-o"]).arg(&fixture).arg(source).status().unwrap().success());
        let budget = Duration::from_secs(2);
        let profile = ManagedSidecarProfile::new("beichen.sidecar", "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN",
            "fixture.sidecar.v1", "fixture.sidecar").unwrap().with_supervised_bootstrap("fixture.supervised.v1",
                ManagedSidecarSupervisionPolicy::new(budget, budget, budget, budget, 3, budget, budget, budget).unwrap()).unwrap();
        let config = ManagedSidecarConfig::new(profile, &fixture, resources, root.0.join("data"))
            .unwrap().with_startup_option("--fixture-plan", "sequence").unwrap().with_furnace_control().unwrap();
        let mut manager = ManagedSidecarManager::new(config).unwrap();
        let start = |manager: &mut ManagedSidecarManager| {
            assert_eq!(manager.start().unwrap(), ManagedSidecarStartOutcome::CoreStarted);
            manager.begin_supervised_load("a".repeat(32), "b".repeat(64)).unwrap();
            manager.health().unwrap();
            manager.grant_supervised_effects("c".repeat(64)).unwrap();
            manager.health().unwrap();
            manager.furnace_port().unwrap()
        };
        let old = start(&mut manager);
        let make_scope = |index| Scope { kind: ScopeKind::Task, id: format!("task-{index}"), parent_id: None };
        let frozen = |port: &ManagedSidecarFurnacePort, worker_generation, scope: Scope| FrozenOwner {
            binding: Binding { person_id: "fixture-person".into(), identity_epoch: "original-identity".into(),
                workbench_generation: 1, furnace_generation: worker_generation, scope },
            owner: ChannelOwner { person_id: "fixture-person".into(), identity_epoch: 1, worker_generation },
            port: port.clone(),
            pin_identity: Arc::new(()),
        };
        let expected = frozen(&old, 1, make_scope(0));
        let checkpoint = EffectCheckpoint { version: 1, binding: expected.binding.clone(),
            snapshot_id: "original-snapshot".into(), attempt_id: "original-attempt".into() };
        let verify = |owner, epoch, generation, port| checkpoint.verify_binding(&expected, owner, epoch, generation, port);
        assert!(verify(&expected.owner, "original-identity", 1, &old).is_ok());
        assert_eq!(verify(&expected.owner, "other-identity", 1, &old).unwrap_err().reason,
            CheckpointRejection::IdentityEpochChanged);
        assert_eq!(verify(&expected.owner, "original-identity", 2, &old).unwrap_err().reason,
            CheckpointRejection::WorkbenchGenerationChanged);
        let mut other_owner = expected.owner.clone();
        other_owner.worker_generation += 1;
        assert_eq!(verify(&other_owner, "original-identity", 1, &old).unwrap_err().reason,
            CheckpointRejection::FurnaceGenerationChanged);
        let mut pins = BoundSnapshots::default();
        let digest = Sha256::digest(br#"{"catalog_generation":1}"#).into();
        for index in 0..MAX_SNAPSHOTS {
            let scope = make_scope(index);
            let (pin, initial) = pins.pin(scope.clone(), digest, 1, || Ok(frozen(&old, 1, scope))).unwrap();
            assert!(initial);
            if index > 0 {
                pins.values.insert(format!("snapshot-{index}"), pin);
            }
        }
        // Old scope zero simulates an original admitted bind whose ACK was lost.
        assert!(!pins.pin(make_scope(0), digest, 1, || Err(UNAVAILABLE)).unwrap().1);
        assert_eq!(pins.pin(make_scope(999), digest, 1, || Err(UNAVAILABLE)).err(), Some(UNAVAILABLE));
        assert_eq!(pins.binds.len(), MAX_SNAPSHOTS, "unavailability is not revocation evidence");
        manager.stop(StopReason::UserRequest).unwrap();
        let new = start(&mut manager);
        assert!(!old.is_current() && new.is_current() && !old.is_same_worker(&new));
        assert_eq!(verify(&expected.owner, "original-identity", 1, &old).unwrap_err().reason,
            CheckpointRejection::FurnacePortStale);
        assert_eq!(verify(&expected.owner, "original-identity", 1, &new).unwrap_err().reason,
            CheckpointRejection::FurnacePortMismatch);
        assert_eq!(pins.pin(make_scope(0), digest, 1, || Ok(frozen(&new, 2, make_scope(0)))).err(), Some(STALE_GENERATION));
        assert!(pins.values.is_empty() && pins.binds.is_empty());
        assert!(pins.pin(make_scope(999), digest, 2, || Ok(frozen(&new, 2, make_scope(999)))).unwrap().1);

        let declaration = serde_json::json!({"catalog_generation": 1, "routes": [
            {"channel_id": "original-channel", "model_id": "original-model", "operation": "chat"}
        ]});
        let scope = make_scope(1000);
        let release = serde_json::json!({"version": 1, "scope": scope,
            "furnace_generation": 2, "abandoned_bind": declaration});
        let command: WorkbenchCommand = serde_json::from_value(release.clone()).unwrap();
        command.validate(Action::Release).unwrap();
        for (key, value) in [("furnace_generation", Value::from(0)), ("snapshot_id", Value::from("other-scope"))] {
            let mut invalid = release.clone();
            invalid[key] = value;
            assert_eq!(serde_json::from_value::<WorkbenchCommand>(invalid).unwrap().validate(Action::Release), Err(INVALID));
        }
        let original_digest = bind_digest(declaration.as_object().unwrap()).unwrap();
        let count_before = pins.binds.len();
        let unpinned = pins.owner_to_abandon(&scope, original_digest, 2, || Ok(frozen(&new, 2, scope.clone()))).unwrap();
        assert_eq!(pins.binds.len(), count_before, "release-only selection cannot allocate a Bind");
        let late_bind = pins.pin(scope.clone(), original_digest, 2, || Ok(frozen(&new, 2, scope.clone()))).unwrap().0;
        assert_eq!(pins.owner_to_abandon(&scope, [0; 32], 2, || panic!("must not select new owner")).err(),
            Some("furnace.idempotency_conflict"));
        assert_eq!(pins.owner_to_abandon(&scope, original_digest, 1, || panic!("must not select new owner")).err(),
            Some("furnace.idempotency_conflict"));
        pins.finish_release(&unpinned, Some(original_digest), None).unwrap();
        assert_eq!(pins.remember_snapshot("late-bind-reply", &late_bind), Err(UNKNOWN));

        let bound = pins.pin(scope.clone(), original_digest, 2, || Ok(frozen(&new, 2, scope.clone()))).unwrap().0;
        pins.remember_snapshot("original-snapshot", &bound).unwrap();
        let original = pins.owner_to_abandon(&scope, original_digest, 2, || panic!("must keep pinned owner")).unwrap();
        assert_eq!(pins.finish_release(&original, Some(original_digest), None), Err(UNKNOWN));
        pins.finish_release(&original, Some(original_digest), Some("original-snapshot")).unwrap();
        assert_eq!(pins.remember_snapshot("original-snapshot", &bound), Err(UNKNOWN));
        assert_eq!(pins.owner_to_abandon(&scope, original_digest, 1, || Ok(frozen(&new, 2, scope.clone()))).err(),
            Some(STALE_GENERATION));
        manager.stop(StopReason::UserRequest).unwrap();
    }
}
