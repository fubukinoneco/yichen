//! Desktop-owned submission bindings and terminal inbox. No Workbench execution state machine.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const STORAGE: &str = "beichen.workbench.delivery_storage_unavailable";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryProbeStep {
    PendingAckPrepare,
    PendingAckQuery,
    PendingAckRows,
    PendingAckJson,
    ObserveRecord,
    ReadFeedback,
    ReadRejection,
    ReadTarget,
    BuildPayload,
    PublishTransport,
    PersistFeedback,
    AckTransport,
    PersistAck,
}

impl DeliveryProbeStep {
    pub(crate) fn timeline_stage(self) -> &'static str {
        match self {
            Self::PendingAckPrepare => "delivery.local_ack.prepare",
            Self::PendingAckQuery => "delivery.local_ack.query",
            Self::PendingAckRows => "delivery.local_ack.rows",
            Self::PendingAckJson => "delivery.local_ack.json",
            Self::ObserveRecord => "delivery.record.observe",
            Self::ReadFeedback => "delivery.record.feedback",
            Self::ReadRejection => "delivery.record.rejection",
            Self::ReadTarget => "delivery.target.read",
            Self::BuildPayload => "delivery.payload.build",
            Self::PublishTransport => "delivery.publish.transport",
            Self::PersistFeedback => "delivery.publish.persist",
            Self::AckTransport => "delivery.ack.transport",
            Self::PersistAck => "delivery.ack.persist",
        }
    }
}

type DeliveryProbe<'a> = &'a mut dyn FnMut(DeliveryProbeStep, &'static str, Option<&'static str>);

type AdmissionStateRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    bool,
    bool,
);
type ExecutionBindingRow = (String, Option<String>, Option<String>, bool, bool, bool);

fn delivery_step<T>(
    probe: DeliveryProbe<'_>,
    step: DeliveryProbeStep,
    operation: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    probe(step, "begin", None);
    let result = operation();
    match &result {
        Ok(_) => probe(step, "succeeded", None),
        Err(code) => probe(step, "failed", Some(*code)),
    }
    result
}
const INVALID: &str = "beichen.workbench.delivery_invalid";

#[cfg(test)]
#[path = "beichen_workbench_delivery_tests.rs"]
mod tests;

#[path = "beichen_workbench_submissions.rs"]
mod submissions;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct BindingRequest {
    pub call_id: String,
    pub owner_run_id: String,
    pub logical_work_thread_ref: Value,
    pub task_summary: String,
    pub display_name: Option<String>,
    pub business_target_ref: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct DeliveryBinding {
    pub person_id: String,
    pub workspace_id: String,
    pub local_task_id: String,
    pub caller_idempotency_key: String,
    pub external_task_ref: String,
    pub request: BindingRequest,
    pub trusted_context: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct PreparedTaskInput {
    pub public_ref: String,
    pub kind: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub media_type: String,
    pub display_name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct PreparedSubmission {
    #[serde(default)]
    pub runtime_instance_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_skill_identity: Option<PreparedTaskSkillIdentity>,
    pub business_request: Value,
    pub task: Value,
    pub inputs: Vec<PreparedTaskInput>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparedTaskSkillIdentity {
    pub subject_id: String,
    pub identity_epoch: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenTaskSkillScope {
    pub owner_person_id: String,
    pub subject_id: String,
    pub workspace_id: String,
    pub identity_epoch: String,
    pub workbench_worker: String,
    pub call_id: String,
}

impl PreparedSubmission {
    pub(crate) fn sequence_skill_scope(
        &self, person: &str, workspace: &str,
    ) -> Option<BeichenTaskSkillScope> {
        let identity = self.sequence_skill_identity.as_ref()?;
        let worker = self.runtime_instance_ref.as_ref()?;
        let call_id = self.task.get("external_task_ref")?.as_str()?.strip_prefix("beichen-task:")?;
        local_task_id_for_call(call_id).ok()?;
        if self.task.get("caller_idempotency_key")?.as_str()? != format!("beichen-submit-{call_id}")
            || self.task.get("task_port_ref")?.as_str()? != "port:llm-workbench-beichen-v2"
            || self.task.get("operation")?.as_str()? != "llm.task.submit"
        {
            return None;
        }
        Some(BeichenTaskSkillScope {
            owner_person_id: person.to_owned(),
            subject_id: identity.subject_id.clone(),
            workspace_id: workspace.to_owned(),
            identity_epoch: identity.identity_epoch.clone(),
            workbench_worker: worker.clone(),
            call_id: call_id.to_owned(),
        })
    }
}

impl DeliveryBinding {
    pub fn receipt(&self) -> Value {
        json!({
            "local_task_id": self.local_task_id,
            "caller_idempotency_key": self.caller_idempotency_key,
            "external_task_ref": self.external_task_ref,
        })
    }
}

pub(crate) fn local_task_id_for_call(call_id: &str) -> Result<String, &'static str> {
    let id = call_id.strip_prefix("call_").ok_or(INVALID)?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(INVALID);
    }
    Ok(format!("batk_{id}"))
}

pub(crate) struct DeliveryStore(Connection);

impl DeliveryStore {
    pub fn open(path: &Path) -> Result<Self, &'static str> {
        let parent = path.parent().ok_or(STORAGE)?;
        std::fs::create_dir_all(parent).map_err(|_| STORAGE)?;
        let mut connection = Connection::open(path).map_err(|_| STORAGE)?;
        connection
            .busy_timeout(Duration::from_secs(3))
            .map_err(|_| STORAGE)?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS workbench_deliveries (
               person_id TEXT NOT NULL, workspace_id TEXT NOT NULL,
               local_task_id TEXT NOT NULL, external_task_ref TEXT NOT NULL,
               binding_json TEXT NOT NULL, prepared_submission_json TEXT,
               submission_result_json TEXT, submission_retry_at INTEGER NOT NULL DEFAULT 0,
               execution_ref TEXT, report_ref TEXT,
               report_json TEXT, feedback_saved INTEGER NOT NULL DEFAULT 0,
               acknowledged INTEGER NOT NULL DEFAULT 0,
               ack_transport_retired INTEGER NOT NULL DEFAULT 0,
               submission_rejected INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(person_id, workspace_id, local_task_id),
               UNIQUE(person_id, workspace_id, report_ref)
             );",
            )
            .map_err(|_| STORAGE)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let has_ack_transport_retired = {
            let mut statement = transaction
                .prepare("PRAGMA table_info(workbench_deliveries)")
                .map_err(|_| STORAGE)?;
            statement
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|_| STORAGE)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| STORAGE)?
                .into_iter()
                .any(|name| name == "ack_transport_retired")
        };
        if !has_ack_transport_retired {
            transaction
                .execute(
                    "ALTER TABLE workbench_deliveries
                     ADD COLUMN ack_transport_retired INTEGER NOT NULL DEFAULT 0",
                    [],
                )
                .map_err(|_| STORAGE)?;
        }
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(Self(connection))
    }

    pub fn open_read_only(path: &Path) -> Result<Self, &'static str> {
        Self::open_read_only_with_timeout(path, Duration::from_secs(3))
    }

    pub(crate) fn open_read_only_with_timeout(
        path: &Path,
        timeout: Duration,
    ) -> Result<Self, &'static str> {
        if !path.try_exists().map_err(|_| STORAGE)? {
            return Err("beichen.workbench.binding_not_found");
        }
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| STORAGE)?;
        connection.busy_timeout(timeout).map_err(|_| STORAGE)?;
        Ok(Self(connection))
    }

    pub fn bind(
        &mut self,
        person_id: &str,
        workspace_id: &str,
        request: BindingRequest,
        trusted_context: Value,
    ) -> Result<DeliveryBinding, &'static str> {
        let local_task_id = local_task_id_for_call(&request.call_id)?;
        if request.owner_run_id.is_empty()
            || !request.logical_work_thread_ref.is_object()
            || request.task_summary.trim().is_empty()
            || request.task_summary.chars().count() > 65536
        {
            return Err(INVALID);
        }
        let binding = DeliveryBinding {
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            local_task_id,
            external_task_ref: format!("beichen-task:{}", request.call_id),
            caller_idempotency_key: format!("beichen-submit-{}", request.call_id),
            request,
            trusted_context,
        };
        let encoded = serde_json::to_string(&binding).map_err(|_| INVALID)?;
        let transaction = self.0.transaction().map_err(|_| STORAGE)?;
        let existing: Option<String> = transaction.query_row(
            "SELECT binding_json FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
            params![person_id, workspace_id, binding.local_task_id], |row| row.get(0)
        ).optional().map_err(|_| STORAGE)?;
        if let Some(existing) = existing {
            let existing: DeliveryBinding = serde_json::from_str(&existing).map_err(|_| STORAGE)?;
            if existing != binding {
                return Err("beichen.workbench.binding_conflict");
            }
        } else {
            transaction.execute(
                "INSERT INTO workbench_deliveries(person_id,workspace_id,local_task_id,external_task_ref,binding_json) VALUES(?1,?2,?3,?4,?5)",
                params![person_id,workspace_id,binding.local_task_id,binding.external_task_ref,encoded]
            ).map_err(|_| STORAGE)?;
        }
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(binding)
    }

    pub fn scopes(&self, person_id: &str) -> Result<Vec<String>, &'static str> {
        let mut statement = self.0.prepare(
            "SELECT DISTINCT workspace_id FROM workbench_deliveries WHERE person_id=?1
             AND acknowledged=0 AND ack_transport_retired=0
             AND (prepared_submission_json IS NOT NULL OR execution_ref IS NOT NULL OR submission_rejected=1)
             AND (submission_rejected=0 OR feedback_saved=0 OR report_ref IS NOT NULL)
             ORDER BY workspace_id"
        ).map_err(|_| STORAGE)?;
        statement
            .query_map([person_id], |row| row.get(0))
            .map_err(|_| STORAGE)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| STORAGE)
    }

    pub fn get_binding_execution(
        &self,
        person: &str,
        workspace: &str,
        local_task_id: &str,
    ) -> Result<(DeliveryBinding, Option<String>), &'static str> {
        let found: Option<(String, Option<String>)> = self.0.query_row(
            "SELECT binding_json,execution_ref FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
            params![person,workspace,local_task_id], |row| Ok((row.get(0)?,row.get(1)?))
        ).optional().map_err(|_| STORAGE)?;
        let (encoded, execution) = found.ok_or("beichen.workbench.binding_not_found")?;
        Ok((
            serde_json::from_str(&encoded).map_err(|_| STORAGE)?,
            execution,
        ))
    }

    pub(crate) fn check_prepared_skill_scope(
        path: &Path, scope: &BeichenTaskSkillScope, settlement_only: bool,
    ) -> bool {
        let verify = || -> Result<bool, &'static str> {
            let local_task_id = local_task_id_for_call(&scope.call_id)?;
            let store = Self::open_read_only(path)?;
            // Skill reads must not inherit the ordinary delivery writer's timeout.
            store.0.busy_timeout(Duration::from_millis(120)).map_err(|_| STORAGE)?;
            let person = &scope.owner_person_id;
            let workspace = &scope.workspace_id;
            let (binding, prepared, retired): (String, Option<String>, bool) = store.0.query_row(
                "SELECT binding_json,prepared_submission_json,
                 submission_rejected OR report_ref IS NOT NULL OR ack_transport_retired
                 FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
                params![person, workspace, local_task_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).map_err(|_| STORAGE)?;
            let Some(prepared) = prepared else {
                return Ok(false);
            };
            if retired && !settlement_only {
                return Ok(false);
            }
            let binding: DeliveryBinding = serde_json::from_str(&binding).map_err(|_| STORAGE)?;
            let prepared: PreparedSubmission = serde_json::from_str(&prepared).map_err(|_| STORAGE)?;
            Ok(binding.person_id == *person && binding.workspace_id == *workspace
                && binding.local_task_id == local_task_id && binding.request.call_id == scope.call_id
                && prepared.task.get("external_task_ref").and_then(Value::as_str)
                    == Some(binding.external_task_ref.as_str())
                && prepared.task.get("caller_idempotency_key").and_then(Value::as_str)
                    == Some(binding.caller_idempotency_key.as_str())
                && prepared.sequence_skill_scope(person, workspace).as_ref() == Some(scope))
        };
        verify().unwrap_or(false)
    }

    pub fn binding_for_execution(
        &self,
        person: &str,
        workspace: &str,
        execution_ref: &str,
    ) -> Result<DeliveryBinding, &'static str> {
        let mut statement = self
            .0
            .prepare(
                "SELECT binding_json FROM workbench_deliveries
                 WHERE person_id=?1 AND workspace_id=?2 AND execution_ref=?3
                 ORDER BY rowid LIMIT 2",
            )
            .map_err(|_| STORAGE)?;
        let encoded = statement
            .query_map(params![person, workspace, execution_ref], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|_| STORAGE)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| STORAGE)?;
        match encoded.as_slice() {
            [] => Err("beichen.workbench.binding_not_found"),
            [value] => {
                let binding: DeliveryBinding = serde_json::from_str(value).map_err(|_| STORAGE)?;
                if binding.person_id != person || binding.workspace_id != workspace {
                    return Err("beichen.workbench.binding_conflict");
                }
                Ok(binding)
            }
            _ => Err("beichen.workbench.binding_conflict"),
        }
    }

    pub fn get_prepared_submission(
        &self,
        person: &str,
        workspace: &str,
        local_task_id: &str,
    ) -> Result<Option<PreparedSubmission>, &'static str> {
        let encoded: Option<String> = self.0.query_row(
            "SELECT prepared_submission_json FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
            params![person, workspace, local_task_id], |row| row.get(0),
        ).optional().map_err(|_| STORAGE)?.ok_or("beichen.workbench.binding_not_found")?;
        encoded
            .map(|value| serde_json::from_str(&value).map_err(|_| STORAGE))
            .transpose()
    }

    pub fn save_prepared_submission(
        &mut self,
        person: &str,
        workspace: &str,
        local_task_id: &str,
        prepared: &PreparedSubmission,
    ) -> Result<PreparedSubmission, &'static str> {
        let transaction = self.0.transaction().map_err(|_| STORAGE)?;
        let encoded: Option<String> = transaction.query_row(
            "SELECT prepared_submission_json FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
            params![person, workspace, local_task_id], |row| row.get(0),
        ).optional().map_err(|_| STORAGE)?.ok_or("beichen.workbench.binding_not_found")?;
        let result = if let Some(encoded) = encoded {
            let existing: PreparedSubmission =
                serde_json::from_str(&encoded).map_err(|_| STORAGE)?;
            if existing.business_request != prepared.business_request {
                return Err("beichen.workbench.binding_conflict");
            }
            existing
        } else {
            transaction.execute(
                "UPDATE workbench_deliveries SET prepared_submission_json=?1,submission_retry_at=?2 WHERE person_id=?3 AND workspace_id=?4 AND local_task_id=?5",
                params![serde_json::to_string(prepared).map_err(|_| INVALID)?, submissions::now_ms()?.saturating_add(30_000), person, workspace, local_task_id],
            ).map_err(|_| STORAGE)?;
            prepared.clone()
        };
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(result)
    }

    pub fn record_admission(
        &mut self,
        person: &str,
        workspace: &str,
        local_task_id: &str,
        expected_runtime_instance_ref: Option<&str>,
        result: &Value,
    ) -> Result<(), &'static str> {
        let transaction = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let found: Option<AdmissionStateRow> = transaction
            .query_row(
                "SELECT binding_json,prepared_submission_json,execution_ref,report_ref,
                 submission_rejected,feedback_saved,acknowledged
                 FROM workbench_deliveries
                 WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
                params![person, workspace, local_task_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| STORAGE)?;
        let (
            encoded_binding,
            encoded_prepared,
            previous_execution,
            previous_report,
            submission_rejected,
            feedback_saved,
            acknowledged,
        ) = found.ok_or("beichen.workbench.binding_not_found")?;
        let binding: DeliveryBinding =
            serde_json::from_str(&encoded_binding).map_err(|_| STORAGE)?;
        let prepared: PreparedSubmission =
            serde_json::from_str(&encoded_prepared.ok_or("beichen.workbench.binding_conflict")?)
                .map_err(|_| STORAGE)?;
        if prepared.runtime_instance_ref.as_deref() != expected_runtime_instance_ref {
            return Err("beichen.workbench.binding_conflict");
        }
        if result.get("caller_idempotency_key").and_then(Value::as_str)
            != Some(binding.caller_idempotency_key.as_str())
        {
            return Err("beichen.workbench.binding_conflict");
        }
        let admitted = result
            .get("admitted")
            .and_then(Value::as_bool)
            .ok_or(INVALID)?;
        if !admitted {
            let retryable = result
                .get("retryable")
                .and_then(Value::as_bool)
                .ok_or(INVALID)?;
            if submission_rejected {
                transaction.commit().map_err(|_| STORAGE)?;
                return Ok(());
            }
            if previous_execution.is_some()
                || previous_report.is_some()
                || feedback_saved
                || acknowledged
            {
                return Err("beichen.workbench.binding_conflict");
            }
            let retry_at = result
                .get("retry_after_unix_ms")
                .and_then(Value::as_u64)
                .unwrap_or(submissions::now_ms()?.saturating_add(30_000));
            let changed = transaction.execute(
                "UPDATE workbench_deliveries SET submission_rejected=?1,submission_result_json=?2,submission_retry_at=?3
                 WHERE person_id=?4 AND workspace_id=?5 AND local_task_id=?6
                 AND execution_ref IS NULL AND report_ref IS NULL AND submission_rejected=0
                 AND feedback_saved=0 AND acknowledged=0",
                params![!retryable, result.to_string(), retry_at, person, workspace, local_task_id]
            ).map_err(|_| STORAGE)?;
            if changed != 1 {
                return Err("beichen.workbench.binding_conflict");
            }
            transaction.commit().map_err(|_| STORAGE)?;
            return Ok(());
        }
        let execution = required(result, "execution_ref")?;
        if previous_execution
            .as_deref()
            .is_some_and(|value| value != execution)
            || submission_rejected
        {
            return Err("beichen.workbench.binding_conflict");
        }
        if previous_execution.is_some() {
            transaction.commit().map_err(|_| STORAGE)?;
            return Ok(());
        }
        if previous_report.is_some() || feedback_saved || acknowledged {
            return Err("beichen.workbench.binding_conflict");
        }
        let changed = transaction
            .execute(
                "UPDATE workbench_deliveries SET execution_ref=?1
                 WHERE person_id=?2 AND workspace_id=?3 AND local_task_id=?4
                 AND execution_ref IS NULL AND report_ref IS NULL AND submission_rejected=0
                 AND feedback_saved=0 AND acknowledged=0",
                params![execution, person, workspace, local_task_id],
            )
            .map_err(|_| STORAGE)?;
        if changed != 1 {
            return Err("beichen.workbench.binding_conflict");
        }
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(())
    }

    pub fn binding_for_report(
        &self,
        person: &str,
        workspace: &str,
        report_ref: &str,
    ) -> Result<DeliveryBinding, &'static str> {
        let encoded: Option<String> = self.0.query_row(
            "SELECT binding_json FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND report_ref=?3",
            params![person, workspace, report_ref], |row| row.get(0),
        ).optional().map_err(|_| STORAGE)?;
        serde_json::from_str(&encoded.ok_or("beichen.workbench.binding_not_found")?)
            .map_err(|_| STORAGE)
    }

    pub fn bind_execution_reference(
        &mut self,
        person: &str,
        workspace: &str,
        execution: &str,
        external: &str,
    ) -> Result<DeliveryBinding, &'static str> {
        let transaction = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let found: Option<ExecutionBindingRow> = transaction.query_row(
            "SELECT binding_json,execution_ref,report_ref,submission_rejected,feedback_saved,acknowledged
             FROM workbench_deliveries
             WHERE person_id=?1 AND workspace_id=?2 AND external_task_ref=?3",
            params![person,workspace,external],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))
        ).optional().map_err(|_| STORAGE)?;
        let (encoded, previous, report_ref, submission_rejected, feedback_saved, acknowledged) =
            found.ok_or("beichen.workbench.binding_not_found")?;
        if previous.as_deref().is_some_and(|value| value != execution) {
            return Err("beichen.workbench.binding_conflict");
        }
        if report_ref.is_some() || submission_rejected || feedback_saved || acknowledged {
            return Err("beichen.workbench.binding_conflict");
        }
        if previous.is_none() {
            let changed = transaction
                .execute(
                    "UPDATE workbench_deliveries SET execution_ref=?1
                 WHERE person_id=?2 AND workspace_id=?3 AND external_task_ref=?4
                 AND execution_ref IS NULL AND report_ref IS NULL AND submission_rejected=0
                 AND feedback_saved=0 AND acknowledged=0",
                    params![execution, person, workspace, external],
                )
                .map_err(|_| STORAGE)?;
            if changed != 1 {
                return Err("beichen.workbench.binding_conflict");
            }
        }
        transaction.commit().map_err(|_| STORAGE)?;
        serde_json::from_str(&encoded).map_err(|_| STORAGE)
    }

    pub fn observe(
        &mut self,
        person: &str,
        workspace: &str,
        report: &Value,
    ) -> Result<DeliveryBinding, &'static str> {
        let report_ref = required(report, "report_ref")?;
        let execution_ref = required(report, "execution_ref")?;
        let external_ref = required(report, "external_task_ref")?;
        if !matches!(
            report.get("terminal_disposition").and_then(Value::as_str),
            Some("completed" | "failed" | "blocked" | "cancelled")
        ) {
            return Err(INVALID);
        }
        let transaction = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let found: Option<(String, Option<String>, Option<String>)> = transaction.query_row(
            "SELECT binding_json,execution_ref,report_ref FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND external_task_ref=?3",
            params![person, workspace, external_ref], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
        ).optional().map_err(|_| STORAGE)?;
        let (encoded, execution, previous_report) =
            found.ok_or("beichen.workbench.binding_not_found")?;
        if execution
            .as_deref()
            .is_some_and(|value| value != execution_ref)
            || previous_report
                .as_deref()
                .is_some_and(|value| value != report_ref)
        {
            return Err("beichen.workbench.binding_conflict");
        }
        let binding: DeliveryBinding = serde_json::from_str(&encoded).map_err(|_| STORAGE)?;
        transaction.execute(
            "UPDATE workbench_deliveries SET execution_ref=?1,report_ref=?2,report_json=?3 WHERE person_id=?4 AND workspace_id=?5 AND local_task_id=?6",
            params![execution_ref,report_ref,serde_json::to_string(report).map_err(|_| INVALID)?,person,workspace,binding.local_task_id]
        ).map_err(|_| STORAGE)?;
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(binding)
    }

    pub fn feedback_saved(
        &self,
        binding: &DeliveryBinding,
        report_ref: &str,
    ) -> Result<bool, &'static str> {
        self.0.query_row(
            "SELECT feedback_saved FROM workbench_deliveries WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3 AND report_ref=?4",
            params![binding.person_id,binding.workspace_id,binding.local_task_id,report_ref], |row| row.get(0)
        ).map_err(|_| STORAGE)
    }

    fn submission_rejected(
        &self,
        binding: &DeliveryBinding,
        report_ref: &str,
    ) -> Result<bool, &'static str> {
        self.0
            .query_row(
                "SELECT submission_rejected FROM workbench_deliveries
             WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3 AND report_ref=?4",
                params![
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id,
                    report_ref
                ],
                |row| row.get(0),
            )
            .map_err(|_| STORAGE)
    }

    #[cfg(test)]
    pub fn pending_acknowledgements(
        &self,
        person: &str,
        workspace: &str,
    ) -> Result<Vec<Value>, &'static str> {
        self.pending_acknowledgements_observed(person, workspace, &mut |_, _, _| {})
    }

    pub(crate) fn pending_acknowledgements_observed(
        &self,
        person: &str,
        workspace: &str,
        probe: DeliveryProbe<'_>,
    ) -> Result<Vec<Value>, &'static str> {
        let mut statement = delivery_step(probe, DeliveryProbeStep::PendingAckPrepare, || {
            self.0
                .prepare(
                    "SELECT report_json FROM workbench_deliveries
                 WHERE person_id=?1 AND workspace_id=?2
                 AND report_ref IS NOT NULL AND report_json IS NOT NULL
                 AND feedback_saved=1 AND acknowledged=0 AND ack_transport_retired=0
                 ORDER BY rowid LIMIT 50",
                )
                .map_err(|_| STORAGE)
        })?;
        let rows = delivery_step(probe, DeliveryProbeStep::PendingAckQuery, || {
            statement
                .query_map(params![person, workspace], |row| row.get::<_, String>(0))
                .map_err(|_| STORAGE)
        })?;
        let rows = delivery_step(probe, DeliveryProbeStep::PendingAckRows, || {
            rows.collect::<Result<Vec<_>, _>>().map_err(|_| STORAGE)
        })?;
        delivery_step(probe, DeliveryProbeStep::PendingAckJson, || {
            rows.into_iter()
                .map(|text| serde_json::from_str(&text).map_err(|_| STORAGE))
                .collect()
        })
    }

    pub fn bind_execution_reference_for_external(
        &mut self,
        person: &str,
        execution: &str,
        external: &str,
    ) -> Result<DeliveryBinding, &'static str> {
        let workspaces = {
            let mut statement=self.0.prepare("SELECT workspace_id FROM workbench_deliveries WHERE person_id=?1 AND external_task_ref=?2 LIMIT 2").map_err(|_| STORAGE)?;
            statement
                .query_map(params![person, external], |row| row.get::<_, String>(0))
                .map_err(|_| STORAGE)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| STORAGE)?
        };
        if workspaces.len() != 1 {
            return Err("beichen.workbench.binding_not_found");
        }
        self.bind_execution_reference(person, &workspaces[0], execution, external)
    }

    pub fn mark_feedback(
        &self,
        binding: &DeliveryBinding,
        report_ref: &str,
    ) -> Result<(), &'static str> {
        self.mark(binding, report_ref, false)
    }

    pub fn mark_acknowledged(
        &self,
        binding: &DeliveryBinding,
        report_ref: &str,
    ) -> Result<(), &'static str> {
        self.mark(binding, report_ref, true)
    }

    fn mark(
        &self,
        binding: &DeliveryBinding,
        report_ref: &str,
        ack: bool,
    ) -> Result<(), &'static str> {
        let sql = if ack {
            "UPDATE workbench_deliveries SET acknowledged=1 WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3 AND report_ref=?4 AND feedback_saved=1 AND ack_transport_retired=0"
        } else {
            "UPDATE workbench_deliveries SET feedback_saved=1 WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3 AND report_ref=?4"
        };
        let count = self
            .0
            .execute(
                sql,
                params![
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id,
                    report_ref
                ],
            )
            .map_err(|_| STORAGE)?;
        if count != 1 {
            return Err(INVALID);
        }
        Ok(())
    }

    pub fn active_projection(&self, person: &str) -> Result<Value, &'static str> {
        let mut statement = self.0.prepare(
            "SELECT binding_json,report_ref FROM workbench_deliveries WHERE person_id=?1 AND acknowledged=0 AND ack_transport_retired=0
             AND (prepared_submission_json IS NOT NULL OR execution_ref IS NOT NULL)
             AND submission_rejected=0 ORDER BY rowid LIMIT 100"
        ).map_err(|_| STORAGE)?;
        let records = statement
            .query_map([person], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(|_| STORAGE)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| STORAGE)?;
        let tasks = records.into_iter().map(|(encoded,report)| {
            let binding: DeliveryBinding = serde_json::from_str(&encoded).map_err(|_| STORAGE)?;
            Ok(json!({"local_task_id":binding.local_task_id,"display_name":binding.request.display_name,
                "state":if report.is_some(){"delivering"}else{"waiting"}}))
        }).collect::<Result<Vec<_>,&'static str>>()?;
        Ok(json!({"tasks":tasks}))
    }
}

pub(crate) fn terminal_payload(
    binding: &DeliveryBinding,
    report: &Value,
) -> Result<Value, &'static str> {
    let disposition = required(report, "terminal_disposition")?;
    let summary = report
        .get("result_summary")
        .and_then(Value::as_str)
        .unwrap_or("");
    let summary: String = summary
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .take(2000)
        .collect();
    Ok(json!({
        "local_task_id": binding.local_task_id,
        "owner_run_id": binding.request.owner_run_id,
        "logical_work_thread_ref": binding.request.logical_work_thread_ref,
        "report_ref": required(report,"report_ref")?,
        "execution_ref": required(report,"execution_ref")?,
        "terminal_disposition": disposition,
        "result_summary": if disposition=="completed" { Some(summary.as_str()) } else { None },
        "failure_summary": if disposition!="completed" { Some(summary.as_str()) } else { None },
        "business_target_ref": binding.request.business_target_ref,
        "finished_at_unix_ms": report.get("finalized_at_unix_ms").cloned().unwrap_or(Value::Null),
    }))
}

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str, &'static str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or(INVALID)
}

/// Each callback is an actual boundary: a failed target read or local delivery leaves the report unacknowledged.
#[cfg(test)]
pub(crate) fn deliver_report(
    store: &mut DeliveryStore,
    person: &str,
    workspace: &str,
    report: &Value,
    mut read_target: impl FnMut(&str) -> Result<(), &'static str>,
    mut publish: impl FnMut(&DeliveryBinding, Value) -> Result<(), &'static str>,
    mut acknowledge: impl FnMut(Value) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    deliver_report_observed(
        store,
        DeliveryReportInput {
            person,
            workspace,
            report,
        },
        &mut read_target,
        &mut publish,
        &mut acknowledge,
        |_, _| {},
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryReportStage {
    Observe,
    Publish,
    Ack,
}

pub(crate) struct DeliveryReportInput<'a> {
    pub person: &'a str,
    pub workspace: &'a str,
    pub report: &'a Value,
}

/// Reports a stage only after its complete local durability boundary succeeds,
/// or once with the exact returned code when that stage fails.
#[cfg(test)]
pub(crate) fn deliver_report_observed(
    store: &mut DeliveryStore,
    input: DeliveryReportInput<'_>,
    read_target: impl FnMut(&str) -> Result<(), &'static str>,
    publish: impl FnMut(&DeliveryBinding, Value) -> Result<(), &'static str>,
    acknowledge: impl FnMut(Value) -> Result<(), &'static str>,
    observe_stage: impl FnMut(DeliveryReportStage, Result<(), &'static str>),
) -> Result<(), &'static str> {
    deliver_report_probed(
        store,
        input,
        read_target,
        publish,
        acknowledge,
        observe_stage,
        &mut |_, _, _| {},
    )
}

pub(crate) fn deliver_report_probed(
    store: &mut DeliveryStore,
    input: DeliveryReportInput<'_>,
    mut read_target: impl FnMut(&str) -> Result<(), &'static str>,
    mut publish: impl FnMut(&DeliveryBinding, Value) -> Result<(), &'static str>,
    mut acknowledge: impl FnMut(Value) -> Result<(), &'static str>,
    mut observe_stage: impl FnMut(DeliveryReportStage, Result<(), &'static str>),
    probe: DeliveryProbe<'_>,
) -> Result<(), &'static str> {
    let DeliveryReportInput {
        person,
        workspace,
        report,
    } = input;
    macro_rules! stage_try {
        ($stage:expr, $expression:expr) => {
            match $expression {
                Ok(value) => value,
                Err(code) => {
                    observe_stage($stage, Err(code));
                    return Err(code);
                }
            }
        };
    }

    let binding = stage_try!(
        DeliveryReportStage::Observe,
        delivery_step(probe, DeliveryProbeStep::ObserveRecord, || store
            .observe(person, workspace, report))
    );
    let report_ref = stage_try!(DeliveryReportStage::Observe, required(report, "report_ref"));
    let feedback_saved = stage_try!(
        DeliveryReportStage::Observe,
        delivery_step(probe, DeliveryProbeStep::ReadFeedback, || store
            .feedback_saved(&binding, report_ref))
    );
    let submission_rejected = stage_try!(
        DeliveryReportStage::Observe,
        delivery_step(probe, DeliveryProbeStep::ReadRejection, || store
            .submission_rejected(&binding, report_ref))
    );
    if submission_rejected && !feedback_saved {
        let code = "beichen.workbench.submission_rejection_pending";
        observe_stage(DeliveryReportStage::Observe, Err(code));
        return Err(code);
    }
    let pending_payload = if !feedback_saved {
        if report.get("terminal_disposition").and_then(Value::as_str) == Some("completed") {
            if let Some(target) = binding.request.business_target_ref.as_deref() {
                stage_try!(
                    DeliveryReportStage::Observe,
                    delivery_step(probe, DeliveryProbeStep::ReadTarget, || read_target(target))
                );
            }
        }
        Some(stage_try!(
            DeliveryReportStage::Observe,
            delivery_step(probe, DeliveryProbeStep::BuildPayload, || terminal_payload(
                &binding, report
            ))
        ))
    } else {
        None
    };
    observe_stage(DeliveryReportStage::Observe, Ok(()));
    if let Some(payload) = pending_payload {
        stage_try!(
            DeliveryReportStage::Publish,
            delivery_step(probe, DeliveryProbeStep::PublishTransport, || publish(
                &binding, payload
            ))
        );
        stage_try!(
            DeliveryReportStage::Publish,
            delivery_step(probe, DeliveryProbeStep::PersistFeedback, || store
                .mark_feedback(&binding, report_ref))
        );
        observe_stage(DeliveryReportStage::Publish, Ok(()));
    }
    stage_try!(
        DeliveryReportStage::Ack,
        delivery_step(probe, DeliveryProbeStep::AckTransport, || acknowledge(
            json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
        "caller_idempotency_key":format!("beichen-ack-{}",binding.request.call_id),
        "report_ref":report_ref,"disposition":"accepted"}),
        ))
    );
    stage_try!(
        DeliveryReportStage::Ack,
        delivery_step(probe, DeliveryProbeStep::PersistAck, || store
            .mark_acknowledged(&binding, report_ref))
    );
    observe_stage(DeliveryReportStage::Ack, Ok(()));
    Ok(())
}
