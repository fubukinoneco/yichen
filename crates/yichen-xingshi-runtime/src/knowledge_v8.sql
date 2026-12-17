ALTER TABLE yichen_xingshi.temporary_knowledge_records
    ADD COLUMN custom_fields_json jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN field_schema_snapshot_json jsonb NOT NULL DEFAULT '[]'::jsonb,
    ADD CONSTRAINT knowledge_custom_fields_check CHECK (
        jsonb_typeof(custom_fields_json) = 'object'
        AND NOT jsonb_path_exists(custom_fields_json, 'strict $.* ? (@.type() != "array")')
        AND NOT jsonb_path_exists(custom_fields_json, 'strict $.*[*] ? (@.type() != "string")')
    ),
    ADD CONSTRAINT knowledge_field_schema_snapshot_check CHECK (
        jsonb_typeof(field_schema_snapshot_json) = 'array'
    );

ALTER TABLE yichen_xingshi.formal_knowledge_records
    ADD COLUMN custom_fields_json jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN field_schema_snapshot_json jsonb NOT NULL DEFAULT '[]'::jsonb,
    ADD CONSTRAINT knowledge_custom_fields_check CHECK (
        jsonb_typeof(custom_fields_json) = 'object'
        AND NOT jsonb_path_exists(custom_fields_json, 'strict $.* ? (@.type() != "array")')
        AND NOT jsonb_path_exists(custom_fields_json, 'strict $.*[*] ? (@.type() != "string")')
    ),
    ADD CONSTRAINT knowledge_field_schema_snapshot_check CHECK (
        jsonb_typeof(field_schema_snapshot_json) = 'array'
    );
