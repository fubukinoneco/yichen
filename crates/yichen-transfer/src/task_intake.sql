CREATE TABLE yichen_transfer.canonical_intakes (
    source_id text NOT NULL,
    idempotency_key text NOT NULL,
    transfer_id text NOT NULL,
    actor_json jsonb NOT NULL,
    request_sha256 text NOT NULL CHECK (request_sha256 ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (source_id, idempotency_key),
    UNIQUE (source_id, transfer_id)
);

-- Existing tasks already contain the immutable receipt of this intake. No
-- queue, lifecycle, progress or business-success fact is introduced here.
INSERT INTO yichen_transfer.canonical_intakes
    (source_id, idempotency_key, transfer_id, actor_json, request_sha256)
SELECT source_id, idempotency_key, transfer_id, actor_json, request_sha256
FROM yichen_transfer.canonical_tasks;

CREATE INDEX canonical_cache_retirement_pending ON yichen_transfer.canonical_tasks
 (source_id, accepted_sequence)
 WHERE terminal_reason='disconnected_expired' AND progress_json->>'state'='failed'
  AND receiver_acceptance_json IS NULL AND receipt_json IS NULL AND cache_retired_at_unix_ms IS NULL;
