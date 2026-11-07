CREATE TABLE yichen_server.conversation_message_files (
    workspace_id character(32) NOT NULL,
    message_id character(32) NOT NULL,
    ordinal smallint NOT NULL CHECK (ordinal BETWEEN 0 AND 3),
    file_attachment_json text NOT NULL,
    PRIMARY KEY (workspace_id, message_id, ordinal),
    FOREIGN KEY (workspace_id, message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE CASCADE
);
