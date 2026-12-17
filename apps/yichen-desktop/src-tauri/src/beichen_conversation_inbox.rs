use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{BeichenConversationUpdate, BeichenConversationUpdateKind, TraceContext};

#[cfg(windows)]
use yichen_webview_native::durable_move;

const INBOX_SCHEMA_VERSION: u16 = 1;
const MAX_INBOX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DELIVERY_BYTES: usize = 2 * 1024 * 1024;
const MAX_DELIVERIES: usize = 64;
const MAX_QUARANTINED_RECORDS: usize = 64;
const REPAIR_EVIDENCE_SCHEMA_VERSION: u16 = 1;
const MAX_REPAIR_EVIDENCE_RECORDS: usize = 8_192;
const MAX_REPAIR_EVIDENCE_TEXT_BYTES: usize = 256 * 1024;

pub(crate) fn conversation_user_display_text(payload: &Value) -> String {
    use yichen_contracts::{
        BeichenConversationInteractionDecision as Decision,
        BeichenConversationInteractionKind as Kind, BeichenConversationInteractionResponse,
    };

    let text = payload
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !text.is_empty() {
        return text.to_owned();
    }
    let interaction = payload.get("interaction_response").and_then(|value| {
        let response =
            serde_json::from_value::<BeichenConversationInteractionResponse>(value.clone()).ok()?;
        response.validate().ok()?;
        Some(response)
    });
    // This is a display receipt, not text to submit to the model or the approval parser.
    let Some(interaction) = interaction else {
        return text.to_owned();
    };
    let label = match (interaction.kind, interaction.decision) {
        (Kind::Confirmation, Some(Decision::Accepted)) => "确认执行",
        (Kind::Confirmation, Some(Decision::Rejected)) => "拒绝执行",
        (_, Some(Decision::Cancelled)) => "取消任务",
        _ => return text.to_owned(),
    };
    match interaction.decision_feedback {
        Some(feedback) => format!("{label}：{}", feedback.trim()),
        None => label.to_owned(),
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationTerminalDelivery {
    pub(crate) delivery_id: String,
    pub(crate) person_id: String,
    pub(crate) session_id: String,
    pub(crate) user_text: String,
    pub(crate) attachments: Vec<yichen_contracts::BeichenConversationAttachment>,
    pub(crate) trace: TraceContext,
    pub(crate) updates: Vec<BeichenConversationUpdate>,
    pub(crate) created_at_unix_ms: u64,
}

impl ConversationTerminalDelivery {
    fn validate(&self) -> Result<(), &'static str> {
        let terminal = self
            .updates
            .last()
            .ok_or("beichen.conversation_terminal_delivery_invalid")?;
        if !valid_identifier(&self.delivery_id)
            || !valid_identifier(&self.person_id)
            || !valid_identifier(&self.session_id)
            || self.user_text.len() > 32_768
            || self
                .attachments
                .iter()
                .any(|attachment| attachment.validate().is_err())
            || self.trace.validate().is_err()
            || terminal.request_id != self.delivery_id
            || !matches!(
                terminal.kind,
                BeichenConversationUpdateKind::Completed
                    | BeichenConversationUpdateKind::Failed
                    | BeichenConversationUpdateKind::Cancelled
                    | BeichenConversationUpdateKind::Interaction
            )
            || self
                .updates
                .iter()
                .any(|update| update.request_id != self.delivery_id || update.validate().is_err())
        {
            return Err("beichen.conversation_terminal_delivery_invalid");
        }
        let bytes = serde_json::to_vec(self)
            .map_err(|_| "beichen.conversation_terminal_delivery_invalid")?;
        if bytes.len() > MAX_DELIVERY_BYTES {
            return Err("beichen.conversation_terminal_delivery_invalid");
        }
        Ok(())
    }

    fn same_terminal(&self, other: &Self) -> bool {
        self.delivery_id == other.delivery_id
            && self.person_id == other.person_id
            && self.session_id == other.session_id
            && self.user_text == other.user_text
            && self.attachments == other.attachments
            && self.updates == other.updates
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RepairEvidenceRole {
    User,
    Assistant,
    System,
}

#[derive(Clone, Debug)]
pub(crate) struct RepairConversationEvidenceInput {
    pub(crate) evidence_id: String,
    pub(crate) request_id: String,
    pub(crate) person_id: String,
    pub(crate) actor_external_id: String,
    pub(crate) session_id: String,
    pub(crate) source_instance_id: String,
    pub(crate) activity_scope: String,
    pub(crate) role: RepairEvidenceRole,
    pub(crate) kind: String,
    pub(crate) text: String,
    pub(crate) code: Option<String>,
    pub(crate) occurred_at_unix_ms: u64,
}

impl RepairConversationEvidenceInput {
    fn validate(&self) -> Result<(), &'static str> {
        if !valid_identifier(&self.evidence_id)
            || !valid_identifier(&self.request_id)
            || !valid_identifier(&self.person_id)
            || !valid_identifier(&self.actor_external_id)
            || !valid_identifier(&self.session_id)
            || !valid_identifier(&self.source_instance_id)
            || !valid_identifier(&self.activity_scope)
            || !valid_identifier(&self.kind)
            || self.text.len() > MAX_REPAIR_EVIDENCE_TEXT_BYTES
            || self
                .code
                .as_deref()
                .is_some_and(|code| !valid_identifier(code))
        {
            return Err("beichen.repair_evidence_invalid");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepairConversationEvidence {
    pub(crate) sequence: u64,
    pub(crate) evidence_id: String,
    pub(crate) request_id: String,
    pub(crate) person_id: String,
    pub(crate) actor_external_id: String,
    pub(crate) session_id: String,
    pub(crate) source_instance_id: String,
    pub(crate) activity_scope: String,
    pub(crate) role: RepairEvidenceRole,
    pub(crate) kind: String,
    pub(crate) text: String,
    pub(crate) code: Option<String>,
    pub(crate) occurred_at_unix_ms: u64,
    pub(crate) import_receipt: Option<RepairEvidenceImportReceipt>,
}

impl RepairConversationEvidence {
    fn same_input(&self, input: &RepairConversationEvidenceInput) -> bool {
        self.evidence_id == input.evidence_id
            && self.request_id == input.request_id
            && self.person_id == input.person_id
            && self.actor_external_id == input.actor_external_id
            && self.session_id == input.session_id
            && self.source_instance_id == input.source_instance_id
            && self.activity_scope == input.activity_scope
            && self.role == input.role
            && self.kind == input.kind
            && self.text == input.text
            && self.code == input.code
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepairEvidenceImportReceipt {
    pub(crate) schema_version: u16,
    pub(crate) evidence_id: String,
    pub(crate) sequence: u64,
    pub(crate) information_id: String,
    pub(crate) final_hash: String,
    pub(crate) journal_source: String,
    pub(crate) recovery_cache_observed: bool,
    pub(crate) recovery_cache_activation_id: Option<String>,
}

impl RepairEvidenceImportReceipt {
    fn valid_for(&self, evidence_id: &str) -> bool {
        self.schema_version == 1
            && self.evidence_id == evidence_id
            && valid_identifier(&self.information_id)
            && self.final_hash.len() == 64
            && self
                .final_hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && self.journal_source == "m01_experience_journal"
            && match (
                self.recovery_cache_observed,
                self.recovery_cache_activation_id.as_deref(),
            ) {
                (true, Some(activation_id)) => valid_identifier(activation_id),
                (false, None) => true,
                _ => false,
            }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RepairEvidenceImportSummary {
    pub(crate) imported_count: u64,
    pub(crate) confirmed_through_sequence: u64,
    pub(crate) all_cache_observed: bool,
    pub(crate) recovery_cache_activation_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RepairEvidenceLedger {
    schema_version: u16,
    next_sequence: u64,
    records: Vec<RepairConversationEvidence>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationTerminalLedger {
    schema_version: u16,
    records: Vec<Value>,
    #[serde(default)]
    quarantined: Vec<Value>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct QuarantinedTerminalRecord {
    quarantined_at_unix_ms: u64,
    reason: String,
    record: Value,
}

pub(crate) struct ConversationTerminalInbox {
    path: PathBuf,
    repair_evidence_path: PathBuf,
    lock: Mutex<()>,
}

impl ConversationTerminalInbox {
    pub(crate) fn new(path: PathBuf) -> Self {
        let repair_evidence_path = path.with_file_name("repair_conversation_evidence.json");
        Self {
            path,
            repair_evidence_path,
            lock: Mutex::new(()),
        }
    }

    pub(crate) fn store_repair_evidence(
        &self,
        evidence: RepairConversationEvidenceInput,
    ) -> Result<(), &'static str> {
        evidence.validate()?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.repair_evidence_unavailable")?;
        let mut ledger = load_repair_evidence_ledger(&self.repair_evidence_path)?;
        if let Some(existing) = ledger
            .records
            .iter()
            .find(|record| record.evidence_id == evidence.evidence_id)
        {
            return if existing.same_input(&evidence) {
                Ok(())
            } else {
                Err("beichen.repair_evidence_conflict")
            };
        }
        if ledger.records.len() >= MAX_REPAIR_EVIDENCE_RECORDS {
            return Err("beichen.repair_evidence_full");
        }
        let sequence = ledger.next_sequence;
        ledger.next_sequence = ledger
            .next_sequence
            .checked_add(1)
            .ok_or("beichen.repair_evidence_full")?;
        ledger.records.push(RepairConversationEvidence {
            sequence,
            evidence_id: evidence.evidence_id,
            request_id: evidence.request_id,
            person_id: evidence.person_id,
            actor_external_id: evidence.actor_external_id,
            session_id: evidence.session_id,
            source_instance_id: evidence.source_instance_id,
            activity_scope: evidence.activity_scope,
            role: evidence.role,
            kind: evidence.kind,
            text: evidence.text,
            code: evidence.code,
            occurred_at_unix_ms: evidence.occurred_at_unix_ms,
            import_receipt: None,
        });
        persist_repair_evidence_ledger(&self.repair_evidence_path, &ledger)
    }

    pub(crate) fn pending_repair_evidence(
        &self,
        person_id: &str,
    ) -> Result<Vec<RepairConversationEvidence>, &'static str> {
        if !valid_identifier(person_id) {
            return Err("beichen.repair_evidence_owner_invalid");
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.repair_evidence_unavailable")?;
        let ledger = load_repair_evidence_ledger(&self.repair_evidence_path)?;
        Ok(ledger
            .records
            .into_iter()
            .filter(|record| record.person_id == person_id && record.import_receipt.is_none())
            .collect())
    }

    pub(crate) fn confirm_repair_evidence_import(
        &self,
        person_id: &str,
        evidence_id: &str,
        receipt: RepairEvidenceImportReceipt,
    ) -> Result<(), &'static str> {
        if !valid_identifier(person_id)
            || !valid_identifier(evidence_id)
            || !receipt.valid_for(evidence_id)
        {
            return Err("beichen.repair_evidence_receipt_invalid");
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.repair_evidence_unavailable")?;
        let mut ledger = load_repair_evidence_ledger(&self.repair_evidence_path)?;
        let record = ledger
            .records
            .iter_mut()
            .find(|record| record.person_id == person_id && record.evidence_id == evidence_id)
            .ok_or("beichen.repair_evidence_not_found")?;
        if let Some(existing) = &record.import_receipt {
            return if existing == &receipt {
                Ok(())
            } else {
                Err("beichen.repair_evidence_receipt_conflict")
            };
        }
        if receipt.sequence != record.sequence {
            return Err("beichen.repair_evidence_receipt_invalid");
        }
        record.import_receipt = Some(receipt);
        persist_repair_evidence_ledger(&self.repair_evidence_path, &ledger)
    }

    /// Removes one owner's repair evidence only after all of that owner's rows
    /// have canonical M01 receipts. Other owners remain untouched.
    pub(crate) fn clear_imported_repair_evidence(
        &self,
        person_id: &str,
    ) -> Result<u64, &'static str> {
        if !valid_identifier(person_id) {
            return Err("beichen.repair_evidence_owner_invalid");
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.repair_evidence_unavailable")?;
        let mut ledger = load_repair_evidence_ledger(&self.repair_evidence_path)?;
        if ledger
            .records
            .iter()
            .any(|record| record.person_id == person_id && record.import_receipt.is_none())
        {
            return Err("beichen.repair_evidence_import_pending");
        }
        let confirmed_through_sequence = ledger
            .records
            .iter()
            .filter(|record| record.person_id == person_id)
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0);
        if confirmed_through_sequence == 0 {
            return Ok(0);
        }
        ledger
            .records
            .retain(|record| record.person_id != person_id);
        if ledger.records.is_empty() && self.repair_evidence_path.exists() {
            fs::remove_file(&self.repair_evidence_path)
                .map_err(|_| "beichen.repair_evidence_unavailable")?;
            if let Some(parent) = self.repair_evidence_path.parent() {
                sync_parent(parent).map_err(|_| "beichen.repair_evidence_unavailable")?;
            }
        } else if !ledger.records.is_empty() {
            persist_repair_evidence_ledger(&self.repair_evidence_path, &ledger)?;
        }
        Ok(confirmed_through_sequence)
    }

    pub(crate) fn import_pending_repair_evidence<F, C>(
        &self,
        person_id: &str,
        mut importer: F,
        before_commit: C,
    ) -> Result<RepairEvidenceImportSummary, &'static str>
    where
        F: FnMut(&RepairConversationEvidence) -> Result<RepairEvidenceImportReceipt, &'static str>,
        C: FnOnce() -> Result<(), &'static str>,
    {
        let pending = self.pending_repair_evidence(person_id)?;
        let imported_count =
            u64::try_from(pending.len()).map_err(|_| "beichen.repair_evidence_full")?;
        let mut all_cache_observed = true;
        let mut recovery_cache_activation_id = None::<String>;
        let mut receipts = Vec::with_capacity(pending.len());
        for evidence in pending {
            let evidence_id = evidence.evidence_id.clone();
            let receipt = importer(&evidence)?;
            if !receipt.valid_for(&evidence_id) || receipt.sequence != evidence.sequence {
                return Err("beichen.repair_evidence_receipt_invalid");
            }
            all_cache_observed &= receipt.recovery_cache_observed;
            if let Some(activation_id) = receipt.recovery_cache_activation_id.as_ref() {
                if recovery_cache_activation_id
                    .as_deref()
                    .is_some_and(|existing| existing != activation_id)
                {
                    return Err("beichen.repair_evidence_cache_generation_mismatch");
                }
                recovery_cache_activation_id = Some(activation_id.clone());
            }
            receipts.push((evidence_id, receipt));
        }
        // No durable receipt is attached and the spool is not cleared until
        // the caller has rechecked the external cache generation.
        before_commit()?;
        for (evidence_id, receipt) in receipts {
            self.confirm_repair_evidence_import(person_id, &evidence_id, receipt)?;
        }
        let confirmed_through_sequence = self.clear_imported_repair_evidence(person_id)?;
        Ok(RepairEvidenceImportSummary {
            imported_count,
            confirmed_through_sequence,
            all_cache_observed,
            recovery_cache_activation_id,
        })
    }

    pub(crate) fn store(
        &self,
        delivery: &ConversationTerminalDelivery,
    ) -> Result<(), &'static str> {
        delivery.validate()?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
        let mut ledger = load_ledger_resilient(&self.path)?;
        if let Some(existing) = ledger.records.iter().find(|record| {
            record.get("delivery_id").and_then(Value::as_str) == Some(delivery.delivery_id.as_str())
        }) {
            let existing = serde_json::from_value::<ConversationTerminalDelivery>(existing.clone())
                .map_err(|_| "beichen.conversation_terminal_inbox_invalid")?;
            return if existing.same_terminal(delivery) {
                Ok(())
            } else {
                Err("beichen.conversation_terminal_delivery_conflict")
            };
        }
        if ledger.records.len() >= MAX_DELIVERIES {
            return Err("beichen.conversation_terminal_inbox_full");
        }
        ledger.records.push(
            serde_json::to_value(delivery)
                .map_err(|_| "beichen.conversation_terminal_delivery_invalid")?,
        );
        persist_ledger(&self.path, &ledger)
    }

    pub(crate) fn store_reload_cancellation(
        &self,
        record: &crate::beichen_conversation_queue::DurableConversationRecord,
        created_at_unix_ms: u64,
    ) -> Result<ConversationTerminalDelivery, &'static str> {
        if record.repair_mode {
            return Err("beichen.conversation_terminal_request_invalid");
        }
        let delivery = ConversationTerminalDelivery {
            delivery_id: record.request_id.clone(),
            person_id: record.person_id.clone(),
            session_id: record
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or("beichen.conversation_terminal_request_invalid")?
                .to_owned(),
            user_text: conversation_user_display_text(&record.payload),
            attachments: Vec::new(),
            trace: record.trace.clone(),
            updates: vec![BeichenConversationUpdate {
                request_id: record.request_id.clone(),
                sidecar_sequence: None,
                kind: BeichenConversationUpdateKind::Cancelled,
                completion_reason: None,
                cot_enabled: None,
                text: None,
                code: None,
                attachment: None,
                progress: None,
                interaction: None,
            }],
            created_at_unix_ms,
        };
        delivery.validate()?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
        let mut ledger = load_ledger_resilient(&self.path)?;
        if let Some(existing) = ledger.records.iter().find(|value| {
            value.get("delivery_id").and_then(Value::as_str) == Some(&record.request_id)
        }) {
            let existing = serde_json::from_value::<ConversationTerminalDelivery>(existing.clone())
                .map_err(|_| "beichen.conversation_terminal_delivery_invalid")?;
            existing.validate()?;
            if existing.person_id != delivery.person_id
                || existing.session_id != delivery.session_id
                || existing.user_text != delivery.user_text
            {
                return Err("beichen.conversation_terminal_delivery_conflict");
            }
            // A reply already committed to the inbox is not lost by reload.
            return Ok(existing);
        }
        if ledger.records.len() >= MAX_DELIVERIES {
            return Err("beichen.conversation_terminal_inbox_full");
        }
        ledger.records.push(
            serde_json::to_value(&delivery)
                .map_err(|_| "beichen.conversation_terminal_delivery_invalid")?,
        );
        persist_ledger(&self.path, &ledger)?;
        Ok(delivery)
    }

    pub(crate) fn pending_for_person(
        &self,
        person_id: &str,
    ) -> Result<Vec<ConversationTerminalDelivery>, &'static str> {
        if !valid_identifier(person_id) {
            return Err("beichen.conversation_terminal_request_invalid");
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
        let mut ledger = load_ledger_resilient(&self.path)?;
        let mut changed = false;
        let mut valid = Vec::new();
        let mut retained = Vec::with_capacity(ledger.records.len());
        for value in ledger.records.drain(..) {
            match serde_json::from_value::<ConversationTerminalDelivery>(value.clone()) {
                Ok(delivery) if delivery.validate().is_ok() => {
                    if delivery.person_id == person_id {
                        valid.push(delivery);
                    }
                    retained.push(value);
                }
                _ => {
                    quarantine_record(
                        &mut ledger.quarantined,
                        value,
                        "beichen.conversation_terminal_delivery_invalid",
                    );
                    changed = true;
                }
            }
        }
        ledger.records = retained;
        if changed {
            persist_ledger(&self.path, &ledger)?;
        }
        valid.sort_by_key(|delivery| delivery.created_at_unix_ms);
        Ok(valid)
    }

    pub(crate) fn acknowledge(
        &self,
        person_id: &str,
        delivery_id: &str,
    ) -> Result<bool, &'static str> {
        if !valid_identifier(person_id) || !valid_identifier(delivery_id) {
            return Err("beichen.conversation_terminal_request_invalid");
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
        let mut ledger = load_ledger_resilient(&self.path)?;
        let previous_len = ledger.records.len();
        ledger.records.retain(|record| {
            record.get("delivery_id").and_then(Value::as_str) != Some(delivery_id)
                || record.get("person_id").and_then(Value::as_str) != Some(person_id)
        });
        let removed = ledger.records.len() != previous_len;
        if removed {
            persist_ledger(&self.path, &ledger)?;
        }
        Ok(removed)
    }
}

fn empty_ledger() -> ConversationTerminalLedger {
    ConversationTerminalLedger {
        schema_version: INBOX_SCHEMA_VERSION,
        records: Vec::new(),
        quarantined: Vec::new(),
    }
}

fn empty_repair_evidence_ledger() -> RepairEvidenceLedger {
    RepairEvidenceLedger {
        schema_version: REPAIR_EVIDENCE_SCHEMA_VERSION,
        next_sequence: 1,
        records: Vec::new(),
    }
}

fn load_repair_evidence_ledger(path: &Path) -> Result<RepairEvidenceLedger, &'static str> {
    if !path.exists() {
        return Ok(empty_repair_evidence_ledger());
    }
    let metadata = fs::metadata(path).map_err(|_| "beichen.repair_evidence_unavailable")?;
    if metadata.len() > MAX_INBOX_BYTES {
        return Err("beichen.repair_evidence_invalid");
    }
    let file = File::open(path).map_err(|_| "beichen.repair_evidence_unavailable")?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_INBOX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "beichen.repair_evidence_unavailable")?;
    let ledger: RepairEvidenceLedger =
        serde_json::from_slice(&bytes).map_err(|_| "beichen.repair_evidence_invalid")?;
    if ledger.schema_version != REPAIR_EVIDENCE_SCHEMA_VERSION
        || ledger.next_sequence == 0
        || ledger.records.len() > MAX_REPAIR_EVIDENCE_RECORDS
        || ledger
            .records
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
        || ledger
            .records
            .last()
            .is_some_and(|record| record.sequence >= ledger.next_sequence)
        || ledger.records.iter().any(|record| {
            RepairConversationEvidenceInput {
                evidence_id: record.evidence_id.clone(),
                request_id: record.request_id.clone(),
                person_id: record.person_id.clone(),
                actor_external_id: record.actor_external_id.clone(),
                session_id: record.session_id.clone(),
                source_instance_id: record.source_instance_id.clone(),
                activity_scope: record.activity_scope.clone(),
                role: record.role.clone(),
                kind: record.kind.clone(),
                text: record.text.clone(),
                code: record.code.clone(),
                occurred_at_unix_ms: record.occurred_at_unix_ms,
            }
            .validate()
            .is_err()
                || record
                    .import_receipt
                    .as_ref()
                    .is_some_and(|receipt| !receipt.valid_for(&record.evidence_id))
        })
    {
        return Err("beichen.repair_evidence_invalid");
    }
    Ok(ledger)
}

fn persist_repair_evidence_ledger(
    path: &Path,
    ledger: &RepairEvidenceLedger,
) -> Result<(), &'static str> {
    let parent = path.parent().ok_or("beichen.repair_evidence_invalid")?;
    fs::create_dir_all(parent).map_err(|_| "beichen.repair_evidence_unavailable")?;
    let bytes = serde_json::to_vec(ledger).map_err(|_| "beichen.repair_evidence_invalid")?;
    if bytes.len() as u64 > MAX_INBOX_BYTES {
        return Err("beichen.repair_evidence_full");
    }
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .map_err(|_| "beichen.repair_evidence_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "beichen.repair_evidence_unavailable")?;
    drop(file);
    atomic_replace_file(&temporary, path).map_err(|_| "beichen.repair_evidence_unavailable")?;
    sync_parent(parent).map_err(|_| "beichen.repair_evidence_unavailable")
}

fn load_ledger_resilient(path: &Path) -> Result<ConversationTerminalLedger, &'static str> {
    match load_ledger(path) {
        Ok(ledger) => Ok(ledger),
        Err("beichen.conversation_terminal_inbox_invalid") if path.exists() => {
            let quarantine = path.with_extension(format!("corrupt-{}.json", unix_time_ms()));
            atomic_replace_file(path, &quarantine)
                .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
            eprintln!(
                "YICHEN-BEICHEN-CONVERSATION-TERMINAL-INBOX-QUARANTINED:{}",
                quarantine.display()
            );
            Ok(empty_ledger())
        }
        Err(code) => Err(code),
    }
}

fn load_ledger(path: &Path) -> Result<ConversationTerminalLedger, &'static str> {
    if !path.exists() {
        return Ok(empty_ledger());
    }
    let metadata =
        fs::metadata(path).map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    if metadata.len() > MAX_INBOX_BYTES {
        return Err("beichen.conversation_terminal_inbox_invalid");
    }
    let file = File::open(path).map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_INBOX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    if bytes.len() as u64 > MAX_INBOX_BYTES {
        return Err("beichen.conversation_terminal_inbox_invalid");
    }
    let ledger: ConversationTerminalLedger = serde_json::from_slice(&bytes)
        .map_err(|_| "beichen.conversation_terminal_inbox_invalid")?;
    if ledger.schema_version != INBOX_SCHEMA_VERSION
        || ledger.records.len() > MAX_DELIVERIES
        || ledger.quarantined.len() > MAX_QUARANTINED_RECORDS
    {
        return Err("beichen.conversation_terminal_inbox_invalid");
    }
    Ok(ledger)
}

fn persist_ledger(path: &Path, ledger: &ConversationTerminalLedger) -> Result<(), &'static str> {
    let parent = path
        .parent()
        .ok_or("beichen.conversation_terminal_inbox_invalid")?;
    fs::create_dir_all(parent).map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    let bytes =
        serde_json::to_vec(ledger).map_err(|_| "beichen.conversation_terminal_inbox_invalid")?;
    if bytes.len() as u64 > MAX_INBOX_BYTES {
        return Err("beichen.conversation_terminal_inbox_full");
    }
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    drop(file);
    atomic_replace_file(&temporary, path)
        .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    sync_parent(parent)
}

fn quarantine_record(quarantined: &mut Vec<Value>, record: Value, reason: &str) {
    quarantined.push(
        serde_json::to_value(QuarantinedTerminalRecord {
            quarantined_at_unix_ms: unix_time_ms(),
            reason: reason.to_owned(),
            record,
        })
        .unwrap_or(Value::Null),
    );
    if quarantined.len() > MAX_QUARANTINED_RECORDS {
        quarantined.drain(..quarantined.len() - MAX_QUARANTINED_RECORDS);
    }
}

fn valid_identifier(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(windows)]
fn atomic_replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    durable_move(source, target, true)
}

#[cfg(not(windows))]
fn atomic_replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(source, target)
}

fn sync_parent(parent: &Path) -> Result<(), &'static str> {
    #[cfg(not(windows))]
    {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| "beichen.conversation_terminal_inbox_unavailable")?;
    }
    #[cfg(windows)]
    let _ = parent;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(1);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-terminal-inbox-{}-{}",
                std::process::id(),
                NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("test root");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn delivery(request_id: &str) -> ConversationTerminalDelivery {
        ConversationTerminalDelivery {
            delivery_id: request_id.to_owned(),
            person_id: "person-1".to_owned(),
            session_id: "session-1".to_owned(),
            user_text: "hello".to_owned(),
            attachments: Vec::new(),
            trace: TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace"),
            updates: vec![
                BeichenConversationUpdate {
                    request_id: request_id.to_owned(),
                    completion_reason: None,
                    cot_enabled: None,
                    sidecar_sequence: Some(1),
                    kind: BeichenConversationUpdateKind::Delta,
                    text: Some("answer".to_owned()),
                    code: None,
                    attachment: None,
                    progress: None,
                    interaction: None,
                },
                BeichenConversationUpdate {
                    request_id: request_id.to_owned(),
                    completion_reason: None,
                    cot_enabled: None,
                    sidecar_sequence: None,
                    kind: BeichenConversationUpdateKind::Completed,
                    text: None,
                    code: None,
                    attachment: None,
                    progress: None,
                    interaction: None,
                },
            ],
            created_at_unix_ms: 1,
        }
    }

    fn repair_evidence(evidence_id: &str) -> RepairConversationEvidenceInput {
        RepairConversationEvidenceInput {
            evidence_id: evidence_id.to_owned(),
            request_id: "repair-request-1".to_owned(),
            person_id: "person-1".to_owned(),
            actor_external_id: "person-1".to_owned(),
            session_id: "repair-session-1".to_owned(),
            source_instance_id: "desktop-instance-1".to_owned(),
            activity_scope: "repair-shell".to_owned(),
            role: RepairEvidenceRole::User,
            kind: "user_message".to_owned(),
            text: "请检查损坏的记忆库".to_owned(),
            code: None,
            occurred_at_unix_ms: 10,
        }
    }

    fn repair_evidence_for(person_id: &str, evidence_id: &str) -> RepairConversationEvidenceInput {
        let mut evidence = repair_evidence(evidence_id);
        evidence.request_id = format!("repair-request-{person_id}");
        evidence.person_id = person_id.to_owned();
        evidence.actor_external_id = person_id.to_owned();
        evidence.session_id = format!("repair-session-{person_id}");
        evidence
    }

    fn import_receipt(evidence_id: &str, sequence: u64) -> RepairEvidenceImportReceipt {
        RepairEvidenceImportReceipt {
            schema_version: 1,
            evidence_id: evidence_id.to_owned(),
            sequence,
            information_id: format!("repair-evidence-{sequence}"),
            final_hash: "a".repeat(64),
            journal_source: "m01_experience_journal".to_owned(),
            recovery_cache_observed: true,
            recovery_cache_activation_id: Some("cog-recovery-test".to_owned()),
        }
    }

    #[test]
    fn interaction_receipts_survive_terminal_reopen_without_changing_model_input() {
        let root = TestRoot::new();
        let path = root.0.join("inbox.json");
        for (decision, label) in [
            ("accepted", "确认执行"),
            ("rejected", "拒绝执行"),
            ("cancelled", "取消任务"),
        ] {
            let payload = serde_json::json!({
                "text": "",
                "interaction_response": {
                    "run_id": "run-1",
                    "interaction_id": "interaction-1",
                    "kind": "confirmation",
                    "decision": decision,
                },
            });
            let mut receipt = delivery(decision);
            receipt.user_text = conversation_user_display_text(&payload);
            ConversationTerminalInbox::new(path.clone())
                .store(&receipt)
                .expect("store interaction receipt");
            let restored = ConversationTerminalInbox::new(path.clone())
                .pending_for_person("person-1")
                .expect("reopen interaction receipt");
            assert_eq!(
                restored
                    .iter()
                    .find(|item| item.delivery_id == decision)
                    .expect("stored interaction decision")
                    .user_text,
                label
            );
            assert_eq!(payload["text"], "");
        }
        for text in ["", "补充信息", "  "] {
            assert_eq!(
                conversation_user_display_text(&serde_json::json!({"text": text})),
                text
            );
        }
        for (decision, label) in [("accepted", "确认执行"), ("rejected", "拒绝执行")] {
            assert_eq!(
                conversation_user_display_text(&serde_json::json!({
                    "text": "", "interaction_response": {
                        "run_id": "run-1", "interaction_id": "interaction-1",
                        "kind": "confirmation", "decision": decision,
                        "decision_feedback": "请核一下结果"
                    }
                })),
                format!("{label}：请核一下结果")
            );
        }
        assert_eq!(
            conversation_user_display_text(&serde_json::json!({
                "text": "", "interaction_response": {
                    "run_id": "run-1", "interaction_id": "interaction-1",
                    "kind": "input", "decision": "cancelled"
                }
            })),
            "取消任务"
        );
    }

    #[test]
    fn terminal_survives_reopen_until_explicit_acknowledgement() {
        let root = TestRoot::new();
        let path = root.0.join("inbox.json");
        ConversationTerminalInbox::new(path.clone())
            .store(&delivery("request-1"))
            .expect("store terminal");

        let reopened = ConversationTerminalInbox::new(path);
        assert_eq!(
            reopened
                .pending_for_person("person-1")
                .expect("pull terminal"),
            vec![delivery("request-1")]
        );
        assert!(
            reopened
                .acknowledge("person-1", "request-1")
                .expect("ack terminal")
        );
        assert!(
            reopened
                .pending_for_person("person-1")
                .expect("pull after ack")
                .is_empty()
        );
    }

    #[test]
    fn duplicate_store_is_idempotent_but_conflicting_payload_is_rejected() {
        let root = TestRoot::new();
        let inbox = ConversationTerminalInbox::new(root.0.join("inbox.json"));
        let original = delivery("request-1");
        inbox.store(&original).expect("first store");
        inbox.store(&original).expect("idempotent store");

        let mut conflict = original.clone();
        conflict.user_text = "different".to_owned();
        assert_eq!(
            inbox.store(&conflict),
            Err("beichen.conversation_terminal_delivery_conflict")
        );
        assert_eq!(
            inbox
                .pending_for_person("person-1")
                .expect("pull terminal")
                .len(),
            1
        );
    }

    #[test]
    fn live_store_followed_by_replay_store_still_pulls_once() {
        let root = TestRoot::new();
        let path = root.0.join("inbox.json");
        let live = ConversationTerminalInbox::new(path.clone());
        let terminal = delivery("request-live-replay");
        live.store(&terminal).expect("live terminal store");

        let after_desktop_restart = ConversationTerminalInbox::new(path);
        let mut replayed_terminal = terminal.clone();
        replayed_terminal.created_at_unix_ms += 1_000;
        after_desktop_restart
            .store(&replayed_terminal)
            .expect("idempotent recovery replay store");
        let pulled = after_desktop_restart
            .pending_for_person("person-1")
            .expect("pull after restart");
        assert_eq!(pulled, vec![terminal]);
    }

    #[test]
    fn one_identity_cannot_pull_or_ack_another_identity_terminal() {
        let root = TestRoot::new();
        let inbox = ConversationTerminalInbox::new(root.0.join("inbox.json"));
        inbox
            .store(&delivery("request-person-one"))
            .expect("person one terminal");

        assert!(
            inbox
                .pending_for_person("person-2")
                .expect("person two pull")
                .is_empty()
        );
        assert!(
            !inbox
                .acknowledge("person-2", "request-person-one")
                .expect("person two ack attempt")
        );
        assert_eq!(
            inbox
                .pending_for_person("person-1")
                .expect("person one terminal retained")
                .len(),
            1
        );
    }

    #[test]
    fn malformed_record_is_quarantined_without_blocking_a_valid_terminal() {
        let root = TestRoot::new();
        let path = root.0.join("inbox.json");
        let inbox = ConversationTerminalInbox::new(path.clone());
        inbox.store(&delivery("request-good")).expect("valid store");
        let mut ledger: Value =
            serde_json::from_slice(&fs::read(&path).expect("read ledger")).expect("ledger");
        ledger["records"]
            .as_array_mut()
            .expect("records")
            .insert(0, serde_json::json!({"delivery_id": "poison"}));
        fs::write(
            &path,
            serde_json::to_vec(&ledger).expect("encode attacked ledger"),
        )
        .expect("write attacked ledger");

        let pending = inbox
            .pending_for_person("person-1")
            .expect("poison-isolated pull");
        assert_eq!(pending, vec![delivery("request-good")]);
        let repaired: Value =
            serde_json::from_slice(&fs::read(path).expect("read repaired ledger"))
                .expect("repaired ledger");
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
    fn repair_evidence_survives_terminal_ack_and_imports_in_stable_order() {
        let root = TestRoot::new();
        let inbox = ConversationTerminalInbox::new(root.0.join("inbox.json"));
        inbox.store(&delivery("request-1")).expect("terminal");
        inbox
            .store_repair_evidence(repair_evidence("repair-request-1:user"))
            .expect("repair user evidence");
        let mut retry = repair_evidence("repair-request-1:user");
        retry.occurred_at_unix_ms = 999;
        inbox
            .store_repair_evidence(retry)
            .expect("idempotent retry keeps first boundary time");
        let mut assistant = repair_evidence("repair-request-1:stream:1");
        assistant.role = RepairEvidenceRole::Assistant;
        assistant.kind = "assistant_delta".to_owned();
        assistant.text = "我正在检查。".to_owned();
        inbox
            .store_repair_evidence(assistant)
            .expect("repair assistant evidence");

        assert!(inbox.acknowledge("person-1", "request-1").expect("ack"));
        let pending = inbox
            .pending_repair_evidence("person-1")
            .expect("pending evidence");
        assert_eq!(
            pending
                .iter()
                .map(|record| (record.sequence, record.evidence_id.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (1, "repair-request-1:user"),
                (2, "repair-request-1:stream:1")
            ]
        );
        assert_eq!(pending[0].occurred_at_unix_ms, 10);
    }

    #[test]
    fn repair_evidence_is_cleared_only_after_every_m01_receipt() {
        let root = TestRoot::new();
        let inbox = ConversationTerminalInbox::new(root.0.join("inbox.json"));
        inbox
            .store_repair_evidence(repair_evidence("repair-request-1:user"))
            .expect("first evidence");
        let mut terminal = repair_evidence("repair-request-1:terminal");
        terminal.role = RepairEvidenceRole::System;
        terminal.kind = "terminal".to_owned();
        terminal.text = "failed".to_owned();
        terminal.code = Some("beichen.repair_failed".to_owned());
        inbox
            .store_repair_evidence(terminal)
            .expect("terminal evidence");

        inbox
            .confirm_repair_evidence_import(
                "person-1",
                "repair-request-1:user",
                import_receipt("repair-request-1:user", 1),
            )
            .expect("confirm first");
        assert_eq!(
            inbox.clear_imported_repair_evidence("person-1"),
            Err("beichen.repair_evidence_import_pending")
        );
        inbox
            .confirm_repair_evidence_import(
                "person-1",
                "repair-request-1:terminal",
                import_receipt("repair-request-1:terminal", 2),
            )
            .expect("confirm second");
        assert_eq!(inbox.clear_imported_repair_evidence("person-1"), Ok(2));
        assert!(
            inbox
                .pending_repair_evidence("person-1")
                .expect("empty pending")
                .is_empty()
        );
    }

    #[test]
    fn repair_evidence_generation_check_precedes_every_receipt_commit() {
        let root = TestRoot::new();
        let inbox = ConversationTerminalInbox::new(root.0.join("inbox.json"));
        inbox
            .store_repair_evidence(repair_evidence("repair-request-1:user"))
            .expect("first evidence");
        let mut terminal = repair_evidence("repair-request-1:terminal");
        terminal.role = RepairEvidenceRole::System;
        terminal.kind = "terminal".to_owned();
        terminal.text = "failed".to_owned();
        terminal.code = Some("beichen.repair_failed".to_owned());
        inbox
            .store_repair_evidence(terminal)
            .expect("terminal evidence");

        let result = inbox.import_pending_repair_evidence(
            "person-1",
            |evidence| Ok(import_receipt(&evidence.evidence_id, evidence.sequence)),
            || Err("beichen.repair_evidence_cache_generation_mismatch"),
        );
        assert_eq!(
            result,
            Err("beichen.repair_evidence_cache_generation_mismatch")
        );
        let pending = inbox
            .pending_repair_evidence("person-1")
            .expect("retained evidence");
        assert_eq!(pending.len(), 2);
        assert!(
            pending
                .iter()
                .all(|evidence| evidence.import_receipt.is_none())
        );
    }

    #[test]
    fn repair_evidence_import_and_cleanup_are_isolated_per_person() {
        let root = TestRoot::new();
        let inbox = ConversationTerminalInbox::new(root.0.join("inbox.json"));
        let evidence_path = root.0.join("repair_conversation_evidence.json");
        inbox
            .store_repair_evidence(repair_evidence_for("person-a", "repair-request-a:user"))
            .expect("person a evidence");
        inbox
            .store_repair_evidence(repair_evidence_for("person-b", "repair-request-b:user"))
            .expect("person b evidence");

        assert_eq!(
            inbox
                .pending_repair_evidence("person-a")
                .expect("person a pending")
                .len(),
            1
        );
        assert_eq!(
            inbox
                .pending_repair_evidence("person-b")
                .expect("person b pending")
                .len(),
            1
        );
        assert_eq!(
            inbox.confirm_repair_evidence_import(
                "person-b",
                "repair-request-a:user",
                import_receipt("repair-request-a:user", 1),
            ),
            Err("beichen.repair_evidence_not_found")
        );

        let imported_a = inbox
            .import_pending_repair_evidence(
                "person-a",
                |evidence| Ok(import_receipt(&evidence.evidence_id, evidence.sequence)),
                || Ok(()),
            )
            .expect("import person a");
        assert_eq!(imported_a.imported_count, 1);
        assert!(
            inbox
                .pending_repair_evidence("person-a")
                .expect("person a cleared")
                .is_empty()
        );
        let pending_b = inbox
            .pending_repair_evidence("person-b")
            .expect("person b retained");
        assert_eq!(pending_b.len(), 1);
        assert_eq!(pending_b[0].evidence_id, "repair-request-b:user");
        assert!(evidence_path.exists());

        inbox
            .import_pending_repair_evidence(
                "person-b",
                |evidence| Ok(import_receipt(&evidence.evidence_id, evidence.sequence)),
                || Ok(()),
            )
            .expect("import person b");
        assert!(!evidence_path.exists());
    }
}
