-- Physical storage is independent of a memory's immutable identity and revision.
-- The logical payload is JSON UTF-8; bytea segments may cross a UTF-8 boundary.
ALTER TABLE yichen_xingshi.formal_memory_records
    ADD COLUMN payload_storage text NOT NULL DEFAULT 'inline',
    ADD COLUMN payload_manifest_json jsonb,
    ADD COLUMN payload_write_fields text[] NOT NULL DEFAULT ARRAY[]::text[];
ALTER TABLE yichen_xingshi.formal_memory_organizer_inputs
    ADD COLUMN payload_storage text NOT NULL DEFAULT 'inline',
    ADD COLUMN payload_manifest_json jsonb,
    ADD COLUMN payload_write_fields text[] NOT NULL DEFAULT ARRAY[]::text[];

CREATE TABLE yichen_xingshi.formal_memory_payload_segments (
    workspace_id text NOT NULL CHECK (octet_length(workspace_id) BETWEEN 1 AND 160),
    canonical_memory_id text NOT NULL CHECK (octet_length(canonical_memory_id) BETWEEN 1 AND 160),
    payload_kind text NOT NULL CHECK (payload_kind IN ('record', 'input', 'backup')),
    payload_revision bigint NOT NULL CHECK (payload_revision > 0),
    segment_index integer NOT NULL CHECK (segment_index >= 0),
    byte_offset bigint NOT NULL CHECK (byte_offset >= 0),
    payload bytea NOT NULL CHECK (octet_length(payload) BETWEEN 1 AND 65536),
    payload_sha256 text NOT NULL CHECK (payload_sha256 ~ '^[0-9a-f]{64}$'),
    -- Backup changes may outlive deletion of the current identity registry row.
    PRIMARY KEY (workspace_id, canonical_memory_id, payload_kind, payload_revision, segment_index)
);

CREATE FUNCTION yichen_xingshi.read_formal_memory_payload(
    workspace text, memory_id text, kind text, payload_revision bigint, manifest jsonb
) RETURNS jsonb LANGUAGE plpgsql STABLE AS $$
DECLARE
    assembled bytea := ''::bytea;
    piece record;
    next_index integer := 0;
    observed_bytes bigint := 0;
    expected_bytes bigint;
    expected_count integer;
    result jsonb;
BEGIN
    IF manifest IS NULL OR jsonb_typeof(manifest) <> 'object'
       OR manifest ->> 'schema_version' IS DISTINCT FROM '1'
       OR manifest ->> 'codec' IS DISTINCT FROM 'postgres-jsonb-text.utf8.v1'
       OR manifest ->> 'payload_kind' IS DISTINCT FROM kind
       OR manifest ->> 'canonical_memory_id' IS DISTINCT FROM memory_id
       OR manifest ->> 'payload_revision' IS DISTINCT FROM payload_revision::text
       OR NOT manifest ?& ARRAY['sha256', 'total_bytes', 'segment_count']
       OR manifest ->> 'sha256' IS NULL
       OR (manifest ->> 'sha256') !~ '^[0-9a-f]{64}$'
       OR manifest ->> 'total_bytes' IS NULL OR manifest ->> 'segment_count' IS NULL
       OR (manifest ->> 'total_bytes') !~ '^[0-9]+$'
       OR (manifest ->> 'segment_count') !~ '^[0-9]+$' THEN
        RAISE EXCEPTION 'formal memory payload manifest invalid' USING ERRCODE = 'XX001';
    END IF;
    expected_bytes := (manifest ->> 'total_bytes')::bigint;
    expected_count := (manifest ->> 'segment_count')::integer;
    IF expected_bytes NOT BETWEEN 1 AND 67108864
       OR expected_count <> ((expected_bytes + 65535) / 65536) THEN
        RAISE EXCEPTION 'formal memory payload manifest budget invalid' USING ERRCODE = 'XX001';
    END IF;
    FOR piece IN
        SELECT segment.segment_index, segment.byte_offset, segment.payload, segment.payload_sha256
        FROM yichen_xingshi.formal_memory_payload_segments AS segment
        WHERE segment.workspace_id = workspace AND segment.canonical_memory_id = memory_id
          AND segment.payload_kind = kind AND segment.payload_revision = read_formal_memory_payload.payload_revision
        ORDER BY segment.segment_index
    LOOP
        IF piece.segment_index <> next_index OR piece.byte_offset <> observed_bytes
           OR encode(sha256(piece.payload), 'hex') <> piece.payload_sha256
           OR observed_bytes + octet_length(piece.payload) > expected_bytes THEN
            RAISE EXCEPTION 'formal memory payload segment invalid' USING ERRCODE = 'XX001';
        END IF;
        observed_bytes := observed_bytes + octet_length(piece.payload);
        next_index := next_index + 1;
    END LOOP;
    SELECT string_agg(segment.payload, ''::bytea ORDER BY segment.segment_index) INTO assembled
    FROM yichen_xingshi.formal_memory_payload_segments AS segment
    WHERE segment.workspace_id = workspace AND segment.canonical_memory_id = memory_id
      AND segment.payload_kind = kind AND segment.payload_revision = read_formal_memory_payload.payload_revision;
    IF next_index <> expected_count OR observed_bytes <> expected_bytes OR assembled IS NULL
       OR encode(sha256(assembled), 'hex') <> manifest ->> 'sha256' THEN
        RAISE EXCEPTION 'formal memory payload incomplete' USING ERRCODE = 'XX001';
    END IF;
    BEGIN
        result := convert_from(assembled, 'UTF8')::jsonb;
    EXCEPTION WHEN OTHERS THEN
        RAISE EXCEPTION 'formal memory payload encoding invalid' USING ERRCODE = 'XX001';
    END;
    IF jsonb_typeof(result) <> 'object' THEN
        RAISE EXCEPTION 'formal memory payload shape invalid' USING ERRCODE = 'XX001';
    END IF;
    RETURN result;
END;
$$;

CREATE FUNCTION yichen_xingshi.write_formal_memory_payload(
    workspace text, memory_id text, kind text, payload_revision bigint, logical_payload jsonb
) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    encoded bytea := convert_to(logical_payload::text, 'UTF8');
    piece bytea;
    position integer := 0;
    next_index integer := 0;
BEGIN
    -- This is a derived envelope with multiple full-text projections. The
    -- ingress snapshot and each logical body remain independently 16 MiB.
    IF octet_length(encoded) NOT BETWEEN 1 AND 67108864 THEN
        RAISE EXCEPTION 'formal memory derived envelope budget exceeded' USING ERRCODE = '22001';
    END IF;
    IF kind <> 'backup' AND NOT EXISTS (
        SELECT 1 FROM yichen_xingshi.formal_memory_identity_registry AS identity
        WHERE identity.workspace_id = workspace AND identity.canonical_memory_id = memory_id
    ) THEN
        RAISE EXCEPTION 'formal memory payload identity missing' USING ERRCODE = 'XX001';
    END IF;
    DELETE FROM yichen_xingshi.formal_memory_payload_segments AS segment
    WHERE segment.workspace_id = workspace AND segment.canonical_memory_id = memory_id
      AND segment.payload_kind = kind AND segment.payload_revision = write_formal_memory_payload.payload_revision;
    WHILE position < octet_length(encoded) LOOP
        piece := substring(encoded FROM position + 1 FOR 65536);
        INSERT INTO yichen_xingshi.formal_memory_payload_segments
            (workspace_id, canonical_memory_id, payload_kind, payload_revision,
             segment_index, byte_offset, payload, payload_sha256)
        VALUES (workspace, memory_id, kind, payload_revision, next_index, position,
                piece, encode(sha256(piece), 'hex'));
        position := position + octet_length(piece);
        next_index := next_index + 1;
    END LOOP;
    RETURN jsonb_build_object('schema_version', 1, 'codec', 'postgres-jsonb-text.utf8.v1', 'payload_kind', kind,
        'canonical_memory_id', memory_id, 'payload_revision', payload_revision,
        'total_bytes', octet_length(encoded), 'segment_count', next_index,
        'sha256', encode(sha256(encoded), 'hex'));
END;
$$;

CREATE FUNCTION yichen_xingshi.formal_memory_record_logical(
    physical yichen_xingshi.formal_memory_records
) RETURNS yichen_xingshi.formal_memory_records LANGUAGE plpgsql STABLE AS $$
DECLARE
    logical_payload jsonb;
BEGIN
    IF physical.payload_storage = 'segmented' THEN
        logical_payload := yichen_xingshi.read_formal_memory_payload(physical.workspace_id,
            physical.canonical_memory_id, 'record', physical.revision, physical.payload_manifest_json);
        IF logical_payload - ARRAY['content', 'context_json', 'source_refs_json',
                'final_standard_information_json', 'path_json', 'source_identity_json',
                'body_parts_json', 'relations_json', 'status_report_json',
                'source_thread_id', 'source_run_id', 'source_event_id'] <> '{}'::jsonb
           OR NOT logical_payload ?& ARRAY['content', 'context_json', 'source_refs_json',
                'final_standard_information_json', 'path_json', 'source_identity_json',
                'body_parts_json', 'relations_json', 'status_report_json',
                'source_thread_id', 'source_run_id', 'source_event_id'] THEN
            RAISE EXCEPTION 'formal memory payload fields invalid' USING ERRCODE = 'XX001';
        END IF;
        physical := jsonb_populate_record(physical, logical_payload);
    ELSIF physical.payload_storage <> 'inline' OR physical.payload_manifest_json IS NOT NULL THEN
        RAISE EXCEPTION 'formal memory storage form invalid' USING ERRCODE = 'XX001';
    END IF;
    -- Empty physical placeholders are never an inline complete memory.
    IF physical.content = '' OR physical.final_standard_information_json = '{}'::jsonb
       OR jsonb_typeof(physical.body_parts_json) <> 'array'
       OR jsonb_array_length(physical.body_parts_json) = 0 THEN
        RAISE EXCEPTION 'formal memory logical content invalid' USING ERRCODE = 'XX001';
    END IF;
    RETURN physical;
END;
$$;

CREATE FUNCTION yichen_xingshi.formal_memory_input_logical(
    physical yichen_xingshi.formal_memory_organizer_inputs
) RETURNS yichen_xingshi.formal_memory_organizer_inputs LANGUAGE plpgsql STABLE AS $$
DECLARE
    logical_payload jsonb;
BEGIN
    IF physical.payload_storage = 'segmented' THEN
        logical_payload := yichen_xingshi.read_formal_memory_payload(physical.workspace_id,
            physical.canonical_memory_id, 'input', physical.input_revision, physical.payload_manifest_json);
        IF logical_payload - ARRAY['organizer_input_json'] <> '{}'::jsonb
           OR NOT logical_payload ? 'organizer_input_json' THEN
            RAISE EXCEPTION 'formal memory input fields invalid' USING ERRCODE = 'XX001';
        END IF;
        physical := jsonb_populate_record(physical, logical_payload);
    ELSIF physical.payload_storage <> 'inline' OR physical.payload_manifest_json IS NOT NULL THEN
        RAISE EXCEPTION 'formal memory input storage form invalid' USING ERRCODE = 'XX001';
    END IF;
    IF physical.organizer_input_json ->> 'canonical_memory_id' IS DISTINCT FROM physical.canonical_memory_id
       OR physical.organizer_input_json ->> 'input_revision' IS DISTINCT FROM physical.input_revision::text
       OR jsonb_typeof(physical.organizer_input_json #> '{zones,body_parts}') IS DISTINCT FROM 'array'
       OR jsonb_array_length(physical.organizer_input_json #> '{zones,body_parts}') = 0 THEN
        RAISE EXCEPTION 'formal memory input logical content invalid' USING ERRCODE = 'XX001';
    END IF;
    RETURN physical;
END;
$$;

CREATE VIEW yichen_xingshi.formal_memory_records_logical AS
    SELECT physical.workspace_id, physical.experienced_at_unix_ms, physical.memory_id,
        physical.memory_channel_scope_id, physical.memory_kind, logical.content,
        logical.context_json, logical.source_refs_json, physical.importance, physical.is_core,
        logical.source_thread_id, logical.source_run_id, logical.source_event_id,
        physical.write_lease_id, physical.revision, physical.created_at_unix_ms, physical.updated_at_unix_ms,
        physical.origin_m01_seq, physical.origin_m01_information_id, physical.origin_m01_final_hash,
        physical.origin_m01_journal_content_hash, logical.final_standard_information_json,
        physical.canonical_memory_id, physical.zone_schema_version, logical.path_json, physical.memory_type,
        logical.source_identity_json, logical.body_parts_json, logical.relations_json,
        physical.memory_status, logical.status_report_json, physical.history_generation,
        physical.payload_storage, physical.payload_manifest_json, physical.payload_write_fields
    FROM yichen_xingshi.formal_memory_records AS physical
    CROSS JOIN LATERAL yichen_xingshi.formal_memory_record_logical(physical) AS logical;
CREATE VIEW yichen_xingshi.formal_memory_organizer_inputs_logical AS
    SELECT physical.workspace_id, physical.canonical_memory_id, physical.input_revision,
        physical.organizer_input_seq, physical.origin_kind, physical.origin_m01_seq,
        physical.memory_revision, physical.organizer_input_sha256, logical.organizer_input_json,
        physical.created_at_unix_ms, physical.payload_storage, physical.payload_manifest_json,
        physical.payload_write_fields
    FROM yichen_xingshi.formal_memory_organizer_inputs AS physical
    CROSS JOIN LATERAL yichen_xingshi.formal_memory_input_logical(physical) AS logical;

CREATE FUNCTION yichen_xingshi.assert_current_formal_memory_payload(workspace text, memory_id text)
RETURNS boolean LANGUAGE plpgsql STABLE AS $$
DECLARE
    verified_bytes bigint;
BEGIN
    SELECT octet_length(memory.content) + octet_length(input.organizer_input_json::text)
    INTO STRICT verified_bytes
    FROM yichen_xingshi.formal_memory_records_logical AS memory
    JOIN yichen_xingshi.formal_memory_revisions AS revision
      ON revision.workspace_id = memory.workspace_id
     AND revision.canonical_memory_id = memory.canonical_memory_id AND revision.revision = memory.revision
    JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
      ON input.workspace_id = revision.workspace_id AND input.canonical_memory_id = revision.canonical_memory_id
     AND input.input_revision = revision.organizer_input_revision
     AND input.organizer_input_sha256 = revision.organizer_input_sha256
    WHERE memory.workspace_id = workspace
      AND memory.canonical_memory_id = assert_current_formal_memory_payload.memory_id;
    RETURN verified_bytes > 0;
EXCEPTION WHEN NO_DATA_FOUND OR TOO_MANY_ROWS THEN
    RAISE EXCEPTION 'formal memory payload closure missing' USING ERRCODE = 'XX001';
END;
$$;

CREATE FUNCTION yichen_xingshi.store_formal_memory_record_payload() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    original yichen_xingshi.formal_memory_records;
    logical_payload jsonb;
    field text;
    payload_fields constant text[] := ARRAY['content', 'context_json', 'source_refs_json',
        'final_standard_information_json', 'path_json', 'source_identity_json',
        'body_parts_json', 'relations_json', 'status_report_json',
        'source_thread_id', 'source_run_id', 'source_event_id'];
BEGIN
    IF NEW.payload_write_fields IS NULL OR array_position(NEW.payload_write_fields, NULL) IS NOT NULL
       OR NOT NEW.payload_write_fields <@ payload_fields THEN
        RAISE EXCEPTION 'formal memory logical write intent invalid' USING ERRCODE = '22023';
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.payload_storage = 'segmented' THEN
        logical_payload := to_jsonb(NEW);
        -- A full verified restore can replace corrupt old segments. Partial
        -- writes preserve old logical fields, never guess intent from preview.
        IF NOT payload_fields <@ NEW.payload_write_fields THEN
            original := yichen_xingshi.formal_memory_record_logical(OLD);
        END IF;
        FOREACH field IN ARRAY payload_fields LOOP
            IF NOT field = ANY(NEW.payload_write_fields) THEN
                IF to_jsonb(NEW) -> field IS DISTINCT FROM to_jsonb(OLD) -> field THEN
                    RAISE EXCEPTION 'formal memory logical write intent required' USING ERRCODE = '22023';
                END IF;
                logical_payload := jsonb_set(logical_payload, ARRAY[field], to_jsonb(original) -> field);
            END IF;
        END LOOP;
        NEW := jsonb_populate_record(NEW, logical_payload);
    ELSIF NEW.payload_storage = 'segmented' THEN
        -- Restore accepts only verified, normalized inline logical backup rows.
        RAISE EXCEPTION 'physical memory manifest cannot be imported as inline' USING ERRCODE = 'XX001';
    END IF;
    IF octet_length(NEW.content) NOT BETWEEN 1 AND 16777216
       OR octet_length(NEW.final_standard_information_json::text) > 33554432
       OR NEW.final_standard_information_json = '{}'::jsonb THEN
        RAISE EXCEPTION 'formal memory logical budget or content invalid' USING ERRCODE = '22001';
    END IF;
    NEW.payload_storage := 'inline';
    NEW.payload_manifest_json := NULL;
    NEW.payload_write_fields := ARRAY[]::text[];
    logical_payload := jsonb_build_object('content', NEW.content, 'context_json', NEW.context_json,
        'source_refs_json', NEW.source_refs_json, 'final_standard_information_json', NEW.final_standard_information_json,
        'path_json', NEW.path_json, 'source_identity_json', NEW.source_identity_json,
        'body_parts_json', NEW.body_parts_json, 'relations_json', NEW.relations_json,
        'status_report_json', NEW.status_report_json, 'source_thread_id', NEW.source_thread_id,
        'source_run_id', NEW.source_run_id, 'source_event_id', NEW.source_event_id);
    IF octet_length(row_to_json(NEW)::text) > 262144 OR char_length(NEW.content) > 65536 THEN
        NEW.payload_manifest_json := yichen_xingshi.write_formal_memory_payload(NEW.workspace_id,
            NEW.canonical_memory_id, 'record', NEW.revision, logical_payload);
        NEW.payload_storage := 'segmented';
        NEW.content := left(NEW.content, 512);
        NEW.context_json := '{}'::jsonb;
        NEW.source_refs_json := '[]'::jsonb;
        NEW.final_standard_information_json := '{}'::jsonb;
        NEW.path_json := '{}'::jsonb;
        NEW.source_identity_json := '{}'::jsonb;
        NEW.body_parts_json := '[{}]'::jsonb;
        NEW.relations_json := '[]'::jsonb;
        -- Retain small searchable IDs, but the manifest owns their full values.
        IF octet_length(NEW.source_thread_id) > 1024 THEN NEW.source_thread_id := NULL; END IF;
        IF octet_length(NEW.source_run_id) > 1024 THEN NEW.source_run_id := NULL; END IF;
        IF octet_length(NEW.source_event_id) > 1024 THEN NEW.source_event_id := NULL; END IF;
        IF NEW.status_report_json IS NOT NULL THEN NEW.status_report_json := '{}'::jsonb; END IF;
    END IF;
    IF octet_length(row_to_json(NEW)::text) > 262144 THEN
        RAISE EXCEPTION 'formal memory physical record budget exceeded' USING ERRCODE = '22001';
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION yichen_xingshi.store_formal_memory_input_payload() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.payload_write_fields IS NULL OR array_position(NEW.payload_write_fields, NULL) IS NOT NULL
       OR NOT NEW.payload_write_fields <@ ARRAY['organizer_input_json']::text[] THEN
        RAISE EXCEPTION 'formal memory input logical write intent invalid' USING ERRCODE = '22023';
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.payload_storage = 'segmented' THEN
        IF NOT 'organizer_input_json' = ANY(NEW.payload_write_fields) THEN
            IF NEW.organizer_input_json IS DISTINCT FROM OLD.organizer_input_json THEN
                RAISE EXCEPTION 'formal memory input logical write intent required' USING ERRCODE = '22023';
            END IF;
            NEW.organizer_input_json := (yichen_xingshi.formal_memory_input_logical(OLD)).organizer_input_json;
        END IF;
    ELSIF NEW.payload_storage = 'segmented' THEN
        RAISE EXCEPTION 'physical input manifest cannot be imported as inline' USING ERRCODE = 'XX001';
    END IF;
    NEW.payload_storage := 'inline';
    NEW.payload_manifest_json := NULL;
    NEW.payload_write_fields := ARRAY[]::text[];
    IF octet_length(row_to_json(NEW)::text) > 262144 THEN
        NEW.payload_manifest_json := yichen_xingshi.write_formal_memory_payload(NEW.workspace_id,
            NEW.canonical_memory_id, 'input', NEW.input_revision,
            jsonb_build_object('organizer_input_json', NEW.organizer_input_json));
        NEW.payload_storage := 'segmented';
        NEW.organizer_input_json := '{}'::jsonb;
    END IF;
    IF octet_length(row_to_json(NEW)::text) > 262144 THEN
        RAISE EXCEPTION 'formal memory input physical record budget exceeded' USING ERRCODE = '22001';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER xingshi_store_memory_payload BEFORE INSERT OR UPDATE
ON yichen_xingshi.formal_memory_records FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi.store_formal_memory_record_payload();
CREATE TRIGGER xingshi_store_memory_input_payload BEFORE INSERT OR UPDATE
ON yichen_xingshi.formal_memory_organizer_inputs FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi.store_formal_memory_input_payload();

CREATE FUNCTION yichen_xingshi.cleanup_formal_memory_payload() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    kind text := CASE WHEN TG_TABLE_NAME = 'formal_memory_organizer_inputs' THEN 'input' ELSE 'record' END;
    old_revision bigint := CASE WHEN kind = 'input' THEN (to_jsonb(OLD) ->> 'input_revision')::bigint ELSE (to_jsonb(OLD) ->> 'revision')::bigint END;
BEGIN
    IF TG_OP = 'DELETE' OR old_revision IS DISTINCT FROM
       (CASE WHEN kind = 'input' THEN (to_jsonb(NEW) ->> 'input_revision')::bigint ELSE (to_jsonb(NEW) ->> 'revision')::bigint END)
       OR NEW.payload_storage = 'inline' THEN
        DELETE FROM yichen_xingshi.formal_memory_payload_segments
        WHERE workspace_id = OLD.workspace_id AND canonical_memory_id = OLD.canonical_memory_id
          AND payload_kind = kind AND payload_revision = old_revision;
    END IF;
    RETURN COALESCE(NEW, OLD);
END;
$$;
-- Run after the backup trigger: DELETE needs the still-complete old payload.
CREATE TRIGGER xingshi_z_cleanup_memory_payload AFTER UPDATE OR DELETE
ON yichen_xingshi.formal_memory_records FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi.cleanup_formal_memory_payload();
CREATE TRIGGER xingshi_z_cleanup_memory_input_payload AFTER UPDATE OR DELETE
ON yichen_xingshi.formal_memory_organizer_inputs FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi.cleanup_formal_memory_payload();

CREATE FUNCTION yichen_xingshi.backup_change_row_logical(physical yichen_xingshi.backup_change_ledger)
RETURNS jsonb LANGUAGE plpgsql STABLE AS $$
BEGIN
    IF physical.row_json ->> 'schema_name' = 'xingshi.backup_change_payload.v1' THEN
        RETURN yichen_xingshi.read_formal_memory_payload(physical.workspace_id,
            physical.row_json ->> 'canonical_memory_id', 'backup', physical.change_seq,
            physical.row_json -> 'payload_manifest_json');
    END IF;
    RETURN physical.row_json;
END;
$$;

CREATE FUNCTION yichen_xingshi.store_formal_memory_backup_change_payload() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    manifest jsonb;
    memory_id text;
BEGIN
    IF NEW.table_name NOT IN ('formal_memory_records', 'formal_memory_organizer_inputs') THEN RETURN NEW; END IF;
    IF NEW.row_json ->> 'schema_name' = 'xingshi.backup_change_payload.v1' THEN
        RAISE EXCEPTION 'physical backup payload cannot be imported' USING ERRCODE = 'XX001';
    END IF;
    IF octet_length(row_to_json(NEW)::text) > 262144 THEN
        memory_id := NEW.row_json ->> 'canonical_memory_id';
        manifest := yichen_xingshi.write_formal_memory_payload(NEW.workspace_id,
            memory_id, 'backup', NEW.change_seq, NEW.row_json);
        NEW.row_json := jsonb_build_object('schema_name', 'xingshi.backup_change_payload.v1',
            'canonical_memory_id', memory_id, 'payload_manifest_json', manifest);
    END IF;
    IF octet_length(row_to_json(NEW)::text) > 262144 THEN
        RAISE EXCEPTION 'formal memory backup physical budget exceeded' USING ERRCODE = '22001';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER xingshi_store_memory_backup_payload BEFORE INSERT OR UPDATE
ON yichen_xingshi.backup_change_ledger FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi.store_formal_memory_backup_change_payload();
CREATE FUNCTION yichen_xingshi.cleanup_formal_memory_backup_payload() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.row_json ->> 'schema_name' = 'xingshi.backup_change_payload.v1' THEN
        DELETE FROM yichen_xingshi.formal_memory_payload_segments
        WHERE workspace_id = OLD.workspace_id
          AND canonical_memory_id = OLD.row_json ->> 'canonical_memory_id'
          AND payload_kind = 'backup' AND payload_revision = OLD.change_seq;
    END IF;
    RETURN OLD;
END;
$$;
CREATE TRIGGER xingshi_cleanup_memory_backup_payload AFTER DELETE
ON yichen_xingshi.backup_change_ledger FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi.cleanup_formal_memory_backup_payload();

-- The backup ledger contains logical rows, not physical placeholders. Segments
-- are regenerated transactionally on restore, so they are not a second source.
CREATE OR REPLACE FUNCTION yichen_xingshi.record_backup_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    payload jsonb;
    workspace text;
    stable_key text;
    logical_table text;
BEGIN
    IF TG_OP = 'DELETE' THEN payload := to_jsonb(OLD); ELSE payload := to_jsonb(NEW); END IF;
    workspace := payload ->> 'workspace_id';
    IF workspace IS NULL OR workspace = '' THEN RETURN COALESCE(NEW, OLD); END IF;
    logical_table := CASE WHEN TG_TABLE_NAME LIKE 'formal_memory_records_%'
        THEN 'formal_memory_records' ELSE TG_TABLE_NAME END;
    IF logical_table = 'formal_memory_records' THEN
        payload := to_jsonb(yichen_xingshi.formal_memory_record_logical(
            jsonb_populate_record(NULL::yichen_xingshi.formal_memory_records, payload)));
        payload := payload || jsonb_build_object('payload_storage', 'inline', 'payload_manifest_json', NULL);
    ELSIF logical_table = 'formal_memory_organizer_inputs' THEN
        payload := to_jsonb(yichen_xingshi.formal_memory_input_logical(
            jsonb_populate_record(NULL::yichen_xingshi.formal_memory_organizer_inputs, payload)));
        payload := payload || jsonb_build_object('payload_storage', 'inline', 'payload_manifest_json', NULL);
    END IF;
    stable_key := CASE logical_table
        WHEN 'formal_memory_records' THEN jsonb_build_array(payload ->> 'experienced_at_unix_ms', payload ->> 'memory_id')::text
        WHEN 'formal_memory_organizer_inputs' THEN jsonb_build_array(payload ->> 'canonical_memory_id', payload ->> 'input_revision')::text
        WHEN 'formal_memory_revisions' THEN jsonb_build_array(payload ->> 'canonical_memory_id', payload ->> 'revision')::text
        WHEN 'organizer_plan_run_bindings' THEN jsonb_build_array(payload ->> 'plan_id', payload ->> 'claim_lease_id')::text
        WHEN 'formal_steps' THEN jsonb_build_array(payload ->> 'run_id', payload ->> 'step_id')::text
        WHEN 'formal_barriers' THEN jsonb_build_array(payload ->> 'run_id', payload ->> 'barrier_id')::text
        WHEN 'formal_run_input_manifest_members' THEN jsonb_build_array(payload ->> 'run_id', payload ->> 'organizer_input_seq')::text
        WHEN 'formal_run_input_consumptions' THEN jsonb_build_array(payload ->> 'period_kind', payload ->> 'organizer_input_seq')::text
        WHEN 'social_organization_memberships' THEN jsonb_build_array(payload ->> 'organization_id', payload ->> 'person_record_id')::text
        ELSE COALESCE(payload ->> 'memory_id', payload ->> 'canonical_memory_id', payload ->> 'information_id',
            payload ->> 'alias_id', payload ->> 'run_id', payload ->> 'binding_id', payload ->> 'commit_id',
            payload ->> 'knowledge_id', payload ->> 'organization_id', payload ->> 'person_id', payload ->> 'log_id',
            payload ->> 'plan_id', payload ->> 'receipt_id', payload ->> 'mutation_id', payload ->> 'record_id',
            payload ->> 'cognition_id', payload ->> 'revision_id', payload ->> 'journal_id',
            payload ->> 'workspace_local_date', payload ->> 'workspace_id')
    END;
    IF stable_key IS NULL OR stable_key = '' THEN RAISE EXCEPTION 'backup change lacks stable key'; END IF;
    IF logical_table IN ('formal_memory_records', 'formal_memory_organizer_inputs',
                        'formal_memory_revisions', 'formal_memory_source_receipts') THEN
        DELETE FROM yichen_xingshi.backup_change_ledger AS ledger
        WHERE ledger.workspace_id = workspace AND ledger.table_name = logical_table AND ledger.row_key = stable_key
          AND ledger.change_seq > COALESCE((SELECT cursor.last_change_seq
              FROM yichen_xingshi.incremental_backup_cursors AS cursor WHERE cursor.workspace_id = workspace), 0);
    END IF;
    INSERT INTO yichen_xingshi.backup_change_ledger
        (workspace_id, table_name, operation, row_key, row_json, changed_at_unix_ms)
    VALUES (workspace, logical_table, lower(TG_OP), stable_key, payload,
            floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint);
    RETURN COALESCE(NEW, OLD);
END;
$$;

-- Re-encode existing inline rows without changing their logical revision or
-- the owner's history-maintenance fence. No old migration checksum changes.
ALTER TABLE yichen_xingshi.formal_memory_records DISABLE TRIGGER formal_memory_history_maintenance_revision;
UPDATE yichen_xingshi.formal_memory_records SET content = content
WHERE octet_length(row_to_json(formal_memory_records)::text) > 262144;
ALTER TABLE yichen_xingshi.formal_memory_records ENABLE TRIGGER formal_memory_history_maintenance_revision;
UPDATE yichen_xingshi.formal_memory_organizer_inputs SET organizer_input_json = organizer_input_json
WHERE octet_length(row_to_json(formal_memory_organizer_inputs)::text) > 262144;
UPDATE yichen_xingshi.backup_change_ledger SET row_json = row_json
WHERE table_name IN ('formal_memory_records', 'formal_memory_organizer_inputs')
  AND octet_length(row_to_json(backup_change_ledger)::text) > 262144;

ALTER TABLE yichen_xingshi.formal_memory_records
    ADD CONSTRAINT formal_memory_records_payload_storage_check CHECK (
        payload_write_fields = ARRAY[]::text[] AND (
        (payload_storage = 'inline' AND payload_manifest_json IS NULL)
        OR (payload_storage = 'segmented' AND jsonb_typeof(payload_manifest_json) = 'object')));
ALTER TABLE yichen_xingshi.formal_memory_organizer_inputs
    ADD CONSTRAINT formal_memory_inputs_payload_storage_check CHECK (
        payload_write_fields = ARRAY[]::text[] AND (
        (payload_storage = 'inline' AND payload_manifest_json IS NULL)
        OR (payload_storage = 'segmented' AND jsonb_typeof(payload_manifest_json) = 'object')));
