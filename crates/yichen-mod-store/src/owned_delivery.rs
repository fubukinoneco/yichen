//! Warehouse evidence only; executable registration remains with the package owner.

use std::collections::BTreeSet;

use postgres::{GenericClient, Row};
use serde::{Deserialize, Serialize};
use yichen_contracts::{ModPackageKind, ModPendingInstallStatus};

use crate::{
    ModStoreError, ModStoreErrorKind, PostgresModStore, RuntimeMemberDigest, RuntimeOwnerIdentity,
    RuntimeReviewEvidence, RuntimeReviewMaterial, allocate_unique_display_name, package_kind_as_str,
    row_to_pending, sha256_hex, to_i64, validate_pending_id,
};

pub(crate) const OWNED_DELIVERY_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_mod_store.owned_archive_imports (
    pending_id text PRIMARY KEY REFERENCES yichen_mod_store.pending_installs(pending_id) ON DELETE CASCADE,
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    zip_sha256 text NOT NULL CHECK (zip_sha256 ~ '^[0-9a-f]{64}$'),
    zip_bytes bytea NOT NULL CHECK (octet_length(zip_bytes) BETWEEN 1 AND 8388608)
);
CREATE TABLE yichen_mod_store.owned_archive_reviews (
    review_id text PRIMARY KEY,
    pending_id text NOT NULL,
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    binding_json text NOT NULL,
    material_json text NOT NULL,
    evidence_json text,
    collected_at_unix_ms bigint NOT NULL CHECK (collected_at_unix_ms > 0),
    UNIQUE (owner_person_id, workspace_id, pending_id, review_id)
);
CREATE INDEX owned_archive_reviews_pending_idx ON yichen_mod_store.owned_archive_reviews
    (owner_person_id, workspace_id, pending_id, collected_at_unix_ms DESC, review_id);
CREATE TABLE yichen_mod_store.owned_archive_deliveries (
    delivery_id text PRIMARY KEY,
    pending_id text NOT NULL UNIQUE,
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    review_id text NOT NULL REFERENCES yichen_mod_store.owned_archive_reviews(review_id),
    binding_sha256 text NOT NULL CHECK (binding_sha256 ~ '^[0-9a-f]{64}$'),
    confirmed_at_unix_ms bigint NOT NULL CHECK (confirmed_at_unix_ms > 0),
    receipt_json text,
    completed_at_unix_ms bigint CHECK (completed_at_unix_ms > 0)
);
"#;

const MAX_RECORD_BYTES: usize = 1024 * 1024;
const MAX_MEMBERS: usize = 128;
const MAX_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnedArchiveBinding {
    pub pending_id: String,
    pub package_kind: ModPackageKind,
    pub package_id: String,
    pub version: String,
    pub zip_sha256: String,
    pub owner_content_sha256: String,
    pub handbook_ref: String,
    pub members: Vec<RuntimeMemberDigest>,
}

impl OwnedArchiveBinding {
    pub fn validate(&self) -> Result<(), ModStoreError> {
        validate_pending_id(&self.pending_id)?;
        let handbook = match self.package_kind {
            ModPackageKind::ConversationPlugin => "handbooks/conversation_plugin_install.md",
            ModPackageKind::BeichenCapabilityProtocol => "handbooks/beichen_capability_protocol_install.md",
            _ => return Err(invalid()),
        };
        if self.handbook_ref != handbook || !reference(&self.package_id, 128) || !reference(&self.version, 128)
            || !digest(&self.zip_sha256) || !digest(&self.owner_content_sha256)
            || self.members.is_empty() || self.members.len() > MAX_MEMBERS
            || self.members.windows(2).any(|pair| pair[0].path >= pair[1].path)
        {
            return Err(invalid());
        }
        let mut seen = BTreeSet::new();
        let mut size = 0_u64;
        for member in &self.members {
            if member.path.is_empty() || member.path.len() > 512 || !member.path.is_ascii()
                || member.path.split('/').any(|part| part.is_empty() || part == "." || part == ".."
                    || !part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte)))
                || !seen.insert(member.path.to_ascii_lowercase()) || !digest(&member.sha256)
            {
                return Err(invalid());
            }
            size = size.checked_add(member.size_bytes).ok_or_else(invalid)?;
        }
        if size > MAX_ARCHIVE_BYTES { return Err(invalid()); }
        Ok(())
    }

    pub fn binding_sha256(&self) -> Result<String, ModStoreError> {
        self.validate()?;
        Ok(sha256_hex(encode(&serde_json::to_value(self).map_err(|_| invalid())?)?.as_bytes()))
    }

    pub fn validate_review(&self, material: &RuntimeReviewMaterial) -> Result<(), ModStoreError> {
        self.validate()?;
        material.validate()?;
        if material.original_request.pointer("/business_input/package_review/owned_archive")
            != Some(&serde_json::to_value(self).map_err(|_| invalid())?)
        {
            return Err(integrity());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnedArchiveReview {
    pub binding: OwnedArchiveBinding,
    pub material: RuntimeReviewMaterial,
    pub accepted_ack_stored: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedArchiveDelivery {
    pub delivery_id: String,
    pub pending_id: String,
    pub review_id: String,
    pub binding_sha256: String,
    pub confirmed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnedArchiveReceipt {
    pub delivery_id: String,
    pub package_kind: ModPackageKind,
    pub package_id: String,
    pub version: String,
    pub owner_content_sha256: String,
    pub owner_record_ref: String,
    pub active: bool,
}

impl OwnedArchiveReceipt {
    fn matches(&self, delivery: &OwnedArchiveDelivery, binding: &OwnedArchiveBinding) -> bool {
        self.delivery_id == delivery.delivery_id && self.package_kind == binding.package_kind
            && self.package_id == binding.package_id && self.version == binding.version
            && self.owner_content_sha256 == binding.owner_content_sha256
            && reference(&self.owner_record_ref, 192)
            && (self.package_kind != ModPackageKind::ConversationPlugin || !self.active)
    }
}

impl PostgresModStore {
    pub fn stage_owned_archive_import(&self, owner: &RuntimeOwnerIdentity, record: &yichen_contracts::ModPendingInstallRecord,
        raw: &[u8]) -> Result<(), ModStoreError> {
        owner.validate()?;
        record.validate().map_err(|_| invalid())?;
        if !matches!(record.package.package_kind, ModPackageKind::ConversationPlugin | ModPackageKind::BeichenCapabilityProtocol)
            || record.status != ModPendingInstallStatus::NeedsLlmReview || raw.is_empty()
            || raw.len() as u64 > MAX_ARCHIVE_BYTES || raw.len() as u64 != record.package.zip_size_bytes
            || sha256_hex(raw) != record.package.zip_sha256 { return Err(invalid()); }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        if !crate::insert_pending_install_if_missing(&mut tx, record)? {
            let old = tx.query_opt("SELECT owner_person_id,workspace_id,zip_sha256 FROM yichen_mod_store.owned_archive_imports WHERE pending_id=$1",
                &[&record.pending_id]).map_err(|_| database())?.ok_or_else(conflict)?;
            let pending = tx.query_one("SELECT pending_id,package_manifest_json,zip_reference_id,status,imported_at_unix_ms,llm_install_notes
                FROM yichen_mod_store.pending_installs WHERE pending_id=$1", &[&record.pending_id]).map_err(|_| database())?;
            return if (old.get::<_, &str>(0), old.get::<_, &str>(1), old.get::<_, &str>(2)) == (
                owner.person_id.as_str(), owner.workspace_id.as_str(), record.package.zip_sha256.as_str())
                && row_to_pending(pending)?.package == record.package { Ok(()) } else { Err(conflict()) };
        }
        if tx.query_opt("SELECT 1 FROM yichen_mod_store.owned_archive_deliveries WHERE pending_id=$1",
            &[&record.pending_id]).map_err(|_| database())?.is_some() {
            return Err(conflict());
        }
        tx.execute("INSERT INTO yichen_mod_store.owned_archive_imports (pending_id,owner_person_id,workspace_id,zip_sha256,zip_bytes)
            VALUES ($1,$2,$3,$4,$5)", &[&record.pending_id,&owner.person_id,&owner.workspace_id,&record.package.zip_sha256,&raw])
            .map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())
    }

    pub fn pending_owned_archive_zip(&self, owner: &RuntimeOwnerIdentity, pending_id: &str) -> Result<Vec<u8>, ModStoreError> {
        owner.validate()?;
        let pending = self.pending_install_record(pending_id)?;
        let mut client = self.lock_client()?;
        let row = client.query_opt("SELECT owner_person_id,workspace_id,zip_sha256,zip_bytes
            FROM yichen_mod_store.owned_archive_imports WHERE pending_id=$1", &[&pending_id]).map_err(|_| database())?;
        drop(client);
        if let Some(row) = row {
            if (row.get::<_, &str>(0), row.get::<_, &str>(1)) != (owner.person_id.as_str(), owner.workspace_id.as_str()) {
                return Err(ModStoreError::new(ModStoreErrorKind::Unauthorized));
            }
            let bytes: Vec<u8> = row.get(3);
            if row.get::<_, &str>(2) != pending.package.zip_sha256 || sha256_hex(&bytes) != pending.package.zip_sha256
                || bytes.len() as u64 != pending.package.zip_size_bytes { return Err(integrity()); }
            return Ok(bytes);
        }
        self.pending_repository_zip(pending_id)
    }

    /// Save original readback before ACK, exactly as for the original Component flow.
    pub fn record_owned_archive_review_material(&self, owner: &RuntimeOwnerIdentity, binding: &OwnedArchiveBinding,
        material: &RuntimeReviewMaterial) -> Result<(), ModStoreError> {
        owner.validate()?;
        binding.validate_review(material)?;
        let binding_json = encode(binding)?;
        let material_json = encode(material)?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let pending = checked_pending(&mut tx, binding)?;
        if let Some(old) = review(&mut tx, owner, &binding.pending_id, &material.review_id)? {
            return if old.binding == *binding && old.material == *material { Ok(()) } else { Err(conflict()) };
        }
        if pending.status != ModPendingInstallStatus::NeedsLlmReview { return Err(conflict()); }
        tx.execute("INSERT INTO yichen_mod_store.owned_archive_reviews (review_id,pending_id,owner_person_id,workspace_id,
            binding_json,material_json,collected_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            &[&material.review_id,&binding.pending_id,&owner.person_id,&owner.workspace_id,&binding_json,
              &material_json,&to_i64(material.collected_at_unix_ms)?]).map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())
    }

    pub fn owned_archive_review(&self, owner: &RuntimeOwnerIdentity, pending_id: &str,
        review_id: &str) -> Result<OwnedArchiveReview, ModStoreError> {
        owner.validate()?;
        validate_pending_id(pending_id)?;
        review(&mut *self.lock_client()?, owner, pending_id, review_id)?.ok_or_else(not_found)
    }

    pub fn owned_archive_reviews(&self, owner: &RuntimeOwnerIdentity, pending_id: &str) -> Result<Vec<OwnedArchiveReview>, ModStoreError> {
        owner.validate()?;
        validate_pending_id(pending_id)?;
        let rows = self.lock_client()?.query("SELECT binding_json,material_json,evidence_json
            FROM yichen_mod_store.owned_archive_reviews WHERE owner_person_id=$1 AND workspace_id=$2 AND pending_id=$3
            ORDER BY collected_at_unix_ms DESC,review_id LIMIT 4", &[&owner.person_id,&owner.workspace_id,&pending_id])
            .map_err(|_| database())?;
        rows.into_iter().map(decode_review).collect()
    }

    pub fn accept_owned_archive_review(&self, owner: &RuntimeOwnerIdentity, binding: &OwnedArchiveBinding,
        evidence: &RuntimeReviewEvidence) -> Result<(), ModStoreError> {
        owner.validate()?;
        evidence.validate()?;
        binding.validate_review(&evidence.material)?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let pending = checked_pending(&mut tx, binding)?;
        let saved = review(&mut tx, owner, &binding.pending_id, &evidence.material.review_id)?.ok_or_else(not_found)?;
        if saved.binding != *binding || saved.material != evidence.material { return Err(integrity()); }
        if saved.accepted_ack_stored {
            let old: String = tx.query_one("SELECT evidence_json FROM yichen_mod_store.owned_archive_reviews WHERE review_id=$1",
                &[&evidence.material.review_id]).map_err(|_| database())?.get(0);
            return if old == encode(evidence)? { Ok(()) } else { Err(conflict()) };
        }
        if pending.status != ModPendingInstallStatus::NeedsLlmReview { return Err(conflict()); }
        tx.execute("UPDATE yichen_mod_store.owned_archive_reviews SET evidence_json=$2 WHERE review_id=$1",
            &[&evidence.material.review_id, &encode(evidence)?]).map_err(|_| database())?;
        tx.execute("UPDATE yichen_mod_store.pending_installs SET status='awaiting_user_confirmation' WHERE pending_id=$1",
            &[&binding.pending_id]).map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())
    }

    /// Native broker only, after its own exact human confirmation. A durable
    /// start intent is not a permission to send a second registration.
    pub fn begin_owned_archive_delivery(&self, owner: &RuntimeOwnerIdentity, binding: &OwnedArchiveBinding,
        review_id: &str, delivery_id: &str, now: u64) -> Result<OwnedArchiveDelivery, ModStoreError> {
        owner.validate()?;
        if delivery_id.len() != 32 || !delivery_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) || now == 0 {
            return Err(invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let pending = checked_pending(&mut tx, binding)?;
        let saved = review(&mut tx, owner, &binding.pending_id, review_id)?.ok_or_else(not_found)?;
        if !saved.accepted_ack_stored || saved.binding != *binding || pending.status != ModPendingInstallStatus::AwaitingUserConfirmation {
            return Err(conflict());
        }
        let binding_sha256 = binding.binding_sha256()?;
        tx.execute("INSERT INTO yichen_mod_store.owned_archive_deliveries
            (delivery_id,pending_id,owner_person_id,workspace_id,review_id,binding_sha256,confirmed_at_unix_ms)
            VALUES ($1,$2,$3,$4,$5,$6,$7)", &[&delivery_id,&binding.pending_id,&owner.person_id,&owner.workspace_id,
            &review_id,&binding_sha256,&to_i64(now)?]).map_err(|_| conflict())?;
        tx.execute("UPDATE yichen_mod_store.pending_installs SET status='installing' WHERE pending_id=$1",
            &[&binding.pending_id]).map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())?;
        Ok(OwnedArchiveDelivery { delivery_id: delivery_id.to_owned(), pending_id: binding.pending_id.clone(),
            review_id: review_id.to_owned(), binding_sha256, confirmed_at_unix_ms: now })
    }

    pub fn owned_archive_delivery(&self, owner: &RuntimeOwnerIdentity, pending_id: &str) -> Result<Option<(OwnedArchiveDelivery, Option<OwnedArchiveReceipt>)>, ModStoreError> {
        owner.validate()?;
        validate_pending_id(pending_id)?;
        let mut client = self.lock_client()?;
        let Some((start, receipt)) = delivery(&mut *client, owner, pending_id)? else { return Ok(None) };
        let saved = review(&mut *client, owner, pending_id, &start.review_id)?.ok_or_else(integrity)?;
        if !saved.accepted_ack_stored || saved.binding.binding_sha256()? != start.binding_sha256
            || receipt.as_ref().is_some_and(|row| !row.matches(&start, &saved.binding)) { return Err(integrity()); }
        Ok(Some((start, receipt)))
    }

    pub fn complete_owned_archive_delivery(&self, owner: &RuntimeOwnerIdentity, start: &OwnedArchiveDelivery,
        receipt: &OwnedArchiveReceipt, now: u64) -> Result<(), ModStoreError> {
        owner.validate()?;
        if now < start.confirmed_at_unix_ms { return Err(invalid()); }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| database())?;
        let saved = review(&mut tx, owner, &start.pending_id, &start.review_id)?.ok_or_else(not_found)?;
        if !saved.accepted_ack_stored || saved.binding.binding_sha256()? != start.binding_sha256
            || !receipt.matches(start, &saved.binding) { return Err(integrity()); }
        let (original, previous) = delivery(&mut tx, owner, &start.pending_id)?.ok_or_else(not_found)?;
        if original != *start { return Err(conflict()); }
        if let Some(old) = previous { return if old == *receipt { Ok(()) } else { Err(conflict()) }; }
        let pending = checked_pending(&mut tx, &saved.binding)?;
        if pending.status != ModPendingInstallStatus::Installing { return Err(conflict()); }
        let display = allocate_unique_display_name(&mut tx, &pending.package.display_name)?;
        let renamed = display != pending.package.display_name;
        let manifest_json = encode(&pending.package)?;
        let installed_id = format!("owned.{}", start.delivery_id);
        tx.execute("INSERT INTO yichen_mod_store.installed_packages (installed_id,package_id,package_kind,display_name,
            display_name_unique,display_name_was_renamed,package_manifest_json,installed_at_unix_ms,active)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)", &[&installed_id,&pending.package.package_id,
            &package_kind_as_str(pending.package.package_kind),&pending.package.display_name,&display,&renamed,
            &manifest_json,&to_i64(now)?,&receipt.active]).map_err(|_| database())?;
        tx.execute("INSERT INTO yichen_mod_store.install_transactions (transaction_id,pending_id,installed_id,status,recorded_at_unix_ms)
            VALUES ($1,$2,$3,'installed',$4)", &[&format!("install.{installed_id}"),&start.pending_id,&installed_id,&to_i64(now)?])
            .map_err(|_| database())?;
        tx.execute("UPDATE yichen_mod_store.owned_archive_deliveries SET receipt_json=$2,completed_at_unix_ms=$3
            WHERE delivery_id=$1 AND receipt_json IS NULL", &[&start.delivery_id,&encode(receipt)?,&to_i64(now)?]).map_err(|_| database())?;
        tx.execute("DELETE FROM yichen_mod_store.pending_installs WHERE pending_id=$1", &[&start.pending_id]).map_err(|_| database())?;
        tx.commit().map_err(|_| uncertain())
    }
}

fn checked_pending(db: &mut impl GenericClient, binding: &OwnedArchiveBinding) -> Result<yichen_contracts::ModPendingInstallRecord, ModStoreError> {
    let row = db.query_opt("SELECT pending_id,package_manifest_json,zip_reference_id,status,imported_at_unix_ms,llm_install_notes
        FROM yichen_mod_store.pending_installs WHERE pending_id=$1 FOR UPDATE", &[&binding.pending_id])
        .map_err(|_| database())?.ok_or_else(not_found)?;
    let pending = row_to_pending(row)?;
    if pending.package.package_id != binding.package_id || pending.package.package_kind != binding.package_kind
        || pending.package.version_label != binding.version || pending.package.zip_sha256 != binding.zip_sha256
        || pending.package.install_handbook_ref != binding.handbook_ref
        || pending.package.zip_size_bytes > MAX_ARCHIVE_BYTES { return Err(integrity()); }
    Ok(pending)
}

fn review(db: &mut impl GenericClient, owner: &RuntimeOwnerIdentity, pending_id: &str, review_id: &str) -> Result<Option<OwnedArchiveReview>, ModStoreError> {
    if !reference(review_id, 256) { return Err(invalid()); }
    db.query_opt("SELECT binding_json,material_json,evidence_json FROM yichen_mod_store.owned_archive_reviews
        WHERE review_id=$1 AND pending_id=$2 AND owner_person_id=$3 AND workspace_id=$4",
        &[&review_id,&pending_id,&owner.person_id,&owner.workspace_id]).map_err(|_| database())?.map(decode_review).transpose()
}

fn decode_review(row: Row) -> Result<OwnedArchiveReview, ModStoreError> {
    let binding: OwnedArchiveBinding = decode(row.get(0))?;
    let material = decode(row.get(1))?;
    binding.validate_review(&material)?;
    let evidence = row.get::<_, Option<&str>>(2).map(decode::<RuntimeReviewEvidence>).transpose()?;
    if let Some(evidence) = &evidence {
        evidence.validate()?;
        if evidence.material != material { return Err(integrity()); }
    }
    Ok(OwnedArchiveReview { binding, material, accepted_ack_stored: evidence.is_some() })
}

fn delivery(db: &mut impl GenericClient, owner: &RuntimeOwnerIdentity, pending_id: &str) -> Result<Option<(OwnedArchiveDelivery, Option<OwnedArchiveReceipt>)>, ModStoreError> {
    db.query_opt("SELECT delivery_id,review_id,binding_sha256,confirmed_at_unix_ms,receipt_json FROM yichen_mod_store.owned_archive_deliveries
        WHERE pending_id=$1 AND owner_person_id=$2 AND workspace_id=$3", &[&pending_id,&owner.person_id,&owner.workspace_id])
        .map_err(|_| database())?.map(|row| {
            Ok((OwnedArchiveDelivery { delivery_id: row.get(0), pending_id: pending_id.to_owned(), review_id: row.get(1),
                binding_sha256: row.get(2), confirmed_at_unix_ms: u64::try_from(row.get::<_, i64>(3)).map_err(|_| integrity())? },
                row.get::<_, Option<&str>>(4).map(decode).transpose()?))
        }).transpose()
}

fn digest(value: &str) -> bool { value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) }
fn reference(value: &str, maximum: usize) -> bool {
    !value.is_empty() && value.len() <= maximum && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:@+-".contains(&b))
}
fn encode<T: Serialize>(value: &T) -> Result<String, ModStoreError> {
    let value = serde_json::to_string(value).map_err(|_| invalid())?;
    if value.len() > MAX_RECORD_BYTES { return Err(invalid()); }
    Ok(value)
}
fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, ModStoreError> {
    if value.len() > MAX_RECORD_BYTES { return Err(integrity()); }
    serde_json::from_str(value).map_err(|_| integrity())
}
fn invalid() -> ModStoreError { ModStoreError::new(ModStoreErrorKind::InvalidInput) }
fn integrity() -> ModStoreError { ModStoreError::new(ModStoreErrorKind::IntegrityMismatch) }
fn database() -> ModStoreError { ModStoreError::new(ModStoreErrorKind::DatabaseFailure) }
fn not_found() -> ModStoreError { ModStoreError::new(ModStoreErrorKind::NotFound) }
fn conflict() -> ModStoreError { ModStoreError::new(ModStoreErrorKind::StateConflict) }
fn uncertain() -> ModStoreError { ModStoreError::new(ModStoreErrorKind::EffectUncertain) }
