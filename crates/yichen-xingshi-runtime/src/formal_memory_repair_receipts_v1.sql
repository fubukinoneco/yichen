CREATE SCHEMA yichen_xingshi_repair;
REVOKE ALL ON SCHEMA yichen_xingshi_repair FROM PUBLIC;

-- Target-local audit only. It is not imported from historical materials.
CREATE TABLE yichen_xingshi_repair.formal_memory_receipts (
    repair_attempt_id text PRIMARY KEY CHECK (octet_length(repair_attempt_id) BETWEEN 1 AND 160),
    workspace_id text NOT NULL CHECK (octet_length(workspace_id) BETWEEN 1 AND 160),
    canonical_memory_id text NOT NULL CHECK (octet_length(canonical_memory_id) BETWEEN 1 AND 160),
    request_sha256 text NOT NULL CHECK (request_sha256 ~ '^[0-9a-f]{64}$'),
    source_sha256 text NOT NULL CHECK (source_sha256 ~ '^[0-9a-f]{64}$'),
    before_sha256 text NOT NULL CHECK (before_sha256 ~ '^[0-9a-f]{64}$'),
    after_sha256 text NOT NULL CHECK (after_sha256 ~ '^[0-9a-f]{64}$'),
    receipt_json jsonb NOT NULL CHECK (jsonb_typeof(receipt_json) = 'object'),
    repaired_at_unix_ms bigint NOT NULL CHECK (repaired_at_unix_ms > 0)
);
REVOKE ALL ON yichen_xingshi_repair.formal_memory_receipts FROM PUBLIC;
CREATE INDEX formal_memory_repair_receipts_target_idx
    ON yichen_xingshi_repair.formal_memory_receipts (workspace_id, canonical_memory_id, repaired_at_unix_ms);

CREATE FUNCTION yichen_xingshi_repair.reject_receipt_rewrite() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'formal memory repair receipts are append only' USING ERRCODE = '55000';
END;
$$;
CREATE TRIGGER formal_memory_repair_receipts_append_only BEFORE UPDATE OR DELETE
ON yichen_xingshi_repair.formal_memory_receipts FOR EACH ROW
EXECUTE FUNCTION yichen_xingshi_repair.reject_receipt_rewrite();
