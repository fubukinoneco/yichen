use crate::{FileError, PostgresLocalFileStore, RootBinding};
use postgres::Transaction;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.entity_anchors
 ADD COLUMN published boolean NOT NULL DEFAULT false,
 ADD COLUMN publication_epoch bigint NOT NULL DEFAULT 0 CHECK(publication_epoch>=0),
 ADD COLUMN pending_catalog_actor text NULL,
 ADD COLUMN pending_catalog_operation text NULL,
 ADD CONSTRAINT entity_pending_catalog_pair CHECK((pending_catalog_actor IS NULL)=(pending_catalog_operation IS NULL)),
 ADD CONSTRAINT entity_pending_catalog_effect FOREIGN KEY(pending_catalog_actor,pending_catalog_operation)
 REFERENCES yichen_local_files.effects(actor_binding,operation_id);
CREATE INDEX entity_directory_publications ON yichen_local_files.entity_anchors(anchor_id)
 WHERE directory AND published AND state='active';
CREATE INDEX entity_directory_sources ON yichen_local_files.entity_anchors(root_id,root_generation)
 WHERE directory AND published AND state='active';
"#;

pub(crate) const SHARING_SQL: &str = r#"
ALTER TABLE yichen_local_files.entity_anchors
 ADD COLUMN sharing_stopped boolean NOT NULL DEFAULT false,
 ADD COLUMN sharing_revision bigint NOT NULL DEFAULT 1 CHECK(sharing_revision>0);
"#;

fn initial_sharing_revision() -> u64 { 1 }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DirectoryPublication {
    pub anchor_id: String,
    pub root_id: String,
    pub root_generation: u64,
    pub physical_key: String,
    pub binding_json: serde_json::Value,
    pub directory: bool,
    pub location_revision: u64,
    pub location_json: serde_json::Value,
    pub state: String,
    pub published: bool,
    pub publication_epoch: u64,
    #[serde(default)]
    pub sharing_stopped: bool,
    #[serde(default = "initial_sharing_revision")]
    pub sharing_revision: u64,
    pub pending_catalog_actor: Option<String>,
    pub pending_catalog_operation: Option<String>,
    #[serde(default)]
    pub permission_binding_version: u16,
    #[serde(default)]
    pub permission_path_key: Option<String>,
    #[serde(default)]
    pub permission_retired_at: Option<u64>,
}

pub(crate) struct PendingPublicationOperation {
    pub operation_id: String,
    pub payload: serde_json::Value,
    pub effect: yichen_contracts::LocalFileEffectReceipt,
    pub root: RootBinding,
    pub directory: Option<DirectoryPublication>,
}
impl DirectoryPublication {
    pub fn directory_anchor(&self) -> String {
        format!("dir:{}:{:016x}", self.anchor_id, self.publication_epoch)
    }
    pub fn confirmed(&self) -> bool {
        self.pending_catalog_actor.is_none() && self.pending_catalog_operation.is_none()
    }
    pub(crate) fn validate(&self) -> Result<(), FileError> {
        if !valid_key(&self.anchor_id) || !valid_key(&self.physical_key)
            || self.root_generation == 0 || self.location_revision == 0 || self.sharing_revision == 0 || !self.directory
            || self.pending_catalog_actor.is_some() != self.pending_catalog_operation.is_some()
            || (self.published && self.publication_epoch == 0)
            || self.permission_binding_version > 1
            || (self.permission_binding_version == 1 && self.permission_path_key.as_deref().is_none_or(|key| !valid_key(key)))
        { return Err(FileError::StorageIntegrity); }
        Ok(())
    }
}
fn valid_key(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub(crate) fn parse_directory_anchor(value: &str) -> Result<(String, u64), FileError> {
    let parts: Vec<_> = value.split(':').collect();
    if parts.len() != 3 || parts[0] != "dir" || !valid_key(parts[1]) || parts[2].len() != 16
        || !parts[2].bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    { return Err(FileError::InvalidRequest); }
    let epoch = u64::from_str_radix(parts[2], 16).map_err(|_| FileError::InvalidRequest)?;
    if epoch == 0 { return Err(FileError::InvalidRequest); }
    Ok((parts[1].into(), epoch))
}
fn record(value: serde_json::Value) -> Result<DirectoryPublication, FileError> {
    let record: DirectoryPublication = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    record.validate()?;
    Ok(record)
}
fn db(_: postgres::Error) -> FileError { FileError::StorageUnavailable }

impl PostgresLocalFileStore {
    /// One persisted, actor-bound metadata page; no history table, catalog ACK,
    /// filesystem proof, or native effect is created by reading this list.
    pub(crate) fn pending_publication_page(&self, actor: &str, after: &str, limit: u16)
        -> Result<Vec<PendingPublicationOperation>, FileError> {
        self.client()?.query(r#"
SELECT * FROM (
 SELECT e.operation_id,e.intent_json,e.receipt_json,r.binding_json,NULL::jsonb AS directory_json
 FROM yichen_local_files.roots r JOIN yichen_local_files.effects e
 ON e.actor_binding=r.binding_json->'pending_publication'->>'actor_binding'
 AND e.operation_id=r.binding_json->'pending_publication'->>'operation_id'
 WHERE e.actor_binding=$1 AND e.state='applied' AND e.operation_id COLLATE "C">$2
 UNION ALL
 SELECT e.operation_id,e.intent_json,e.receipt_json,r.binding_json,to_jsonb(a)
 FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id)
 JOIN yichen_local_files.effects e ON e.actor_binding=a.pending_catalog_actor
 AND e.operation_id=a.pending_catalog_operation
 WHERE a.directory AND e.actor_binding=$1 AND e.state='applied' AND e.operation_id COLLATE "C">$2
) pending ORDER BY operation_id COLLATE "C" LIMIT $3
"#, &[&actor, &after, &i64::from(limit)]).map_err(db)?.into_iter().map(|row| {
            Ok(PendingPublicationOperation {
                operation_id: row.get(0), payload: row.get(1),
                effect: serde_json::from_value(row.get::<_, Option<serde_json::Value>>(2)
                    .ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?,
                root: serde_json::from_value(row.get(3)).map_err(|_| FileError::StorageIntegrity)?,
                directory: row.get::<_, Option<serde_json::Value>>(4).map(record).transpose()?,
            })
        }).collect()
    }
    pub(crate) fn root_has_directory_publication(&self, root: &str, generation: u64, confirmed_only: bool) -> Result<bool, FileError> {
        let generation = i64::try_from(generation).map_err(|_| FileError::StorageIntegrity)?;
        crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::DirectorySources);
        Ok(self.client()?.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.entity_anchors WHERE root_id=$1 AND root_generation=$2 AND directory AND published AND state='active' AND (NOT $3 OR pending_catalog_actor IS NULL))", &[&root, &generation, &confirmed_only]).map_err(db)?.get(0))
    }
    /// One bounded key query per chunk, never one query per item or ancestor.
    pub(crate) fn directory_facts(&self, root: &str, generation: u64, keys: &[String])
        -> Result<BTreeMap<String, DirectoryPublication>, FileError> {
        let generation = i64::try_from(generation).map_err(|_| FileError::StorageIntegrity)?;
        let mut facts = BTreeMap::new();
        // Include the root directory's boundary even when the requested path is empty.
        let mut requested = keys.to_vec(); requested.push(String::new());
        let mut client = self.client()?;
        for keys in requested.chunks(512) {
            crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::DirectoryFacts);
            let keys = keys.to_vec();
            for row in client.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE root_id=$1 AND root_generation=$2 AND (physical_key=ANY($3) OR (''=ANY($3) AND location_json#>'{entry,path}'='[]'::jsonb)) AND directory AND state IN ('active','moving','quarantined')", &[&root, &generation, &keys]).map_err(db)? {
                let value = record(row.get(0))?;
                if facts.insert(value.physical_key.clone(), value).is_some() { return Err(FileError::StorageIntegrity); }
            }
        }
        Ok(facts)
    }
    pub(crate) fn directory_publication(&self, id: &str) -> Result<Option<DirectoryPublication>, FileError> {
        self.client()?.query_opt("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE anchor_id=$1", &[&id])
            .map_err(db)?.map(|row| record(row.get(0))).transpose()
    }
    /// Request-local metadata for several candidate roots, chunked by keys, not
    /// one database round trip per visible directory or ancestor.
    pub(crate) fn directory_facts_many(&self, requests: &[(String, u64, Vec<String>)])
        -> Result<BTreeMap<(String, u64), BTreeMap<String, DirectoryPublication>>, FileError> {
        let mut inputs = Vec::new();
        for (root, generation, keys) in requests {
            let generation = i64::try_from(*generation).map_err(|_| FileError::StorageIntegrity)?;
            inputs.extend(keys.iter().map(|key| (root.clone(), generation, key.clone())));
            inputs.push((root.clone(), generation, String::new()));
        }
        let mut facts: BTreeMap<(String, u64), BTreeMap<String, DirectoryPublication>> = BTreeMap::new();
        if inputs.is_empty() { return Ok(facts); }
        let mut client = self.client()?;
        for chunk in inputs.chunks(512) {
            crate::read_diagnostics::query(crate::read_diagnostics::ReadQuery::DirectoryFacts);
            let roots: Vec<_> = chunk.iter().map(|(root, _, _)| root.clone()).collect();
            let generations: Vec<_> = chunk.iter().map(|(_, generation, _)| *generation).collect();
            let keys: Vec<_> = chunk.iter().map(|(_, _, key)| key.clone()).collect();
            for row in client.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a JOIN unnest($1::text[],$2::bigint[],$3::text[]) q(root_id,root_generation,physical_key) ON a.root_id=q.root_id AND a.root_generation=q.root_generation AND (a.physical_key=q.physical_key OR (q.physical_key='' AND a.location_json#>'{entry,path}'='[]'::jsonb)) WHERE a.directory AND a.state IN ('active','moving','quarantined')", &[&roots, &generations, &keys]).map_err(db)? {
                let value = record(row.get(0))?;
                if facts.entry((value.root_id.clone(), value.root_generation)).or_default()
                    .insert(value.physical_key.clone(), value).is_some() { return Err(FileError::StorageIntegrity); }
            }
        }
        Ok(facts)
    }
    pub(crate) fn directory_projection(&self, pending: Option<(&str, &str)>) -> Result<Vec<DirectoryPublication>, FileError> {
        let (actor, operation) = pending.map_or((None, None), |(a, o)| (Some(a), Some(o)));
        self.client()?.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id) WHERE a.root_generation=r.security_generation AND a.directory AND a.published AND a.state='active' AND (a.pending_catalog_actor IS NULL OR (a.pending_catalog_actor=$1 AND a.pending_catalog_operation=$2)) ORDER BY a.anchor_id", &[&actor, &operation])
            .map_err(db)?.into_iter().map(|row| record(row.get(0))).collect()
    }
    pub(crate) fn directory_sharing_boundaries(&self) -> Result<Vec<DirectoryPublication>, FileError> {
        self.client()?.query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id) WHERE a.root_generation=r.security_generation AND a.directory AND (a.sharing_stopped OR (a.sharing_revision>1 AND a.pending_catalog_actor IS NOT NULL)) ORDER BY a.anchor_id", &[])
            .map_err(db)?.into_iter().map(|row| record(row.get(0))).collect()
    }
    pub(crate) fn register_directory(tx: &mut Transaction<'_>, publication: &DirectoryPublication) -> Result<(), FileError> {
        publication.validate()?;
        let generation = i64::try_from(publication.root_generation).map_err(|_| FileError::StorageIntegrity)?;
        let revision = i64::try_from(publication.location_revision).map_err(|_| FileError::StorageIntegrity)?;
        let epoch = i64::try_from(publication.publication_epoch).map_err(|_| FileError::StorageIntegrity)?;
        let sharing_revision = i64::try_from(publication.sharing_revision).map_err(|_| FileError::StorageIntegrity)?;
        let permission_version = i16::try_from(publication.permission_binding_version).map_err(|_| FileError::StorageIntegrity)?;
        let retired = publication.permission_retired_at.map(i64::try_from).transpose().map_err(|_| FileError::StorageIntegrity)?;
        if tx.execute("INSERT INTO yichen_local_files.entity_anchors(anchor_id,root_id,root_generation,physical_key,binding_json,directory,location_revision,location_json,state,published,publication_epoch,pending_catalog_actor,pending_catalog_operation,sharing_stopped,sharing_revision,permission_binding_version,permission_path_key,permission_retired_at) VALUES($1,$2,$3,$4,$5,true,$6,$7,'active',$11,$8,$9,$10,$12,$13,$14,$15,$16) ON CONFLICT DO NOTHING", &[&publication.anchor_id, &publication.root_id, &generation, &publication.physical_key, &publication.binding_json, &revision, &publication.location_json, &epoch, &publication.pending_catalog_actor, &publication.pending_catalog_operation, &publication.published, &publication.sharing_stopped, &sharing_revision, &permission_version, &publication.permission_path_key, &retired]).map_err(db)? != 1 {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
    pub(crate) fn acknowledge_directory_catalog(&self, publication: &DirectoryPublication, actor: &str, operation: &str) -> Result<(), FileError> {
        let generation = i64::try_from(publication.root_generation).map_err(|_| FileError::StorageIntegrity)?;
        let epoch = i64::try_from(publication.publication_epoch).map_err(|_| FileError::StorageIntegrity)?;
        let revision = i64::try_from(publication.location_revision).map_err(|_| FileError::StorageIntegrity)?;
        if self.client()?.execute("UPDATE yichen_local_files.entity_anchors a SET pending_catalog_actor=NULL,pending_catalog_operation=NULL WHERE anchor_id=$1 AND root_generation=$2 AND publication_epoch=$3 AND pending_catalog_actor=$4 AND pending_catalog_operation=$5 AND location_revision=$6 AND published AND state='active' AND EXISTS(SELECT 1 FROM yichen_local_files.roots r WHERE r.root_id=a.root_id AND r.security_generation=a.root_generation)", &[&publication.anchor_id, &generation, &epoch, &actor, &operation, &revision]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }
    pub(crate) fn set_sharing_boundary(tx: &mut Transaction<'_>, previous: Option<&DirectoryPublication>,
        next: &DirectoryPublication) -> Result<(), FileError> {
        next.validate()?;
        let Some(previous) = previous else { return Self::register_directory(tx, next); };
        let expected = serde_json::to_value(previous).map_err(|_| FileError::StorageIntegrity)?;
        let revision = i64::try_from(next.sharing_revision).map_err(|_| FileError::LimitExceeded)?;
        if tx.execute("UPDATE yichen_local_files.entity_anchors a SET sharing_stopped=$2,sharing_revision=$3,pending_catalog_actor=$4,pending_catalog_operation=$5 WHERE anchor_id=$1 AND to_jsonb(a)=$6",
            &[&next.anchor_id, &next.sharing_stopped, &revision, &next.pending_catalog_actor,
                &next.pending_catalog_operation, &expected]).map_err(db)? != 1 { return Err(FileError::Conflict); }
        Ok(())
    }
    pub(crate) fn publish_restored_directory(tx: &mut Transaction<'_>, previous: &DirectoryPublication,
        next: &DirectoryPublication) -> Result<(), FileError> {
        next.validate()?;
        if previous.published || previous.sharing_stopped || !previous.confirmed() || previous.state != "active"
            || previous.anchor_id != next.anchor_id || previous.root_id != next.root_id
            || previous.root_generation != next.root_generation || previous.physical_key != next.physical_key
            || previous.binding_json != next.binding_json || previous.location_revision != next.location_revision
            || previous.sharing_revision != next.sharing_revision || !next.published || next.sharing_stopped
            || previous.publication_epoch.checked_add(1) != Some(next.publication_epoch) {
            return Err(FileError::Conflict);
        }
        let epoch = i64::try_from(next.publication_epoch).map_err(|_| FileError::LimitExceeded)?;
        let expected = serde_json::to_value(previous).map_err(|_| FileError::StorageIntegrity)?;
        if tx.execute("UPDATE yichen_local_files.entity_anchors a SET published=true,publication_epoch=$2,location_json=$3,pending_catalog_actor=$4,pending_catalog_operation=$5 WHERE anchor_id=$1 AND to_jsonb(a)=$6",
            &[&next.anchor_id, &epoch, &next.location_json, &next.pending_catalog_actor, &next.pending_catalog_operation, &expected])
            .map_err(db)? != 1 { return Err(FileError::Conflict); }
        Ok(())
    }
    pub(crate) fn acknowledge_sharing_boundary(tx: &mut Transaction<'_>, expected: &DirectoryPublication,
        actor: &str, operation: &str) -> Result<(), FileError> {
        let value = serde_json::to_value(expected).map_err(|_| FileError::StorageIntegrity)?;
        if tx.execute("UPDATE yichen_local_files.entity_anchors a SET pending_catalog_actor=NULL,pending_catalog_operation=NULL WHERE anchor_id=$1 AND pending_catalog_actor=$2 AND pending_catalog_operation=$3 AND to_jsonb(a)=$4",
            &[&expected.anchor_id, &actor, &operation, &value]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        Ok(())
    }
    pub(crate) fn directory_target_page(&self, root_ids: &[String], anchor_ids: &[String], after: &str, limit: u16)
        -> Result<Vec<(String, RootBinding, Option<DirectoryPublication>)>, FileError> {
        let limit = i64::from(limit);
        self.client()?.query("SELECT * FROM (SELECT 'r:'||r.root_id AS key,r.binding_json AS root_json,NULL::jsonb AS publication_json FROM yichen_local_files.roots r WHERE r.root_id=ANY($1) AND 'r:'||r.root_id>$3 UNION ALL SELECT 'a:'||a.anchor_id,r.binding_json,to_jsonb(a) FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.roots r USING(root_id) WHERE a.anchor_id=ANY($2) AND a.root_generation=r.security_generation AND a.directory AND a.published AND a.state='active' AND a.pending_catalog_actor IS NULL AND 'a:'||a.anchor_id>$3) candidates ORDER BY key LIMIT $4", &[&root_ids, &anchor_ids, &after, &limit]).map_err(db)?.into_iter().map(|row| {
            let root = serde_json::from_value(row.get(1)).map_err(|_| FileError::StorageIntegrity)?;
            let publication = row.get::<_, Option<serde_json::Value>>(2).map(record).transpose()?;
            Ok((row.get(0), root, publication))
        }).collect()
    }
}
