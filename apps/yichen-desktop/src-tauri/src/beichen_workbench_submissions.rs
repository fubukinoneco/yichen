//! Submission retries stay within one worker instance; interruptions end old work.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

type AckTransportStateRow = (String, Option<String>, Option<String>, bool, bool, bool);
type InterruptedExecution = (DeliveryBinding, String, Option<String>);

pub(super) fn now_ms() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .map_err(|_| "beichen.clock_unavailable")
}

impl DeliveryStore {
    pub fn retire_stale_acknowledgements(
        &mut self,
        person: &str,
        workspace: &str,
        current_runtime_instance_ref: &str,
    ) -> Result<(), &'static str> {
        let transaction = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let candidates = {
            let mut statement = transaction
                .prepare(
                    "SELECT local_task_id,prepared_submission_json,report_ref
                     FROM workbench_deliveries
                     WHERE person_id=?1 AND workspace_id=?2 AND report_ref IS NOT NULL
                     AND feedback_saved=1 AND acknowledged=0 AND ack_transport_retired=0
                     ORDER BY rowid LIMIT 50",
                )
                .map_err(|_| STORAGE)?;
            statement
                .query_map(params![person, workspace], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(|_| STORAGE)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| STORAGE)?
        };
        for (local_task_id, encoded_prepared, report_ref) in candidates {
            let prepared_instance_ref = encoded_prepared
                .as_deref()
                .map(|encoded| {
                    serde_json::from_str::<PreparedSubmission>(encoded)
                        .map(|prepared| prepared.runtime_instance_ref)
                        .map_err(|_| STORAGE)
                })
                .transpose()?
                .flatten();
            if prepared_instance_ref.as_deref() == Some(current_runtime_instance_ref) {
                continue;
            }
            let changed = transaction
                .execute(
                    "UPDATE workbench_deliveries SET ack_transport_retired=1
                     WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3
                     AND report_ref=?4 AND feedback_saved=1 AND acknowledged=0
                     AND ack_transport_retired=0",
                    params![person, workspace, local_task_id, report_ref],
                )
                .map_err(|_| STORAGE)?;
            if changed != 1 {
                return Err("beichen.workbench.binding_conflict");
            }
        }
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(())
    }

    pub fn retire_ack_transport(
        &mut self,
        binding: &DeliveryBinding,
        report_ref: &str,
        expected_runtime_instance_ref: Option<&str>,
    ) -> Result<(), &'static str> {
        let transaction = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let found: Option<AckTransportStateRow> = transaction
            .query_row(
                "SELECT binding_json,prepared_submission_json,report_ref,
                     feedback_saved,acknowledged,ack_transport_retired
                     FROM workbench_deliveries
                     WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3",
                params![
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| STORAGE)?;
        let (
            encoded_binding,
            encoded_prepared,
            stored_report_ref,
            feedback_saved,
            acknowledged,
            ack_transport_retired,
        ) = found.ok_or("beichen.workbench.binding_not_found")?;
        let stored_binding: DeliveryBinding =
            serde_json::from_str(&encoded_binding).map_err(|_| STORAGE)?;
        if &stored_binding != binding || stored_report_ref.as_deref() != Some(report_ref) {
            return Err("beichen.workbench.binding_conflict");
        }
        let stored_runtime_instance_ref = encoded_prepared
            .as_deref()
            .map(|encoded| {
                serde_json::from_str::<PreparedSubmission>(encoded)
                    .map(|prepared| prepared.runtime_instance_ref)
                    .map_err(|_| STORAGE)
            })
            .transpose()?
            .flatten();
        if stored_runtime_instance_ref.as_deref() != expected_runtime_instance_ref {
            return Err("beichen.workbench.binding_conflict");
        }
        if acknowledged || ack_transport_retired {
            transaction.commit().map_err(|_| STORAGE)?;
            return Ok(());
        }
        if !feedback_saved {
            return Err("beichen.workbench.binding_conflict");
        }
        let changed = transaction
            .execute(
                "UPDATE workbench_deliveries SET ack_transport_retired=1
                 WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3
                 AND report_ref=?4 AND feedback_saved=1 AND acknowledged=0
                 AND ack_transport_retired=0",
                params![
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id,
                    report_ref
                ],
            )
            .map_err(|_| STORAGE)?;
        if changed != 1 {
            return Err("beichen.workbench.binding_conflict");
        }
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(())
    }

    pub fn stale_execution_bindings(
        &self,
        person: &str,
        workspace: &str,
        runtime_instance_ref: &str,
    ) -> Result<Vec<InterruptedExecution>, &'static str> {
        let mut statement = self
            .0
            .prepare(
                "SELECT binding_json,execution_ref,prepared_submission_json
             FROM workbench_deliveries
             WHERE person_id=?1 AND workspace_id=?2 AND execution_ref IS NOT NULL
             AND report_ref IS NULL AND submission_rejected=0 AND acknowledged=0
             ORDER BY local_task_id",
            )
            .map_err(|_| STORAGE)?;
        let mut stale = Vec::new();
        let rows = statement
            .query_map(params![person, workspace], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(|_| STORAGE)?;
        for row in rows {
            let (binding, execution_ref, prepared) = row.map_err(|_| STORAGE)?;
            let prepared: Option<PreparedSubmission> = prepared
                .map(|value| serde_json::from_str(&value))
                .transpose()
                .map_err(|_| STORAGE)?;
            let prepared_instance_ref = prepared
                .as_ref()
                .and_then(|value| value.runtime_instance_ref.clone());
            if prepared_instance_ref.as_deref() != Some(runtime_instance_ref) {
                stale.push((
                    serde_json::from_str(&binding).map_err(|_| STORAGE)?,
                    execution_ref,
                    prepared_instance_ref,
                ));
                if stale.len() == 50 {
                    break;
                }
            }
        }
        Ok(stale)
    }

    pub fn retire_stale_executions(
        &mut self,
        person: &str,
        workspace: &str,
        current_instance: &str,
    ) -> Result<(), &'static str> {
        for (binding, execution_ref, previous_instance) in
            self.stale_execution_bindings(person, workspace, current_instance)?
        {
            self.reject_interrupted_execution(
                &binding,
                &execution_ref,
                previous_instance.as_deref(),
            )?;
        }
        Ok(())
    }

    pub fn reject_interrupted_execution(
        &mut self,
        binding: &DeliveryBinding,
        expected_execution_ref: &str,
        expected_runtime_instance_ref: Option<&str>,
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
                params![
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id
                ],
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
            execution_ref,
            report_ref,
            submission_rejected,
            feedback_saved,
            acknowledged,
        ) = found.ok_or("beichen.workbench.binding_not_found")?;
        let stored_binding: DeliveryBinding =
            serde_json::from_str(&encoded_binding).map_err(|_| STORAGE)?;
        if &stored_binding != binding || execution_ref.as_deref() != Some(expected_execution_ref) {
            return Err("beichen.workbench.binding_conflict");
        }
        let stored_runtime_instance_ref = encoded_prepared
            .as_deref()
            .map(|encoded| {
                serde_json::from_str::<PreparedSubmission>(encoded)
                    .map(|prepared| prepared.runtime_instance_ref)
                    .map_err(|_| STORAGE)
            })
            .transpose()?
            .flatten();
        if stored_runtime_instance_ref.as_deref() != expected_runtime_instance_ref {
            return Err("beichen.workbench.binding_conflict");
        }
        if report_ref.is_some() || submission_rejected {
            transaction.commit().map_err(|_| STORAGE)?;
            return Ok(());
        }
        if feedback_saved || acknowledged {
            return Err("beichen.workbench.binding_conflict");
        }
        let changed = transaction
            .execute(
                "UPDATE workbench_deliveries SET submission_rejected=1,submission_result_json=?1
                 WHERE person_id=?2 AND workspace_id=?3 AND local_task_id=?4
                 AND execution_ref=?5 AND report_ref IS NULL AND submission_rejected=0
                 AND feedback_saved=0 AND acknowledged=0",
                params![
                    json!({"failure_summary":"llm.workbench.task_interrupted_by_restart"})
                        .to_string(),
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id,
                    expected_execution_ref,
                ],
            )
            .map_err(|_| STORAGE)?;
        if changed != 1 {
            return Err("beichen.workbench.binding_conflict");
        }
        transaction.commit().map_err(|_| STORAGE)?;
        Ok(())
    }

    pub fn due_submissions(
        &self,
        person: &str,
        workspace: &str,
    ) -> Result<Vec<(DeliveryBinding, PreparedSubmission)>, &'static str> {
        let mut statement = self
            .0
            .prepare(
                "SELECT binding_json,prepared_submission_json FROM workbench_deliveries
             WHERE person_id=?1 AND workspace_id=?2 AND execution_ref IS NULL
             AND submission_rejected=0 AND prepared_submission_json IS NOT NULL
             AND submission_retry_at<=?3 ORDER BY submission_retry_at,local_task_id LIMIT 50",
            )
            .map_err(|_| STORAGE)?;
        statement
            .query_map(params![person, workspace, now_ms()?], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|_| STORAGE)?
            .map(|row| {
                let (binding, prepared) = row.map_err(|_| STORAGE)?;
                Ok((
                    serde_json::from_str(&binding).map_err(|_| STORAGE)?,
                    serde_json::from_str(&prepared).map_err(|_| STORAGE)?,
                ))
            })
            .collect()
    }

    pub fn defer_submission(&self, binding: &DeliveryBinding) -> Result<(), &'static str> {
        self.0
            .execute(
                "UPDATE workbench_deliveries SET submission_retry_at=?1
             WHERE person_id=?2 AND workspace_id=?3 AND local_task_id=?4
             AND execution_ref IS NULL AND submission_rejected=0",
                params![
                    now_ms()?.saturating_add(30_000),
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id
                ],
            )
            .map_err(|_| STORAGE)?;
        Ok(())
    }

    pub fn reject_submission(
        &self,
        binding: &DeliveryBinding,
        failure_summary: &str,
    ) -> Result<(), &'static str> {
        let result =
            json!({"failure_summary": failure_summary.chars().take(2000).collect::<String>()});
        self.0
            .execute(
                "UPDATE workbench_deliveries SET submission_rejected=1,submission_result_json=?1
             WHERE person_id=?2 AND workspace_id=?3 AND local_task_id=?4 AND execution_ref IS NULL",
                params![
                    result.to_string(),
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id
                ],
            )
            .map_err(|_| STORAGE)?;
        Ok(())
    }

    pub fn pending_submission_rejections(
        &self,
        person: &str,
        workspace: &str,
    ) -> Result<Vec<(DeliveryBinding, Value)>, &'static str> {
        let mut statement = self
            .0
            .prepare(
                "SELECT binding_json,submission_result_json FROM workbench_deliveries
             WHERE person_id=?1 AND workspace_id=?2 AND submission_rejected=1
             AND feedback_saved=0 ORDER BY local_task_id LIMIT 50",
            )
            .map_err(|_| STORAGE)?;
        statement
            .query_map(params![person, workspace], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|_| STORAGE)?
            .map(|row| {
                let (binding, result) = row.map_err(|_| STORAGE)?;
                let binding: DeliveryBinding =
                    serde_json::from_str(&binding).map_err(|_| STORAGE)?;
                let result: Value = serde_json::from_str(&result).map_err(|_| STORAGE)?;
                let summary = result
                    .get("failure_summary")
                    .or_else(|| result.pointer("/error/message"))
                    .or_else(|| result.pointer("/error/code"))
                    .and_then(Value::as_str)
                    .unwrap_or("llm.task.submission_rejected");
                let payload = json!({
                    "local_task_id": binding.local_task_id,
                    "owner_run_id": binding.request.owner_run_id,
                    "logical_work_thread_ref": binding.request.logical_work_thread_ref,
                    "failure_summary": summary.chars().take(2000).collect::<String>(),
                });
                Ok((binding, payload))
            })
            .collect()
    }

    pub fn mark_submission_rejection_delivered(
        &self,
        binding: &DeliveryBinding,
    ) -> Result<(), &'static str> {
        self.0
            .execute(
                "UPDATE workbench_deliveries SET feedback_saved=1
             WHERE person_id=?1 AND workspace_id=?2 AND local_task_id=?3 AND submission_rejected=1",
                params![
                    binding.person_id,
                    binding.workspace_id,
                    binding.local_task_id
                ],
            )
            .map_err(|_| STORAGE)?;
        Ok(())
    }
}
