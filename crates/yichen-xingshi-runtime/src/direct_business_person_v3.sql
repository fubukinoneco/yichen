ALTER TABLE yichen_xingshi.relationship_records
    DROP CONSTRAINT relationship_records_creation_provenance_check;
ALTER TABLE yichen_xingshi.relationship_records
    ADD CONSTRAINT relationship_records_creation_provenance_check CHECK (
        (creation_provenance_kind = 'formal_run' AND creation_bootstrap_ref IS NULL AND origin_run_id IS NOT NULL)
        OR (creation_provenance_kind = 'system_bootstrap' AND creation_bootstrap_ref ~ '^[0-9a-f]{64}$')
        OR (creation_provenance_kind = 'direct_business' AND creation_bootstrap_ref IS NULL
            AND origin_run_id IS NULL AND origin_step_id IS NULL AND origin_item_index IS NULL)
    );
ALTER TABLE yichen_xingshi.relationship_records
    DROP CONSTRAINT relationship_records_authoritative_json_check;
ALTER TABLE yichen_xingshi.relationship_records
    ADD CONSTRAINT relationship_records_authoritative_json_check CHECK (
        jsonb_typeof(objective_identity_attributes_json) = 'object'
        AND jsonb_typeof(channel_identity_index_json) = 'object'
        AND jsonb_typeof(channel_identities_json) = 'object'
        AND jsonb_typeof(objective_relationships_json) = 'array'
        AND jsonb_typeof(subjective_relationships_json) = 'array'
        AND jsonb_typeof(knowledge_and_experiences_json) = 'array'
        AND jsonb_typeof(person_relationships_json) = 'array'
        AND subjective_affinity >= -100 AND subjective_affinity <= 200
    );
