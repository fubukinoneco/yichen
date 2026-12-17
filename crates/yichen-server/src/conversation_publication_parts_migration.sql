-- Only multi-row publications get a projection. There is no trustworthy way
-- to recover missing ordinals for messages predating this migration.
CREATE TABLE yichen_server.conversation_publication_parts (
    workspace_id character(32) NOT NULL,
    message_id character(32) NOT NULL,
    response_id character(32) NOT NULL CHECK (response_id ~ '^[0-9a-f]{32}$'),
    response_ordinal smallint NOT NULL,
    response_segment_count smallint NOT NULL CHECK (response_segment_count BETWEEN 2 AND 40),
    PRIMARY KEY (workspace_id, message_id),
    UNIQUE (workspace_id, response_id, response_ordinal),
    CHECK (response_ordinal >= 0 AND response_ordinal < response_segment_count),
    FOREIGN KEY (workspace_id, message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE CASCADE
);
