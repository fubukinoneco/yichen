ALTER TABLE yichen_xingshi.cognition_records
    DROP CONSTRAINT cognition_records_source_refs_json_check,
    ADD CONSTRAINT cognition_records_source_refs_json_check
        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);

ALTER TABLE yichen_xingshi.temporary_knowledge_records
    DROP CONSTRAINT temporary_knowledge_records_source_refs_json_check,
    ADD CONSTRAINT temporary_knowledge_records_source_refs_json_check
        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);

ALTER TABLE yichen_xingshi.relationship_records
    DROP CONSTRAINT relationship_records_source_refs_json_check,
    ADD CONSTRAINT relationship_records_source_refs_json_check
        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);

ALTER TABLE yichen_xingshi.relationship_person_edges
    DROP CONSTRAINT relationship_person_edges_source_refs_json_check,
    ADD CONSTRAINT relationship_person_edges_source_refs_json_check
        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);

ALTER TABLE yichen_xingshi.social_organizations
    DROP CONSTRAINT social_organizations_source_refs_json_check,
    ADD CONSTRAINT social_organizations_source_refs_json_check
        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);

ALTER TABLE yichen_xingshi.social_organization_memberships
    DROP CONSTRAINT social_organization_memberships_source_refs_json_check,
    ADD CONSTRAINT social_organization_memberships_source_refs_json_check
        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);

CREATE INDEX xingshi_formal_memory_history_start_idx
ON yichen_xingshi.formal_memory_records
    (workspace_id, history_generation, experienced_at_unix_ms, memory_id);
