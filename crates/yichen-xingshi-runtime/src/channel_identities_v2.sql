ALTER TABLE yichen_xingshi.relationship_records
    ADD COLUMN channel_identities_json jsonb NOT NULL DEFAULT '{}'::jsonb;

CREATE INDEX xingshi_backup_change_identity_history_idx
    ON yichen_xingshi.backup_change_ledger (workspace_id, table_name, row_key, change_seq);

ALTER TABLE yichen_xingshi.relationship_records
    DROP CONSTRAINT relationship_records_authoritative_json_check;

ALTER TABLE yichen_xingshi.relationship_records
    ADD CONSTRAINT relationship_records_authoritative_json_check CHECK (
        jsonb_typeof(objective_identity_attributes_json) = 'object'
        AND jsonb_typeof(channel_identity_index_json) = 'object'
        AND channel_identity_index_json <> '{}'::jsonb
        AND jsonb_typeof(channel_identities_json) = 'object'
        AND jsonb_typeof(objective_relationships_json) = 'array'
        AND jsonb_typeof(subjective_relationships_json) = 'array'
        AND jsonb_typeof(knowledge_and_experiences_json) = 'array'
        AND jsonb_typeof(person_relationships_json) = 'array'
        AND subjective_affinity >= -100 AND subjective_affinity <= 200
    );

UPDATE yichen_xingshi.relationship_records AS relationship
SET channel_identities_json = jsonb_build_object('unclassified', jsonb_build_object(
    'account_ids', (SELECT jsonb_agg(jsonb_build_object('account_key', account.key, 'account_id', account.value) ORDER BY account.key)
        FROM jsonb_each_text(relationship.channel_identity_index_json) AS account),
    'nicknames', '[]'::jsonb,
    'attributes', '{}'::jsonb
));
