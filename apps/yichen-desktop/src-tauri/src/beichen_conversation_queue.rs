use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(windows)]
use yichen_webview_native::durable_move;

const CANCELLATION_POLL: Duration = Duration::from_millis(100);
const LEDGER_SCHEMA_VERSION: u16 = 1;
const MAX_LEDGER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RECORD_BYTES: usize = 512 * 1024;
const MAX_QUARANTINED_RECORDS: usize = 64;
const MAX_PENDING_NATIVE_RESETS: usize = 64;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DurableConversationRecord {
    pub(crate) request_id: String,
    pub(crate) person_id: String,
    pub(crate) identity_epoch: u64,
    pub(crate) worker_generation: u64,
    pub(crate) repair_mode: bool,
    pub(crate) trace: yichen_contracts::TraceContext,
    pub(crate) payload: Value,
    pub(crate) created_at_unix_ms: u64,
}

impl DurableConversationRecord {
    fn validate(&self) -> Result<(), &'static str> {
        if !valid_request_id(&self.request_id)
            || !valid_person_id(&self.person_id)
            || self.identity_epoch == 0
            || self.worker_generation == 0
            || self.trace.validate().is_err()
            || !self.payload.is_object()
            || contains_local_path_key(&self.payload)
        {
            return Err("beichen.conversation_queue_record_invalid");
        }
        let bytes =
            serde_json::to_vec(self).map_err(|_| "beichen.conversation_queue_record_invalid")?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err("beichen.conversation_queue_record_invalid");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DurableConversationLedger {
    schema_version: u16,
    records: Vec<Value>,
    #[serde(default)]
    quarantined: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_native_reset_owners: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct QuarantinedConversationRecord {
    quarantined_at_unix_ms: u64,
    reason: String,
    record: Value,
}

#[derive(Default)]
struct AdmissionState {
    active_request_id: Option<String>,
    pending_request_ids: VecDeque<String>,
}

impl AdmissionState {
    fn contains(&self, request_id: &str) -> bool {
        self.active_request_id.as_deref() == Some(request_id)
            || self.pending_request_ids.iter().any(|pending| pending == request_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BeichenConversationActivity {
    pub(crate) active_requests: u32,
    pub(crate) pending_requests: u32,
}

/// Serializes Desktop-to-Beichen protocol exchanges without rejecting messages
/// that arrive while the single sidecar transport is already in use.
pub(crate) struct BeichenConversationAdmission {
    capacity: usize,
    ledger_path: Option<PathBuf>,
    state: Mutex<AdmissionState>,
    wake: Condvar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DurableAdmission {
    Enqueued,
    Existing,
}

impl BeichenConversationAdmission {
    #[cfg(test)]
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            ledger_path: None,
            state: Mutex::new(AdmissionState::default()),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn new_persistent(capacity: usize, ledger_path: PathBuf) -> Self {
        Self {
            capacity,
            ledger_path: Some(ledger_path),
            state: Mutex::new(AdmissionState::default()),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn enqueue(&self, request_id: &str) -> Result<(), &'static str> {
        let mut state = self.lock_state()?;
        self.check_enqueue(&state, request_id)?;
        state.pending_request_ids.push_back(request_id.to_owned());
        self.wake.notify_all();
        Ok(())
    }

    pub(crate) fn enqueue_durable(
        &self,
        record: &DurableConversationRecord,
    ) -> Result<DurableAdmission, &'static str> {
        record.validate()?;
        let mut state = self.lock_state()?;
        if state.active_request_id.as_deref() == Some(&record.request_id)
            || state
                .pending_request_ids
                .iter()
                .any(|pending| pending == &record.request_id)
        {
            return self.reconcile_existing_record(record);
        }
        self.check_capacity(&state)?;
        let _persisted = self.append_record(record)?;
        state
            .pending_request_ids
            .push_back(record.request_id.clone());
        self.wake.notify_all();
        Ok(DurableAdmission::Enqueued)
    }

    pub(crate) fn reconcile_durable(
        &self,
        request_id: &str,
        person_id: &str,
        repair_mode: bool,
        payload: &Value,
    ) -> Result<DurableAdmission, &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Err("beichen.request_conflict");
        };
        let state = self.lock_state()?;
        let present = state.active_request_id.as_deref() == Some(request_id)
            || state
                .pending_request_ids
                .iter()
                .any(|pending| pending == request_id);
        if !present {
            return Err("beichen.request_not_found");
        }
        let ledger = load_ledger(path)?;
        reconcile_record_values(&ledger, request_id, person_id, repair_mode, payload)
    }

    #[cfg(test)]
    pub(crate) fn recover(&self) -> Result<Vec<DurableConversationRecord>, &'static str> {
        self.recover_matching(|_| true)
    }

    pub(crate) fn recover_repair(
        &self,
        person_id: &str,
    ) -> Result<Vec<DurableConversationRecord>, &'static str> {
        self.recover_matching(|value| {
            value.get("person_id").and_then(Value::as_str) == Some(person_id)
                && value.get("repair_mode").and_then(Value::as_bool) == Some(true)
        })
    }

    fn recover_matching(
        &self,
        include_record: impl Fn(&Value) -> bool,
    ) -> Result<Vec<DurableConversationRecord>, &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(Vec::new());
        };
        let mut state = self.lock_state()?;
        if state.active_request_id.is_some() || !state.pending_request_ids.is_empty() {
            return Err("beichen.conversation_queue_recovery_busy");
        }
        let mut ledger = load_ledger_resilient(path)?;
        let mut recovered = Vec::new();
        let mut retained = Vec::new();
        let mut changed = false;
        let persisted_records = std::mem::take(&mut ledger.records);
        for value in persisted_records {
            if !include_record(&value) {
                retained.push(value);
                continue;
            }
            match serde_json::from_value::<DurableConversationRecord>(value.clone()) {
                Ok(record)
                    if record.validate().is_ok()
                        && !recovered.iter().any(|item: &DurableConversationRecord| {
                            item.request_id == record.request_id
                        })
                        && recovered.len() < self.capacity =>
                {
                    retained.push(value);
                    recovered.push(record);
                }
                _ => {
                    changed = true;
                    quarantine_record(
                        &mut ledger.quarantined,
                        value,
                        "beichen.conversation_queue_record_invalid",
                    );
                }
            }
        }
        ledger.records = retained;
        if changed {
            persist_ledger(path, &ledger)?;
        }
        state.pending_request_ids.extend(
            recovered.iter().map(|record| record.request_id.clone()),
        );
        if !recovered.is_empty() {
            self.wake.notify_all();
        }
        Ok(recovered)
    }

    pub(crate) fn quarantine(
        &self,
        request_id: &str,
        reason: &'static str,
    ) -> Result<(), &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(());
        };
        let mut state = self.lock_state()?;
        let mut ledger = load_ledger(path)?;
        let Some(index) = ledger
            .records
            .iter()
            .position(|value| value.get("request_id").and_then(Value::as_str) == Some(request_id))
        else {
            return Err("beichen.request_not_found");
        };
        let record = ledger.records.remove(index);
        quarantine_record(&mut ledger.quarantined, record, reason);
        persist_ledger(path, &ledger)?;
        remove_from_state(&mut state, request_id);
        self.wake.notify_all();
        Ok(())
    }

    pub(crate) fn reset_native_owner_for_reload(
        &self,
        person_id: &str,
        process_request_ids: &[String],
        publish_cancelled: impl FnMut(&DurableConversationRecord) -> Result<(), &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        self.retire_native_owner(person_id, Some(process_request_ids), publish_cancelled)
    }

    pub(crate) fn retire_unleased_native_owner(
        &self,
        person_id: &str,
        publish_cancelled: impl FnMut(&DurableConversationRecord) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        self.retire_native_owner(person_id, None, publish_cancelled)
            .map(|_| ())
    }

    fn retire_native_owner(
        &self,
        person_id: &str,
        reload_request_ids: Option<&[String]>,
        mut publish_cancelled: impl FnMut(&DurableConversationRecord) -> Result<(), &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let reloading = reload_request_ids.is_some();
        let mut state = self.lock_state()?;
        let mut cancelled_ids = reload_request_ids.unwrap_or_default().to_vec();
        let mut durable_cancelled_ids = Vec::new();
        if let Some(path) = self.ledger_path.as_deref() {
            let mut ledger = load_ledger_resilient(path)?;
            if reloading
                && !ledger.pending_native_reset_owners.iter().any(|owner| owner == person_id)
            {
                if ledger.pending_native_reset_owners.len() >= MAX_PENDING_NATIVE_RESETS {
                    return Err("beichen.conversation_queue_full");
                }
                ledger
                    .pending_native_reset_owners
                    .push(person_id.to_owned());
                // This ledger is outside the canonical profile rollback. Keep
                // the approved intent until the replacement generation is ready.
                persist_ledger(path, &ledger)?;
            }
            let mut retained = Vec::new();
            let mut published_ids = HashSet::new();
            let mut changed = false;
            for value in std::mem::take(&mut ledger.records) {
                let owner = value.get("person_id").and_then(Value::as_str);
                let owns_record = owner == Some(person_id);
                if owner.is_some_and(valid_person_id)
                    && (!owns_record || value.get("repair_mode").and_then(Value::as_bool) == Some(true))
                {
                    retained.push(value);
                    continue;
                }
                let request_id = value.get("request_id").and_then(Value::as_str);
                // On a cold boundary, only records without a live FIFO slot are
                // ambiguous. A Stop in this process still belongs to its worker.
                if owns_record && !reloading && request_id.is_some_and(|id| state.contains(id)) {
                    retained.push(value);
                    continue;
                }
                changed = true;
                if let Some(request_id) = request_id.filter(|id| owns_record && valid_request_id(id)) {
                    cancelled_ids.push(request_id.to_owned());
                }
                let reason = match serde_json::from_value::<DurableConversationRecord>(value.clone()) {
                    Ok(record) if record.validate().is_ok() && !published_ids.contains(&record.request_id) => {
                        match publish_cancelled(&record) {
                            Ok(()) => {
                                published_ids.insert(record.request_id.clone());
                                durable_cancelled_ids.push(record.request_id);
                                if reloading {
                                    "beichen.native_conversation_reset"
                                } else {
                                    "beichen.native_conversation_cold_start"
                                }
                            }
                            Err(code @ ("beichen.conversation_terminal_request_invalid"
                                | "beichen.conversation_terminal_delivery_invalid"
                                | "beichen.conversation_terminal_delivery_conflict")) => code,
                            Err(code) => return Err(code),
                        }
                    }
                    _ => "beichen.conversation_queue_record_invalid",
                };
                quarantine_record(&mut ledger.quarantined, value, reason);
            }
            // Terminal durability precedes removing ingress. A failed publication
            // leaves ingress intact for another cleanup, never for model replay.
            ledger.records = retained;
            if changed {
                persist_ledger(path, &ledger)?;
            }
        }
        for request_id in cancelled_ids {
            remove_from_state(&mut state, &request_id);
        }
        self.wake.notify_all();
        Ok(durable_cancelled_ids)
    }

    pub(crate) fn pending_native_owner_reset(&self, person_id: &str) -> Result<bool, &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(false);
        };
        let _state = self.lock_state()?;
        Ok(load_ledger(path)?
            .pending_native_reset_owners
            .iter()
            .any(|owner| owner == person_id))
    }

    pub(crate) fn complete_native_owner_reset(&self, person_id: &str) -> Result<(), &'static str> {
        if !valid_person_id(person_id) {
            return Err("beichen.person_id_invalid");
        }
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(());
        };
        let _state = self.lock_state()?;
        let mut ledger = load_ledger(path)?;
        let previous_count = ledger.pending_native_reset_owners.len();
        ledger
            .pending_native_reset_owners
            .retain(|owner| owner != person_id);
        if ledger.pending_native_reset_owners.len() != previous_count {
            persist_ledger(path, &ledger)?;
        }
        Ok(())
    }

    /// Releases a recovered request from the process-local admission queue
    /// while retaining its durable record for a later recovery attempt.
    pub(crate) fn defer_recovered(&self, request_id: &str) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let state = poisoned.into_inner();
                self.state.clear_poison();
                state
            }
        };
        remove_from_state(&mut state, request_id);
        self.wake.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn pending_durable_records(
        &self,
    ) -> Result<Vec<DurableConversationRecord>, &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(Vec::new());
        };
        let _state = self.lock_state()?;
        let ledger = load_ledger(path)?;
        ledger
            .records
            .into_iter()
            .map(|value| {
                let record = serde_json::from_value::<DurableConversationRecord>(value)
                    .map_err(|_| "beichen.conversation_queue_storage_invalid")?;
                record
                    .validate()
                    .map_err(|_| "beichen.conversation_queue_storage_invalid")?;
                Ok(record)
            })
            .collect()
    }

    fn check_enqueue(&self, state: &AdmissionState, request_id: &str) -> Result<(), &'static str> {
        if state.active_request_id.as_deref() == Some(request_id)
            || state
                .pending_request_ids
                .iter()
                .any(|pending| pending == request_id)
        {
            return Err("beichen.request_duplicate");
        }
        self.check_capacity(state)
    }

    fn check_capacity(&self, state: &AdmissionState) -> Result<(), &'static str> {
        let occupied =
            state.pending_request_ids.len() + usize::from(state.active_request_id.is_some());
        if occupied >= self.capacity {
            return Err("beichen.conversation_queue_full");
        }
        Ok(())
    }

    pub(crate) fn wait_for_turn(
        &self,
        request_id: &str,
        cancellation: &AtomicBool,
    ) -> Result<(), &'static str> {
        self.wait_for_turn_inner(request_id, cancellation, None)
    }

    pub(crate) fn wait_for_turn_until(
        &self,
        request_id: &str,
        cancellation: &AtomicBool,
        deadline: Instant,
    ) -> Result<(), &'static str> {
        self.wait_for_turn_inner(request_id, cancellation, Some(deadline))
    }

    fn wait_for_turn_inner(
        &self,
        request_id: &str,
        cancellation: &AtomicBool,
        deadline: Option<Instant>,
    ) -> Result<(), &'static str> {
        let mut state = self.state.lock().map_err(|_| "beichen.state_unavailable")?;
        loop {
            if cancellation.load(Ordering::Acquire) {
                return Err("beichen.request_cancelled");
            }
            if state.active_request_id.as_deref() == Some(request_id) {
                return Ok(());
            }
            let queued = state
                .pending_request_ids
                .iter()
                .any(|pending| pending == request_id);
            if !queued {
                return Err("beichen.request_not_found");
            }
            if state.active_request_id.is_none()
                && state.pending_request_ids.front().map(String::as_str) == Some(request_id)
            {
                state.pending_request_ids.pop_front();
                state.active_request_id = Some(request_id.to_owned());
                return Ok(());
            }
            let wait_for = match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err("beichen.request_timed_out");
                    }
                    CANCELLATION_POLL.min(remaining)
                }
                None => CANCELLATION_POLL,
            };
            let (next, _) = self
                .wake
                .wait_timeout(state, wait_for)
                .map_err(|_| "beichen.state_unavailable")?;
            state = next;
        }
    }

    pub(crate) fn finish(&self, request_id: &str) {
        let Ok(mut state) = self.lock_state() else {
            self.wake.notify_all();
            return;
        };
        remove_from_state(&mut state, request_id);
        if let Err(error) = self.remove_record(request_id) {
            eprintln!("YICHEN-BEICHEN-CONVERSATION-QUEUE-COMPLETE-FAILED:{error}");
        }
        self.wake.notify_all();
    }

    fn append_record(
        &self,
        record: &DurableConversationRecord,
    ) -> Result<DurableAdmission, &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(DurableAdmission::Enqueued);
        };
        let mut ledger = load_ledger_resilient(path)?;
        if ledger.records.iter().any(|value| {
            value.get("request_id").and_then(Value::as_str) == Some(&record.request_id)
        }) {
            return reconcile_record_values(
                &ledger,
                &record.request_id,
                &record.person_id,
                record.repair_mode,
                &record.payload,
            );
        }
        if ledger.records.len() >= self.capacity {
            return Err("beichen.conversation_queue_full");
        }
        ledger.records.push(
            serde_json::to_value(record)
                .map_err(|_| "beichen.conversation_queue_record_invalid")?,
        );
        persist_ledger(path, &ledger)?;
        Ok(DurableAdmission::Enqueued)
    }

    fn reconcile_existing_record(
        &self,
        record: &DurableConversationRecord,
    ) -> Result<DurableAdmission, &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Err("beichen.request_conflict");
        };
        let ledger = load_ledger(path)?;
        reconcile_record_values(
            &ledger,
            &record.request_id,
            &record.person_id,
            record.repair_mode,
            &record.payload,
        )
    }

    fn remove_record(&self, request_id: &str) -> Result<(), &'static str> {
        let Some(path) = self.ledger_path.as_deref() else {
            return Ok(());
        };
        let mut ledger = load_ledger(path)?;
        let previous_len = ledger.records.len();
        ledger
            .records
            .retain(|value| value.get("request_id").and_then(Value::as_str) != Some(request_id));
        if ledger.records.len() != previous_len {
            persist_ledger(path, &ledger)?;
        }
        Ok(())
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, AdmissionState>, &'static str> {
        self.state.lock().map_err(|_| "beichen.state_unavailable")
    }

    pub(crate) fn notify_cancellation(&self) {
        self.wake.notify_all();
    }

    /// Takes a point-in-time count of the process-local admission queue without waiting.
    /// The count is authoritative for this queue only; it is not a global job count.
    pub(crate) fn try_activity(&self) -> Result<BeichenConversationActivity, &'static str> {
        let state = self.state.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "system_activity.beichen_queue_busy",
            std::sync::TryLockError::Poisoned(_) => "system_activity.beichen_queue_unavailable",
        })?;
        Ok(BeichenConversationActivity {
            active_requests: if state.active_request_id.is_some() {
                1
            } else {
                0
            },
            pending_requests: u32::try_from(state.pending_request_ids.len())
                .map_err(|_| "system_activity.beichen_queue_count_overflow")?,
        })
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> (Option<String>, Vec<String>) {
        let state = self.state.lock().expect("conversation admission");
        (
            state.active_request_id.clone(),
            state.pending_request_ids.iter().cloned().collect(),
        )
    }
}

fn load_ledger_resilient(path: &Path) -> Result<DurableConversationLedger, &'static str> {
    match load_ledger(path) {
        Ok(ledger) => Ok(ledger),
        Err("beichen.conversation_queue_storage_invalid") if path.exists() => {
            let quarantine = path.with_extension(format!("corrupt-{}.json", unix_time_ms()));
            atomic_replace_file(path, &quarantine)
                .map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
            eprintln!(
                "YICHEN-BEICHEN-CONVERSATION-QUEUE-CORRUPT-QUARANTINED:{}",
                quarantine.display()
            );
            Ok(DurableConversationLedger {
                schema_version: LEDGER_SCHEMA_VERSION,
                records: Vec::new(),
                quarantined: Vec::new(),
                pending_native_reset_owners: Vec::new(),
            })
        }
        Err(code) => Err(code),
    }
}

fn load_ledger(path: &Path) -> Result<DurableConversationLedger, &'static str> {
    if !path.exists() {
        return Ok(DurableConversationLedger {
            schema_version: LEDGER_SCHEMA_VERSION,
            records: Vec::new(),
            quarantined: Vec::new(),
            pending_native_reset_owners: Vec::new(),
        });
    }
    let metadata =
        fs::metadata(path).map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    if metadata.len() > MAX_LEDGER_BYTES {
        return Err("beichen.conversation_queue_storage_invalid");
    }
    let file = File::open(path).map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_LEDGER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    if bytes.len() as u64 > MAX_LEDGER_BYTES {
        return Err("beichen.conversation_queue_storage_invalid");
    }
    let ledger: DurableConversationLedger =
        serde_json::from_slice(&bytes).map_err(|_| "beichen.conversation_queue_storage_invalid")?;
    if ledger.schema_version != LEDGER_SCHEMA_VERSION
        || ledger.records.len() > 1_024
        || ledger.quarantined.len() > MAX_QUARANTINED_RECORDS
        || ledger.pending_native_reset_owners.len() > MAX_PENDING_NATIVE_RESETS
        || ledger
            .pending_native_reset_owners
            .iter()
            .any(|owner| !valid_person_id(owner))
    {
        return Err("beichen.conversation_queue_storage_invalid");
    }
    Ok(ledger)
}

fn persist_ledger(path: &Path, ledger: &DurableConversationLedger) -> Result<(), &'static str> {
    let parent = path
        .parent()
        .ok_or("beichen.conversation_queue_storage_invalid")?;
    fs::create_dir_all(parent).map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    let bytes =
        serde_json::to_vec(ledger).map_err(|_| "beichen.conversation_queue_storage_invalid")?;
    if bytes.len() as u64 > MAX_LEDGER_BYTES {
        return Err("beichen.conversation_queue_storage_invalid");
    }
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    drop(file);
    atomic_replace_file(&temporary, path)
        .map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    sync_parent(parent)
}

fn remove_from_state(state: &mut AdmissionState, request_id: &str) {
    if state.active_request_id.as_deref() == Some(request_id) {
        state.active_request_id = None;
    } else if let Some(index) = state
        .pending_request_ids
        .iter()
        .position(|pending| pending == request_id)
    {
        state.pending_request_ids.remove(index);
    }
}

fn reconcile_record_values(
    ledger: &DurableConversationLedger,
    request_id: &str,
    person_id: &str,
    repair_mode: bool,
    payload: &Value,
) -> Result<DurableAdmission, &'static str> {
    let value = ledger
        .records
        .iter()
        .find(|value| value.get("request_id").and_then(Value::as_str) == Some(request_id))
        .ok_or("beichen.request_not_found")?;
    let existing = serde_json::from_value::<DurableConversationRecord>(value.clone())
        .map_err(|_| "beichen.conversation_queue_storage_invalid")?;
    existing
        .validate()
        .map_err(|_| "beichen.conversation_queue_storage_invalid")?;
    if existing.person_id == person_id
        && existing.repair_mode == repair_mode
        && existing.payload == *payload
    {
        Ok(DurableAdmission::Existing)
    } else {
        Err("beichen.request_conflict")
    }
}

fn quarantine_record(quarantined: &mut Vec<Value>, record: Value, reason: &str) {
    let value = serde_json::to_value(QuarantinedConversationRecord {
        quarantined_at_unix_ms: unix_time_ms(),
        reason: reason.to_owned(),
        record,
    })
    .unwrap_or(Value::Null);
    if quarantined.len() == MAX_QUARANTINED_RECORDS {
        quarantined.remove(0);
    }
    quarantined.push(value);
}

fn contains_local_path_key(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            matches!(key.as_str(), "local_path" | "path" | "absolute_path")
                || contains_local_path_key(value)
        }),
        Value::Array(values) => values.iter().any(contains_local_path_key),
        _ => false,
    }
}

fn valid_request_id(value: &str) -> bool {
    valid_identifier(value, 128) && value.starts_with("conversation-")
}

fn valid_person_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte != b'0')
}

fn valid_identifier(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(windows)]
fn atomic_replace_file(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    durable_move(temporary, destination, true)
}

#[cfg(not(windows))]
fn atomic_replace_file(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(temporary, destination)
}

fn sync_parent(parent: &Path) -> Result<(), &'static str> {
    #[cfg(not(windows))]
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| "beichen.conversation_queue_storage_unavailable")?;
    let _ = parent;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use serde_json::{Value, json};
    use yichen_contracts::TraceContext;

    use super::{
        BeichenConversationActivity, BeichenConversationAdmission, DurableAdmission,
        DurableConversationRecord, load_ledger,
    };

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-desktop-conversation-queue-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("test clock")
                    .as_nanos()
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn durable_record(request_id: &str) -> DurableConversationRecord {
        DurableConversationRecord {
            request_id: request_id.to_owned(),
            person_id: "1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef"
                .to_owned(),
            identity_epoch: 1,
            worker_generation: 1,
            repair_mode: false,
            trace: TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
                .expect("trace"),
            payload: json!({
                "text": "hello",
                "session_id": "session-01",
                "actor_id": "1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef",
                "actor_name": "Test User",
                "workspace_id": "personal",
                "activity_context": {},
                "attachments": []
            }),
            created_at_unix_ms: 10,
        }
    }

    #[test]
    fn messages_wait_in_fifo_order_instead_of_failing_busy() {
        let admission = Arc::new(BeichenConversationAdmission::new(4));
        admission.enqueue("first").expect("enqueue first");
        admission.enqueue("second").expect("enqueue second");
        let first_cancel = AtomicBool::new(false);
        admission
            .wait_for_turn("first", &first_cancel)
            .expect("claim first");

        let second_admission = Arc::clone(&admission);
        let (ready_tx, ready_rx) = mpsc::channel();
        let second = thread::spawn(move || {
            let cancellation = AtomicBool::new(false);
            second_admission
                .wait_for_turn("second", &cancellation)
                .expect("claim second");
            ready_tx.send(()).expect("send ready");
        });

        assert!(ready_rx.recv_timeout(Duration::from_millis(80)).is_err());
        assert_eq!(
            admission.snapshot(),
            (Some("first".to_owned()), vec!["second".to_owned()])
        );
        admission.finish("first");
        ready_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second admitted");
        second.join().expect("second waiter");
        admission.finish("second");
        assert_eq!(admission.snapshot(), (None, Vec::new()));
    }

    #[test]
    fn activity_is_exact_for_the_local_queue_and_never_waits() {
        let admission = BeichenConversationAdmission::new(4);
        admission.enqueue("active").expect("enqueue active");
        admission.enqueue("pending").expect("enqueue pending");
        admission
            .wait_for_turn("active", &AtomicBool::new(false))
            .expect("claim active");

        assert_eq!(
            admission.try_activity(),
            Ok(BeichenConversationActivity {
                active_requests: 1,
                pending_requests: 1,
            })
        );

        let state = admission.state.lock().expect("hold admission state");
        assert_eq!(
            admission.try_activity(),
            Err("system_activity.beichen_queue_busy")
        );
        drop(state);
        admission.finish("pending");
        admission.finish("active");
    }

    #[test]
    fn queued_cancellation_and_capacity_are_bounded() {
        let admission = Arc::new(BeichenConversationAdmission::new(2));
        admission.enqueue("active").expect("enqueue active");
        admission.enqueue("queued").expect("enqueue queued");
        assert_eq!(
            admission.enqueue("overflow"),
            Err("beichen.conversation_queue_full")
        );
        let active_cancel = AtomicBool::new(false);
        admission
            .wait_for_turn("active", &active_cancel)
            .expect("claim active");

        let queued_admission = Arc::clone(&admission);
        let queued_cancel = Arc::new(AtomicBool::new(false));
        let waiter_cancel = Arc::clone(&queued_cancel);
        let waiter =
            thread::spawn(move || queued_admission.wait_for_turn("queued", waiter_cancel.as_ref()));
        queued_cancel.store(true, std::sync::atomic::Ordering::Release);
        admission.notify_cancellation();
        assert_eq!(
            waiter.join().expect("queued waiter"),
            Err("beichen.request_cancelled")
        );
        admission.finish("queued");
        admission.finish("active");
    }

    #[test]
    fn bounded_wait_times_out_without_stranding_the_queue() {
        let admission = BeichenConversationAdmission::new(3);
        admission.enqueue("active").expect("enqueue active");
        admission.enqueue("callback").expect("enqueue callback");
        admission.enqueue("healthy").expect("enqueue healthy");
        let cancellation = AtomicBool::new(false);
        admission
            .wait_for_turn("active", &cancellation)
            .expect("claim active");

        assert_eq!(
            admission.wait_for_turn_until(
                "callback",
                &cancellation,
                std::time::Instant::now() + Duration::from_millis(20),
            ),
            Err("beichen.request_timed_out")
        );
        admission.finish("callback");
        admission.finish("active");
        admission
            .wait_for_turn_until(
                "healthy",
                &cancellation,
                std::time::Instant::now() + Duration::from_secs(1),
            )
            .expect("healthy request remains admissible");
        admission.finish("healthy");
        assert_eq!(admission.snapshot(), (None, Vec::new()));
    }

    #[test]
    fn native_conversation_reload_resets_only_the_owner_after_durable_terminals() {
        let root = TestRoot::new();
        let path = root.0.join("reload-ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(8, path.clone());
        let old_failed = durable_record("conversation-old-failed");
        let old_completed = durable_record("conversation-old-completed");
        let mut foreign = durable_record("conversation-foreign-owner");
        foreign.person_id = "a".repeat(64);
        let mut repair = durable_record("conversation-repair-work");
        repair.repair_mode = true;
        for record in [&old_failed, &old_completed, &foreign, &repair] {
            admission.enqueue_durable(record).expect("old ingress");
        }
        admission
            .wait_for_turn(&old_failed.request_id, &AtomicBool::new(false))
            .expect("old active request");
        let inbox = crate::beichen_conversation_inbox::ConversationTerminalInbox::new(
            root.0.join("reload-terminal.json"),
        );
        let mut already_completed = inbox
            .store_reload_cancellation(&old_completed, 1)
            .expect("seed terminal");
        inbox
            .acknowledge(&old_completed.person_id, &old_completed.request_id)
            .expect("replace seed");
        already_completed.updates[0].kind =
            yichen_contracts::BeichenConversationUpdateKind::Completed;
        already_completed.updates[0].code = None;
        inbox
            .store(&already_completed)
            .expect("existing completed inbox");

        let reset_ids = admission
            .reset_native_owner_for_reload(&old_failed.person_id, &[], |record| {
                inbox.store_reload_cancellation(record, 20)?;
                Ok(())
            })
            .expect("controlled reload reset");
        assert_eq!(
            reset_ids,
            vec!["conversation-old-failed", "conversation-old-completed"]
        );
        let terminals = inbox
            .pending_for_person(&old_failed.person_id)
            .expect("durable terminals");
        assert_eq!(terminals.len(), 2);
        assert!(terminals.contains(&already_completed));
        assert!(terminals.iter().any(|delivery| {
            delivery.delivery_id == "conversation-old-failed"
                && delivery.updates[0].kind
                    == yichen_contracts::BeichenConversationUpdateKind::Cancelled
        }));
        assert_eq!(
            admission
                .pending_durable_records()
                .expect("scope retention"),
            vec![foreign.clone(), repair.clone()]
        );
        assert_eq!(
            admission.snapshot(),
            (
                None,
                vec![
                    "conversation-foreign-owner".to_owned(),
                    "conversation-repair-work".to_owned()
                ]
            )
        );
        assert!(
            admission
                .reset_native_owner_for_reload(&old_failed.person_id, &[], |_| Ok(()))
                .expect("repeat reset")
                .is_empty()
        );
        let reopened = BeichenConversationAdmission::new_persistent(8, path);
        assert_eq!(
            reopened.recover().expect("no old ingress revival"),
            vec![foreign, repair]
        );
        admission.finish("conversation-foreign-owner");
        admission.finish("conversation-repair-work");
        admission
            .complete_native_owner_reset(&old_failed.person_id)
            .expect("replacement normal ready receipt");
        let fresh = durable_record("conversation-new-generation");
        admission.enqueue_durable(&fresh).expect("new ingress");
        admission
            .wait_for_turn(&fresh.request_id, &AtomicBool::new(false))
            .expect("old failed and completed requests cannot block new work");
    }

    #[test]
    fn native_conversation_reload_publication_failure_keeps_ingress_and_admission() {
        let root = TestRoot::new();
        let path = root.0.join("failed-reset.json");
        let admission = BeichenConversationAdmission::new_persistent(4, path.clone());
        let record = durable_record("conversation-unpublished-cancel");
        admission.enqueue_durable(&record).expect("old ingress");
        assert_eq!(
            admission.reset_native_owner_for_reload(&record.person_id, &[], |_| {
                Err("beichen.conversation_terminal_inbox_unavailable")
            }),
            Err("beichen.conversation_terminal_inbox_unavailable")
        );
        assert_eq!(
            admission.snapshot(),
            (None, vec![record.request_id.clone()])
        );
        let reopened = BeichenConversationAdmission::new_persistent(4, path);
        assert!(
            reopened
                .pending_native_owner_reset(&record.person_id)
                .expect("intent survives failed publication")
        );
        assert_eq!(reopened.recover().expect("retryable ingress"), vec![record]);
    }

    #[test]
    fn native_conversation_reload_isolates_bad_rows_and_preserves_other_work() {
        let root = TestRoot::new();
        let path = root.0.join("malformed-reset.json");
        let good = durable_record("conversation-good-after-malformed");
        let mut bad_terminal = durable_record("conversation-bad-terminal");
        bad_terminal.payload["session_id"] = Value::Null;
        let mut repair = durable_record("conversation-repair-is-retained");
        repair.repair_mode = true;
        let mut foreign = durable_record("conversation-foreign-is-retained");
        foreign.person_id = "a".repeat(64);
        fs::write(&path, serde_json::to_vec(&json!({
            "schema_version": 1,
            "records": [
                {"person_id": good.person_id, "request_id": "conversation-bad-ingress", "repair_mode": false},
                bad_terminal, good, foreign, repair, null,
            ],
        })).expect("ledger bytes")).expect("seed ledger");
        let admission = BeichenConversationAdmission::new_persistent(8, path.clone());
        let inbox = crate::beichen_conversation_inbox::ConversationTerminalInbox::new(
            root.0.join("malformed-reset-terminal.json"),
        );
        assert_eq!(admission.reset_native_owner_for_reload(&good.person_id, &[], |record| {
            inbox.store_reload_cancellation(record, 20)?;
            Ok(())
        }).expect("reset around bad records"), [good.request_id.clone()]);
        assert_eq!(admission.pending_durable_records().expect("only untouched records"), [foreign, repair]);
        let repaired = load_ledger(&path).expect("isolated rows");
        let reasons = repaired.quarantined.iter().map(|record| record["reason"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(reasons, [
            "beichen.conversation_queue_record_invalid",
            "beichen.conversation_terminal_request_invalid",
            "beichen.native_conversation_reset",
            "beichen.conversation_queue_record_invalid",
        ]);
        let terminals = inbox.pending_for_person(&good.person_id).expect("durable cancellation");
        assert_eq!(terminals.len(), 1);
        assert_eq!(terminals[0].delivery_id, good.request_id);
    }

    #[test]
    fn native_conversation_cold_start_retires_only_unleased_ingress_before_new_work() {
        let root = TestRoot::new();
        let path = root.0.join("cold-ingress.json");
        let previous = BeichenConversationAdmission::new_persistent(4, path.clone());
        let stale = durable_record("conversation-old-running-or-queued");
        previous.enqueue_durable(&stale).expect("previous Desktop ingress");
        previous.wait_for_turn(&stale.request_id, &AtomicBool::new(false)).expect("previous FIFO turn");
        drop(previous);

        let reopened = BeichenConversationAdmission::new_persistent(4, path);
        let live = durable_record("conversation-current-live");
        reopened.enqueue_durable(&live).expect("current process lease");
        let cancellation = AtomicBool::new(false);
        reopened.wait_for_turn(&live.request_id, &cancellation).expect("current FIFO turn");
        cancellation.store(true, std::sync::atomic::Ordering::Release);
        let inbox = crate::beichen_conversation_inbox::ConversationTerminalInbox::new(
            root.0.join("cold-terminal.json"),
        );
        reopened.retire_unleased_native_owner(&stale.person_id, |record| {
            assert_eq!(record, &stale);
            inbox.store_reload_cancellation(record, 20)?;
            Ok(())
        }).expect("close ambiguous prior ingress, not the current Stop");
        assert!(!reopened.pending_native_owner_reset(&stale.person_id).expect("no explicit reset intent"));
        assert_eq!(reopened.snapshot(), (Some(live.request_id.clone()), Vec::new()));
        assert_eq!(reopened.pending_durable_records().expect("live record preserved"), [live.clone()]);
        let terminals = inbox.pending_for_person(&stale.person_id).expect("cold-start terminal");
        assert_eq!(terminals.len(), 1);
        assert_eq!(terminals[0].delivery_id, stale.request_id);
        assert_eq!(terminals[0].updates[0].kind, yichen_contracts::BeichenConversationUpdateKind::Cancelled);
        reopened.retire_unleased_native_owner(&stale.person_id, |_| panic!("no retired ingress to replay"))
            .expect("idempotent boundary");
        reopened.finish(&live.request_id);
        let fresh = durable_record("conversation-after-cold-start");
        reopened.enqueue_durable(&fresh).expect("fresh ingress");
        reopened.wait_for_turn(&fresh.request_id, &AtomicBool::new(false)).expect("fresh FIFO turn");
    }

    #[test]
    fn native_conversation_reload_intent_survives_reopen_until_the_same_owner_is_ready() {
        let root = TestRoot::new();
        let path = root.0.join("reload-intent.json");
        let old = durable_record("conversation-pregrant-old");
        let admission = BeichenConversationAdmission::new_persistent(4, path.clone());
        admission.enqueue_durable(&old).expect("old ingress");
        admission
            .reset_native_owner_for_reload(&old.person_id, &[], |_| Ok(()))
            .expect("record reset intent");
        let reopened = BeichenConversationAdmission::new_persistent(4, path.clone());
        assert!(
            reopened
                .pending_native_owner_reset(&old.person_id)
                .expect("intent outside profile rollback")
        );
        let foreign_owner = "b".repeat(64);
        assert!(
            !reopened
                .pending_native_owner_reset(&foreign_owner)
                .expect("new owner is unaffected")
        );
        reopened
            .complete_native_owner_reset(&foreign_owner)
            .expect("foreign ready is not our reset receipt");
        assert!(
            reopened
                .pending_native_owner_reset(&old.person_id)
                .expect("old intent still pending")
        );
        assert!(
            reopened
                .recover()
                .expect("old ingress stays cancelled")
                .is_empty()
        );
        reopened
            .complete_native_owner_reset(&old.person_id)
            .expect("normal ready after effects grant");
        let fresh = durable_record("conversation-post-ready-new");
        reopened.enqueue_durable(&fresh).expect("fresh work");
        let ordinary_boot = BeichenConversationAdmission::new_persistent(4, path);
        assert!(
            !ordinary_boot
                .pending_native_owner_reset(&old.person_id)
                .expect("completed intent is not replayed")
        );
        assert_eq!(
            ordinary_boot
                .recover()
                .expect("ordinary boot retains new work"),
            vec![fresh]
        );
    }

    #[test]
    fn durable_enqueue_survives_reopen_and_completion_removes_it() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        admission
            .enqueue_durable(&durable_record("conversation-replay"))
            .expect("durable admission");
        assert!(
            ledger.is_file(),
            "accepted admission must already be on disk"
        );

        let reopened = BeichenConversationAdmission::new_persistent(4, ledger);
        let recovered = reopened.recover().expect("recover ledger");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].request_id, "conversation-replay");
        reopened.finish("conversation-replay");
        assert!(
            reopened
                .pending_durable_records()
                .expect("read completed ledger")
                .is_empty()
        );
    }

    #[test]
    fn durable_record_rejects_local_paths_before_writing() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        let mut record = durable_record("conversation-with-path");
        record.payload["attachments"] = json!([{"local_path": "C:/secret.txt"}]);

        assert_eq!(
            admission.enqueue_durable(&record),
            Err("beichen.conversation_queue_record_invalid")
        );
        assert!(!ledger.exists());
    }

    #[test]
    fn durable_duplicate_reconciles_only_an_identical_request() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger);
        let record = durable_record("conversation-duplicate");
        assert_eq!(
            admission.enqueue_durable(&record),
            Ok(DurableAdmission::Enqueued)
        );
        assert_eq!(
            admission.enqueue_durable(&record),
            Ok(DurableAdmission::Existing)
        );
        assert_eq!(
            admission.snapshot(),
            (None, vec!["conversation-duplicate".to_owned()])
        );

        let mut conflict = record.clone();
        conflict.payload["text"] = json!("different message");
        assert_eq!(
            admission.enqueue_durable(&conflict),
            Err("beichen.request_conflict")
        );
    }

    #[test]
    fn durable_reconcile_reports_only_a_live_identical_admission() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let initial = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        let record = durable_record("conversation-reconcile");
        initial.enqueue_durable(&record).expect("durable admission");

        let reopened = BeichenConversationAdmission::new_persistent(4, ledger);
        assert_eq!(
            reopened.reconcile_durable(
                &record.request_id,
                &record.person_id,
                record.repair_mode,
                &record.payload,
            ),
            Err("beichen.request_not_found")
        );
        reopened.recover().expect("recover live admission");
        assert_eq!(
            reopened.reconcile_durable(
                &record.request_id,
                &record.person_id,
                record.repair_mode,
                &record.payload,
            ),
            Ok(DurableAdmission::Existing)
        );
    }

    #[test]
    fn resend_before_startup_recovery_admits_the_existing_disk_record() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let initial = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        let record = durable_record("conversation-resend-before-recovery");
        initial
            .enqueue_durable(&record)
            .expect("initial durable admission");

        let reopened = BeichenConversationAdmission::new_persistent(4, ledger);
        assert_eq!(
            reopened.enqueue_durable(&record),
            Ok(DurableAdmission::Enqueued)
        );
        assert_eq!(
            reopened.snapshot(),
            (None, vec!["conversation-resend-before-recovery".to_owned()])
        );
        assert_eq!(
            reopened
                .pending_durable_records()
                .expect("single retained disk record")
                .len(),
            1
        );
    }

    #[test]
    fn recovery_quarantines_one_bad_record_without_blocking_healthy_records() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        admission
            .enqueue_durable(&durable_record("conversation-good"))
            .expect("durable admission");
        let mut persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger).expect("read ledger")).expect("ledger json");
        persisted["records"]
            .as_array_mut()
            .expect("records")
            .insert(0, json!({"request_id": "broken"}));
        fs::write(
            &ledger,
            serde_json::to_vec(&persisted).expect("encode ledger"),
        )
        .expect("write attacked ledger");

        let reopened = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        let recovered = reopened.recover().expect("recover healthy record");
        assert_eq!(
            recovered
                .iter()
                .map(|record| record.request_id.as_str())
                .collect::<Vec<_>>(),
            vec!["conversation-good"]
        );
        let repaired: serde_json::Value =
            serde_json::from_slice(&fs::read(ledger).expect("read repaired ledger"))
                .expect("repaired ledger json");
        assert_eq!(repaired["records"].as_array().expect("records").len(), 1);
        assert_eq!(
            repaired["quarantined"]
                .as_array()
                .expect("quarantine")
                .len(),
            1
        );
    }

    #[test]
    fn recovery_persist_failure_leaves_no_unowned_queue_and_can_retry() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        admission.enqueue_durable(&durable_record("conversation-good")).unwrap();
        let mut persisted: serde_json::Value = serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
        persisted["records"].as_array_mut().unwrap().push(json!({"request_id": "broken"}));
        let original = serde_json::to_vec(&persisted).unwrap();
        fs::write(&ledger, &original).unwrap();
        let temporary = ledger.with_extension("tmp");
        fs::create_dir(&temporary).unwrap();
        let reopened = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        assert_eq!(reopened.recover().unwrap_err(), "beichen.conversation_queue_storage_unavailable");
        assert_eq!(reopened.snapshot(), (None, Vec::new()));
        assert_eq!(fs::read(&ledger).unwrap(), original);
        fs::remove_dir(&temporary).unwrap();
        let recovered = reopened.recover().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(reopened.snapshot(), (None, vec!["conversation-good".to_owned()]));
    }

    #[test]
    fn recovery_quarantines_duplicate_and_over_capacity_records_individually() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        admission
            .enqueue_durable(&durable_record("conversation-first"))
            .expect("durable first");
        admission
            .enqueue_durable(&durable_record("conversation-second"))
            .expect("durable second");
        let mut persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger).expect("read ledger")).expect("ledger json");
        let records = persisted["records"].as_array_mut().expect("records");
        records.push(records[0].clone());
        records.push(
            serde_json::to_value(durable_record("conversation-overflow")).expect("encode overflow"),
        );
        fs::write(
            &ledger,
            serde_json::to_vec(&persisted).expect("encode attacked ledger"),
        )
        .expect("write attacked ledger");

        let reopened = BeichenConversationAdmission::new_persistent(2, ledger.clone());
        let recovered = reopened.recover().expect("recover bounded queue");
        assert_eq!(recovered.len(), 2);
        let repaired: serde_json::Value =
            serde_json::from_slice(&fs::read(ledger).expect("read repaired ledger"))
                .expect("repaired ledger json");
        assert_eq!(repaired["records"].as_array().expect("records").len(), 2);
        assert_eq!(
            repaired["quarantined"]
                .as_array()
                .expect("quarantine")
                .len(),
            2
        );
    }

    #[test]
    fn corrupt_top_level_ledger_is_isolated_and_does_not_block_new_admission() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        fs::write(&ledger, b"{not-json").expect("write corrupt ledger");
        let admission = BeichenConversationAdmission::new_persistent(2, ledger.clone());

        assert!(
            admission
                .recover()
                .expect("corrupt startup ledger is quarantined")
                .is_empty(),
            "a corrupt ledger must not block startup recovery"
        );

        admission
            .enqueue_durable(&durable_record("conversation-after-corruption"))
            .expect("new admission after corruption quarantine");
        assert_eq!(
            admission
                .pending_durable_records()
                .expect("read repaired ledger")[0]
                .request_id,
            "conversation-after-corruption"
        );
        assert!(
            fs::read_dir(&root.0)
                .expect("read root")
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains("corrupt-")),
            "the attacked ledger must remain available for diagnosis"
        );
    }

    #[test]
    fn explicit_quarantine_is_durable_and_unblocks_the_queue() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let admission = BeichenConversationAdmission::new_persistent(4, ledger.clone());
        admission
            .enqueue_durable(&durable_record("conversation-stale-owner"))
            .expect("durable admission");

        admission
            .quarantine("conversation-stale-owner", "beichen.request_owner_mismatch")
            .expect("quarantine stale owner");
        assert_eq!(admission.snapshot(), (None, Vec::new()));
        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(ledger).expect("read ledger")).expect("ledger json");
        assert!(persisted["records"].as_array().expect("records").is_empty());
        assert_eq!(
            persisted["quarantined"][0]["reason"],
            "beichen.request_owner_mismatch"
        );
    }

    #[test]
    fn deferred_recovery_stays_durable_without_blocking_new_admission() {
        let root = TestRoot::new();
        let ledger = root.0.join("ingress.json");
        let initial = BeichenConversationAdmission::new_persistent(3, ledger.clone());
        initial
            .enqueue_durable(&durable_record("conversation-needs-visibility"))
            .expect("durable admission");

        let reopened = BeichenConversationAdmission::new_persistent(3, ledger);
        reopened.recover().expect("recover ledger");
        reopened.defer_recovered("conversation-needs-visibility");
        assert_eq!(reopened.snapshot(), (None, Vec::new()));
        assert_eq!(
            reopened
                .pending_durable_records()
                .expect("deferred record remains observable")[0]
                .request_id,
            "conversation-needs-visibility"
        );

        reopened
            .enqueue_durable(&durable_record("conversation-healthy"))
            .expect("healthy message can still enter");
        let cancellation = AtomicBool::new(false);
        reopened
            .wait_for_turn("conversation-healthy", &cancellation)
            .expect("healthy message is not head-of-line blocked");
        reopened.finish("conversation-healthy");
    }

    #[test]
    fn terminal_publication_happens_before_the_next_request_can_start() {
        let admission = Arc::new(BeichenConversationAdmission::new(2));
        admission.enqueue("first").expect("enqueue first");
        admission.enqueue("second").expect("enqueue second");
        let first_cancel = AtomicBool::new(false);
        admission
            .wait_for_turn("first", &first_cancel)
            .expect("claim first");

        let second_admission = Arc::clone(&admission);
        let (event_tx, event_rx) = mpsc::channel();
        let second = thread::spawn(move || {
            let cancellation = AtomicBool::new(false);
            second_admission
                .wait_for_turn("second", &cancellation)
                .expect("claim second");
            event_tx
                .send("started-second")
                .expect("publish second start");
        });

        let mut events = vec!["terminal-first"];
        admission.finish("first");
        events.push(
            event_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("second start"),
        );
        second.join().expect("second waiter");
        admission.finish("second");
        assert_eq!(events, vec!["terminal-first", "started-second"]);
    }
}
