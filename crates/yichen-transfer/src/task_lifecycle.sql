ALTER TABLE yichen_transfer.canonical_tasks
 ADD COLUMN disconnected_at_unix_ms bigint NULL CHECK (disconnected_at_unix_ms > 0),
 ADD COLUMN terminal_reason text NULL CHECK (terminal_reason = 'disconnected_expired'),
 ADD COLUMN cache_retired_at_unix_ms bigint NULL CHECK (cache_retired_at_unix_ms > 0),
 ADD COLUMN last_activity_at_unix_ms bigint NULL CHECK (last_activity_at_unix_ms > 0);
UPDATE yichen_transfer.canonical_tasks SET last_activity_at_unix_ms=updated_at_unix_ms;
ALTER TABLE yichen_transfer.canonical_tasks ALTER COLUMN last_activity_at_unix_ms SET NOT NULL;

CREATE INDEX canonical_interruption_due ON yichen_transfer.canonical_tasks
 (source_id, disconnected_at_unix_ms, accepted_sequence)
 WHERE disconnected_at_unix_ms IS NOT NULL AND terminal_reason IS NULL
  AND receiver_acceptance_json IS NULL
  AND progress_json->>'state' IN ('queued','admitted','transferring','disconnected');

CREATE INDEX canonical_connection_candidates ON yichen_transfer.canonical_tasks
 (source_id, accepted_sequence)
 WHERE terminal_reason IS NULL AND receiver_acceptance_json IS NULL
  AND progress_json->>'state' IN ('queued','admitted','transferring','disconnected');
