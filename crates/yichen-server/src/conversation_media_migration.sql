CREATE TABLE yichen_server.conversation_media_snapshots (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.conversation_scopes(workspace_id) ON DELETE CASCADE,
    media_id character(32) NOT NULL CHECK (media_id ~ '^[a-f0-9]{32}$'),
    media_ref_json text NOT NULL CHECK (octet_length(media_ref_json) <= 2048),
    completed_at_unix_ms bigint NOT NULL CHECK (completed_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, media_id)
);
CREATE TABLE yichen_server.conversation_media_uploads (
    workspace_id character(32) NOT NULL,
    media_id character(32) NOT NULL,
    thread_id character(32) NOT NULL,
    uploader_actor_id character(32) NOT NULL,
    publication_sha256 character(64) NOT NULL CHECK (publication_sha256 ~ '^[a-f0-9]{64}$'),
    upload_binding_json text NOT NULL CHECK (octet_length(upload_binding_json) <= 16384),
    transfer_receipt_id text NOT NULL,
    completed_at_unix_ms bigint NOT NULL CHECK (completed_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, media_id, thread_id, uploader_actor_id, publication_sha256),
    FOREIGN KEY (workspace_id, media_id) REFERENCES yichen_server.conversation_media_snapshots(workspace_id, media_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, thread_id) REFERENCES yichen_server.conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, uploader_actor_id) REFERENCES yichen_server.conversation_actors(workspace_id, actor_id)
);
CREATE TABLE yichen_server.conversation_message_content (
    workspace_id character(32) NOT NULL,
    message_id character(32) NOT NULL,
    content_json text NOT NULL CHECK (octet_length(content_json) <= 160000),
    content_sha256 character(64) NOT NULL CHECK (content_sha256 ~ '^[a-f0-9]{64}$'),
    PRIMARY KEY (workspace_id, message_id),
    FOREIGN KEY (workspace_id, message_id) REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.conversation_message_media (
    workspace_id character(32) NOT NULL,
    message_id character(32) NOT NULL,
    media_id character(32) NOT NULL,
    PRIMARY KEY (workspace_id, message_id, media_id),
    FOREIGN KEY (workspace_id, message_id) REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, media_id) REFERENCES yichen_server.conversation_media_snapshots(workspace_id, media_id)
);
CREATE TABLE yichen_server.conversation_content_publications (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    publication_id text NOT NULL,
    request_fingerprint character(64) NOT NULL CHECK (request_fingerprint ~ '^[a-f0-9]{64}$'),
    message_id character(32) NOT NULL,
    PRIMARY KEY (workspace_id, actor_id, publication_id),
    FOREIGN KEY (workspace_id, message_id) REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.conversation_content_preparations (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    mutation_id character(32) NOT NULL CHECK (mutation_id ~ '^[a-f0-9]{32}$'),
    target_fingerprint character(64) NOT NULL CHECK (target_fingerprint ~ '^[a-f0-9]{64}$'),
    thread_id character(32) NOT NULL,
    PRIMARY KEY (workspace_id, actor_id, mutation_id),
    FOREIGN KEY (workspace_id, thread_id) REFERENCES yichen_server.conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE
);
