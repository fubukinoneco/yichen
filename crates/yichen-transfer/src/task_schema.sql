CREATE TABLE yichen_transfer.canonical_tasks (
    source_id text NOT NULL,
    transfer_id text NOT NULL,
    idempotency_key text NOT NULL,
    accepted_sequence bigserial NOT NULL UNIQUE,
    descriptor_json jsonb NOT NULL,
    actor_json jsonb NOT NULL,
    request_sha256 text NOT NULL CHECK (request_sha256 ~ '^[0-9a-f]{64}$'),
    receiver_intent_json jsonb NULL,
    receiver_acceptance_json jsonb NULL,
    staging_id text NOT NULL,
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > 0),
    progress_json jsonb NOT NULL,
    visibility text NOT NULL CHECK (visibility IN ('private', 'shared')),
    display_name text NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    sent_bytes bigint NOT NULL DEFAULT 0 CHECK (sent_bytes >= 0),
    receipt_json jsonb NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (source_id, transfer_id),
    UNIQUE (source_id, idempotency_key)
);
CREATE INDEX canonical_shared_queue ON yichen_transfer.canonical_tasks
    (source_id, accepted_sequence) WHERE visibility = 'shared';

-- Incremental evidence is part of the one canonical task journal. Updating a
-- range never rewrites or returns all earlier ranges.
CREATE TABLE yichen_transfer.canonical_verified_chunks (
    source_id text NOT NULL,
    transfer_id text NOT NULL,
    chunk_offset bigint NOT NULL CHECK (chunk_offset >= 0),
    chunk_length integer NOT NULL CHECK (chunk_length > 0 AND chunk_length <= 1048576),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (source_id, transfer_id, chunk_offset),
    FOREIGN KEY (source_id, transfer_id)
        REFERENCES yichen_transfer.canonical_tasks(source_id, transfer_id)
);

-- Qualification only. All lifecycle, progress and receipts live in canonical_tasks.
CREATE TABLE yichen_transfer.task_tickets (
    ticket_id text PRIMARY KEY,
    token_sha256 text NOT NULL UNIQUE CHECK (length(token_sha256) = 64),
    source_id text NOT NULL,
    transfer_id text NOT NULL,
    context_json jsonb NOT NULL,
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > 0),
    revoked boolean NOT NULL DEFAULT false,
    FOREIGN KEY (source_id, transfer_id)
        REFERENCES yichen_transfer.canonical_tasks(source_id, transfer_id)
);

-- A legacy byte offset is not a verified chunk or a second task authority.
ALTER TABLE yichen_transfer.local_requests
    ADD COLUMN canonical_source_id text NULL,
    ADD COLUMN canonical_transfer_id text NULL,
    ADD CONSTRAINT local_canonical_binding CHECK
        ((canonical_source_id IS NULL) = (canonical_transfer_id IS NULL)),
    ADD CONSTRAINT local_canonical_task FOREIGN KEY
        (canonical_source_id, canonical_transfer_id)
        REFERENCES yichen_transfer.canonical_tasks(source_id, transfer_id);
ALTER TABLE yichen_transfer.remote_download_requests
    ADD COLUMN canonical_source_id text NULL,
    ADD COLUMN canonical_transfer_id text NULL,
    ADD CONSTRAINT remote_canonical_binding CHECK
        ((canonical_source_id IS NULL) = (canonical_transfer_id IS NULL)),
    ADD CONSTRAINT remote_canonical_task FOREIGN KEY
        (canonical_source_id, canonical_transfer_id)
        REFERENCES yichen_transfer.canonical_tasks(source_id, transfer_id);
ALTER TABLE yichen_transfer.remote_checkpoints
    ADD COLUMN verification_basis text NOT NULL DEFAULT 'unverified_legacy'
        CHECK (verification_basis = 'unverified_legacy');
