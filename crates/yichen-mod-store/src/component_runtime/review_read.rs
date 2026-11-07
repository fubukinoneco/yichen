//! Read-only discovery of this store's original review and installation facts.
//! No historical row can reopen a Task, ACK a report or grant installation.

use super::*;

const SAVED_REVIEWS_SQL: &str = "
    SELECT m.review_id,m.collected_at_unix_ms,m.material_json,m.material_sha256,
           r.pending_id,r.owner_person_id,r.workspace_id,r.evidence_json,r.evidence_sha256
    FROM yichen_mod_store.component_runtime_review_materials m
    LEFT JOIN yichen_mod_store.component_runtime_reviews r ON r.review_id=m.review_id
    WHERE m.pending_id=$1 AND m.owner_person_id=$2 AND m.workspace_id=$3
      AND ($4::bigint IS NULL OR m.collected_at_unix_ms<$4
           OR (m.collected_at_unix_ms=$4 AND m.review_id<$5))
    ORDER BY m.collected_at_unix_ms DESC,m.review_id DESC LIMIT $6";

const SAVED_CONFIRMATIONS_SQL: &str = "
    SELECT c.confirmation_id,c.confirmed_at_unix_ms,c.confirmation_json,c.confirmation_sha256
    FROM yichen_mod_store.component_runtime_confirmations c
    JOIN yichen_mod_store.component_runtime_reviews r ON r.review_id=c.review_id
    WHERE r.pending_id=$1 AND r.review_id=$2
      AND r.owner_person_id=$3 AND r.workspace_id=$4
      AND c.owner_person_id=$3 AND c.workspace_id=$4
      AND ($5::bigint IS NULL OR c.confirmed_at_unix_ms<$5
           OR (c.confirmed_at_unix_ms=$5 AND c.confirmation_id<$6))
    ORDER BY c.confirmed_at_unix_ms DESC,c.confirmation_id DESC LIMIT $7";

impl PostgresModStore {
    /// Discover saved material even when the original native Run has ended.
    /// A material-only row deliberately remains distinguishable from a real ACK.
    pub fn runtime_saved_reviews(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        limit: u16,
        after: Option<&RuntimeSavedReviewCursor>,
    ) -> Result<RuntimeSavedReviewPage, ModStoreError> {
        owner.validate()?;
        validate_ref(pending_id, 128)?;
        validate_page(
            limit,
            after.map(|cursor| (cursor.collected_at_unix_ms, cursor.review_id.as_str())),
        )?;
        let after_time = after
            .map(|cursor| to_i64(cursor.collected_at_unix_ms))
            .transpose()?;
        let after_id = after.map(|cursor| cursor.review_id.as_str());
        let sql_limit = i64::from(limit) + 1;
        let mut client = self.lock_client()?;
        let mut tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .map_err(|_| database())?;
        bounded_transaction(&mut tx)?;
        let frozen = pending_metadata(&mut tx, owner, pending_id)?.ok_or_else(not_found)?;
        let rows = tx
            .query(
                SAVED_REVIEWS_SQL,
                &[
                    &pending_id,
                    &owner.person_id,
                    &owner.workspace_id,
                    &after_time,
                    &after_id,
                    &sql_limit,
                ],
            )
            .map_err(|_| database())?;
        let has_more = rows.len() > usize::from(limit);
        let mut reviews = Vec::with_capacity(rows.len().min(usize::from(limit)));
        for row in rows.iter().take(usize::from(limit)) {
            let evidence = match row.get::<_, Option<&str>>(4) {
                None => None,
                Some(original_pending) => {
                    if original_pending != pending_id
                        || row.get::<_, Option<&str>>(5) != Some(owner.person_id.as_str())
                        || row.get::<_, Option<&str>>(6) != Some(owner.workspace_id.as_str())
                    {
                        return Err(integrity());
                    }
                    Some((
                        row.get::<_, Option<&str>>(7).ok_or_else(corrupt)?,
                        row.get::<_, Option<&str>>(8).ok_or_else(corrupt)?,
                    ))
                }
            };
            reviews.push(read_summary(
                &frozen,
                pending_id,
                row.get(0),
                from_i64(row.get(1))?,
                row.get(2),
                row.get(3),
                evidence,
            )?);
        }
        let next_cursor = if has_more {
            reviews.last().map(|last| RuntimeSavedReviewCursor {
                collected_at_unix_ms: last.collected_at_unix_ms,
                review_id: last.review_id.clone(),
            })
        } else {
            None
        };
        tx.commit().map_err(|_| database())?;
        Ok(RuntimeSavedReviewPage {
            pending_id: pending_id.to_owned(),
            reviews,
            next_cursor,
        })
    }

    /// Read only actual confirmations and their original activation receipts.
    /// A missing receipt is unconfirmed, never proof of failure or zero effect.
    pub fn runtime_saved_confirmations(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        review_id: &str,
        limit: u16,
        after: Option<&RuntimeSavedConfirmationCursor>,
    ) -> Result<RuntimeSavedConfirmationPage, ModStoreError> {
        owner.validate()?;
        validate_ref(pending_id, 128)?;
        validate_ref(review_id, 256)?;
        validate_page(
            limit,
            after.map(|cursor| (cursor.confirmed_at_unix_ms, cursor.confirmation_id.as_str())),
        )?;
        let after_time = after
            .map(|cursor| to_i64(cursor.confirmed_at_unix_ms))
            .transpose()?;
        let after_id = after.map(|cursor| cursor.confirmation_id.as_str());
        let sql_limit = i64::from(limit) + 1;
        let mut client = self.lock_client()?;
        let mut tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .map_err(|_| database())?;
        bounded_transaction(&mut tx)?;
        let frozen = pending_metadata(&mut tx, owner, pending_id)?.ok_or_else(not_found)?;
        let original = review_material(&mut tx, owner, review_id)?.ok_or_else(not_found)?;
        original.validate_binding(pending_id, &frozen.zip_sha256, &frozen.material)?;
        let rows = tx
            .query(
                SAVED_CONFIRMATIONS_SQL,
                &[
                    &pending_id,
                    &review_id,
                    &owner.person_id,
                    &owner.workspace_id,
                    &after_time,
                    &after_id,
                    &sql_limit,
                ],
            )
            .map_err(|_| database())?;
        let has_more = rows.len() > usize::from(limit);
        let mut confirmations = Vec::with_capacity(rows.len().min(usize::from(limit)));
        for row in rows.iter().take(usize::from(limit)) {
            let confirmation = read_confirmation(
                &frozen,
                pending_id,
                review_id,
                row.get(0),
                from_i64(row.get(1))?,
                row.get(2),
                row.get(3),
            )?;
            let receipts = tx.query(
                "SELECT activation_id FROM yichen_mod_store.component_runtime_activations
                 WHERE confirmation_id=$1 ORDER BY activated_at_unix_ms DESC,activation_id DESC LIMIT 2",
                &[&confirmation.confirmation_id]).map_err(|_| database())?;
            // The existing activation transaction admits this confirmation only
            // once. Never pick an arbitrary winner from contradictory history.
            if receipts.len() > 1 {
                return Err(corrupt());
            }
            let receipt = match receipts.first() {
                None => None,
                Some(row) => {
                    let receipt =
                        activation_receipt(&mut tx, owner, row.get(0))?.ok_or_else(corrupt)?;
                    require_receipt(&frozen, &confirmation, &receipt)?;
                    Some(receipt)
                }
            };
            confirmations.push(RuntimeSavedConfirmation {
                confirmation,
                receipt,
            });
        }
        let next_cursor = if has_more {
            confirmations
                .last()
                .map(|last| RuntimeSavedConfirmationCursor {
                    confirmed_at_unix_ms: last.confirmation.confirmed_at_unix_ms,
                    confirmation_id: last.confirmation.confirmation_id.clone(),
                })
        } else {
            None
        };
        tx.commit().map_err(|_| database())?;
        Ok(RuntimeSavedConfirmationPage {
            confirmations,
            next_cursor,
        })
    }
}

fn validate_page(limit: u16, cursor: Option<(u64, &str)>) -> Result<(), ModStoreError> {
    if limit == 0 || limit > RUNTIME_SAVED_REVIEW_MAX_PAGE_SIZE {
        return Err(invalid());
    }
    if let Some((time, reference)) = cursor {
        if time == 0 {
            return Err(invalid());
        }
        to_i64(time)?;
        validate_ref(reference, 256)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn read_summary(
    frozen: &FrozenRuntimeMetadata,
    pending_id: &str,
    review_id: &str,
    collected_at_unix_ms: u64,
    material_json: &str,
    material_sha256: &str,
    evidence: Option<(&str, &str)>,
) -> Result<RuntimeSavedReviewSummary, ModStoreError> {
    if sha256_hex(material_json.as_bytes()) != material_sha256 {
        return Err(corrupt());
    }
    let material: RuntimeReviewMaterial = parse_json(material_json)?;
    material
        .validate_binding(pending_id, &frozen.zip_sha256, &frozen.material)
        .map_err(|_| corrupt())?;
    if material.review_id != review_id || material.collected_at_unix_ms != collected_at_unix_ms {
        return Err(corrupt());
    }
    let accepted_ack_stored = match evidence {
        None => false,
        Some((json, digest)) => {
            if sha256_hex(json.as_bytes()) != digest {
                return Err(corrupt());
            }
            let evidence: RuntimeReviewEvidence = parse_json(json)?;
            evidence.validate().map_err(|_| corrupt())?;
            if evidence.material != material {
                return Err(corrupt());
            }
            true
        }
    };
    Ok(RuntimeSavedReviewSummary {
        review_id: review_id.to_owned(),
        collected_at_unix_ms,
        accepted_ack_stored,
    })
}

fn read_confirmation(
    frozen: &FrozenRuntimeMetadata,
    pending_id: &str,
    review_id: &str,
    confirmation_id: &str,
    confirmed_at_unix_ms: u64,
    json: &str,
    digest: &str,
) -> Result<RuntimeLocalConfirmation, ModStoreError> {
    if sha256_hex(json.as_bytes()) != digest {
        return Err(corrupt());
    }
    let confirmation: RuntimeLocalConfirmation = parse_json(json)?;
    confirmation
        .validate(&frozen.material)
        .map_err(|_| corrupt())?;
    if confirmation.pending_id != pending_id
        || confirmation.review_id != review_id
        || confirmation.confirmation_id != confirmation_id
        || confirmation.confirmed_at_unix_ms != confirmed_at_unix_ms
        || confirmation.zip_sha256 != frozen.zip_sha256
    {
        return Err(corrupt());
    }
    Ok(confirmation)
}

fn require_receipt(
    frozen: &FrozenRuntimeMetadata,
    confirmation: &RuntimeLocalConfirmation,
    receipt: &RuntimeActivationReceipt,
) -> Result<(), ModStoreError> {
    validate_ref(&receipt.activation_id, 256).map_err(|_| corrupt())?;
    if receipt.confirmation_id != confirmation.confirmation_id
        || receipt.component_id != frozen.material.component_id
        || receipt.component_version != frozen.material.component_version
        || receipt.version_digest != frozen.material.version_digest
        || receipt.generation == 0
        || receipt.activated_at_unix_ms == 0
    {
        return Err(corrupt());
    }
    Ok(())
}

#[cfg(test)]
#[path = "review_read_tests.rs"]
mod tests;
