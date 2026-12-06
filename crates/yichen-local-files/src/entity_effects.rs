//! The file owner owns logical locations and finite effect phases. Nothing here
//! creates a second transfer scheduler or grants access to internal work storage.

pub(crate) const SQL: &str = r#"
CREATE TABLE yichen_local_files.shared_source_binding (
 singleton boolean PRIMARY KEY CHECK(singleton), workspace_id text NULL,
 version bigint NOT NULL CHECK(version>=0),
 CHECK((workspace_id IS NULL AND version=0) OR (workspace_id IS NOT NULL AND version>0))
);
CREATE TABLE yichen_local_files.staging_chunks (
 staging_id text NOT NULL REFERENCES yichen_local_files.staging(staging_id),
 chunk_offset bigint NOT NULL CHECK(chunk_offset>=0), chunk_length integer NOT NULL CHECK(chunk_length>0),
 sha256 text NOT NULL CHECK(sha256 ~ '^[0-9a-f]{64}$'),
 descriptor_digest text NOT NULL CHECK(descriptor_digest ~ '^[0-9a-f]{64}$'),
 PRIMARY KEY(staging_id,chunk_offset)
);
CREATE TABLE yichen_local_files.entity_anchors (
 anchor_id text PRIMARY KEY, root_id text NOT NULL REFERENCES yichen_local_files.roots(root_id),
 root_generation bigint NOT NULL CHECK(root_generation>0), physical_key text NOT NULL,
 binding_json jsonb NOT NULL, directory boolean NOT NULL,
 location_revision bigint NOT NULL CHECK(location_revision>0), location_json jsonb NOT NULL,
 state text NOT NULL CHECK(state IN ('active','moving','quarantined','recycled','orphaned'))
);
CREATE UNIQUE INDEX entity_current_physical ON yichen_local_files.entity_anchors(root_id,root_generation,physical_key)
 WHERE state IN ('active','moving','quarantined');
CREATE TABLE yichen_local_files.directory_effects (
 actor_binding text NOT NULL, operation_id text NOT NULL, manifest_digest text NOT NULL,
 manifest_json jsonb NOT NULL, phase text NOT NULL
 CHECK(phase IN ('planning','ready','committing','partial','applied','reconcile_required')),
 PRIMARY KEY(actor_binding,operation_id),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.effects(actor_binding,operation_id)
);
CREATE TABLE yichen_local_files.directory_effect_items (
 actor_binding text NOT NULL, operation_id text NOT NULL, ordinal integer NOT NULL CHECK(ordinal>=0),
 item_json jsonb NOT NULL, phase text NOT NULL
 CHECK(phase IN ('planned','copy_verified','destination_started','destination_applied','source_started','source_recycled','refused','reconcile_required')),
 phase_operation_id text NOT NULL, accepted_sequence bigint NULL REFERENCES yichen_local_files.effect_queue(sequence),
 evidence_json jsonb NULL,
 PRIMARY KEY(actor_binding,operation_id,ordinal), UNIQUE(actor_binding,phase_operation_id),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.directory_effects(actor_binding,operation_id)
);
CREATE TABLE yichen_local_files.overwrite_effects (
 actor_binding text NOT NULL, operation_id text NOT NULL,
 target_anchor text NOT NULL REFERENCES yichen_local_files.entity_anchors(anchor_id),
 backup_json jsonb NOT NULL, phase text NOT NULL
 CHECK(phase IN ('backup_verified','write_started','restore_started','restored','applied','reconcile_required')),
 evidence_json jsonb NOT NULL,
 PRIMARY KEY(actor_binding,operation_id),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.effects(actor_binding,operation_id)
);
CREATE TABLE yichen_local_files.entity_quarantines (
 anchor_id text NOT NULL REFERENCES yichen_local_files.entity_anchors(anchor_id),
 actor_binding text NOT NULL, operation_id text NOT NULL, evidence_json jsonb NOT NULL,
 PRIMARY KEY(anchor_id,actor_binding,operation_id),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.effects(actor_binding,operation_id)
);
CREATE TABLE yichen_local_files.location_reservations (
 parent_anchor text NOT NULL REFERENCES yichen_local_files.entity_anchors(anchor_id),
 name_key text NOT NULL, actor_binding text NOT NULL, operation_id text NOT NULL,
 evidence_json jsonb NOT NULL, PRIMARY KEY(parent_anchor,name_key),
 FOREIGN KEY(actor_binding,operation_id) REFERENCES yichen_local_files.effects(actor_binding,operation_id)
);
"#;

// Index the Windows identity of an effect item, independent of its recorded
// root, actor or birth. Unknown identity shapes use the NULL lookup; matching
// or unkeyable rows are still decoded by the authoritative Rust proof parser.
pub(crate) const RECYCLE_EXCLUSION_LOOKUP_SQL: &str = r#"
CREATE FUNCTION yichen_local_files.recycle_exclusion_identity(item jsonb)
 RETURNS jsonb LANGUAGE SQL IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE
   WHEN jsonb_typeof(k) IS DISTINCT FROM 'object'
     OR jsonb_typeof(k->'volume') IS DISTINCT FROM 'number'
     OR k->>'volume' !~ '^[1-9][0-9]{0,19}$'
     OR k->'volume' > '18446744073709551615'::jsonb THEN NULL
   WHEN k ? 'file_id' AND NOT (k ? 'file_index') AND jsonb_typeof(k->'file_id')='array' THEN
     CASE WHEN jsonb_array_length(k->'file_id')=16
       AND k->'file_id' <> '[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]'::jsonb
       AND NOT EXISTS (
         SELECT 1 FROM jsonb_array_elements(k->'file_id') AS b(value)
         WHERE jsonb_typeof(b.value)<>'number' OR b.value#>>'{}' !~ '^[0-9]{1,3}$'
           OR b.value > '255'::jsonb
       )
     THEN jsonb_build_object('volume',k->'volume','file_id',k->'file_id') END
   WHEN k->>'scheme'='windows_file_index_64' AND NOT (k ? 'file_id')
     AND jsonb_typeof(k->'file_index')='number' AND k->>'file_index' ~ '^[1-9][0-9]{0,19}$'
     AND k->'file_index' <= '18446744073709551615'::jsonb AND k->'volume' <= '4294967295'::jsonb
     THEN jsonb_build_object('scheme',k->'scheme','volume',k->'volume','file_index',k->'file_index')
 END
 FROM (SELECT item#>'{binding_json,identity}' AS k) AS key_source;
 $$;

CREATE INDEX directory_effect_recycle_exclusion_identity
 ON yichen_local_files.directory_effect_items (yichen_local_files.recycle_exclusion_identity(item_json))
 WHERE phase IN ('source_started','source_recycled');
"#;
