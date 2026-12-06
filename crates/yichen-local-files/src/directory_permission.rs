//! Sparse location-qualified directory bindings in the original entity owner.
//! Physical/effect history stays intact when an authorization binding retires.
use crate::{FileError, PostgresLocalFileStore};
use crate::directory_publication::DirectoryPublication;
use postgres::Transaction;

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.entity_anchors
 ADD COLUMN permission_binding_version smallint NOT NULL DEFAULT 0
 CHECK(permission_binding_version IN (0,1)),
 ADD COLUMN permission_path_key text NULL CHECK(permission_path_key ~ '^[0-9a-f]{64}$'),
 ADD COLUMN permission_retired_at bigint NULL CHECK(permission_retired_at>=0),
 ADD CONSTRAINT permission_binding_shape CHECK(permission_binding_version=0 OR
 (directory AND permission_path_key IS NOT NULL));
CREATE INDEX directory_permission_current ON yichen_local_files.entity_anchors(root_id,root_generation,anchor_id)
 WHERE directory AND permission_binding_version=1 AND permission_retired_at IS NULL AND state='active';
CREATE INDEX directory_permission_path ON yichen_local_files.entity_anchors(root_id,root_generation,permission_path_key)
 WHERE directory AND permission_binding_version=1 AND permission_retired_at IS NULL;
CREATE INDEX directory_permission_proof_intents ON yichen_local_files.effects(actor_binding COLLATE "C",operation_id COLLATE "C")
 WHERE intent_json ? 'directory_binding_retirement';
"#;

pub(crate) fn parse_anchor(value: &str) -> Result<(String, u64), FileError> {
    let mut parts = value.split(':');
    let (Some("loc"), Some(id), Some(revision), None) =
        (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(FileError::InvalidRequest);
    };
    if id.len() != 64 || revision.len() != 16
        || !id.bytes().chain(revision.bytes()).all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return Err(FileError::InvalidRequest);
    }
    let revision = u64::from_str_radix(revision, 16).map_err(|_| FileError::InvalidRequest)?;
    if revision == 0 || revision > i64::MAX as u64 { return Err(FileError::InvalidRequest); }
    Ok((id.into(), revision))
}

impl DirectoryPublication {
    pub(crate) fn permission_anchor(&self) -> String {
        format!("loc:{}:{:016x}", self.anchor_id, self.location_revision)
    }
    pub(crate) fn permission_current(&self) -> bool {
        self.permission_binding_version == 1 && self.permission_retired_at.is_none()
            && self.directory && self.state == "active"
    }
}

fn db(_: postgres::Error) -> FileError { FileError::StorageUnavailable }
fn decode(value: serde_json::Value) -> Result<DirectoryPublication, FileError> {
    let value: DirectoryPublication = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    value.validate()?;
    Ok(value)
}
pub(crate) fn permission_location_matches(current: &DirectoryPublication, expected: &DirectoryPublication) -> bool {
    current.root_id == expected.root_id && current.root_generation == expected.root_generation
        && current.location_revision == expected.location_revision && current.binding_json == expected.binding_json
        && current.location_json == expected.location_json && current.permission_binding_version == expected.permission_binding_version
        && current.permission_path_key == expected.permission_path_key
}

impl PostgresLocalFileStore {
    pub(crate) fn directory_permission_projection(&self, pending: Option<(&str, &str)>)
        -> Result<Vec<DirectoryPublication>, FileError> {
        let (actor, operation) = pending.map_or((None, None), |(a, o)| (Some(a), Some(o)));
        self.client()?.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id) WHERE a.root_generation=r.security_generation AND r.binding_json->>'source_kind'='mapped_drive' AND r.binding_json->'identity_quarantine' IS NULL AND a.directory AND a.permission_binding_version=1 AND a.permission_retired_at IS NULL AND a.state='active' AND (a.pending_catalog_actor IS NULL OR (a.pending_catalog_actor=$1 AND a.pending_catalog_operation=$2)) ORDER BY a.anchor_id", &[&actor, &operation])
            .map_err(db)?.into_iter().map(|row| decode(row.get(0))).collect()
    }

    pub(crate) fn directory_permission_page(&self, ids: &[String], after: &str, limit: u16)
        -> Result<Vec<(String, crate::RootBinding, Option<DirectoryPublication>)>, FileError> {
        self.client()?.query("SELECT 'a:'||a.anchor_id,r.binding_json,to_jsonb(a) FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id) WHERE a.anchor_id=ANY($1) AND a.root_generation=r.security_generation AND r.binding_json->>'source_kind'='mapped_drive' AND r.binding_json->'identity_quarantine' IS NULL AND a.directory AND a.permission_binding_version=1 AND a.permission_retired_at IS NULL AND a.state='active' AND a.pending_catalog_actor IS NULL AND 'a:'||a.anchor_id COLLATE \"C\">$2 ORDER BY a.anchor_id COLLATE \"C\" LIMIT $3", &[&ids, &after, &i64::from(limit)]).map_err(db)?
            .into_iter().map(|row| Ok((row.get(0), serde_json::from_value(row.get(1))
                .map_err(|_| FileError::StorageIntegrity)?, Some(decode(row.get(2))?)))).collect()
    }

    /// Only already-proved routes are queried. No ancestor directory contents
    /// or volume search participates in this request-local metadata batch.
    pub(crate) fn directory_permission_facts(&self, root: &str, generation: u64,
        physical_keys: &[String], path_keys: &[String]) -> Result<Vec<DirectoryPublication>, FileError> {
        let generation = i64::try_from(generation).map_err(|_| FileError::StorageIntegrity)?;
        if physical_keys.len() > 512 || path_keys.len() > 512 { return Err(FileError::LimitExceeded); }
        crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::DirectoryFacts);
        self.client()?.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE directory AND ((root_id=$1 AND root_generation=$2 AND permission_binding_version=1 AND permission_retired_at IS NULL AND state IN ('active','moving','quarantined') AND (physical_key=ANY($3) OR permission_path_key=ANY($4))) OR (physical_key=ANY($3) AND state IN ('moving','quarantined')))", &[&root, &generation, &physical_keys, &path_keys])
            .map_err(db)?.into_iter().map(|row| decode(row.get(0))).collect()
    }

    pub(crate) fn directory_permission_dependents(&self, root: &str, generation: u64,
        prefix: &serde_json::Value, through_sequence: u64) -> Result<Vec<DirectoryPublication>, FileError> {
        let generation = i64::try_from(generation).map_err(|_| FileError::StorageIntegrity)?;
        let through_sequence = i64::try_from(through_sequence).map_err(|_| FileError::StorageIntegrity)?;
        let depth = i64::try_from(prefix.as_array().ok_or(FileError::StorageIntegrity)?.len())
            .map_err(|_| FileError::LimitExceeded)?;
        self.client()?.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE root_id=$1 AND root_generation=$2 AND directory AND permission_binding_version=1 AND permission_retired_at IS NULL AND CASE WHEN jsonb_typeof(a.location_json->'registered_sequence')='number' AND a.location_json->>'registered_sequence' ~ '^[1-9][0-9]{0,18}$' THEN (a.location_json->>'registered_sequence')::numeric<=$5 ELSE false END AND ($3=0 OR (SELECT jsonb_agg(value ORDER BY ordinal) FROM jsonb_array_elements(a.location_json#>'{entry,path}') WITH ORDINALITY parts(value,ordinal) WHERE ordinal<=$3)=$4)",
            &[&root, &generation, &depth, prefix, &through_sequence]).map_err(db)?.into_iter().map(|row| decode(row.get(0))).collect()
    }

    pub(crate) fn retire_directory_permission_tree(tx: &mut Transaction<'_>, expected: &DirectoryPublication,
        prefix: &serde_json::Value, now: u64, through_sequence: u64) -> Result<(), FileError> {
        let now = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        let generation = i64::try_from(expected.root_generation).map_err(|_| FileError::StorageIntegrity)?;
        let revision = i64::try_from(expected.location_revision).map_err(|_| FileError::StorageIntegrity)?;
        let through_sequence = i64::try_from(through_sequence).map_err(|_| FileError::StorageIntegrity)?;
        let depth = i64::try_from(prefix.as_array().ok_or(FileError::StorageIntegrity)?.len())
            .map_err(|_| FileError::LimitExceeded)?;
        let current = tx.query_opt("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE anchor_id=$1 FOR UPDATE",
            &[&expected.anchor_id]).map_err(db)?.map(|row| decode(row.get(0))).transpose()?;
        let Some(current) = current else { return Err(FileError::StorageIntegrity); };
        let expected_matches = permission_location_matches(&current, expected);
        // Only recorded metadata dependent on this proved old chain is touched.
        // No physical state, FK, receipt, template or user directory is changed.
        tx.execute("UPDATE yichen_local_files.entity_anchors a SET permission_retired_at=$5 WHERE root_id=$1 AND root_generation=$2 AND directory AND permission_binding_version=1 AND permission_retired_at IS NULL AND CASE WHEN jsonb_typeof(a.location_json->'registered_sequence')='number' AND a.location_json->>'registered_sequence' ~ '^[1-9][0-9]{0,18}$' THEN (a.location_json->>'registered_sequence')::numeric<=$8 ELSE false END AND (anchor_id=$6 AND location_revision=$7 AND $9 OR anchor_id<>$6 AND ($3=0 OR (SELECT jsonb_agg(value ORDER BY ordinal) FROM jsonb_array_elements(a.location_json#>'{entry,path}') WITH ORDINALITY parts(value,ordinal) WHERE ordinal<=$3)=$4))",
            &[&expected.root_id, &generation, &depth, prefix, &now, &expected.anchor_id, &revision, &through_sequence, &expected_matches]).map_err(db)?;
        Ok(())
    }

    pub(crate) fn set_directory_permission(tx: &mut Transaction<'_>, previous: Option<&DirectoryPublication>,
        next: &DirectoryPublication) -> Result<(), FileError> {
        next.validate()?;
        if !next.permission_current() || !next.location_json.get("registered_sequence").and_then(serde_json::Value::as_u64)
            .is_some_and(|sequence| sequence > 0 && sequence <= i64::MAX as u64) { return Err(FileError::StorageIntegrity); }
        let Some(previous) = previous else { return Self::register_directory(tx, next); };
        let old = serde_json::to_value(previous).map_err(|_| FileError::StorageIntegrity)?;
        let revision = i64::try_from(next.location_revision).map_err(|_| FileError::LimitExceeded)?;
        if previous.anchor_id != next.anchor_id || previous.physical_key != next.physical_key
            || previous.root_id != next.root_id || previous.root_generation != next.root_generation
            || next.location_revision <= previous.location_revision {
            return Err(FileError::Conflict);
        }
        if tx.execute("UPDATE yichen_local_files.entity_anchors a SET location_revision=$2,location_json=$3,permission_binding_version=1,permission_path_key=$4,permission_retired_at=NULL,pending_catalog_actor=$5,pending_catalog_operation=$6 WHERE anchor_id=$1 AND to_jsonb(a)=$7", &[&next.anchor_id, &revision, &next.location_json, &next.permission_path_key, &next.pending_catalog_actor, &next.pending_catalog_operation, &old]).map_err(db)? != 1 {
            return Err(FileError::Conflict);
        }
        Ok(())
    }

    pub(crate) fn acknowledge_directory_permission(&self, expected: &DirectoryPublication,
        actor: &str, operation: &str) -> Result<(), FileError> {
        let value = serde_json::to_value(expected).map_err(|_| FileError::StorageIntegrity)?;
        if self.client()?.execute("UPDATE yichen_local_files.entity_anchors a SET pending_catalog_actor=NULL,pending_catalog_operation=NULL WHERE anchor_id=$1 AND to_jsonb(a)=$2 AND pending_catalog_actor=$3 AND pending_catalog_operation=$4 AND permission_binding_version=1 AND permission_retired_at IS NULL AND state='active' AND EXISTS(SELECT 1 FROM yichen_local_files.roots r WHERE r.root_id=a.root_id AND r.security_generation=a.root_generation)", &[&expected.anchor_id, &value, &actor, &operation]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permission_selector_never_aliases_legacy_publication() {
        let id = "a".repeat(64);
        assert_eq!(parse_anchor(&format!("loc:{id}:0000000000000001")), Ok((id.clone(), 1)));
        for value in [format!("dir:{id}:0000000000000001"), format!("loc:{id}:0000000000000000"),
            format!("loc:{id}:ffffffffffffffff"), format!("loc:{id}:1"), format!("rootpub:{id}:0000000000000001")] {
            assert_eq!(parse_anchor(&value), Err(FileError::InvalidRequest));
        }
    }
}
