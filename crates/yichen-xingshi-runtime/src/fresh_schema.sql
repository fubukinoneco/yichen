-- Single fresh schema for the current Xingshi formal runtime.
CREATE SCHEMA IF NOT EXISTS yichen_xingshi;

CREATE TABLE yichen_xingshi.backup_change_ledger (
    change_seq bigint GENERATED ALWAYS AS IDENTITY NOT NULL,
    workspace_id text NOT NULL,
    table_name text NOT NULL,
    operation text NOT NULL,
    row_key text NOT NULL,
    row_json jsonb NOT NULL,
    changed_at_unix_ms bigint NOT NULL,
    CONSTRAINT backup_change_ledger_pkey PRIMARY KEY (change_seq),
    CONSTRAINT backup_change_ledger_changed_at_unix_ms_check CHECK (changed_at_unix_ms > 0),
    CONSTRAINT backup_change_ledger_operation_check CHECK (operation = ANY (ARRAY['insert'::text, 'update'::text, 'delete'::text])),
    CONSTRAINT backup_change_ledger_row_json_check CHECK (jsonb_typeof(row_json) = 'object'::text),
    CONSTRAINT backup_change_ledger_row_key_check CHECK (char_length(row_key) >= 1 AND char_length(row_key) <= 4096),
    CONSTRAINT backup_change_ledger_table_name_check CHECK (char_length(table_name) >= 1 AND char_length(table_name) <= 160)
);

CREATE TABLE yichen_xingshi.business_mutation_receipts (
    workspace_id text NOT NULL,
    mutation_id text NOT NULL,
    request_sha256 text NOT NULL,
    dataset text NOT NULL,
    action text NOT NULL,
    record_id text NOT NULL,
    disposition text NOT NULL,
    before_revision bigint,
    result_revision bigint,
    request_json jsonb NOT NULL,
    before_row_json jsonb,
    result_json jsonb NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT business_mutation_receipts_pkey PRIMARY KEY (workspace_id, mutation_id),
    CONSTRAINT business_mutation_receipts_action_check CHECK (action = ANY (ARRAY['create'::text, 'update'::text, 'delete'::text, 'retire'::text, 'membership_attach'::text, 'membership_update'::text, 'membership_detach'::text])),
    CONSTRAINT business_mutation_receipts_before_revision_check CHECK (before_revision IS NULL OR before_revision > 0),
    CONSTRAINT business_mutation_receipts_before_row_json_check CHECK (before_row_json IS NULL OR jsonb_typeof(before_row_json) = 'object'::text),
    CONSTRAINT business_mutation_receipts_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT business_mutation_receipts_dataset_check CHECK (dataset = ANY (ARRAY['event_records'::text, 'cognition_records'::text, 'temporary_knowledge'::text, 'relationship_records'::text, 'social_organizations'::text, 'weekly_journals'::text, 'monthly_journals'::text, 'yearly_journals'::text])),
    CONSTRAINT business_mutation_receipts_disposition_check CHECK (disposition = ANY (ARRAY['created'::text, 'updated'::text, 'deleted'::text, 'retired'::text, 'membership_attached'::text, 'membership_updated'::text, 'membership_detached'::text])),
    CONSTRAINT business_mutation_receipts_mutation_id_check CHECK (char_length(mutation_id) >= 1 AND char_length(mutation_id) <= 160),
    CONSTRAINT business_mutation_receipts_record_id_check CHECK (char_length(record_id) >= 1 AND char_length(record_id) <= 160),
    CONSTRAINT business_mutation_receipts_request_json_check CHECK (jsonb_typeof(request_json) = 'object'::text),
    CONSTRAINT business_mutation_receipts_request_sha256_check CHECK (request_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT business_mutation_receipts_result_json_check CHECK (jsonb_typeof(result_json) = 'object'::text),
    CONSTRAINT business_mutation_receipts_result_revision_check CHECK (result_revision IS NULL OR result_revision > 0),
    CONSTRAINT business_mutation_receipts_workspace_id_check CHECK (char_length(workspace_id) >= 1 AND char_length(workspace_id) <= 160)
);

CREATE TABLE yichen_xingshi.cognition_records (
    workspace_id text NOT NULL,
    cognition_id text NOT NULL,
    content text NOT NULL,
    notes text,
    score smallint,
    tags_json jsonb,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    source_refs_json jsonb NOT NULL,
    classification_basis text,
    short_summary text,
    domain text,
    action_hint text,
    CONSTRAINT cognition_records_pkey PRIMARY KEY (workspace_id, cognition_id),
    CONSTRAINT cognition_records_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT cognition_records_content_check CHECK (btrim(content) <> '' AND char_length(content) <= 65536),
    CONSTRAINT cognition_records_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT cognition_records_optional_text_check CHECK ((notes IS NULL OR btrim(notes) <> '') AND (classification_basis IS NULL OR btrim(classification_basis) <> '') AND (short_summary IS NULL OR btrim(short_summary) <> '') AND (domain IS NULL OR btrim(domain) <> '') AND (action_hint IS NULL OR btrim(action_hint) <> '')),
    CONSTRAINT cognition_records_revision_check CHECK (revision > 0),
    CONSTRAINT cognition_records_score_check CHECK (score >= 1 AND score <= 100),
    CONSTRAINT cognition_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT cognition_records_tags_json_check CHECK (tags_json IS NULL OR jsonb_typeof(tags_json) = 'array'::text AND jsonb_array_length(tags_json) > 0)
);

CREATE TABLE yichen_xingshi.cognition_workspace_epochs (
    workspace_id text NOT NULL,
    current_set_epoch bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT cognition_workspace_epochs_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT cognition_workspace_epochs_current_set_epoch_check CHECK (current_set_epoch >= 0),
    CONSTRAINT cognition_workspace_epochs_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0)
);

CREATE TABLE yichen_xingshi.formal_memory_identity_registry (
    workspace_id text NOT NULL,
    canonical_memory_id text NOT NULL,
    identity_kind text NOT NULL,
    physical_memory_id text NOT NULL,
    experienced_at_unix_ms bigint NOT NULL,
    workspace_local_date text NOT NULL,
    local_date_ordinal bigint NOT NULL,
    origin_m01_information_id text NOT NULL,
    origin_m01_final_hash text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_identity_registry_pkey PRIMARY KEY (workspace_id, canonical_memory_id),
    CONSTRAINT formal_memory_identity_regist_workspace_id_experienced_at_u_key UNIQUE (workspace_id, experienced_at_unix_ms, physical_memory_id),
    CONSTRAINT formal_memory_identity_regist_workspace_id_origin_m01_infor_key UNIQUE (workspace_id, origin_m01_information_id),
    CONSTRAINT formal_memory_identity_registry_check CHECK (physical_memory_id = canonical_memory_id AND canonical_memory_id ~ '^[0-9]{8}-[0-9]{9}[+-][0-9]{4}-[0-9A-HJKMNP-TV-Z]{10}$'::text),
    CONSTRAINT formal_memory_identity_registry_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_memory_identity_registry_experienced_at_unix_ms_check CHECK (experienced_at_unix_ms > 0),
    CONSTRAINT formal_memory_identity_registry_identity_kind_check CHECK (identity_kind = 'current'::text),
    CONSTRAINT formal_memory_identity_registry_local_date_ordinal_check CHECK (local_date_ordinal >= 1 AND local_date_ordinal <= '1125899906842623'::bigint),
    CONSTRAINT formal_memory_identity_registry_origin_m01_final_hash_check CHECK (origin_m01_final_hash IS NULL OR origin_m01_final_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_identity_registry_workspace_local_date_check CHECK (workspace_local_date ~ '^[0-9]{8}$'::text)
);

CREATE TABLE yichen_xingshi.formal_memory_local_date_ordinals (
    workspace_id text NOT NULL,
    workspace_local_date text NOT NULL,
    last_allocated_ordinal bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_local_date_ordinals_pkey PRIMARY KEY (workspace_id, workspace_local_date),
    CONSTRAINT formal_memory_local_date_ordinals_last_allocated_ordinal_check CHECK (last_allocated_ordinal >= 0 AND last_allocated_ordinal <= '1125899906842623'::bigint),
    CONSTRAINT formal_memory_local_date_ordinals_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0),
    CONSTRAINT formal_memory_local_date_ordinals_workspace_local_date_check CHECK (workspace_local_date ~ '^[0-9]{8}$'::text)
);

CREATE TABLE yichen_xingshi.formal_memory_m01_origins (
    workspace_id text NOT NULL,
    origin_m01_seq bigint NOT NULL,
    information_id text NOT NULL,
    final_hash text NOT NULL,
    journal_content_hash text NOT NULL,
    memory_id text,
    experienced_at_unix_ms bigint NOT NULL,
    ingested_at_unix_ms bigint NOT NULL,
    destination_kind text NOT NULL,
    destination_id text NOT NULL,
    audit_job_id text,
    CONSTRAINT formal_memory_m01_origins_pkey PRIMARY KEY (workspace_id, origin_m01_seq),
    CONSTRAINT formal_memory_m01_origins_workspace_id_information_id_key UNIQUE (workspace_id, information_id),
    CONSTRAINT formal_memory_m01_origins_destination_check CHECK (destination_kind = 'formal_memory'::text AND memory_id IS NOT NULL AND audit_job_id IS NULL AND memory_id = destination_id AND char_length(destination_id) >= 1 AND char_length(destination_id) <= 160 OR destination_kind = 'audit_only'::text AND memory_id IS NULL AND audit_job_id IS NOT NULL AND audit_job_id ~ '^xjob_[0-9a-f]{32}$'::text AND destination_id = information_id AND char_length(destination_id) >= 1 AND char_length(destination_id) <= 512),
    CONSTRAINT formal_memory_m01_origins_experienced_at_unix_ms_check CHECK (experienced_at_unix_ms > 0),
    CONSTRAINT formal_memory_m01_origins_final_hash_check CHECK (final_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_m01_origins_information_id_check CHECK (char_length(information_id) >= 1 AND char_length(information_id) <= 512),
    CONSTRAINT formal_memory_m01_origins_ingested_at_unix_ms_check CHECK (ingested_at_unix_ms > 0),
    CONSTRAINT formal_memory_m01_origins_journal_content_hash_check CHECK (journal_content_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_m01_origins_memory_id_check CHECK (char_length(memory_id) >= 1 AND char_length(memory_id) <= 160),
    CONSTRAINT formal_memory_m01_origins_origin_m01_seq_check CHECK (origin_m01_seq > 0)
);

CREATE TABLE yichen_xingshi.formal_memory_m01_watermarks (
    workspace_id text NOT NULL,
    highest_contiguous_origin_m01_seq bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_m01_watermarks_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT formal_memory_m01_watermarks_highest_contiguous_origin_m0_check CHECK (highest_contiguous_origin_m01_seq >= 0),
    CONSTRAINT formal_memory_m01_watermarks_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0)
);

CREATE TABLE yichen_xingshi.formal_memory_organizer_commit_heads (
    workspace_id text NOT NULL,
    highest_contiguous_organizer_input_seq bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_organizer_commit_heads_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT formal_memory_organizer_comm_highest_contiguous_organizer_check CHECK (highest_contiguous_organizer_input_seq >= 0),
    CONSTRAINT formal_memory_organizer_commit_heads_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0)
);

CREATE TABLE yichen_xingshi.formal_memory_records (
    workspace_id text NOT NULL,
    experienced_at_unix_ms bigint NOT NULL,
    memory_id text NOT NULL,
    memory_channel_scope_id text NOT NULL,
    memory_kind text NOT NULL,
    content text NOT NULL,
    context_json jsonb NOT NULL,
    source_refs_json jsonb NOT NULL,
    importance smallint NOT NULL,
    is_core boolean NOT NULL,
    source_thread_id text,
    source_run_id text,
    source_event_id text,
    write_lease_id text NOT NULL,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    origin_m01_seq bigint NOT NULL,
    origin_m01_information_id text NOT NULL,
    origin_m01_final_hash text NOT NULL,
    origin_m01_journal_content_hash text NOT NULL,
    final_standard_information_json jsonb NOT NULL,
    canonical_memory_id text NOT NULL,
    zone_schema_version integer NOT NULL,
    path_json jsonb NOT NULL,
    memory_type text NOT NULL,
    source_identity_json jsonb NOT NULL,
    body_parts_json jsonb NOT NULL,
    relations_json jsonb NOT NULL,
    memory_status text NOT NULL,
    status_report_json jsonb,
    CONSTRAINT formal_memory_records_pkey PRIMARY KEY (workspace_id, experienced_at_unix_ms, memory_id),
    CONSTRAINT formal_memory_records_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT formal_memory_records_content_check CHECK (char_length(content) >= 1 AND char_length(content) <= 65536),
    CONSTRAINT formal_memory_records_context_json_check CHECK (jsonb_typeof(context_json) = 'object'::text),
    CONSTRAINT formal_memory_records_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_memory_records_experienced_at_unix_ms_check CHECK (experienced_at_unix_ms > 0),
    CONSTRAINT formal_memory_records_final_standard_information_json_check CHECK (final_standard_information_json IS NULL OR jsonb_typeof(final_standard_information_json) = 'object'::text),
    CONSTRAINT formal_memory_records_importance_check CHECK (importance >= 0 AND importance <= 100),
    CONSTRAINT formal_memory_records_memory_channel_scope_id_check CHECK (char_length(memory_channel_scope_id) >= 1 AND char_length(memory_channel_scope_id) <= 160),
    CONSTRAINT formal_memory_records_memory_id_check CHECK (char_length(memory_id) >= 1 AND char_length(memory_id) <= 160),
    CONSTRAINT formal_memory_records_memory_kind_check CHECK (char_length(memory_kind) >= 1 AND char_length(memory_kind) <= 160),
    CONSTRAINT formal_memory_records_origin_m01_final_hash_check CHECK (origin_m01_final_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_records_origin_m01_information_id_check CHECK (char_length(origin_m01_information_id) >= 1 AND char_length(origin_m01_information_id) <= 512),
    CONSTRAINT formal_memory_records_origin_m01_journal_content_hash_check CHECK (origin_m01_journal_content_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_records_origin_m01_seq_check CHECK (origin_m01_seq > 0),
    CONSTRAINT formal_memory_records_revision_check CHECK (revision > 0),
    CONSTRAINT formal_memory_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text),
    CONSTRAINT formal_memory_records_write_lease_id_check CHECK (char_length(write_lease_id) >= 1 AND char_length(write_lease_id) <= 160),
    CONSTRAINT xingshi_formal_memory_current_shape CHECK (zone_schema_version = 1 AND jsonb_typeof(path_json) = 'object'::text AND char_length(memory_type) >= 3 AND char_length(memory_type) <= 321 AND memory_type ~ '^[^.]+\.[^.]+$'::text AND jsonb_typeof(source_identity_json) = 'object'::text AND jsonb_typeof(body_parts_json) = 'array'::text AND jsonb_array_length(body_parts_json) > 0 AND jsonb_typeof(relations_json) = 'array'::text AND (memory_status = ANY (ARRAY['complete'::text, 'partial'::text, 'conflict'::text, 'damaged'::text])) AND (memory_status = 'complete'::text AND status_report_json IS NULL OR memory_status <> 'complete'::text AND jsonb_typeof(status_report_json) = 'object'::text))
) PARTITION BY RANGE (experienced_at_unix_ms);

CREATE TABLE yichen_xingshi.formal_runs (
    run_id text NOT NULL,
    job_id text NOT NULL,
    workspace_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    generation bigint NOT NULL,
    supersedes_run_id text,
    supersession_kind text,
    trigger_kind text NOT NULL,
    status text NOT NULL,
    timezone_name text NOT NULL,
    window_start_unix_ms bigint NOT NULL,
    window_end_exclusive_unix_ms bigint NOT NULL,
    graph_id text NOT NULL,
    graph_hash text NOT NULL,
    binding_version integer NOT NULL,
    prompt_bundle_hash text NOT NULL,
    output_contract_version integer NOT NULL,
    route_json jsonb NOT NULL,
    source_manifest_sha256 text,
    source_fingerprint_sha256 text,
    error_code text,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    source_selection_json jsonb,
    CONSTRAINT formal_runs_pkey PRIMARY KEY (run_id),
    CONSTRAINT formal_runs_job_id_key UNIQUE (job_id),
    CONSTRAINT formal_runs_workspace_id_task_kind_period_key_generation_key UNIQUE (workspace_id, task_kind, period_key, generation),
    CONSTRAINT formal_runs_binding_version_check CHECK (binding_version > 0),
    CONSTRAINT formal_runs_check1 CHECK (window_end_exclusive_unix_ms > window_start_unix_ms),
    CONSTRAINT formal_runs_check2 CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT formal_runs_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_runs_generation_check CHECK (generation > 0),
    CONSTRAINT formal_runs_graph_hash_check CHECK (char_length(graph_hash) = 64),
    CONSTRAINT formal_runs_output_contract_version_check CHECK (output_contract_version > 0),
    CONSTRAINT formal_runs_prompt_bundle_hash_check CHECK (char_length(prompt_bundle_hash) = 64),
    CONSTRAINT formal_runs_revision_check CHECK (revision > 0),
    CONSTRAINT formal_runs_route_json_check CHECK (jsonb_typeof(route_json) = 'object'::text),
    CONSTRAINT formal_runs_source_fingerprint_check CHECK (source_fingerprint_sha256 IS NULL OR char_length(source_fingerprint_sha256) = 64),
    CONSTRAINT formal_runs_source_manifest_sha256_check CHECK (source_manifest_sha256 IS NULL OR char_length(source_manifest_sha256) = 64),
    CONSTRAINT formal_runs_source_selection_json_check CHECK (source_selection_json IS NULL OR jsonb_typeof(source_selection_json) = 'object'::text),
    CONSTRAINT formal_runs_status_check CHECK (status = ANY (ARRAY['pending'::text, 'running'::text, 'blocked'::text, 'completed'::text, 'completed_noop'::text, 'failed'::text, 'cancelled'::text])),
    CONSTRAINT formal_runs_supersession_kind_check CHECK (supersession_kind = ANY (ARRAY['cancelled_rerun'::text, 'late_amendment'::text, 'manual_rerun'::text])),
    CONSTRAINT formal_runs_supersession_pair_check CHECK ((supersedes_run_id IS NULL) = (supersession_kind IS NULL)),
    CONSTRAINT formal_runs_task_kind_check CHECK (task_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly_journal'::text, 'monthly_journal'::text, 'yearly_journal'::text, 'monthly_backup'::text])),
    CONSTRAINT formal_runs_trigger_kind_check CHECK (trigger_kind = ANY (ARRAY['scheduled'::text, 'manual'::text, 'recovery_repair'::text])),
    CONSTRAINT formal_runs_window_start_unix_ms_check CHECK (window_start_unix_ms > 0),
    CONSTRAINT formal_runs_supersedes_run_id_fkey FOREIGN KEY (supersedes_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.formal_settings (
    workspace_id text NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    timezone_name text NOT NULL,
    binding_profile_id text NOT NULL,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_settings_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT formal_settings_binding_profile_id_check CHECK (binding_profile_id = 'xingshi.default.formal.v2.long_task'::text),
    CONSTRAINT formal_settings_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT formal_settings_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_settings_revision_check CHECK (revision > 0)
);

CREATE TABLE yichen_xingshi.incremental_backup_cursors (
    workspace_id text NOT NULL,
    last_change_seq bigint NOT NULL,
    last_segment_id text,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT incremental_backup_cursors_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT incremental_backup_cursors_last_change_seq_check CHECK (last_change_seq >= 0),
    CONSTRAINT incremental_backup_cursors_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0)
);

CREATE TABLE yichen_xingshi.organizer_maintenance_leases (
    workspace_id text NOT NULL,
    lease_id text NOT NULL,
    holder_id text NOT NULL,
    maintenance_kind text NOT NULL,
    acquired_at_unix_ms bigint NOT NULL,
    expires_at_unix_ms bigint NOT NULL,
    released_at_unix_ms bigint,
    CONSTRAINT organizer_maintenance_leases_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT organizer_maintenance_leases_acquired_at_unix_ms_check CHECK (acquired_at_unix_ms > 0),
    CONSTRAINT organizer_maintenance_leases_check CHECK (expires_at_unix_ms > acquired_at_unix_ms),
    CONSTRAINT organizer_maintenance_leases_check1 CHECK (released_at_unix_ms IS NULL OR released_at_unix_ms >= acquired_at_unix_ms),
    CONSTRAINT organizer_maintenance_leases_maintenance_kind_check CHECK (maintenance_kind = 'monthly_backup'::text)
);

CREATE TABLE yichen_xingshi.organizer_plans (
    plan_id text NOT NULL,
    workspace_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    cutoff_end_unix_ms bigint NOT NULL,
    due_at_unix_ms bigint NOT NULL,
    priority smallint NOT NULL,
    status text NOT NULL,
    claimed_by text,
    lease_id text,
    lease_expires_at_unix_ms bigint,
    error_code text,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT organizer_plans_pkey PRIMARY KEY (plan_id),
    CONSTRAINT organizer_plans_workspace_id_task_kind_period_key_key UNIQUE (workspace_id, task_kind, period_key),
    CONSTRAINT organizer_plans_check CHECK (due_at_unix_ms >= cutoff_end_unix_ms),
    CONSTRAINT organizer_plans_check1 CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT organizer_plans_check2 CHECK ((status = 'running'::text) = (claimed_by IS NOT NULL AND lease_id IS NOT NULL AND lease_expires_at_unix_ms IS NOT NULL)),
    CONSTRAINT organizer_plans_check3 CHECK (lease_expires_at_unix_ms IS NULL OR lease_expires_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT organizer_plans_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT organizer_plans_cutoff_end_unix_ms_check CHECK (cutoff_end_unix_ms > 0),
    CONSTRAINT organizer_plans_period_key_check CHECK (char_length(period_key) >= 1 AND char_length(period_key) <= 160),
    CONSTRAINT organizer_plans_plan_id_check CHECK (char_length(plan_id) >= 1 AND char_length(plan_id) <= 160),
    CONSTRAINT organizer_plans_priority_check CHECK (priority = ANY (ARRAY[10, 20, 30, 40, 50, 60, 90])),
    CONSTRAINT organizer_plans_status_check CHECK (status = ANY (ARRAY['pending'::text, 'running'::text, 'blocked'::text, 'completed'::text, 'completed_noop'::text, 'failed'::text])),
    CONSTRAINT organizer_plans_task_kind_check CHECK (task_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly'::text, 'monthly'::text, 'yearly'::text, 'monthly_backup'::text]))
);

CREATE TABLE yichen_xingshi.organizer_user_activity (
    workspace_id text NOT NULL,
    last_user_interaction_at_unix_ms bigint NOT NULL,
    actor_id text NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT organizer_user_activity_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT organizer_user_activity_actor_id_check CHECK (char_length(actor_id) >= 1 AND char_length(actor_id) <= 160),
    CONSTRAINT organizer_user_activity_last_user_interaction_at_unix_ms_check CHECK (last_user_interaction_at_unix_ms > 0),
    CONSTRAINT organizer_user_activity_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0)
);

CREATE TABLE yichen_xingshi.organizer_workspace_leases (
    workspace_id text NOT NULL,
    holder_id text NOT NULL,
    lease_id text NOT NULL,
    acquired_at_unix_ms bigint NOT NULL,
    expires_at_unix_ms bigint NOT NULL,
    released_at_unix_ms bigint,
    revision bigint NOT NULL,
    CONSTRAINT organizer_workspace_leases_pkey PRIMARY KEY (workspace_id),
    CONSTRAINT organizer_workspace_leases_acquired_at_unix_ms_check CHECK (acquired_at_unix_ms > 0),
    CONSTRAINT organizer_workspace_leases_check CHECK (expires_at_unix_ms > acquired_at_unix_ms),
    CONSTRAINT organizer_workspace_leases_check1 CHECK (released_at_unix_ms IS NULL OR released_at_unix_ms >= acquired_at_unix_ms),
    CONSTRAINT organizer_workspace_leases_holder_id_check CHECK (char_length(holder_id) >= 1 AND char_length(holder_id) <= 160),
    CONSTRAINT organizer_workspace_leases_lease_id_check CHECK (char_length(lease_id) >= 1 AND char_length(lease_id) <= 160),
    CONSTRAINT organizer_workspace_leases_revision_check CHECK (revision > 0)
);

CREATE TABLE yichen_xingshi.organizer_write_leases (
    workspace_id text NOT NULL,
    lease_id text NOT NULL,
    holder_id text NOT NULL,
    scope text NOT NULL,
    acquired_at_unix_ms bigint NOT NULL,
    expires_at_unix_ms bigint NOT NULL,
    released_at_unix_ms bigint,
    CONSTRAINT organizer_write_leases_pkey PRIMARY KEY (workspace_id, lease_id),
    CONSTRAINT organizer_write_leases_acquired_at_unix_ms_check CHECK (acquired_at_unix_ms > 0),
    CONSTRAINT organizer_write_leases_check CHECK (expires_at_unix_ms > acquired_at_unix_ms),
    CONSTRAINT organizer_write_leases_check1 CHECK (released_at_unix_ms IS NULL OR released_at_unix_ms >= acquired_at_unix_ms),
    CONSTRAINT organizer_write_leases_holder_id_check CHECK (char_length(holder_id) >= 1 AND char_length(holder_id) <= 160),
    CONSTRAINT organizer_write_leases_lease_id_check CHECK (char_length(lease_id) >= 1 AND char_length(lease_id) <= 160),
    CONSTRAINT organizer_write_leases_scope_check CHECK (scope = ANY (ARRAY['formal_memory'::text, 'event'::text, 'cognition'::text, 'temporary_knowledge'::text, 'relationship'::text, 'organization'::text, 'journal'::text]))
);

CREATE TABLE yichen_xingshi.reading_increment_fences (
    workspace_id text NOT NULL,
    fence_id text NOT NULL,
    holder_id text NOT NULL,
    acquired_at_unix_ms bigint NOT NULL,
    expires_at_unix_ms bigint NOT NULL,
    released_at_unix_ms bigint,
    CONSTRAINT reading_increment_fences_pkey PRIMARY KEY (workspace_id, fence_id),
    CONSTRAINT reading_increment_fences_acquired_at_unix_ms_check CHECK (acquired_at_unix_ms > 0),
    CONSTRAINT reading_increment_fences_check CHECK (expires_at_unix_ms > acquired_at_unix_ms),
    CONSTRAINT reading_increment_fences_check1 CHECK (released_at_unix_ms IS NULL OR released_at_unix_ms >= acquired_at_unix_ms),
    CONSTRAINT reading_increment_fences_fence_id_check CHECK (char_length(fence_id) >= 1 AND char_length(fence_id) <= 160),
    CONSTRAINT reading_increment_fences_holder_id_check CHECK (char_length(holder_id) >= 1 AND char_length(holder_id) <= 160)
);

CREATE TABLE yichen_xingshi.relationship_person_identity_registry (
    workspace_id text NOT NULL,
    person_id text NOT NULL,
    identity_kind text NOT NULL,
    lifecycle_status text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    tombstoned_at_unix_ms bigint,
    CONSTRAINT relationship_person_identity_registry_pkey PRIMARY KEY (workspace_id, person_id),
    CONSTRAINT relationship_person_identity_registry_check CHECK (tombstoned_at_unix_ms IS NULL OR tombstoned_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT relationship_person_identity_registry_check1 CHECK ((lifecycle_status = 'active'::text) = (tombstoned_at_unix_ms IS NULL)),
    CONSTRAINT relationship_person_identity_registry_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT relationship_person_identity_registry_identity_kind_check CHECK (identity_kind = 'current'::text),
    CONSTRAINT relationship_person_identity_registry_lifecycle_status_check CHECK (lifecycle_status = ANY (ARRAY['active'::text, 'tombstoned'::text]))
);

CREATE TABLE yichen_xingshi.restore_receipts (
    restore_id text NOT NULL,
    workspace_id text NOT NULL,
    backup_id text NOT NULL,
    source_run_id text NOT NULL,
    period_key text NOT NULL,
    expected_manifest_sha256 text NOT NULL,
    manifest_sha256 text NOT NULL,
    offline_fence_id text NOT NULL,
    restore_mode text NOT NULL,
    request_sha256 text NOT NULL,
    restored_row_counts_json jsonb NOT NULL,
    restored_at_unix_ms bigint NOT NULL,
    restored_row_error_counts_json jsonb DEFAULT '{}'::jsonb NOT NULL,
    CONSTRAINT restore_receipts_pkey PRIMARY KEY (restore_id),
    CONSTRAINT restore_receipts_request_sha256_key UNIQUE (request_sha256),
    CONSTRAINT restore_receipts_error_counts_json_check CHECK (jsonb_typeof(restored_row_error_counts_json) = 'object'::text),
    CONSTRAINT restore_receipts_expected_manifest_sha256_check CHECK (char_length(expected_manifest_sha256) = 64),
    CONSTRAINT restore_receipts_manifest_sha256_check CHECK (char_length(manifest_sha256) = 64),
    CONSTRAINT restore_receipts_request_sha256_check CHECK (char_length(request_sha256) = 64),
    CONSTRAINT restore_receipts_restore_mode_check CHECK (restore_mode = ANY (ARRAY['require_empty'::text, 'replace_workspace'::text])),
    CONSTRAINT restore_receipts_restored_at_unix_ms_check CHECK (restored_at_unix_ms > 0),
    CONSTRAINT restore_receipts_restored_row_counts_json_check CHECK (jsonb_typeof(restored_row_counts_json) = 'object'::text)
);

CREATE TABLE yichen_xingshi.restore_row_errors (
    workspace_id text NOT NULL,
    table_name text NOT NULL,
    target_key_sha256 text NOT NULL,
    target_key_json jsonb NOT NULL,
    source_row_key text NOT NULL,
    source_kind text NOT NULL,
    source_id text NOT NULL,
    operation text NOT NULL,
    error_code text NOT NULL,
    source_row_json jsonb NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT restore_row_errors_pkey PRIMARY KEY (workspace_id, table_name, target_key_sha256),
    CONSTRAINT restore_row_errors_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT restore_row_errors_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT restore_row_errors_error_code_check CHECK (char_length(error_code) >= 1 AND char_length(error_code) <= 160),
    CONSTRAINT restore_row_errors_operation_check CHECK (operation = ANY (ARRAY['snapshot'::text, 'insert'::text, 'update'::text, 'delete'::text])),
    CONSTRAINT restore_row_errors_source_id_check CHECK (char_length(source_id) >= 1 AND char_length(source_id) <= 160),
    CONSTRAINT restore_row_errors_source_kind_check CHECK (source_kind = ANY (ARRAY['baseline'::text, 'incremental'::text])),
    CONSTRAINT restore_row_errors_source_row_json_check CHECK (jsonb_typeof(source_row_json) = 'object'::text),
    CONSTRAINT restore_row_errors_source_row_key_check CHECK (char_length(source_row_key) >= 1 AND char_length(source_row_key) <= 4096),
    CONSTRAINT restore_row_errors_table_name_check CHECK (char_length(table_name) >= 1 AND char_length(table_name) <= 160),
    CONSTRAINT restore_row_errors_target_key_json_check CHECK (jsonb_typeof(target_key_json) = 'object'::text),
    CONSTRAINT restore_row_errors_target_key_sha256_check CHECK (target_key_sha256 ~ '^[0-9a-f]{64}$'::text)
);

CREATE TABLE yichen_xingshi.row_restore_receipts (
    restore_attempt_id text NOT NULL,
    workspace_id text NOT NULL,
    backup_id text NOT NULL,
    source_run_id text NOT NULL,
    period_key text NOT NULL,
    backup_created_at_unix_ms bigint NOT NULL,
    expected_manifest_sha256 text NOT NULL,
    manifest_sha256 text,
    table_name text NOT NULL,
    target_key_sha256 text NOT NULL,
    target_key_json jsonb NOT NULL,
    source_row_key text,
    source_row_sha256 text,
    expected_current_state text NOT NULL,
    expected_current_row_sha256 text,
    result_disposition text NOT NULL,
    restored_row_sha256 text,
    error_code text,
    request_sha256 text NOT NULL,
    restored_at_unix_ms bigint NOT NULL,
    CONSTRAINT row_restore_receipts_pkey PRIMARY KEY (restore_attempt_id),
    CONSTRAINT row_restore_receipts_request_sha256_key UNIQUE (request_sha256),
    CONSTRAINT row_restore_receipts_backup_created_at_unix_ms_check CHECK (backup_created_at_unix_ms > 0),
    CONSTRAINT row_restore_receipts_backup_id_check CHECK (char_length(backup_id) >= 1 AND char_length(backup_id) <= 160),
    CONSTRAINT row_restore_receipts_check CHECK (expected_current_state = 'absent'::text AND expected_current_row_sha256 IS NULL OR expected_current_state = 'row_sha256'::text AND expected_current_row_sha256 IS NOT NULL),
    CONSTRAINT row_restore_receipts_check1 CHECK (result_disposition = 'restored'::text AND manifest_sha256 IS NOT NULL AND source_row_key IS NOT NULL AND source_row_sha256 IS NOT NULL AND restored_row_sha256 IS NOT NULL AND error_code IS NULL OR result_disposition = 'row_error'::text AND source_row_key IS NOT NULL AND restored_row_sha256 IS NULL AND error_code IS NOT NULL OR result_disposition = 'rebuild_required'::text AND manifest_sha256 IS NOT NULL AND source_row_key IS NULL AND source_row_sha256 IS NULL AND restored_row_sha256 IS NULL AND error_code IS NULL),
    CONSTRAINT row_restore_receipts_error_code_check CHECK (error_code IS NULL OR char_length(error_code) >= 1 AND char_length(error_code) <= 160),
    CONSTRAINT row_restore_receipts_expected_current_row_sha256_check CHECK (expected_current_row_sha256 IS NULL OR expected_current_row_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_expected_current_state_check CHECK (expected_current_state = ANY (ARRAY['absent'::text, 'row_sha256'::text])),
    CONSTRAINT row_restore_receipts_expected_manifest_sha256_check CHECK (expected_manifest_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_manifest_sha256_check CHECK (manifest_sha256 IS NULL OR manifest_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_period_key_check CHECK (char_length(period_key) >= 1 AND char_length(period_key) <= 160),
    CONSTRAINT row_restore_receipts_request_sha256_check CHECK (request_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_restore_attempt_id_check CHECK (char_length(restore_attempt_id) >= 1 AND char_length(restore_attempt_id) <= 160),
    CONSTRAINT row_restore_receipts_restored_at_unix_ms_check CHECK (restored_at_unix_ms > 0),
    CONSTRAINT row_restore_receipts_restored_row_sha256_check CHECK (restored_row_sha256 IS NULL OR restored_row_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_result_disposition_check CHECK (result_disposition = ANY (ARRAY['restored'::text, 'row_error'::text, 'rebuild_required'::text])),
    CONSTRAINT row_restore_receipts_source_row_key_check CHECK (source_row_key IS NULL OR char_length(source_row_key) >= 1 AND char_length(source_row_key) <= 4096),
    CONSTRAINT row_restore_receipts_source_row_sha256_check CHECK (source_row_sha256 IS NULL OR source_row_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_source_run_id_check CHECK (char_length(source_run_id) >= 1 AND char_length(source_run_id) <= 160),
    CONSTRAINT row_restore_receipts_table_name_check CHECK (char_length(table_name) >= 1 AND char_length(table_name) <= 160),
    CONSTRAINT row_restore_receipts_target_key_json_check CHECK (jsonb_typeof(target_key_json) = 'object'::text),
    CONSTRAINT row_restore_receipts_target_key_sha256_check CHECK (target_key_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT row_restore_receipts_workspace_id_check CHECK (char_length(workspace_id) >= 1 AND char_length(workspace_id) <= 160)
);

CREATE TABLE yichen_xingshi.social_organizations (
    workspace_id text NOT NULL,
    organization_id text NOT NULL,
    organization_kind text NOT NULL,
    title text NOT NULL,
    perception text,
    member_notes text,
    acquaintance_notes text,
    memo text,
    tags_json jsonb,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    source_refs_json jsonb NOT NULL,
    CONSTRAINT social_organizations_pkey PRIMARY KEY (workspace_id, organization_id),
    CONSTRAINT social_organizations_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT social_organizations_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT social_organizations_organization_id_check CHECK (char_length(organization_id) >= 1 AND char_length(organization_id) <= 160),
    CONSTRAINT social_organizations_optional_text_check CHECK ((perception IS NULL OR btrim(perception) <> '') AND (member_notes IS NULL OR btrim(member_notes) <> '') AND (acquaintance_notes IS NULL OR btrim(acquaintance_notes) <> '') AND (memo IS NULL OR btrim(memo) <> '')),
    CONSTRAINT social_organizations_organization_kind_check CHECK (btrim(organization_kind) <> '' AND char_length(organization_kind) <= 160),
    CONSTRAINT social_organizations_revision_check CHECK (revision > 0),
    CONSTRAINT social_organizations_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT social_organizations_tags_json_check CHECK (tags_json IS NULL OR jsonb_typeof(tags_json) = 'array'::text AND jsonb_array_length(tags_json) > 0),
    CONSTRAINT social_organizations_title_check CHECK (btrim(title) <> '' AND char_length(title) <= 2048)
);

CREATE TABLE yichen_xingshi.temporary_knowledge_records (
    workspace_id text NOT NULL,
    knowledge_id text NOT NULL,
    content text NOT NULL,
    source_refs_json jsonb NOT NULL,
    recorded_at_unix_ms bigint NOT NULL,
    write_lease_id text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    classification_basis text,
    notes text,
    tags_json jsonb,
    revision bigint DEFAULT 1 NOT NULL,
    updated_at_unix_ms bigint DEFAULT (floor((EXTRACT(epoch FROM clock_timestamp()) * (1000)::numeric)))::bigint NOT NULL,
    CONSTRAINT temporary_knowledge_records_pkey PRIMARY KEY (workspace_id, knowledge_id),
    CONSTRAINT temporary_knowledge_records_content_check CHECK (btrim(content) <> '' AND char_length(content) <= 65536),
    CONSTRAINT temporary_knowledge_records_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT temporary_knowledge_records_knowledge_id_check CHECK (char_length(knowledge_id) >= 1 AND char_length(knowledge_id) <= 160),
    CONSTRAINT temporary_knowledge_records_optional_text_check CHECK ((classification_basis IS NULL OR btrim(classification_basis) <> '') AND (notes IS NULL OR btrim(notes) <> '')),
    CONSTRAINT temporary_knowledge_records_recorded_at_unix_ms_check CHECK (recorded_at_unix_ms > 0),
    CONSTRAINT temporary_knowledge_records_revision_check CHECK (revision > 0),
    CONSTRAINT temporary_knowledge_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT temporary_knowledge_records_tags_json_check CHECK (tags_json IS NULL OR jsonb_typeof(tags_json) = 'array'::text AND jsonb_array_length(tags_json) > 0),
    CONSTRAINT temporary_knowledge_records_write_lease_id_check CHECK (char_length(write_lease_id) >= 1 AND char_length(write_lease_id) <= 160),
    CONSTRAINT temporary_knowledge_updated_time_check CHECK (updated_at_unix_ms >= created_at_unix_ms)
);

CREATE TABLE yichen_xingshi.backup_receipts (
    backup_id text NOT NULL,
    run_id text NOT NULL,
    workspace_id text NOT NULL,
    period_key text NOT NULL,
    manifest_json jsonb NOT NULL,
    manifest_sha256 text NOT NULL,
    backup_directory text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    availability text DEFAULT 'local_verified'::text NOT NULL,
    source_backup_directory text,
    CONSTRAINT backup_receipts_pkey PRIMARY KEY (backup_id),
    CONSTRAINT backup_receipts_availability_check CHECK (availability = ANY (ARRAY['local_verified'::text, 'imported_unavailable'::text])),
    CONSTRAINT backup_receipts_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT backup_receipts_directory_availability_check CHECK (availability = 'local_verified'::text AND backup_directory <> ''::text AND source_backup_directory IS NULL OR availability = 'imported_unavailable'::text AND backup_directory = ''::text AND source_backup_directory IS NOT NULL AND source_backup_directory <> ''::text),
    CONSTRAINT backup_receipts_manifest_json_check CHECK (jsonb_typeof(manifest_json) = 'object'::text),
    CONSTRAINT backup_receipts_manifest_sha256_check CHECK (char_length(manifest_sha256) = 64),
    CONSTRAINT backup_receipts_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.cognition_fast_map (
    workspace_id text NOT NULL,
    cognition_id text NOT NULL,
    short_summary text,
    tags_json jsonb,
    domain text,
    action_hint text,
    cognition_revision bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT cognition_fast_map_pkey PRIMARY KEY (workspace_id, cognition_id),
    CONSTRAINT cognition_fast_map_cognition_revision_check CHECK (cognition_revision > 0),
    CONSTRAINT cognition_fast_map_tags_json_check CHECK (jsonb_typeof(tags_json) = 'array'::text),
    CONSTRAINT cognition_fast_map_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0),
    CONSTRAINT cognition_fast_map_workspace_id_cognition_id_fkey FOREIGN KEY (workspace_id, cognition_id) REFERENCES yichen_xingshi.cognition_records(workspace_id, cognition_id)
);

CREATE TABLE yichen_xingshi.event_records (
    workspace_id text NOT NULL,
    record_id text NOT NULL,
    summary text NOT NULL,
    notes text,
    score smallint,
    occurred_week text NOT NULL,
    source_refs_json jsonb NOT NULL,
    origin_run_id text,
    origin_step_id text,
    origin_item_index integer,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    start_memory_ref text,
    cutoff_date text,
    experienced_start_unix_ms bigint,
    experienced_end_unix_ms bigint,
    CONSTRAINT event_records_pkey PRIMARY KEY (workspace_id, record_id),
    CONSTRAINT event_records_origin_run_id_origin_step_id_origin_item_inde_key UNIQUE (origin_run_id, origin_step_id, origin_item_index),
    CONSTRAINT event_records_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT event_records_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT event_records_optional_text_check CHECK (notes IS NULL OR btrim(notes) <> ''),
    CONSTRAINT event_records_origin_item_index_check CHECK (origin_item_index >= 0),
    CONSTRAINT event_records_origin_shape CHECK (origin_run_id IS NULL AND origin_step_id IS NULL AND origin_item_index IS NULL OR origin_run_id IS NOT NULL AND origin_step_id IS NOT NULL AND origin_item_index IS NOT NULL),
    CONSTRAINT event_records_revision_check CHECK (revision > 0),
    CONSTRAINT event_records_score_check CHECK (score >= 1 AND score <= 100),
    CONSTRAINT event_records_source_range_shape CHECK (start_memory_ref IS NULL AND cutoff_date IS NULL AND experienced_start_unix_ms IS NULL AND experienced_end_unix_ms IS NULL OR start_memory_ref IS NOT NULL AND cutoff_date ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}$'::text AND experienced_start_unix_ms > 0 AND experienced_end_unix_ms >= experienced_start_unix_ms),
    CONSTRAINT event_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT event_records_summary_check CHECK (btrim(summary) <> '' AND char_length(summary) <= 8192),
    CONSTRAINT event_records_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.formal_barriers (
    run_id text NOT NULL,
    barrier_id text NOT NULL,
    barrier_kind text NOT NULL,
    status text NOT NULL,
    evidence_json jsonb NOT NULL,
    evidence_sha256 text NOT NULL,
    recorded_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_barriers_pkey PRIMARY KEY (run_id, barrier_id),
    CONSTRAINT formal_barriers_run_id_barrier_kind_key UNIQUE (run_id, barrier_kind),
    CONSTRAINT formal_barriers_barrier_kind_check CHECK (barrier_kind = ANY (ARRAY['source_frozen'::text, 'proposal_validated'::text, 'commit_applied'::text, 'weekly_runs_complete'::text, 'december_monthly_complete'::text, 'backup_verified'::text])),
    CONSTRAINT formal_barriers_evidence_sha256_check CHECK (char_length(evidence_sha256) = 64),
    CONSTRAINT formal_barriers_recorded_at_unix_ms_check CHECK (recorded_at_unix_ms > 0),
    CONSTRAINT formal_barriers_status_check CHECK (status = ANY (ARRAY['satisfied'::text, 'blocked'::text])),
    CONSTRAINT formal_barriers_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.formal_memory_identity_aliases (
    workspace_id text NOT NULL,
    alias_id text NOT NULL,
    canonical_memory_id text NOT NULL,
    alias_kind text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_identity_aliases_pkey PRIMARY KEY (workspace_id, alias_id),
    CONSTRAINT formal_memory_identity_aliases_alias_kind_check CHECK (alias_kind = 'm01_sequence'::text),
    CONSTRAINT formal_memory_identity_aliases_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_memory_identity_aliase_workspace_id_canonical_memor_fkey FOREIGN KEY (workspace_id, canonical_memory_id) REFERENCES yichen_xingshi.formal_memory_identity_registry(workspace_id, canonical_memory_id) ON DELETE RESTRICT
);

CREATE TABLE yichen_xingshi.formal_memory_organizer_inputs (
    workspace_id text NOT NULL,
    canonical_memory_id text NOT NULL,
    input_revision bigint NOT NULL,
    organizer_input_json jsonb NOT NULL,
    organizer_input_sha256 text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    organizer_input_seq bigint NOT NULL,
    origin_kind text NOT NULL,
    origin_m01_seq bigint,
    memory_revision bigint NOT NULL,
    CONSTRAINT formal_memory_organizer_inputs_pkey PRIMARY KEY (workspace_id, canonical_memory_id, input_revision),
    CONSTRAINT formal_memory_organizer_input_seq_unique UNIQUE (workspace_id, organizer_input_seq),
    CONSTRAINT formal_memory_organizer_input_workspace_id_canonical_memor_key1 UNIQUE (workspace_id, canonical_memory_id, input_revision, organizer_input_sha256),
    CONSTRAINT formal_memory_organizer_input_workspace_id_canonical_memory_key UNIQUE (workspace_id, canonical_memory_id, organizer_input_sha256),
    CONSTRAINT formal_memory_organizer_input_seq_positive CHECK (organizer_input_seq > 0),
    CONSTRAINT formal_memory_organizer_inputs_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_memory_organizer_inputs_input_revision_check CHECK (input_revision > 0),
    CONSTRAINT formal_memory_organizer_inputs_organizer_input_json_check CHECK (jsonb_typeof(organizer_input_json) = 'object'::text),
    CONSTRAINT formal_memory_organizer_inputs_organizer_input_sha256_check CHECK (organizer_input_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_organizer_memory_revision_positive CHECK (memory_revision > 0),
    CONSTRAINT formal_memory_organizer_origin_kind_check CHECK (origin_kind = ANY (ARRAY['initial'::text, 'human_revision'::text, 'recovery'::text, 'error_replacement'::text])),
    CONSTRAINT formal_memory_organizer_origin_shape CHECK ((origin_kind = 'initial'::text) = (origin_m01_seq IS NOT NULL)),
    CONSTRAINT formal_memory_organizer_input_workspace_id_canonical_memor_fkey FOREIGN KEY (workspace_id, canonical_memory_id) REFERENCES yichen_xingshi.formal_memory_identity_registry(workspace_id, canonical_memory_id) ON DELETE RESTRICT
);

CREATE TABLE yichen_xingshi.formal_memory_source_receipts (
    workspace_id text NOT NULL,
    canonical_memory_id text NOT NULL,
    origin_m01_seq bigint NOT NULL,
    information_id text NOT NULL,
    final_hash text NOT NULL,
    journal_content_hash text NOT NULL,
    receipt_json jsonb NOT NULL,
    receipt_sha256 text NOT NULL,
    received_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_source_receipts_pkey PRIMARY KEY (workspace_id, canonical_memory_id),
    CONSTRAINT formal_memory_source_receipts_workspace_id_information_id_key UNIQUE (workspace_id, information_id),
    CONSTRAINT formal_memory_source_receipts_workspace_id_origin_m01_seq_key UNIQUE (workspace_id, origin_m01_seq),
    CONSTRAINT formal_memory_source_receipts_final_hash_check CHECK (final_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_source_receipts_journal_content_hash_check CHECK (journal_content_hash ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_source_receipts_origin_m01_seq_check CHECK (origin_m01_seq > 0),
    CONSTRAINT formal_memory_source_receipts_receipt_json_check CHECK (jsonb_typeof(receipt_json) = 'object'::text),
    CONSTRAINT formal_memory_source_receipts_receipt_sha256_check CHECK (receipt_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_source_receipts_received_at_unix_ms_check CHECK (received_at_unix_ms > 0),
    CONSTRAINT formal_memory_source_receipts_workspace_id_canonical_memor_fkey FOREIGN KEY (workspace_id, canonical_memory_id) REFERENCES yichen_xingshi.formal_memory_identity_registry(workspace_id, canonical_memory_id) ON DELETE RESTRICT
);

CREATE TABLE yichen_xingshi.formal_period_heads (
    workspace_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    head_run_id text NOT NULL,
    head_generation bigint NOT NULL,
    revision bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_period_heads_pkey PRIMARY KEY (workspace_id, task_kind, period_key),
    CONSTRAINT formal_period_heads_head_run_id_key UNIQUE (head_run_id),
    CONSTRAINT formal_period_heads_head_generation_check CHECK (head_generation > 0),
    CONSTRAINT formal_period_heads_revision_check CHECK (revision > 0),
    CONSTRAINT formal_period_heads_task_kind_check CHECK (task_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly_journal'::text, 'monthly_journal'::text, 'yearly_journal'::text, 'monthly_backup'::text])),
    CONSTRAINT formal_period_heads_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0),
    CONSTRAINT formal_period_heads_head_run_id_fkey FOREIGN KEY (head_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.formal_run_input_manifests (
    run_id text NOT NULL,
    workspace_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    source_kind text NOT NULL,
    m01_cutoff_seq bigint NOT NULL,
    organizer_input_cutoff_seq bigint NOT NULL,
    selection_rule_version integer NOT NULL,
    member_count bigint NOT NULL,
    manifest_sha256 text NOT NULL,
    last_organizer_input_seq bigint,
    last_memory_id text,
    last_memory_revision bigint,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_run_input_manifests_pkey PRIMARY KEY (run_id),
    CONSTRAINT formal_run_input_manifests_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_run_input_manifests_last_memory_revision_check CHECK (last_memory_revision > 0),
    CONSTRAINT formal_run_input_manifests_last_organizer_input_seq_check CHECK (last_organizer_input_seq > 0),
    CONSTRAINT formal_run_input_manifests_m01_cutoff_seq_check CHECK (m01_cutoff_seq >= 0),
    CONSTRAINT formal_run_input_manifests_manifest_sha256_check CHECK (manifest_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_run_input_manifests_member_count_check CHECK (member_count >= 0),
    CONSTRAINT formal_run_input_manifests_organizer_input_cutoff_seq_check CHECK (organizer_input_cutoff_seq >= 0),
    CONSTRAINT formal_run_input_manifests_period_key_check CHECK (char_length(period_key) >= 1 AND char_length(period_key) <= 160),
    CONSTRAINT formal_run_input_manifests_selection_rule_version_check CHECK (selection_rule_version = 1),
    CONSTRAINT formal_run_input_manifests_source_kind_check CHECK (source_kind = ANY (ARRAY['organizer_inputs'::text, 'host_business_results'::text])),
    CONSTRAINT formal_run_input_manifests_task_kind_check CHECK (task_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly_journal'::text, 'monthly_journal'::text, 'yearly_journal'::text])),
    CONSTRAINT formal_run_input_manifests_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.formal_run_source_activations (
    run_id text NOT NULL,
    workspace_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    status text NOT NULL,
    manifest_sha256 text NOT NULL,
    m01_cutoff_seq bigint NOT NULL,
    organizer_input_cutoff_seq bigint NOT NULL,
    last_organizer_input_seq bigint,
    last_memory_id text,
    last_memory_revision bigint,
    activated_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_run_source_activations_pkey PRIMARY KEY (run_id),
    CONSTRAINT formal_run_source_activations_activated_at_unix_ms_check CHECK (activated_at_unix_ms > 0),
    CONSTRAINT formal_run_source_activations_last_memory_revision_check CHECK (last_memory_revision > 0),
    CONSTRAINT formal_run_source_activations_last_organizer_input_seq_check CHECK (last_organizer_input_seq > 0),
    CONSTRAINT formal_run_source_activations_m01_cutoff_seq_check CHECK (m01_cutoff_seq >= 0),
    CONSTRAINT formal_run_source_activations_manifest_sha256_check CHECK (manifest_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_run_source_activations_organizer_input_cutoff_seq_check CHECK (organizer_input_cutoff_seq >= 0),
    CONSTRAINT formal_run_source_activations_status_check CHECK (status = ANY (ARRAY['completed'::text, 'completed_noop'::text])),
    CONSTRAINT formal_run_source_activations_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.formal_source_bindings (
    workspace_id text NOT NULL,
    binding_id text NOT NULL,
    run_id text NOT NULL,
    source_kind text NOT NULL,
    source_ref text NOT NULL,
    source_sha256 text NOT NULL,
    receipt_json jsonb NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_source_bindings_pkey PRIMARY KEY (binding_id),
    CONSTRAINT formal_source_bindings_run_id_key UNIQUE (run_id),
    CONSTRAINT formal_source_bindings_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_source_bindings_receipt_json_check CHECK (jsonb_typeof(receipt_json) = 'object'::text),
    CONSTRAINT formal_source_bindings_source_kind_check CHECK (source_kind = ANY (ARRAY['formal_memory_bundle'::text, 'host_business_bundle'::text])),
    CONSTRAINT formal_source_bindings_source_sha256_check CHECK (char_length(source_sha256) = 64),
    CONSTRAINT formal_source_bindings_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.formal_steps (
    run_id text NOT NULL,
    step_id text NOT NULL,
    step_kind text NOT NULL,
    status text NOT NULL,
    attempt integer NOT NULL,
    input_sha256 text NOT NULL,
    output_sha256 text,
    input_artifact_refs_json jsonb NOT NULL,
    output_artifact_ref text,
    beichen_run_id text,
    error_code text,
    started_at_unix_ms bigint NOT NULL,
    finished_at_unix_ms bigint,
    CONSTRAINT formal_steps_pkey PRIMARY KEY (run_id, step_id),
    CONSTRAINT formal_steps_run_id_step_kind_key UNIQUE (run_id, step_kind),
    CONSTRAINT formal_steps_attempt_check CHECK (attempt > 0),
    CONSTRAINT formal_steps_check CHECK (finished_at_unix_ms IS NULL OR finished_at_unix_ms >= started_at_unix_ms),
    CONSTRAINT formal_steps_input_artifact_refs_json_check CHECK (jsonb_typeof(input_artifact_refs_json) = 'array'::text),
    CONSTRAINT formal_steps_input_sha256_check CHECK (char_length(input_sha256) = 64),
    CONSTRAINT formal_steps_kind_check CHECK (step_kind = ANY (ARRAY['preflight'::text, 'source_manifest'::text, 'daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly_journal_write'::text, 'monthly_journal_write'::text, 'yearly_journal_write'::text, 'contribution_commit'::text, 'backup'::text, 'finalize'::text])),
    CONSTRAINT formal_steps_output_sha256_check CHECK (output_sha256 IS NULL OR char_length(output_sha256) = 64),
    CONSTRAINT formal_steps_started_at_unix_ms_check CHECK (started_at_unix_ms > 0),
    CONSTRAINT formal_steps_status_check CHECK (status = ANY (ARRAY['pending'::text, 'running'::text, 'blocked'::text, 'completed'::text, 'completed_noop'::text, 'failed'::text, 'cancelled'::text])),
    CONSTRAINT formal_steps_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.incremental_backup_segments (
    segment_id text NOT NULL,
    workspace_id text NOT NULL,
    run_id text,
    period_key text NOT NULL,
    first_change_seq bigint NOT NULL,
    last_change_seq bigint NOT NULL,
    change_count bigint NOT NULL,
    storage_ref text NOT NULL,
    payload_sha256 text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT incremental_backup_segments_pkey PRIMARY KEY (segment_id),
    CONSTRAINT incremental_backup_segments_workspace_id_run_id_key UNIQUE (workspace_id, run_id),
    CONSTRAINT incremental_backup_segments_change_count_check CHECK (change_count >= 0),
    CONSTRAINT incremental_backup_segments_check CHECK (last_change_seq >= first_change_seq),
    CONSTRAINT incremental_backup_segments_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT incremental_backup_segments_first_change_seq_check CHECK (first_change_seq >= 0),
    CONSTRAINT incremental_backup_segments_payload_sha256_check CHECK (char_length(payload_sha256) = 64),
    CONSTRAINT incremental_backup_segments_segment_id_check CHECK (char_length(segment_id) >= 1 AND char_length(segment_id) <= 160),
    CONSTRAINT incremental_backup_segments_storage_ref_check CHECK (char_length(storage_ref) >= 1 AND char_length(storage_ref) <= 4096),
    CONSTRAINT incremental_backup_segments_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.monthly_journals (
    workspace_id text NOT NULL,
    journal_id text NOT NULL,
    title text NOT NULL,
    content text NOT NULL,
    last_month_plan_review text,
    new_month_plan text,
    month_start text NOT NULL,
    month_end text NOT NULL,
    source_refs_json jsonb NOT NULL,
    origin_run_id text,
    origin_step_id text,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT monthly_journals_pkey PRIMARY KEY (workspace_id, journal_id),
    CONSTRAINT monthly_journals_origin_run_id_origin_step_id_key UNIQUE (origin_run_id, origin_step_id),
    CONSTRAINT monthly_journals_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT monthly_journals_content_check CHECK (btrim(content) <> '' AND char_length(content) <= 65536),
    CONSTRAINT monthly_journals_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT monthly_journals_optional_plan_check CHECK ((last_month_plan_review IS NULL OR btrim(last_month_plan_review) <> '') AND (new_month_plan IS NULL OR btrim(new_month_plan) <> '')),
    CONSTRAINT monthly_journals_origin_shape CHECK (origin_run_id IS NULL AND origin_step_id IS NULL OR origin_run_id IS NOT NULL AND origin_step_id IS NOT NULL),
    CONSTRAINT monthly_journals_revision_check CHECK (revision > 0),
    CONSTRAINT monthly_journals_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text),
    CONSTRAINT monthly_journals_title_check CHECK (btrim(title) <> '' AND char_length(title) <= 2048),
    CONSTRAINT monthly_journals_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.organizer_plan_run_bindings (
    plan_id text NOT NULL,
    workspace_id text NOT NULL,
    claim_lease_id text NOT NULL,
    run_id text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT organizer_plan_run_bindings_pkey PRIMARY KEY (plan_id, claim_lease_id),
    CONSTRAINT organizer_plan_run_bindings_run_id_key UNIQUE (run_id),
    CONSTRAINT organizer_plan_run_bindings_claim_lease_id_check CHECK (char_length(claim_lease_id) >= 1 AND char_length(claim_lease_id) <= 160),
    CONSTRAINT organizer_plan_run_bindings_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT organizer_plan_run_bindings_workspace_id_check CHECK (char_length(workspace_id) >= 1 AND char_length(workspace_id) <= 160),
    CONSTRAINT organizer_plan_run_bindings_plan_id_fkey FOREIGN KEY (plan_id) REFERENCES yichen_xingshi.organizer_plans(plan_id),
    CONSTRAINT organizer_plan_run_bindings_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.organizer_receipts (
    receipt_id text NOT NULL,
    plan_id text NOT NULL,
    workspace_id text NOT NULL,
    claim_lease_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    status text NOT NULL,
    result_json jsonb NOT NULL,
    result_sha256 text NOT NULL,
    completed_at_unix_ms bigint NOT NULL,
    CONSTRAINT organizer_receipts_pkey PRIMARY KEY (receipt_id),
    CONSTRAINT organizer_receipts_claim_lease_id_check CHECK (char_length(claim_lease_id) >= 1 AND char_length(claim_lease_id) <= 160),
    CONSTRAINT organizer_receipts_completed_at_unix_ms_check CHECK (completed_at_unix_ms > 0),
    CONSTRAINT organizer_receipts_receipt_id_check CHECK (char_length(receipt_id) >= 1 AND char_length(receipt_id) <= 160),
    CONSTRAINT organizer_receipts_result_json_check CHECK (jsonb_typeof(result_json) = 'object'::text),
    CONSTRAINT organizer_receipts_result_sha256_check CHECK (char_length(result_sha256) = 64),
    CONSTRAINT organizer_receipts_status_check CHECK (status = ANY (ARRAY['completed'::text, 'completed_noop'::text, 'failed'::text])),
    CONSTRAINT organizer_receipts_task_kind_check CHECK (task_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly'::text, 'monthly'::text, 'yearly'::text, 'monthly_backup'::text])),
    CONSTRAINT organizer_receipts_plan_id_fkey FOREIGN KEY (plan_id) REFERENCES yichen_xingshi.organizer_plans(plan_id)
);

CREATE TABLE yichen_xingshi.relationship_records (
    workspace_id text NOT NULL,
    record_id text NOT NULL,
    occurred_week text NOT NULL,
    source_refs_json jsonb NOT NULL,
    origin_run_id text,
    origin_step_id text,
    origin_item_index integer,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    person_id text NOT NULL,
    objective_identity_attributes_json jsonb NOT NULL,
    channel_identity_index_json jsonb NOT NULL,
    objective_relationships_json jsonb NOT NULL,
    subjective_relationships_json jsonb NOT NULL,
    subjective_affinity smallint NOT NULL,
    knowledge_and_experiences_json jsonb NOT NULL,
    long_term_summary text NOT NULL,
    temporary_notes text,
    person_relationships_json jsonb DEFAULT '[]'::jsonb NOT NULL,
    permission_group_id text DEFAULT 'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP'::text NOT NULL,
    creation_provenance_kind text DEFAULT 'formal_run'::text NOT NULL,
    creation_bootstrap_ref text,
    CONSTRAINT relationship_records_pkey PRIMARY KEY (workspace_id, record_id),
    CONSTRAINT relationship_records_origin_run_id_origin_step_id_origin_it_key UNIQUE (origin_run_id, origin_step_id, origin_item_index),
    CONSTRAINT relationship_records_person_id_key UNIQUE (workspace_id, person_id),
    CONSTRAINT relationship_records_record_person_key UNIQUE (workspace_id, record_id, person_id),
    CONSTRAINT relationship_records_authoritative_json_check CHECK (jsonb_typeof(objective_identity_attributes_json) = 'object'::text AND objective_identity_attributes_json <> '{}'::jsonb AND jsonb_typeof(channel_identity_index_json) = 'object'::text AND channel_identity_index_json <> '{}'::jsonb AND jsonb_typeof(objective_relationships_json) = 'array'::text AND jsonb_typeof(subjective_relationships_json) = 'array'::text AND jsonb_typeof(knowledge_and_experiences_json) = 'array'::text AND jsonb_typeof(person_relationships_json) = 'array'::text AND subjective_affinity >= '-100'::integer AND subjective_affinity <= 200),
    CONSTRAINT relationship_records_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT relationship_records_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT relationship_records_creation_provenance_check CHECK (creation_provenance_kind = 'formal_run'::text AND creation_bootstrap_ref IS NULL AND origin_run_id IS NOT NULL OR creation_provenance_kind = 'system_bootstrap'::text AND creation_bootstrap_ref ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT relationship_records_long_term_summary_check CHECK (btrim(long_term_summary) <> '' AND char_length(long_term_summary) <= 1024),
    CONSTRAINT relationship_records_origin_item_index_check CHECK (origin_item_index >= 0),
    CONSTRAINT relationship_records_origin_shape CHECK (origin_run_id IS NULL AND origin_step_id IS NULL AND origin_item_index IS NULL OR origin_run_id IS NOT NULL AND origin_step_id IS NOT NULL AND origin_item_index IS NOT NULL),
    CONSTRAINT relationship_records_permission_group_id_check CHECK (permission_group_id ~ '^PGR_[0-9A-HJKMNP-TV-Z]{26}$'::text),
    CONSTRAINT relationship_records_revision_check CHECK (revision > 0),
    CONSTRAINT relationship_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT relationship_records_temporary_notes_check CHECK (temporary_notes IS NULL OR btrim(temporary_notes) <> ''),
    CONSTRAINT relationship_records_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id),
    CONSTRAINT relationship_records_person_identity_fk FOREIGN KEY (workspace_id, person_id) REFERENCES yichen_xingshi.relationship_person_identity_registry(workspace_id, person_id)
);

CREATE TABLE yichen_xingshi.run_receipts (
    receipt_id text NOT NULL,
    run_id text NOT NULL,
    status text NOT NULL,
    barrier_summary_json jsonb NOT NULL,
    commit_ids_json jsonb NOT NULL,
    result_json jsonb NOT NULL,
    result_sha256 text NOT NULL,
    completed_at_unix_ms bigint NOT NULL,
    CONSTRAINT run_receipts_pkey PRIMARY KEY (receipt_id),
    CONSTRAINT run_receipts_run_id_key UNIQUE (run_id),
    CONSTRAINT run_receipts_barrier_summary_json_check CHECK (jsonb_typeof(barrier_summary_json) = 'object'::text),
    CONSTRAINT run_receipts_commit_ids_json_check CHECK (jsonb_typeof(commit_ids_json) = 'array'::text),
    CONSTRAINT run_receipts_completed_at_unix_ms_check CHECK (completed_at_unix_ms > 0),
    CONSTRAINT run_receipts_result_sha256_check CHECK (char_length(result_sha256) = 64),
    CONSTRAINT run_receipts_status_check CHECK (status = ANY (ARRAY['completed'::text, 'completed_noop'::text])),
    CONSTRAINT run_receipts_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.weekly_journals (
    workspace_id text NOT NULL,
    journal_id text NOT NULL,
    title text NOT NULL,
    content text NOT NULL,
    week_start text NOT NULL,
    week_end text NOT NULL,
    source_refs_json jsonb NOT NULL,
    origin_run_id text,
    origin_step_id text,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT weekly_journals_pkey PRIMARY KEY (workspace_id, journal_id),
    CONSTRAINT weekly_journals_origin_run_id_origin_step_id_key UNIQUE (origin_run_id, origin_step_id),
    CONSTRAINT weekly_journals_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT weekly_journals_content_check CHECK (btrim(content) <> '' AND char_length(content) <= 65536),
    CONSTRAINT weekly_journals_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT weekly_journals_origin_shape CHECK (origin_run_id IS NULL AND origin_step_id IS NULL OR origin_run_id IS NOT NULL AND origin_step_id IS NOT NULL),
    CONSTRAINT weekly_journals_revision_check CHECK (revision > 0),
    CONSTRAINT weekly_journals_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text),
    CONSTRAINT weekly_journals_title_check CHECK (btrim(title) <> '' AND char_length(title) <= 2048),
    CONSTRAINT weekly_journals_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.yearly_journals (
    workspace_id text NOT NULL,
    journal_id text NOT NULL,
    title text NOT NULL,
    content text NOT NULL,
    year_start text NOT NULL,
    year_end text NOT NULL,
    source_refs_json jsonb NOT NULL,
    origin_run_id text,
    origin_step_id text,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT yearly_journals_pkey PRIMARY KEY (workspace_id, journal_id),
    CONSTRAINT yearly_journals_origin_run_id_origin_step_id_key UNIQUE (origin_run_id, origin_step_id),
    CONSTRAINT yearly_journals_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT yearly_journals_content_check CHECK (btrim(content) <> '' AND char_length(content) <= 65536),
    CONSTRAINT yearly_journals_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT yearly_journals_origin_shape CHECK (origin_run_id IS NULL AND origin_step_id IS NULL OR origin_run_id IS NOT NULL AND origin_step_id IS NOT NULL),
    CONSTRAINT yearly_journals_revision_check CHECK (revision > 0),
    CONSTRAINT yearly_journals_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text),
    CONSTRAINT yearly_journals_title_check CHECK (btrim(title) <> '' AND char_length(title) <= 2048),
    CONSTRAINT yearly_journals_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.commit_receipts (
    commit_id text NOT NULL,
    run_id text NOT NULL,
    step_id text NOT NULL,
    output_sha256 text NOT NULL,
    row_counts_json jsonb NOT NULL,
    commit_sha256 text NOT NULL,
    committed_at_unix_ms bigint NOT NULL,
    CONSTRAINT commit_receipts_pkey PRIMARY KEY (commit_id),
    CONSTRAINT commit_receipts_run_id_step_id_output_sha256_key UNIQUE (run_id, step_id, output_sha256),
    CONSTRAINT commit_receipts_commit_sha256_check CHECK (char_length(commit_sha256) = 64),
    CONSTRAINT commit_receipts_committed_at_unix_ms_check CHECK (committed_at_unix_ms > 0),
    CONSTRAINT commit_receipts_output_sha256_check CHECK (char_length(output_sha256) = 64),
    CONSTRAINT commit_receipts_row_counts_json_check CHECK (jsonb_typeof(row_counts_json) = 'object'::text),
    CONSTRAINT commit_receipts_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id),
    CONSTRAINT commit_receipts_run_id_step_id_fkey FOREIGN KEY (run_id, step_id) REFERENCES yichen_xingshi.formal_steps(run_id, step_id)
);

CREATE TABLE yichen_xingshi.formal_memory_revisions (
    workspace_id text NOT NULL,
    canonical_memory_id text NOT NULL,
    revision bigint NOT NULL,
    organizer_input_revision bigint NOT NULL,
    organizer_input_sha256 text NOT NULL,
    zones_sha256 text NOT NULL,
    revision_json jsonb NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_memory_revisions_pkey PRIMARY KEY (workspace_id, canonical_memory_id, revision),
    CONSTRAINT formal_memory_revisions_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT formal_memory_revisions_organizer_input_revision_check CHECK (organizer_input_revision > 0),
    CONSTRAINT formal_memory_revisions_organizer_input_sha256_check CHECK (organizer_input_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_revisions_revision_check CHECK (revision > 0),
    CONSTRAINT formal_memory_revisions_revision_json_check CHECK (jsonb_typeof(revision_json) = 'object'::text),
    CONSTRAINT formal_memory_revisions_zones_sha256_check CHECK (zones_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_memory_revisions_workspace_id_canonical_memory_id_fkey FOREIGN KEY (workspace_id, canonical_memory_id) REFERENCES yichen_xingshi.formal_memory_identity_registry(workspace_id, canonical_memory_id) ON DELETE RESTRICT,
    CONSTRAINT formal_memory_revisions_workspace_id_canonical_memory_id_o_fkey FOREIGN KEY (workspace_id, canonical_memory_id, organizer_input_revision, organizer_input_sha256) REFERENCES yichen_xingshi.formal_memory_organizer_inputs(workspace_id, canonical_memory_id, input_revision, organizer_input_sha256) ON DELETE RESTRICT
);

CREATE TABLE yichen_xingshi.formal_run_input_consumptions (
    workspace_id text NOT NULL,
    period_kind text NOT NULL,
    organizer_input_seq bigint NOT NULL,
    run_id text NOT NULL,
    disposition text NOT NULL,
    consumed_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_run_input_consumptions_pkey PRIMARY KEY (workspace_id, period_kind, organizer_input_seq),
    CONSTRAINT formal_run_input_consumptions_consumed_at_unix_ms_check CHECK (consumed_at_unix_ms > 0),
    CONSTRAINT formal_run_input_consumptions_disposition_check CHECK (disposition = ANY (ARRAY['consumed'::text, 'not_applicable'::text])),
    CONSTRAINT formal_run_input_consumptions_organizer_input_seq_check CHECK (organizer_input_seq > 0),
    CONSTRAINT formal_run_input_consumptions_period_kind_check CHECK (period_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly_journal'::text])),
    CONSTRAINT formal_run_input_consumptions_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_run_source_activations(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.formal_run_input_manifest_members (
    run_id text NOT NULL,
    organizer_input_seq bigint NOT NULL,
    canonical_memory_id text NOT NULL,
    memory_revision bigint NOT NULL,
    origin_kind text NOT NULL,
    origin_m01_seq bigint,
    organizer_input_sha256 text NOT NULL,
    member_sha256 text NOT NULL,
    CONSTRAINT formal_run_input_manifest_members_pkey PRIMARY KEY (run_id, organizer_input_seq),
    CONSTRAINT formal_run_input_manifest_members_member_sha256_check CHECK (member_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_run_input_manifest_members_memory_revision_check CHECK (memory_revision > 0),
    CONSTRAINT formal_run_input_manifest_members_organizer_input_seq_check CHECK (organizer_input_seq > 0),
    CONSTRAINT formal_run_input_manifest_members_organizer_input_sha256_check CHECK (organizer_input_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_run_input_manifest_members_origin_kind_check CHECK (origin_kind = ANY (ARRAY['initial'::text, 'human_revision'::text, 'recovery'::text, 'error_replacement'::text])),
    CONSTRAINT formal_run_input_manifest_members_origin_m01_seq_check CHECK (origin_m01_seq > 0),
    CONSTRAINT formal_run_input_manifest_members_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_run_input_manifests(run_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.incremental_backup_manifests (
    manifest_id text NOT NULL,
    workspace_id text NOT NULL,
    segment_id text NOT NULL,
    previous_segment_id text,
    manifest_json jsonb NOT NULL,
    manifest_sha256 text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT incremental_backup_manifests_pkey PRIMARY KEY (manifest_id),
    CONSTRAINT incremental_backup_manifests_segment_id_key UNIQUE (segment_id),
    CONSTRAINT incremental_backup_manifests_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT incremental_backup_manifests_manifest_id_check CHECK (char_length(manifest_id) >= 1 AND char_length(manifest_id) <= 160),
    CONSTRAINT incremental_backup_manifests_manifest_json_check CHECK (jsonb_typeof(manifest_json) = 'object'::text),
    CONSTRAINT incremental_backup_manifests_manifest_sha256_check CHECK (char_length(manifest_sha256) = 64),
    CONSTRAINT incremental_backup_manifests_previous_segment_id_fkey FOREIGN KEY (previous_segment_id) REFERENCES yichen_xingshi.incremental_backup_segments(segment_id),
    CONSTRAINT incremental_backup_manifests_segment_id_fkey FOREIGN KEY (segment_id) REFERENCES yichen_xingshi.incremental_backup_segments(segment_id)
);

CREATE TABLE yichen_xingshi.organizer_period_progress (
    workspace_id text NOT NULL,
    task_kind text NOT NULL,
    period_key text NOT NULL,
    cutoff_end_unix_ms bigint NOT NULL,
    status text NOT NULL,
    receipt_id text NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    source_run_id text,
    m01_cutoff_seq bigint,
    organizer_input_cutoff_seq bigint,
    source_manifest_sha256 text,
    last_organizer_input_seq bigint,
    last_memory_id text,
    last_memory_revision bigint,
    CONSTRAINT organizer_period_progress_pkey PRIMARY KEY (workspace_id, task_kind, period_key),
    CONSTRAINT organizer_period_progress_receipt_id_key UNIQUE (receipt_id),
    CONSTRAINT organizer_period_progress_cutoff_end_unix_ms_check CHECK (cutoff_end_unix_ms > 0),
    CONSTRAINT organizer_period_progress_status_check CHECK (status = ANY (ARRAY['completed'::text, 'completed_noop'::text])),
    CONSTRAINT organizer_period_progress_task_kind_check CHECK (task_kind = ANY (ARRAY['daily_event'::text, 'daily_cognition_and_temporary_knowledge'::text, 'daily_relationship_and_organization'::text, 'weekly'::text, 'monthly'::text, 'yearly'::text, 'monthly_backup'::text])),
    CONSTRAINT organizer_period_progress_updated_at_unix_ms_check CHECK (updated_at_unix_ms > 0),
    CONSTRAINT organizer_period_progress_receipt_id_fkey FOREIGN KEY (receipt_id) REFERENCES yichen_xingshi.organizer_receipts(receipt_id)
);

CREATE TABLE yichen_xingshi.relationship_account_bindings (
    workspace_id text NOT NULL,
    account_key text NOT NULL,
    account_value text NOT NULL,
    record_id text NOT NULL,
    person_id text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    CONSTRAINT relationship_account_bindings_pkey PRIMARY KEY (workspace_id, account_key),
    CONSTRAINT relationship_account_bindings_account_key_check CHECK (char_length(account_key) >= 1 AND char_length(account_key) <= 160),
    CONSTRAINT relationship_account_bindings_account_value_check CHECK (char_length(account_value) >= 1 AND char_length(account_value) <= 2048),
    CONSTRAINT relationship_account_bindings_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT relationship_account_bindings_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT relationship_account_bindings_workspace_record_person_fkey FOREIGN KEY (workspace_id, record_id, person_id) REFERENCES yichen_xingshi.relationship_records(workspace_id, record_id, person_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.relationship_person_edges (
    workspace_id text NOT NULL,
    source_record_id text NOT NULL,
    target_record_id text NOT NULL,
    relation_labels_json jsonb NOT NULL,
    source_refs_json jsonb NOT NULL,
    origin_run_id text,
    origin_step_id text,
    origin_item_index integer,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    mutation_id text,
    CONSTRAINT relationship_person_edges_pkey PRIMARY KEY (workspace_id, source_record_id, target_record_id),
    CONSTRAINT relationship_person_edges_origin_run_id_origin_step_id_orig_key UNIQUE (origin_run_id, origin_step_id, origin_item_index),
    CONSTRAINT relationship_person_edges_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT relationship_person_edges_check1 CHECK (source_record_id <> target_record_id),
    CONSTRAINT relationship_person_edges_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT relationship_person_edges_mutation_id_check CHECK (mutation_id IS NULL OR char_length(mutation_id) >= 1 AND char_length(mutation_id) <= 160),
    CONSTRAINT relationship_person_edges_origin_item_index_check CHECK (origin_item_index >= 0),
    CONSTRAINT relationship_person_edges_origin_shape CHECK (origin_run_id IS NULL AND origin_step_id IS NULL AND origin_item_index IS NULL OR origin_run_id IS NOT NULL AND origin_step_id IS NOT NULL AND origin_item_index IS NOT NULL),
    CONSTRAINT relationship_person_edges_relation_labels_json_check CHECK (jsonb_typeof(relation_labels_json) = 'array'::text AND jsonb_array_length(relation_labels_json) > 0),
    CONSTRAINT relationship_person_edges_revision_check CHECK (revision > 0),
    CONSTRAINT relationship_person_edges_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT relationship_person_edges_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id),
    CONSTRAINT relationship_person_edges_workspace_id_source_record_id_fkey FOREIGN KEY (workspace_id, source_record_id) REFERENCES yichen_xingshi.relationship_records(workspace_id, record_id) ON DELETE CASCADE,
    CONSTRAINT relationship_person_edges_workspace_id_target_record_id_fkey FOREIGN KEY (workspace_id, target_record_id) REFERENCES yichen_xingshi.relationship_records(workspace_id, record_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.social_organization_memberships (
    workspace_id text NOT NULL,
    organization_id text NOT NULL,
    person_record_id text NOT NULL,
    relation_label text NOT NULL,
    notes text,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    source_refs_json jsonb NOT NULL,
    CONSTRAINT social_organization_memberships_pkey PRIMARY KEY (workspace_id, organization_id, person_record_id),
    CONSTRAINT social_organization_memberships_check CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CONSTRAINT social_organization_memberships_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT social_organization_memberships_notes_check CHECK (notes IS NULL OR btrim(notes) <> ''),
    CONSTRAINT social_organization_memberships_relation_label_check CHECK (btrim(relation_label) <> '' AND char_length(relation_label) <= 2048),
    CONSTRAINT social_organization_memberships_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0),
    CONSTRAINT social_organization_membershi_workspace_id_organization_id_fkey FOREIGN KEY (workspace_id, organization_id) REFERENCES yichen_xingshi.social_organizations(workspace_id, organization_id) ON DELETE CASCADE,
    CONSTRAINT social_organization_membershi_workspace_id_person_record_i_fkey FOREIGN KEY (workspace_id, person_record_id) REFERENCES yichen_xingshi.relationship_records(workspace_id, record_id) ON DELETE CASCADE
);

CREATE TABLE yichen_xingshi.cognition_revision_ledger (
    workspace_id text NOT NULL,
    revision_id text NOT NULL,
    new_cognition_id text,
    new_cognition_payload_json jsonb,
    all_old_refs_json jsonb NOT NULL,
    model_judgment text NOT NULL,
    model_reasoning text,
    operations_json jsonb NOT NULL,
    origin_run_id text NOT NULL,
    origin_step_id text NOT NULL,
    origin_item_index integer NOT NULL,
    commit_id text NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    CONSTRAINT cognition_revision_ledger_pkey PRIMARY KEY (workspace_id, revision_id),
    CONSTRAINT cognition_revision_ledger_origin_run_id_origin_step_id_orig_key UNIQUE (origin_run_id, origin_step_id, origin_item_index),
    CONSTRAINT cognition_revision_ledger_all_old_refs_json_check CHECK (jsonb_typeof(all_old_refs_json) = 'array'::text),
    CONSTRAINT cognition_revision_ledger_check CHECK ((new_cognition_id IS NULL) = (new_cognition_payload_json IS NULL)),
    CONSTRAINT cognition_revision_ledger_created_at_unix_ms_check CHECK (created_at_unix_ms > 0),
    CONSTRAINT cognition_revision_ledger_new_cognition_payload_json_check CHECK (new_cognition_payload_json IS NULL OR jsonb_typeof(new_cognition_payload_json) = 'object'::text),
    CONSTRAINT cognition_revision_ledger_operations_json_check CHECK (jsonb_typeof(operations_json) = 'array'::text),
    CONSTRAINT cognition_revision_ledger_origin_item_index_check CHECK (origin_item_index >= 0),
    CONSTRAINT cognition_revision_ledger_commit_id_fkey FOREIGN KEY (commit_id) REFERENCES yichen_xingshi.commit_receipts(commit_id) DEFERRABLE INITIALLY DEFERRED,
    CONSTRAINT cognition_revision_ledger_origin_run_id_fkey FOREIGN KEY (origin_run_id) REFERENCES yichen_xingshi.formal_runs(run_id)
);

CREATE TABLE yichen_xingshi.formal_staged_commit_payloads (
    commit_id text NOT NULL,
    run_id text NOT NULL,
    workspace_id text NOT NULL,
    proposal_envelopes_json jsonb NOT NULL,
    payload_sha256 text NOT NULL,
    expected_cognition_epoch bigint,
    staged_at_unix_ms bigint NOT NULL,
    CONSTRAINT formal_staged_commit_payloads_pkey PRIMARY KEY (commit_id),
    CONSTRAINT formal_staged_commit_payloads_run_id_commit_id_key UNIQUE (run_id, commit_id),
    CONSTRAINT formal_staged_commit_payloads_expected_cognition_epoch_check CHECK (expected_cognition_epoch >= 0),
    CONSTRAINT formal_staged_commit_payloads_payload_sha256_check CHECK (payload_sha256 ~ '^[0-9a-f]{64}$'::text),
    CONSTRAINT formal_staged_commit_payloads_proposal_envelopes_json_check CHECK (jsonb_typeof(proposal_envelopes_json) = 'array'::text),
    CONSTRAINT formal_staged_commit_payloads_staged_at_unix_ms_check CHECK (staged_at_unix_ms > 0),
    CONSTRAINT formal_staged_commit_payloads_commit_id_fkey FOREIGN KEY (commit_id) REFERENCES yichen_xingshi.commit_receipts(commit_id) ON DELETE CASCADE,
    CONSTRAINT formal_staged_commit_payloads_run_id_fkey FOREIGN KEY (run_id) REFERENCES yichen_xingshi.formal_runs(run_id) ON DELETE CASCADE
);

CREATE FUNCTION yichen_xingshi.assert_formal_memory_identity_key_unique()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_TABLE_NAME = 'formal_memory_identity_aliases' THEN
        IF EXISTS (
            SELECT 1
            FROM yichen_xingshi.formal_memory_identity_registry AS identity
            WHERE identity.workspace_id = NEW.workspace_id
              AND identity.canonical_memory_id = NEW.alias_id
              AND identity.canonical_memory_id <> NEW.canonical_memory_id
        ) THEN
            RAISE EXCEPTION 'formal memory identity key collision';
        END IF;
    ELSIF EXISTS (
        SELECT 1
        FROM yichen_xingshi.formal_memory_identity_aliases AS alias
        WHERE alias.workspace_id = NEW.workspace_id
          AND alias.alias_id = NEW.canonical_memory_id
          AND alias.canonical_memory_id <> NEW.canonical_memory_id
    ) THEN
        RAISE EXCEPTION 'formal memory identity key collision';
    END IF;
    RETURN NEW;
END;
$function$;


CREATE FUNCTION yichen_xingshi.ensure_formal_memory_partition(p_experienced_at_unix_ms bigint)
 RETURNS text
 LANGUAGE plpgsql
AS $function$
DECLARE
    month_start timestamp;
    month_end timestamp;
    range_start bigint;
    range_end bigint;
    partition_name text;
BEGIN
    IF p_experienced_at_unix_ms <= 0 THEN
        RAISE EXCEPTION 'invalid formal memory experienced_at';
    END IF;
    month_start := date_trunc(
        'month',
        to_timestamp(p_experienced_at_unix_ms::numeric / 1000) AT TIME ZONE 'UTC'
    );
    month_end := month_start + INTERVAL '1 month';
    range_start := floor(extract(epoch FROM (month_start AT TIME ZONE 'UTC')) * 1000)::bigint;
    range_end := floor(extract(epoch FROM (month_end AT TIME ZONE 'UTC')) * 1000)::bigint;
    partition_name := 'formal_memory_records_' || to_char(month_start, 'YYYYMM');
    PERFORM pg_advisory_xact_lock(
        hashtextextended('xingshi-formal-memory-partition:' || partition_name, 0)
    );
    EXECUTE format(
        'CREATE TABLE IF NOT EXISTS yichen_xingshi.%I PARTITION OF '
        || 'yichen_xingshi.formal_memory_records FOR VALUES FROM (%s) TO (%s)',
        partition_name, range_start, range_end
    );
    RETURN partition_name;
END;
$function$;


CREATE FUNCTION yichen_xingshi.protect_relationship_creation_provenance()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF OLD.creation_provenance_kind IS DISTINCT FROM NEW.creation_provenance_kind
       OR OLD.creation_bootstrap_ref IS DISTINCT FROM NEW.creation_bootstrap_ref THEN
        RAISE EXCEPTION 'relationship creation provenance is immutable';
    END IF;
    RETURN NEW;
END;
$function$;


CREATE FUNCTION yichen_xingshi.protect_relationship_person_identity()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'person identities are never reusable';
    END IF;
    IF OLD.workspace_id <> NEW.workspace_id
       OR OLD.person_id <> NEW.person_id
       OR OLD.identity_kind <> NEW.identity_kind
       OR OLD.created_at_unix_ms <> NEW.created_at_unix_ms
       OR OLD.lifecycle_status <> 'active'
       OR NEW.lifecycle_status <> 'tombstoned'
       OR OLD.tombstoned_at_unix_ms IS NOT NULL
       OR NEW.tombstoned_at_unix_ms IS NULL THEN
        RAISE EXCEPTION 'person identity registry is immutable except one-way tombstoning';
    END IF;
    RETURN NEW;
END $function$;


CREATE FUNCTION yichen_xingshi.record_backup_change()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
DECLARE
    payload jsonb;
    workspace text;
    stable_key text;
    logical_table text;
BEGIN
    IF TG_OP = 'DELETE' THEN payload := to_jsonb(OLD); ELSE payload := to_jsonb(NEW); END IF;
    workspace := payload ->> 'workspace_id';
    IF workspace IS NULL OR workspace = '' THEN RETURN COALESCE(NEW, OLD); END IF;
    logical_table := CASE
        WHEN TG_TABLE_NAME LIKE 'formal_memory_records_%' THEN 'formal_memory_records'
        ELSE TG_TABLE_NAME
    END;
    stable_key := CASE logical_table
        WHEN 'formal_memory_records' THEN jsonb_build_array(
            payload ->> 'experienced_at_unix_ms', payload ->> 'memory_id'
        )::text
        WHEN 'formal_memory_organizer_inputs' THEN jsonb_build_array(
            payload ->> 'canonical_memory_id', payload ->> 'input_revision'
        )::text
        WHEN 'formal_memory_revisions' THEN jsonb_build_array(
            payload ->> 'canonical_memory_id', payload ->> 'revision'
        )::text
        WHEN 'organizer_plan_run_bindings' THEN jsonb_build_array(
            payload ->> 'plan_id', payload ->> 'claim_lease_id'
        )::text
        WHEN 'formal_steps' THEN jsonb_build_array(
            payload ->> 'run_id', payload ->> 'step_id'
        )::text
        WHEN 'formal_barriers' THEN jsonb_build_array(
            payload ->> 'run_id', payload ->> 'barrier_id'
        )::text
        WHEN 'formal_run_input_manifest_members' THEN jsonb_build_array(
            payload ->> 'run_id', payload ->> 'organizer_input_seq'
        )::text
        WHEN 'formal_run_input_consumptions' THEN jsonb_build_array(
            payload ->> 'period_kind', payload ->> 'organizer_input_seq'
        )::text
        WHEN 'social_organization_memberships' THEN jsonb_build_array(
            payload ->> 'organization_id', payload ->> 'person_record_id'
        )::text
        ELSE COALESCE(
            payload ->> 'memory_id', payload ->> 'canonical_memory_id',
            payload ->> 'information_id', payload ->> 'alias_id',
            payload ->> 'run_id', payload ->> 'binding_id', payload ->> 'commit_id',
            payload ->> 'knowledge_id', payload ->> 'organization_id',
            payload ->> 'person_id', payload ->> 'log_id', payload ->> 'plan_id',
            payload ->> 'receipt_id', payload ->> 'mutation_id',
            payload ->> 'record_id', payload ->> 'cognition_id',
            payload ->> 'revision_id', payload ->> 'journal_id',
            payload ->> 'workspace_local_date', payload ->> 'workspace_id'
        )
    END;
    IF stable_key IS NULL OR stable_key = '' THEN
        RAISE EXCEPTION 'backup change lacks stable key for table %', logical_table;
    END IF;
    IF logical_table IN (
        'formal_memory_records',
        'formal_memory_organizer_inputs',
        'formal_memory_revisions',
        'formal_memory_source_receipts'
    ) THEN
        DELETE FROM yichen_xingshi.backup_change_ledger AS ledger
        WHERE ledger.workspace_id = workspace
          AND ledger.table_name = logical_table
          AND ledger.row_key = stable_key
          AND ledger.change_seq > COALESCE((
              SELECT cursor.last_change_seq
              FROM yichen_xingshi.incremental_backup_cursors AS cursor
              WHERE cursor.workspace_id = workspace
          ), 0);
    END IF;
    INSERT INTO yichen_xingshi.backup_change_ledger
        (workspace_id, table_name, operation, row_key, row_json, changed_at_unix_ms)
    VALUES (
        workspace, logical_table, lower(TG_OP), stable_key, payload,
        floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint
    );
    RETURN COALESCE(NEW, OLD);
END;
$function$;


CREATE UNIQUE INDEX relationship_records_bootstrap_ref_once ON yichen_xingshi.relationship_records USING btree (workspace_id, creation_bootstrap_ref) WHERE (creation_provenance_kind = 'system_bootstrap'::text);

CREATE INDEX xingshi_backup_change_ledger_workspace_idx ON yichen_xingshi.backup_change_ledger USING btree (workspace_id, change_seq);

CREATE UNIQUE INDEX xingshi_backup_receipts_run_id_idx ON yichen_xingshi.backup_receipts USING btree (run_id);

CREATE INDEX xingshi_business_mutation_target_idx ON yichen_xingshi.business_mutation_receipts USING btree (workspace_id, dataset, record_id, action);

CREATE INDEX xingshi_cognition_workspace_epoch_lookup_idx ON yichen_xingshi.cognition_workspace_epochs USING btree (workspace_id, current_set_epoch);

CREATE INDEX xingshi_cognition_workspace_epoch_update_idx ON yichen_xingshi.cognition_workspace_epochs USING btree (workspace_id, updated_at_unix_ms);

CREATE INDEX xingshi_formal_memory_canonical_idx ON ONLY yichen_xingshi.formal_memory_records USING btree (workspace_id, canonical_memory_id, experienced_at_unix_ms) WHERE (canonical_memory_id IS NOT NULL);

CREATE INDEX xingshi_formal_memory_context_idx ON ONLY yichen_xingshi.formal_memory_records USING btree (workspace_id, memory_channel_scope_id, experienced_at_unix_ms DESC, memory_id);

CREATE INDEX xingshi_formal_memory_m01_destination_idx ON yichen_xingshi.formal_memory_m01_origins USING btree (workspace_id, destination_kind, destination_id);

CREATE INDEX xingshi_formal_memory_m01_final_hash_idx ON yichen_xingshi.formal_memory_m01_origins USING btree (workspace_id, final_hash, origin_m01_seq);

CREATE INDEX xingshi_formal_memory_m01_lookup_idx ON ONLY yichen_xingshi.formal_memory_records USING btree (workspace_id, origin_m01_seq, experienced_at_unix_ms, memory_id) WHERE (origin_m01_seq IS NOT NULL);

CREATE INDEX xingshi_formal_memory_thread_idx ON ONLY yichen_xingshi.formal_memory_records USING btree (workspace_id, source_thread_id, experienced_at_unix_ms DESC, memory_id) WHERE (source_thread_id IS NOT NULL);

CREATE INDEX xingshi_formal_run_input_manifest_task_idx ON yichen_xingshi.formal_run_input_manifests USING btree (workspace_id, task_kind, created_at_unix_ms, run_id);

CREATE UNIQUE INDEX xingshi_formal_runs_period_generation_idx ON yichen_xingshi.formal_runs USING btree (workspace_id, task_kind, period_key, generation);

CREATE INDEX xingshi_formal_runs_status_idx ON yichen_xingshi.formal_runs USING btree (status, updated_at_unix_ms, run_id);

CREATE INDEX xingshi_formal_staged_commit_run_idx ON yichen_xingshi.formal_staged_commit_payloads USING btree (run_id, staged_at_unix_ms, commit_id);

CREATE INDEX xingshi_organizer_plan_claim_idx ON yichen_xingshi.organizer_plans USING btree (workspace_id, status, cutoff_end_unix_ms, priority, due_at_unix_ms, plan_id);

CREATE UNIQUE INDEX xingshi_organizer_plan_run_claim_idx ON yichen_xingshi.organizer_plan_run_bindings USING btree (workspace_id, plan_id, claim_lease_id);

CREATE UNIQUE INDEX xingshi_organizer_receipt_claim_idx ON yichen_xingshi.organizer_receipts USING btree (workspace_id, plan_id, claim_lease_id);

CREATE INDEX xingshi_organizer_receipt_plan_idx ON yichen_xingshi.organizer_receipts USING btree (workspace_id, plan_id, completed_at_unix_ms);

CREATE INDEX xingshi_organizer_write_lease_active_idx ON yichen_xingshi.organizer_write_leases USING btree (workspace_id, expires_at_unix_ms, lease_id) WHERE (released_at_unix_ms IS NULL);

CREATE INDEX xingshi_reading_increment_fence_active_idx ON yichen_xingshi.reading_increment_fences USING btree (workspace_id, expires_at_unix_ms, fence_id) WHERE (released_at_unix_ms IS NULL);

CREATE INDEX xingshi_relationship_account_record_idx ON yichen_xingshi.relationship_account_bindings USING btree (workspace_id, record_id, account_key);

CREATE INDEX xingshi_relationship_person_edges_target_idx ON yichen_xingshi.relationship_person_edges USING btree (workspace_id, target_record_id, source_record_id);

CREATE INDEX xingshi_restore_receipts_workspace_idx ON yichen_xingshi.restore_receipts USING btree (workspace_id, restored_at_unix_ms, restore_id);

CREATE INDEX xingshi_restore_row_errors_workspace_idx ON yichen_xingshi.restore_row_errors USING btree (workspace_id, updated_at_unix_ms, table_name, target_key_sha256);

CREATE INDEX xingshi_row_restore_receipts_workspace_idx ON yichen_xingshi.row_restore_receipts USING btree (workspace_id, restored_at_unix_ms, restore_attempt_id);

CREATE INDEX xingshi_social_membership_person_idx ON yichen_xingshi.social_organization_memberships USING btree (workspace_id, person_record_id, organization_id);

CREATE INDEX xingshi_temporary_knowledge_order_idx ON yichen_xingshi.temporary_knowledge_records USING btree (workspace_id, recorded_at_unix_ms, knowledge_id);

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.backup_receipts FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.business_mutation_receipts FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.cognition_fast_map FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.cognition_records FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.cognition_revision_ledger FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.cognition_workspace_epochs FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.commit_receipts FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.event_records FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_barriers FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER formal_memory_identity_alias_key_unique BEFORE INSERT OR UPDATE OF workspace_id, alias_id, canonical_memory_id ON yichen_xingshi.formal_memory_identity_aliases FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.assert_formal_memory_identity_key_unique();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_identity_aliases FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER formal_memory_identity_registry_key_unique BEFORE INSERT OR UPDATE OF workspace_id, canonical_memory_id ON yichen_xingshi.formal_memory_identity_registry FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.assert_formal_memory_identity_key_unique();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_identity_registry FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_local_date_ordinals FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_m01_origins FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_m01_watermarks FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_organizer_commit_heads FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_organizer_inputs FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_records FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_revisions FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_memory_source_receipts FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_period_heads FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_run_input_consumptions FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_run_input_manifest_members FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_run_input_manifests FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_run_source_activations FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_runs FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_settings FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_source_bindings FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.formal_steps FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.monthly_journals FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.organizer_period_progress FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.organizer_plan_run_bindings FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.organizer_plans FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.organizer_receipts FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.relationship_account_bindings FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.relationship_person_edges FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER relationship_person_identity_registry_immutable BEFORE DELETE OR UPDATE ON yichen_xingshi.relationship_person_identity_registry FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.protect_relationship_person_identity();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.relationship_person_identity_registry FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER relationship_creation_provenance_immutable BEFORE UPDATE ON yichen_xingshi.relationship_records FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.protect_relationship_creation_provenance();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.relationship_records FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.restore_row_errors FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.run_receipts FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.social_organization_memberships FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.social_organizations FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.temporary_knowledge_records FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.weekly_journals FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE ON yichen_xingshi.yearly_journals FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();

