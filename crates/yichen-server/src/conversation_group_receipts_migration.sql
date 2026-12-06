ALTER TABLE yichen_server.conversation_mutation_receipts
    ADD COLUMN mutation_operation text NOT NULL DEFAULT 'message.publish'
        CHECK (mutation_operation IN ('message.publish', 'group.create', 'group.dissolve')),
    ADD COLUMN group_thread_id character(32),
    ADD COLUMN mutation_result_json text
        CHECK (mutation_result_json IS NULL OR octet_length(mutation_result_json) BETWEEN 2 AND 160000),
    ALTER COLUMN message_id DROP NOT NULL,
    ADD FOREIGN KEY (workspace_id, group_thread_id)
        REFERENCES yichen_server.conversation_groups(workspace_id, thread_id) ON DELETE CASCADE,
    ADD CONSTRAINT conversation_mutation_result_kind_valid CHECK (
        (mutation_operation = 'message.publish' AND message_id IS NOT NULL
            AND group_thread_id IS NULL AND mutation_result_json IS NULL)
        OR (mutation_operation IN ('group.create', 'group.dissolve') AND message_id IS NULL
            AND group_thread_id IS NOT NULL AND mutation_result_json IS NOT NULL)
    );
