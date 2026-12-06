use std::collections::BTreeMap;
use std::sync::Arc;

use postgres::{GenericClient, IsolationLevel, Row, Transaction};
use serde_json::Value;
use yichen_contracts::{
    COMPONENT_RUNTIME_MAX_ZIP_BYTES, ModPackageKind, ModPackageManifest, ModPendingInstallRecord,
    ModPendingInstallStatus,
};

use super::model::*;
use crate::{ModStoreError, ModStoreErrorKind, PostgresModStore, from_i64, sha256_hex, to_i64};

#[path = "review_read.rs"]
mod review_read;

impl PostgresModStore {
    pub fn pending_install_record(
        &self,
        pending_id: &str,
    ) -> Result<ModPendingInstallRecord, ModStoreError> {
        validate_ref(pending_id, 128)?;
        let row=self.lock_client()?.query_opt("SELECT pending_id,package_manifest_json,zip_reference_id,status,
            imported_at_unix_ms,llm_install_notes FROM yichen_mod_store.pending_installs WHERE pending_id=$1",
            &[&pending_id]).map_err(|_|database())?.ok_or_else(not_found)?;
        crate::row_to_pending(row)
    }
    /// Freeze a verified package before requesting a review. Repository rows may
    /// later change; this exact ZIP and declaration are the review's input.
    pub fn freeze_runtime_pending(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        material: &RuntimePackageMaterial,
        zip_bytes: &[u8],
        now: u64,
    ) -> Result<RuntimePendingSnapshot, ModStoreError> {
        self.freeze_runtime_pending_inner(owner, pending_id, None, material, zip_bytes, now)
    }

    /// Local picker bytes cannot be recovered from a repository. Commit the
    /// pending record and its exact review input together under the original ID.
    pub fn freeze_local_runtime_pending(
        &self,
        owner: &RuntimeOwnerIdentity,
        record: &ModPendingInstallRecord,
        material: &RuntimePackageMaterial,
        zip_bytes: &[u8],
        now: u64,
    ) -> Result<RuntimePendingSnapshot, ModStoreError> {
        record.validate().map_err(|_| invalid())?;
        if record.status != ModPendingInstallStatus::NeedsLlmReview {
            return Err(invalid());
        }
        self.freeze_runtime_pending_inner(
            owner,
            &record.pending_id,
            Some(record),
            material,
            zip_bytes,
            now,
        )
    }

    fn freeze_runtime_pending_inner(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        local_record: Option<&ModPendingInstallRecord>,
        material: &RuntimePackageMaterial,
        zip_bytes: &[u8],
        now: u64,
    ) -> Result<RuntimePendingSnapshot, ModStoreError> {
        owner.validate()?;
        validate_ref(pending_id, 128)?;
        material.validate()?;
        if now == 0 || zip_bytes.is_empty() || zip_bytes.len() > COMPONENT_RUNTIME_MAX_ZIP_BYTES {
            return Err(invalid());
        }
        let zip_sha256 = sha256_hex(zip_bytes);
        let json = bounded_json(material, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let metadata_inserted = match local_record {
            Some(record) => crate::insert_pending_install_if_missing(&mut tx, record)?,
            None => false,
        };
        let pending = tx
            .query_opt(
                "SELECT package_manifest_json, status, zip_reference_id
                 FROM yichen_mod_store.pending_installs
             WHERE pending_id = $1 FOR UPDATE",
                &[&pending_id],
            )
            .map_err(|_| database())?
            .ok_or_else(not_found)?;
        let package: ModPackageManifest = parse_json(pending.get(0))?;
        if let Some(record) = local_record {
            if package != record.package || pending.get::<_, &str>(2) != record.zip_reference_id {
                return Err(conflict());
            }
        }
        if package.package_kind != ModPackageKind::Component
            || package.package_id != material.package_id
            || package.version_label != material.component_version
            || package.zip_sha256 != zip_sha256
            || package.zip_size_bytes != zip_bytes.len() as u64
        {
            return Err(integrity());
        }
        if let Some(existing) = pending_snapshot(&mut tx, owner, pending_id)? {
            if existing.material != *material
                || existing.zip_sha256 != zip_sha256
                || existing.zip_bytes.as_ref() != zip_bytes
            {
                return Err(conflict());
            }
            if metadata_inserted {
                tx.commit().map_err(|_| uncertain())?;
            }
            return Ok(existing);
        }
        if !matches!(pending.get::<_, &str>(1), "downloaded" | "needs_llm_review") {
            return Err(conflict());
        }
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_pending (
                pending_id, owner_person_id, workspace_id, provider_id, component_id,
                component_version, zip_sha256, zip_size_bytes, zip_bytes, version_digest,
                material_json, created_at_unix_ms
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
            &[
                &pending_id,
                &owner.person_id,
                &owner.workspace_id,
                &material.provider_id,
                &material.component_id,
                &material.component_version,
                &zip_sha256,
                &to_i64(zip_bytes.len() as u64)?,
                &zip_bytes,
                &material.version_digest,
                &json,
                &to_i64(now)?,
            ],
        )
        .map_err(|_| database())?;
        tx.execute(
            "UPDATE yichen_mod_store.pending_installs SET status='needs_llm_review'
                    WHERE pending_id=$1",
            &[&pending_id],
        )
        .map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())?;
        Ok(RuntimePendingSnapshot {
            pending_id: pending_id.to_owned(),
            owner: owner.clone(),
            material: material.clone(),
            zip_sha256,
            zip_bytes: Arc::from(zip_bytes),
        })
    }

    pub fn runtime_pending_snapshot(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
    ) -> Result<RuntimePendingSnapshot, ModStoreError> {
        owner.validate()?;
        validate_ref(pending_id, 128)?;
        let mut client = self.lock_client()?;
        pending_snapshot(&mut *client, owner, pending_id)?.ok_or_else(not_found)
    }

    /// Re-read the repository bytes and verify them against the original pending
    /// manifest. A later repository replacement cannot silently change the ZIP.
    pub fn pending_repository_zip(&self, pending_id: &str) -> Result<Vec<u8>, ModStoreError> {
        validate_ref(pending_id, 128)?;
        let mut client = self.lock_client()?;
        let row = client.query_opt(
            "SELECT package_manifest_json FROM yichen_mod_store.pending_installs WHERE pending_id=$1",
            &[&pending_id],
        ).map_err(|_| database())?.ok_or_else(not_found)?;
        let package: ModPackageManifest = parse_json(row.get(0))?;
        if package.zip_size_bytes > COMPONENT_RUNTIME_MAX_ZIP_BYTES as u64 {
            return Err(invalid());
        }
        let row = client
            .query_opt(
                "SELECT zip_bytes FROM yichen_mod_store.repository_package_blobs
             WHERE package_id=$1 AND zip_sha256=$2 AND zip_size_bytes=$3
               AND octet_length(zip_bytes)=$3 AND octet_length(zip_bytes)<=67108864
             LIMIT 1",
                &[
                    &package.package_id,
                    &package.zip_sha256,
                    &to_i64(package.zip_size_bytes)?,
                ],
            )
            .map_err(|_| database())?;
        let row = row.ok_or_else(not_found)?;
        let bytes: Vec<u8> = row.get(0);
        if sha256_hex(&bytes) != package.zip_sha256 {
            return Err(integrity());
        }
        Ok(bytes)
    }

    pub fn record_runtime_review_material(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        material: &RuntimeReviewMaterial,
    ) -> Result<(), ModStoreError> {
        owner.validate()?;
        validate_ref(pending_id, 128)?;
        material.validate()?;
        let json = bounded_json(material, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        let digest = sha256_hex(json.as_bytes());
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let frozen = pending_metadata(&mut tx, owner, pending_id)?.ok_or_else(not_found)?;
        material.validate_binding(pending_id, &frozen.zip_sha256, &frozen.material)?;
        let pending=tx.query_opt("SELECT status FROM yichen_mod_store.pending_installs WHERE pending_id=$1 FOR UPDATE",
            &[&pending_id]).map_err(|_|database())?.ok_or_else(not_found)?;
        if let Some(old) = tx
            .query_opt(
                "SELECT pending_id,owner_person_id,workspace_id,material_json,material_sha256
            FROM yichen_mod_store.component_runtime_review_materials WHERE review_id=$1",
                &[&material.review_id],
            )
            .map_err(|_| database())?
        {
            return if old.get::<_, &str>(0) == pending_id
                && row_owner(&old, 1, 2) == *owner
                && old.get::<_, &str>(3) == json
                && old.get::<_, &str>(4) == digest
            {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        if pending.get::<_, &str>(0) != "needs_llm_review" {
            return Err(conflict());
        }
        tx.execute("INSERT INTO yichen_mod_store.component_runtime_review_materials
            (review_id,pending_id,owner_person_id,workspace_id,execution_ref,material_json,material_sha256,collected_at_unix_ms)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            &[&material.review_id,&pending_id,&owner.person_id,&owner.workspace_id,&material.execution_ref,
                &json,&digest,&to_i64(material.collected_at_unix_ms)?]).map_err(|_|database())?;
        tx.commit().map_err(|_| uncertain())
    }

    /// Historical material is data only. Reading this method never calls a Task
    /// or its ACK and cannot turn it into an installable review receipt.
    pub fn runtime_review_material(
        &self,
        owner: &RuntimeOwnerIdentity,
        review_id: &str,
    ) -> Result<RuntimeReviewMaterial, ModStoreError> {
        owner.validate()?;
        validate_ref(review_id, 256)?;
        let mut client = self.lock_client()?;
        review_material(&mut *client, owner, review_id)?.ok_or_else(not_found)
    }

    /// The desktop review owner must validate the original Task/report/ACK chain
    /// before this persistence call. This is not a renderer-facing operation.
    pub fn record_runtime_review(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        evidence: &RuntimeReviewEvidence,
    ) -> Result<(), ModStoreError> {
        owner.validate()?;
        validate_ref(pending_id, 128)?;
        evidence.validate()?;
        let evidence_json = bounded_json(evidence, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        let evidence_sha = sha256_hex(evidence_json.as_bytes());
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let frozen = pending_metadata(&mut tx, owner, pending_id)?.ok_or_else(not_found)?;
        evidence
            .material
            .validate_binding(pending_id, &frozen.zip_sha256, &frozen.material)?;
        if review_material(&mut tx, owner, &evidence.material.review_id)?.as_ref()
            != Some(&evidence.material)
        {
            return Err(integrity());
        }
        let pending = tx
            .query_opt(
                "SELECT status FROM yichen_mod_store.pending_installs
                                   WHERE pending_id=$1 FOR UPDATE",
                &[&pending_id],
            )
            .map_err(|_| database())?
            .ok_or_else(not_found)?;
        if let Some(old) = tx
            .query_opt(
                "SELECT pending_id, owner_person_id, workspace_id, evidence_sha256, evidence_json
             FROM yichen_mod_store.component_runtime_reviews WHERE review_id=$1",
                &[&evidence.material.review_id],
            )
            .map_err(|_| database())?
        {
            if old.get::<_, &str>(0) == pending_id
                && row_owner(&old, 1, 2) == *owner
                && old.get::<_, &str>(3) == evidence_sha
                && old.get::<_, &str>(4) == evidence_json
            {
                return Ok(());
            }
            return Err(conflict());
        }
        if pending.get::<_, &str>(0) != "needs_llm_review" {
            return Err(conflict());
        }
        let permissions_digest = frozen.material.permissions_digest()?;
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_reviews (
                review_id,pending_id,owner_person_id,workspace_id,zip_sha256,version_digest,
                permissions_digest,task_ref,execution_ref,report_ref,evidence_json,
                evidence_sha256,reviewed_at_unix_ms
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
            &[
                &evidence.material.review_id,
                &pending_id,
                &owner.person_id,
                &owner.workspace_id,
                &frozen.zip_sha256,
                &frozen.material.version_digest,
                &permissions_digest,
                &evidence.material.task_ref,
                &evidence.material.execution_ref,
                &evidence.material.report_ref,
                &evidence_json,
                &evidence_sha,
                &to_i64(evidence.reviewed_at_unix_ms)?,
            ],
        )
        .map_err(|_| database())?;
        tx.execute(
            "UPDATE yichen_mod_store.pending_installs SET status='awaiting_user_confirmation'
                    WHERE pending_id=$1",
            &[&pending_id],
        )
        .map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())
    }

    /// Called only after a trusted local confirmation for the exact review and
    /// permission set. No author code or model result can call this directly.
    pub fn confirm_runtime_install(
        &self,
        owner: &RuntimeOwnerIdentity,
        confirmation: &RuntimeLocalConfirmation,
    ) -> Result<(), ModStoreError> {
        self.confirm_runtime_install_guarded(owner, confirmation, || Ok::<(), ()>(()))
    }

    pub fn confirm_runtime_install_guarded<F, G, E>(
        &self,
        owner: &RuntimeOwnerIdentity,
        confirmation: &RuntimeLocalConfirmation,
        admit: F,
    ) -> Result<(), ModStoreError>
    where
        F: FnOnce() -> Result<G, E>,
    {
        owner.validate()?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        bounded_transaction(&mut tx)?;
        let frozen =
            pending_metadata(&mut tx, owner, &confirmation.pending_id)?.ok_or_else(not_found)?;
        confirmation.validate(&frozen.material)?;
        if confirmation.zip_sha256 != frozen.zip_sha256 {
            return Err(integrity());
        }
        let json = bounded_json(confirmation, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        let digest = sha256_hex(json.as_bytes());
        if let Some(row) = tx
            .query_opt(
                "SELECT owner_person_id,workspace_id,confirmation_sha256,confirmation_json
             FROM yichen_mod_store.component_runtime_confirmations WHERE confirmation_id=$1",
                &[&confirmation.confirmation_id],
            )
            .map_err(|_| database())?
        {
            if row_owner(&row, 0, 1) == *owner
                && row.get::<_, &str>(2) == digest
                && row.get::<_, &str>(3) == json
            {
                return Ok(());
            }
            return Err(conflict());
        }
        lock_source_state(&mut tx)?;
        let actual_head = activation_head(&mut tx, &frozen.material.component_id)?;
        if actual_head != confirmation.confirmed_previous_head {
            return Err(conflict());
        }
        if let Some(head) = &actual_head {
            require_owner(
                &mut tx,
                owner,
                &head.component_id,
                Some(&frozen.material.provider_id),
            )?;
        }
        let review = tx.query_opt(
            "SELECT pending_id,owner_person_id,workspace_id,zip_sha256,version_digest,permissions_digest
             FROM yichen_mod_store.component_runtime_reviews WHERE review_id=$1",
            &[&confirmation.review_id],
        ).map_err(|_| database())?.ok_or_else(not_found)?;
        if review.get::<_, &str>(0) != confirmation.pending_id
            || row_owner(&review, 1, 2) != *owner
            || review.get::<_, &str>(3) != confirmation.zip_sha256
            || review.get::<_, &str>(4) != confirmation.version_digest
            || review.get::<_, &str>(5) != confirmation.permissions_digest
        {
            return Err(integrity());
        }
        let updated = tx
            .execute(
                "UPDATE yichen_mod_store.pending_installs SET status='installing'
             WHERE pending_id=$1 AND status IN ('awaiting_user_confirmation','installing')",
                &[&confirmation.pending_id],
            )
            .map_err(|_| database())?;
        if updated != 1 {
            return Err(conflict());
        }
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_confirmations (
                confirmation_id,review_id,owner_person_id,workspace_id,confirmation_json,
                confirmation_sha256,confirmed_at_unix_ms
             ) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            &[
                &confirmation.confirmation_id,
                &confirmation.review_id,
                &owner.person_id,
                &owner.workspace_id,
                &json,
                &digest,
                &to_i64(confirmation.confirmed_at_unix_ms)?,
            ],
        )
        .map_err(|_| database())?;
        let _commit_admission = admit().map_err(|_| unauthorized())?;
        tx.commit().map_err(|_| uncertain())
    }

    /// All blobs, version facts and the admission head become visible in one
    /// transaction. A failed commit is Unknown until this activation ID is read.
    pub fn activate_runtime_package_guarded<F, G, E>(
        &self,
        owner: &RuntimeOwnerIdentity,
        pending_id: &str,
        confirmation_id: &str,
        activation_id: &str,
        material: &RuntimePackageMaterial,
        members: &BTreeMap<String, Arc<[u8]>>,
        expected: &RuntimeActivationExpectation,
        now: u64,
        admit: F,
    ) -> Result<RuntimeActivationReceipt, ModStoreError>
    where
        F: FnOnce() -> Result<G, E>,
    {
        owner.validate()?;
        for value in [pending_id, confirmation_id, activation_id] {
            validate_ref(value, 256)?;
        }
        material.verify_members(members)?;
        if now == 0 {
            return Err(invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        bounded_transaction(&mut tx)?;
        if let Some(receipt) = activation_receipt(&mut tx, owner, activation_id)? {
            if receipt.component_id != material.component_id
                || receipt.component_version != material.component_version
                || receipt.version_digest != material.version_digest
                || receipt.confirmation_id != confirmation_id
            {
                return Err(conflict());
            }
            return Ok(receipt);
        }
        expected.validate_for(&material.component_id)?;
        let current_generation = lock_source_state(&mut tx)?;
        let actual_head = activation_head(&mut tx, &material.component_id)?;
        if current_generation != expected.source_generation
            || actual_head != expected.previous_head
            || actual_head.as_ref().is_some_and(|head| {
                matches!(
                    head.admission_state,
                    RuntimeAdmissionState::DrainingDisable
                        | RuntimeAdmissionState::DrainingUninstall
                )
            })
        {
            return Err(conflict());
        }
        let frozen = pending_metadata(&mut tx, owner, pending_id)?.ok_or_else(not_found)?;
        if frozen.material != *material {
            return Err(integrity());
        }
        let confirmation_row = tx
            .query_opt(
                "SELECT owner_person_id,workspace_id,confirmation_json,confirmation_sha256
             FROM yichen_mod_store.component_runtime_confirmations WHERE confirmation_id=$1",
                &[&confirmation_id],
            )
            .map_err(|_| database())?
            .ok_or_else(not_found)?;
        if row_owner(&confirmation_row, 0, 1) != *owner {
            return Err(unauthorized());
        }
        let confirmation_json: &str = confirmation_row.get(2);
        if sha256_hex(confirmation_json.as_bytes()) != confirmation_row.get::<_, &str>(3) {
            return Err(corrupt());
        }
        let confirmation: RuntimeLocalConfirmation = parse_json(confirmation_json)?;
        confirmation.validate(material)?;
        if confirmation.pending_id != pending_id || confirmation.zip_sha256 != frozen.zip_sha256 {
            return Err(integrity());
        }
        if confirmation.confirmed_previous_head != expected.previous_head {
            return Err(conflict());
        }
        let generation = next_generation(&mut tx)?;
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_owners
                (component_id,owner_person_id,workspace_id,provider_id,created_at_unix_ms)
             VALUES ($1,$2,$3,$4,$5) ON CONFLICT (component_id) DO NOTHING",
            &[
                &material.component_id,
                &owner.person_id,
                &owner.workspace_id,
                &material.provider_id,
                &to_i64(now)?,
            ],
        )
        .map_err(|_| database())?;
        require_owner(
            &mut tx,
            owner,
            &material.component_id,
            Some(&material.provider_id),
        )?;
        let grants_json = bounded_json(&confirmation.approved_features, 256 * 1024)?;
        let material_json = bounded_json(material, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        if let Some(old) = tx.query_opt(
            "SELECT version_digest,material_json,granted_features_json FROM yichen_mod_store.component_runtime_versions
             WHERE component_id=$1 AND component_version=$2", &[&material.component_id,&material.component_version],
        ).map_err(|_| database())? {
            if old.get::<_, &str>(0) != material.version_digest
                || old.get::<_, &str>(1) != material_json || old.get::<_, &str>(2) != grants_json {
                return Err(conflict());
            }
        } else {
            tx.execute(
                "INSERT INTO yichen_mod_store.component_runtime_versions (
                    component_id,component_version,version_digest,zip_sha256,material_json,
                    review_id,confirmation_id,granted_features_json,created_at_unix_ms
                 ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                &[&material.component_id,&material.component_version,&material.version_digest,
                  &frozen.zip_sha256,&material_json,&confirmation.review_id,&confirmation_id,
                  &grants_json,&to_i64(now)?],
            ).map_err(|_| database())?;
            for member in &material.members {
                let bytes = members.get(&member.path).ok_or_else(integrity)?;
                tx.execute(
                    "INSERT INTO yichen_mod_store.component_runtime_blobs (sha256,size_bytes,bytes)
                     VALUES ($1,$2,$3) ON CONFLICT (sha256) DO NOTHING",
                    &[&member.sha256,&to_i64(member.size_bytes)?,&bytes.as_ref()],
                ).map_err(|_| database())?;
                let stored = tx.query_one(
                    "SELECT size_bytes,bytes FROM yichen_mod_store.component_runtime_blobs WHERE sha256=$1",
                    &[&member.sha256],
                ).map_err(|_| database())?;
                if from_i64(stored.get(0))? != member.size_bytes
                    || stored.get::<_, &[u8]>(1) != bytes.as_ref() { return Err(integrity()); }
                tx.execute(
                    "INSERT INTO yichen_mod_store.component_runtime_version_members
                        (component_id,component_version,member_path,blob_sha256)
                     VALUES ($1,$2,$3,$4)",
                    &[&material.component_id,&material.component_version,&member.path,&member.sha256],
                ).map_err(|_| database())?;
            }
        }
        if tx
            .execute(
                "UPDATE yichen_mod_store.pending_installs SET status='installed'
             WHERE pending_id=$1 AND status='installing'",
                &[&pending_id],
            )
            .map_err(|_| database())?
            != 1
        {
            return Err(conflict());
        }
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_heads
                (component_id,component_version,generation,admission_state,changed_at_unix_ms)
             VALUES ($1,$2,$3,'active',$4) ON CONFLICT (component_id) DO UPDATE SET
                component_version=EXCLUDED.component_version,generation=EXCLUDED.generation,
                admission_state='active',changed_at_unix_ms=EXCLUDED.changed_at_unix_ms",
            &[
                &material.component_id,
                &material.component_version,
                &to_i64(generation)?,
                &to_i64(now)?,
            ],
        )
        .map_err(|_| database())?;
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_activations (
                activation_id,component_id,component_version,version_digest,generation,
                confirmation_id,activated_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            &[
                &activation_id,
                &material.component_id,
                &material.component_version,
                &material.version_digest,
                &to_i64(generation)?,
                &confirmation_id,
                &to_i64(now)?,
            ],
        )
        .map_err(|_| database())?;
        let _commit_admission = admit().map_err(|_| unauthorized())?;
        tx.commit().map_err(|_| uncertain())?;
        Ok(RuntimeActivationReceipt {
            activation_id: activation_id.to_owned(),
            component_id: material.component_id.clone(),
            component_version: material.component_version.clone(),
            version_digest: material.version_digest.clone(),
            generation,
            confirmation_id: confirmation_id.to_owned(),
            activated_at_unix_ms: now,
        })
    }

    pub fn runtime_activation_receipt(
        &self,
        owner: &RuntimeOwnerIdentity,
        activation_id: &str,
    ) -> Result<Option<RuntimeActivationReceipt>, ModStoreError> {
        owner.validate()?;
        validate_ref(activation_id, 256)?;
        activation_receipt(&mut *self.lock_client()?, owner, activation_id)
    }

    /// One database snapshot supplies preflight facts. Neither this value nor
    /// the old code digest grants activation or business-data migration rights.
    pub fn runtime_activation_expectation(
        &self,
        owner: &RuntimeOwnerIdentity,
        component_id: &str,
    ) -> Result<RuntimeActivationExpectation, ModStoreError> {
        owner.validate()?;
        validate_ref(component_id, 128)?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(|_| database())?;
        let generation: i64 = tx
            .query_one(
                "SELECT generation FROM yichen_mod_store.component_runtime_source_state
            WHERE singleton=1",
                &[],
            )
            .map_err(|_| database())?
            .get(0);
        let previous_head = activation_head(&mut tx, component_id)?;
        if previous_head.is_some() {
            require_owner(&mut tx, owner, component_id, None)?;
        }
        let expectation = RuntimeActivationExpectation {
            source_generation: from_i64(generation)?,
            previous_head,
        };
        expectation
            .validate_for(component_id)
            .map_err(|_| corrupt())?;
        tx.commit().map_err(|_| database())?;
        Ok(expectation)
    }

    pub fn runtime_install_confirmation(
        &self,
        owner: &RuntimeOwnerIdentity,
        confirmation_id: &str,
    ) -> Result<RuntimeLocalConfirmation, ModStoreError> {
        owner.validate()?;
        validate_ref(confirmation_id, 256)?;
        let mut client = self.lock_client()?;
        let row = client
            .query_opt(
                "SELECT owner_person_id,workspace_id,confirmation_json,confirmation_sha256
             FROM yichen_mod_store.component_runtime_confirmations WHERE confirmation_id=$1",
                &[&confirmation_id],
            )
            .map_err(|_| database())?
            .ok_or_else(not_found)?;
        if row_owner(&row, 0, 1) != *owner {
            return Err(unauthorized());
        }
        let json: &str = row.get(2);
        if sha256_hex(json.as_bytes()) != row.get::<_, &str>(3) {
            return Err(corrupt());
        }
        let confirmation: RuntimeLocalConfirmation = parse_json(json)?;
        let material = pending_metadata(&mut *client, owner, &confirmation.pending_id)?
            .ok_or_else(not_found)?;
        confirmation
            .validate(&material.material)
            .map_err(|_| corrupt())?;
        Ok(confirmation)
    }

    /// One repeatable-read snapshot supplies all heads. Its immutable version
    /// keys may then be fetched without observing a half-installed package.
    pub fn runtime_catalog_snapshot(
        &self,
        owner: &RuntimeOwnerIdentity,
    ) -> Result<RuntimeCatalogSnapshot, ModStoreError> {
        owner.validate()?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(|_| database())?;
        let generation = from_i64(tx.query_one(
            "SELECT generation FROM yichen_mod_store.component_runtime_source_state WHERE singleton=1", &[],
        ).map_err(|_| database())?.get(0))?;
        let rows = tx
            .query(
                "SELECT h.component_id,h.component_version,h.generation,h.admission_state,
                (SELECT COUNT(*) FROM yichen_mod_store.component_runtime_pins p
                 WHERE p.component_id=h.component_id AND p.lifecycle='live')
             FROM yichen_mod_store.component_runtime_heads h
             JOIN yichen_mod_store.component_runtime_owners o ON o.component_id=h.component_id
             WHERE o.owner_person_id=$1 AND o.workspace_id=$2 ORDER BY h.component_id LIMIT 1025",
                &[&owner.person_id, &owner.workspace_id],
            )
            .map_err(|_| database())?;
        if rows.len() > 1024 {
            return Err(corrupt());
        }
        let heads = rows
            .into_iter()
            .map(head_from_row)
            .collect::<Result<_, _>>()?;
        tx.commit().map_err(|_| database())?;
        Ok(RuntimeCatalogSnapshot { generation, heads })
    }

    /// Returned bytes must still pass the current runtime-package/bootstrap
    /// validator before they enter any realm or private Worker.
    pub fn runtime_version_snapshot(
        &self,
        owner: &RuntimeOwnerIdentity,
        component_id: &str,
        component_version: &str,
    ) -> Result<RuntimeVersionSnapshot, ModStoreError> {
        owner.validate()?;
        validate_ref(component_id, 128)?;
        validate_ref(component_version, 128)?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(|_| database())?;
        require_owner(&mut tx, owner, component_id, None)?;
        let row = tx.query_opt(
            "SELECT material_json,granted_features_json FROM yichen_mod_store.component_runtime_versions
             WHERE component_id=$1 AND component_version=$2", &[&component_id,&component_version],
        ).map_err(|_| database())?.ok_or_else(not_found)?;
        let material: RuntimePackageMaterial = parse_json(row.get(0))?;
        material.validate().map_err(|_| corrupt())?;
        let granted_features: Vec<RuntimeFeature> = parse_json(row.get(1))?;
        material
            .validate_grants(&granted_features)
            .map_err(|_| corrupt())?;
        let rows = tx
            .query(
                "SELECT m.member_path,b.sha256,b.size_bytes,octet_length(b.bytes)
             FROM yichen_mod_store.component_runtime_version_members m
             JOIN yichen_mod_store.component_runtime_blobs b ON b.sha256=m.blob_sha256
             WHERE m.component_id=$1 AND m.component_version=$2
               AND b.size_bytes<=8388608 AND octet_length(b.bytes)=b.size_bytes
             ORDER BY m.member_path LIMIT 257",
                &[&component_id, &component_version],
            )
            .map_err(|_| database())?;
        if rows.len() != material.members.len() {
            return Err(corrupt());
        }
        let mut members = BTreeMap::new();
        for (row, expected) in rows.into_iter().zip(&material.members) {
            let path: String = row.get(0);
            let digest: String = row.get(1);
            let length = from_i64(row.get(2))?;
            let stored_length: i32 = row.get(3);
            if path != expected.path
                || digest != expected.sha256
                || length != expected.size_bytes
                || u64::try_from(stored_length).ok() != Some(length)
            {
                return Err(corrupt());
            }
            let bytes_row = tx.query_one(
                "SELECT bytes FROM yichen_mod_store.component_runtime_blobs
                 WHERE sha256=$1 AND size_bytes=$2 AND octet_length(bytes)=$2 AND size_bytes<=8388608",
                &[&digest,&to_i64(length)?],
            ).map_err(|_| database())?;
            let bytes: Vec<u8> = bytes_row.get(0);
            if bytes.len() as u64 != length || sha256_hex(&bytes) != digest {
                return Err(corrupt());
            }
            members.insert(path, Arc::from(bytes));
        }
        tx.commit().map_err(|_| database())?;
        Ok(RuntimeVersionSnapshot {
            owner: owner.clone(),
            material,
            granted_features,
            members,
        })
    }

    pub fn admit_runtime_pin(
        &self,
        owner: &RuntimeOwnerIdentity,
        admission: &RuntimePinAdmission,
    ) -> Result<RuntimeVersionPin, ModStoreError> {
        owner.validate()?;
        admission.validate()?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        lock_source_state(&mut tx)?;
        require_owner(&mut tx, owner, &admission.component_id, None)?;
        let head = locked_head(&mut tx, &admission.component_id)?;
        if let Some((pin, lifecycle)) = find_pin(&mut tx, owner, &admission.pin_id)? {
            if lifecycle != "live"
                || pin.component_id != admission.component_id
                || pin.kind != admission.kind
                || pin.parent_pin_id != admission.parent_pin_id
                || pin.host_session_ref != admission.host_session_ref
                || pin.session_ref != admission.session_ref
            {
                return Err(conflict());
            }
            return Ok(pin);
        }
        let continuation = admission.kind == RuntimePinKind::Handoff;
        if head.generation != admission.expected_generation
            || (!continuation && head.admission_state != RuntimeAdmissionState::Active)
            || (continuation
                && matches!(
                    head.admission_state,
                    RuntimeAdmissionState::Disabled | RuntimeAdmissionState::Uninstalled
                ))
        {
            return Err(conflict());
        }
        let (version, digest) = if let Some(parent_id) = &admission.parent_pin_id {
            let (parent, lifecycle) = find_pin(&mut tx, owner, parent_id)?.ok_or_else(not_found)?;
            let expected_kind = if continuation {
                RuntimePinKind::Task
            } else {
                RuntimePinKind::Instance
            };
            if lifecycle != "live"
                || parent.component_id != admission.component_id
                || parent.kind != expected_kind
                || parent.host_session_ref != admission.host_session_ref
                || (continuation && parent.session_ref != admission.session_ref)
            {
                return Err(conflict());
            }
            (parent.component_version, parent.version_digest)
        } else {
            let row = tx
                .query_one(
                    "SELECT version_digest FROM yichen_mod_store.component_runtime_versions
                 WHERE component_id=$1 AND component_version=$2",
                    &[&admission.component_id, &head.component_version],
                )
                .map_err(|_| database())?;
            (head.component_version, row.get(0))
        };
        if head.open_pins >= RUNTIME_STORE_MAX_OPEN_PINS as u64 {
            return Err(conflict());
        }
        tx.execute(
            "INSERT INTO yichen_mod_store.component_runtime_pins (
                pin_id,component_id,component_version,version_digest,owner_person_id,workspace_id,
                kind,host_session_ref,session_ref,lifecycle,parent_pin_id,created_at_unix_ms
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'live',$10,$11)",
            &[
                &admission.pin_id,
                &admission.component_id,
                &version,
                &digest,
                &owner.person_id,
                &owner.workspace_id,
                &admission.kind.as_str(),
                &admission.host_session_ref,
                &admission.session_ref,
                &admission.parent_pin_id,
                &to_i64(admission.admitted_at_unix_ms)?,
            ],
        )
        .map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())?;
        Ok(RuntimeVersionPin {
            pin_id: admission.pin_id.clone(),
            component_id: admission.component_id.clone(),
            component_version: version,
            version_digest: digest,
            owner: owner.clone(),
            kind: admission.kind,
            parent_pin_id: admission.parent_pin_id.clone(),
            session_ref: admission.session_ref.clone(),
            host_session_ref: admission.host_session_ref.clone(),
        })
    }

    /// Reconcile only the original admission ID after an uncertain commit.
    /// Absence is not NoEffect, and historical pins never become live here.
    pub fn runtime_pin_snapshot(
        &self,
        owner: &RuntimeOwnerIdentity,
        pin_id: &str,
    ) -> Result<Option<RuntimePinSnapshot>, ModStoreError> {
        owner.validate()?;
        validate_ref(pin_id, 256)?;
        let mut client = self.lock_client()?;
        find_pin(&mut *client, owner, pin_id)?
            .map(|(pin, lifecycle)| {
                Ok(RuntimePinSnapshot {
                    pin,
                    lifecycle: RuntimePinLifecycle::parse(&lifecycle)?,
                })
            })
            .transpose()
    }

    /// The original native instance/task owner supplies its actual finalization
    /// evidence. This only persists it; it is not an AI or renderer release API.
    pub fn finalize_runtime_pin(
        &self,
        pin: &RuntimeVersionPin,
        settlement: &Value,
        now: u64,
    ) -> Result<(), ModStoreError> {
        pin.owner.validate()?;
        if now == 0 || !settlement.is_object() {
            return Err(invalid());
        }
        let json = bounded_json(settlement, RUNTIME_STORE_MAX_RECORD_BYTES)?;
        let digest = sha256_hex(json.as_bytes());
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        lock_source_state(&mut tx)?;
        require_owner(&mut tx, &pin.owner, &pin.component_id, None)?;
        let _head = locked_head(&mut tx, &pin.component_id)?;
        let (actual, lifecycle) =
            find_pin(&mut tx, &pin.owner, &pin.pin_id)?.ok_or_else(not_found)?;
        if actual != *pin {
            return Err(conflict());
        }
        if lifecycle == "finalized" {
            let row = tx.query_one(
                "SELECT settlement_json,settlement_sha256 FROM yichen_mod_store.component_runtime_pins WHERE pin_id=$1",
                &[&pin.pin_id],
            ).map_err(|_| database())?;
            return if row.get::<_, &str>(0) == json && row.get::<_, &str>(1) == digest {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        if lifecycle != "live" {
            return Err(conflict());
        }
        tx.execute(
            "UPDATE yichen_mod_store.component_runtime_pins SET lifecycle='finalized',
                closed_at_unix_ms=$2,settlement_json=$3,settlement_sha256=$4
             WHERE pin_id=$1 AND lifecycle='live'",
            &[&pin.pin_id, &to_i64(now)?, &json, &digest],
        )
        .map_err(|_| database())?;
        settle_draining(&mut tx, &pin.component_id, now)?;
        tx.commit().map_err(|_| uncertain())
    }

    pub fn request_runtime_stop(
        &self,
        owner: &RuntimeOwnerIdentity,
        component_id: &str,
        expected_generation: u64,
        action: RuntimeStopAction,
        now: u64,
    ) -> Result<RuntimeHead, ModStoreError> {
        owner.validate()?;
        validate_ref(component_id, 128)?;
        if now == 0 {
            return Err(invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        lock_source_state(&mut tx)?;
        require_owner(&mut tx, owner, component_id, None)?;
        let head = locked_head(&mut tx, component_id)?;
        if head.generation != expected_generation {
            return Err(conflict());
        }
        let state = match action {
            RuntimeStopAction::Disable => RuntimeAdmissionState::DrainingDisable,
            RuntimeStopAction::Uninstall => RuntimeAdmissionState::DrainingUninstall,
        };
        if head.admission_state == RuntimeAdmissionState::Uninstalled
            || (head.admission_state == RuntimeAdmissionState::DrainingUninstall
                && action == RuntimeStopAction::Disable)
        {
            return Err(conflict());
        }
        let generation = next_generation(&mut tx)?;
        tx.execute(
            "UPDATE yichen_mod_store.component_runtime_heads SET generation=$2,
                admission_state=$3,changed_at_unix_ms=$4 WHERE component_id=$1",
            &[
                &component_id,
                &to_i64(generation)?,
                &state.as_str(),
                &to_i64(now)?,
            ],
        )
        .map_err(|_| database())?;
        settle_draining(&mut tx, component_id, now)?;
        let result = locked_head(&mut tx, component_id)?;
        tx.commit().map_err(|_| uncertain())?;
        Ok(result)
    }

    /// Only the native host holding the original exclusive Data writer may call
    /// this at a new host session. Old pins remain Unknown history, not resumable
    /// work and not evidence that their original effects did not happen.
    pub fn abandon_previous_runtime_host_sessions(
        &self,
        owner: &RuntimeOwnerIdentity,
        current_host_session_ref: &str,
        now: u64,
    ) -> Result<u64, ModStoreError> {
        self.abandon_runtime_pins(owner, current_host_session_ref, None, now)
    }

    /// The existing workbench lifecycle calls this after its captured generation
    /// actually ended. It never polls or replays the retired Task or its ACK.
    pub fn abandon_runtime_workbench_session(
        &self,
        owner: &RuntimeOwnerIdentity,
        host_session_ref: &str,
        ended_session_ref: &str,
        now: u64,
    ) -> Result<u64, ModStoreError> {
        validate_ref(ended_session_ref, 256)?;
        self.abandon_runtime_pins(owner, host_session_ref, Some(ended_session_ref), now)
    }

    fn abandon_runtime_pins(
        &self,
        owner: &RuntimeOwnerIdentity,
        host_session_ref: &str,
        ended_session_ref: Option<&str>,
        now: u64,
    ) -> Result<u64, ModStoreError> {
        owner.validate()?;
        validate_ref(host_session_ref, 256)?;
        if now == 0 {
            return Err(invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        lock_source_state(&mut tx)?;
        let rows = tx
            .query(
                "SELECT component_id FROM yichen_mod_store.component_runtime_owners
             WHERE owner_person_id=$1 AND workspace_id=$2 ORDER BY component_id LIMIT 1025",
                &[&owner.person_id, &owner.workspace_id],
            )
            .map_err(|_| database())?;
        if rows.len() > 1024 {
            return Err(corrupt());
        }
        let mut total = 0;
        for row in rows {
            let component_id: String = row.get(0);
            let _head = locked_head(&mut tx, &component_id)?;
            let changed = tx.execute(
                "UPDATE yichen_mod_store.component_runtime_pins SET lifecycle='abandoned_unknown',
                    abandoned_at_unix_ms=$4 WHERE component_id=$1 AND lifecycle='live'
                    AND (($3::text IS NULL AND host_session_ref<>$2)
                      OR ($3::text IS NOT NULL AND host_session_ref=$2 AND session_ref=$3 AND kind<>'instance'))",
                &[&component_id,&host_session_ref,&ended_session_ref,&to_i64(now)?],
            ).map_err(|_| database())?;
            total += changed;
            settle_draining(&mut tx, &component_id, now)?;
        }
        tx.commit().map_err(|_| uncertain())?;
        Ok(total)
    }
}

fn locked_head(tx: &mut Transaction<'_>, component_id: &str) -> Result<RuntimeHead, ModStoreError> {
    let row = tx
        .query_opt(
            "SELECT h.component_id,h.component_version,h.generation,h.admission_state,
            (SELECT COUNT(*) FROM yichen_mod_store.component_runtime_pins p
             WHERE p.component_id=h.component_id AND p.lifecycle='live')
         FROM yichen_mod_store.component_runtime_heads h WHERE component_id=$1 FOR UPDATE OF h",
            &[&component_id],
        )
        .map_err(|_| database())?
        .ok_or_else(not_found)?;
    head_from_row(row)
}

fn settle_draining(
    tx: &mut Transaction<'_>,
    component_id: &str,
    now: u64,
) -> Result<(), ModStoreError> {
    let head = locked_head(tx, component_id)?;
    if head.open_pins != 0 {
        return Ok(());
    }
    let state = match head.admission_state {
        RuntimeAdmissionState::DrainingDisable => RuntimeAdmissionState::Disabled,
        RuntimeAdmissionState::DrainingUninstall => RuntimeAdmissionState::Uninstalled,
        _ => return Ok(()),
    };
    let generation = next_generation(tx)?;
    tx.execute(
        "UPDATE yichen_mod_store.component_runtime_heads SET generation=$2,
            admission_state=$3,changed_at_unix_ms=$4 WHERE component_id=$1",
        &[
            &component_id,
            &to_i64(generation)?,
            &state.as_str(),
            &to_i64(now)?,
        ],
    )
    .map_err(|_| database())?;
    Ok(())
}

fn find_pin<C: GenericClient>(
    client: &mut C,
    owner: &RuntimeOwnerIdentity,
    pin_id: &str,
) -> Result<Option<(RuntimeVersionPin, String)>, ModStoreError> {
    let row = client
        .query_opt(
            "SELECT component_id,component_version,version_digest,owner_person_id,workspace_id,
                kind,parent_pin_id,host_session_ref,session_ref,lifecycle
         FROM yichen_mod_store.component_runtime_pins WHERE pin_id=$1",
            &[&pin_id],
        )
        .map_err(|_| database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row_owner(&row, 3, 4) != *owner {
        return Err(unauthorized());
    }
    let kind = match row.get::<_, &str>(5) {
        "instance" => RuntimePinKind::Instance,
        "task" => RuntimePinKind::Task,
        "handoff" => RuntimePinKind::Handoff,
        _ => return Err(corrupt()),
    };
    Ok(Some((
        RuntimeVersionPin {
            pin_id: pin_id.to_owned(),
            component_id: row.get(0),
            component_version: row.get(1),
            version_digest: row.get(2),
            owner: owner.clone(),
            kind,
            parent_pin_id: row.get(6),
            host_session_ref: row.get(7),
            session_ref: row.get(8),
        },
        row.get(9),
    )))
}

fn pending_snapshot<C: GenericClient>(
    client: &mut C,
    owner: &RuntimeOwnerIdentity,
    pending_id: &str,
) -> Result<Option<RuntimePendingSnapshot>, ModStoreError> {
    let row = client
        .query_opt(
            "SELECT owner_person_id,workspace_id,zip_sha256,zip_size_bytes,zip_bytes,material_json,
                provider_id,component_id,component_version,version_digest
         FROM yichen_mod_store.component_runtime_pending
         WHERE pending_id=$1 AND zip_size_bytes<=67108864
           AND octet_length(zip_bytes)=zip_size_bytes",
            &[&pending_id],
        )
        .map_err(|_| database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row_owner(&row, 0, 1) != *owner {
        return Err(unauthorized());
    }
    let material: RuntimePackageMaterial = parse_json(row.get(5))?;
    material.validate().map_err(|_| corrupt())?;
    if material.provider_id != row.get::<_, &str>(6)
        || material.component_id != row.get::<_, &str>(7)
        || material.component_version != row.get::<_, &str>(8)
        || material.version_digest != row.get::<_, &str>(9)
    {
        return Err(corrupt());
    }
    let bytes: Vec<u8> = row.get(4);
    let zip_sha256: String = row.get(2);
    if from_i64(row.get(3))? != bytes.len() as u64 || sha256_hex(&bytes) != zip_sha256 {
        return Err(corrupt());
    }
    Ok(Some(RuntimePendingSnapshot {
        pending_id: pending_id.to_owned(),
        owner: owner.clone(),
        material,
        zip_sha256,
        zip_bytes: Arc::from(bytes),
    }))
}

fn review_material<C: GenericClient>(
    client: &mut C,
    owner: &RuntimeOwnerIdentity,
    review_id: &str,
) -> Result<Option<RuntimeReviewMaterial>, ModStoreError> {
    let row = client
        .query_opt(
            "SELECT owner_person_id,workspace_id,material_json,material_sha256
        FROM yichen_mod_store.component_runtime_review_materials WHERE review_id=$1",
            &[&review_id],
        )
        .map_err(|_| database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row_owner(&row, 0, 1) != *owner {
        return Err(unauthorized());
    }
    let json: &str = row.get(2);
    if sha256_hex(json.as_bytes()) != row.get::<_, &str>(3) {
        return Err(corrupt());
    }
    let material: RuntimeReviewMaterial = parse_json(json)?;
    material.validate().map_err(|_| corrupt())?;
    Ok(Some(material))
}

struct FrozenRuntimeMetadata {
    material: RuntimePackageMaterial,
    zip_sha256: String,
}

fn pending_metadata<C: GenericClient>(
    client: &mut C,
    owner: &RuntimeOwnerIdentity,
    pending_id: &str,
) -> Result<Option<FrozenRuntimeMetadata>, ModStoreError> {
    let row = client
        .query_opt(
            "SELECT owner_person_id,workspace_id,material_json,zip_sha256,provider_id,
                component_id,component_version,version_digest
         FROM yichen_mod_store.component_runtime_pending WHERE pending_id=$1",
            &[&pending_id],
        )
        .map_err(|_| database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row_owner(&row, 0, 1) != *owner {
        return Err(unauthorized());
    }
    let material: RuntimePackageMaterial = parse_json(row.get(2))?;
    material.validate().map_err(|_| corrupt())?;
    let zip_sha256: String = row.get(3);
    validate_sha256(&zip_sha256).map_err(|_| corrupt())?;
    if material.provider_id != row.get::<_, &str>(4)
        || material.component_id != row.get::<_, &str>(5)
        || material.component_version != row.get::<_, &str>(6)
        || material.version_digest != row.get::<_, &str>(7)
    {
        return Err(corrupt());
    }
    Ok(Some(FrozenRuntimeMetadata {
        material,
        zip_sha256,
    }))
}

fn require_owner<C: GenericClient>(
    client: &mut C,
    owner: &RuntimeOwnerIdentity,
    component_id: &str,
    provider_id: Option<&str>,
) -> Result<(), ModStoreError> {
    let row = client.query_opt(
        "SELECT owner_person_id,workspace_id,provider_id FROM yichen_mod_store.component_runtime_owners
         WHERE component_id=$1", &[&component_id],
    ).map_err(|_| database())?.ok_or_else(not_found)?;
    if row_owner(&row, 0, 1) != *owner
        || provider_id.is_some_and(|provider| row.get::<_, &str>(2) != provider)
    {
        return Err(unauthorized());
    }
    Ok(())
}

fn next_generation(tx: &mut Transaction<'_>) -> Result<u64, ModStoreError> {
    let row = tx
        .query_one(
            "UPDATE yichen_mod_store.component_runtime_source_state SET generation=generation+1
         WHERE singleton=1 RETURNING generation",
            &[],
        )
        .map_err(|_| database())?;
    from_i64(row.get(0))
}

fn lock_source_state(tx: &mut Transaction<'_>) -> Result<u64, ModStoreError> {
    let row=tx.query_one(
        "SELECT generation FROM yichen_mod_store.component_runtime_source_state WHERE singleton=1 FOR UPDATE", &[],
    ).map_err(|_| database())?;
    from_i64(row.get(0))
}

fn activation_head<C: GenericClient>(
    client: &mut C,
    component_id: &str,
) -> Result<Option<RuntimeActivationHead>, ModStoreError> {
    let row=client.query_opt("SELECT h.component_id,h.component_version,v.version_digest,h.generation,h.admission_state
        FROM yichen_mod_store.component_runtime_heads h
        JOIN yichen_mod_store.component_runtime_versions v ON v.component_id=h.component_id AND v.component_version=h.component_version
        WHERE h.component_id=$1",&[&component_id]).map_err(|_|database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let head = RuntimeActivationHead {
        component_id: row.get(0),
        component_version: row.get(1),
        version_digest: row.get(2),
        generation: from_i64(row.get(3))?,
        admission_state: RuntimeAdmissionState::parse(row.get(4))?,
    };
    head.validate_for(component_id).map_err(|_| corrupt())?;
    Ok(Some(head))
}

fn bounded_transaction(tx: &mut Transaction<'_>) -> Result<(), ModStoreError> {
    tx.batch_execute("SET LOCAL lock_timeout='3s'; SET LOCAL statement_timeout='5s'")
        .map_err(|_| database())
}

fn activation_receipt<C: GenericClient>(
    client: &mut C,
    owner: &RuntimeOwnerIdentity,
    activation_id: &str,
) -> Result<Option<RuntimeActivationReceipt>, ModStoreError> {
    let row = client.query_opt(
        "SELECT a.activation_id,a.component_id,a.component_version,a.version_digest,a.generation,
                a.confirmation_id,a.activated_at_unix_ms,o.owner_person_id,o.workspace_id
         FROM yichen_mod_store.component_runtime_activations a
         JOIN yichen_mod_store.component_runtime_owners o ON o.component_id=a.component_id
         WHERE a.activation_id=$1", &[&activation_id],
    ).map_err(|_| database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row_owner(&row, 7, 8) != *owner {
        return Err(unauthorized());
    }
    Ok(Some(RuntimeActivationReceipt {
        activation_id: row.get(0),
        component_id: row.get(1),
        component_version: row.get(2),
        version_digest: row.get(3),
        generation: from_i64(row.get(4))?,
        confirmation_id: row.get(5),
        activated_at_unix_ms: from_i64(row.get(6))?,
    }))
}

fn head_from_row(row: Row) -> Result<RuntimeHead, ModStoreError> {
    Ok(RuntimeHead {
        component_id: row.get(0),
        component_version: row.get(1),
        generation: from_i64(row.get(2))?,
        admission_state: RuntimeAdmissionState::parse(row.get(3))?,
        open_pins: from_i64(row.get(4))?,
    })
}

fn row_owner(row: &Row, person: usize, workspace: usize) -> RuntimeOwnerIdentity {
    RuntimeOwnerIdentity {
        person_id: row.get(person),
        workspace_id: row.get(workspace),
    }
}
fn parse_json<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, ModStoreError> {
    if json.len() > RUNTIME_STORE_MAX_RECORD_BYTES {
        return Err(corrupt());
    }
    serde_json::from_str(json).map_err(|_| corrupt())
}
fn database() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::DatabaseFailure)
}
fn uncertain() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::EffectUncertain)
}
fn corrupt() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::CorruptRecord)
}
fn conflict() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::StateConflict)
}
fn not_found() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::NotFound)
}
fn unauthorized() -> ModStoreError {
    ModStoreError::new(ModStoreErrorKind::Unauthorized)
}
