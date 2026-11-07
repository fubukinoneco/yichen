use super::*;

const MAX_LOGICAL_BYTES: usize = yichen_xingshi_runtime::MAX_FORMAL_MEMORY_LOGICAL_BYTES;
const MAX_PAGE_LOGICAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_FRAGMENT_BYTES: usize = 256 * 1024;
const PAYLOAD_VERSION: &str = "experience.envelope.canonical_json.v1";
const INVALID: &str = "xingshi.formal_memory_source_integrity_failed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FragmentEnvelope {
    schema_version: u32,
    source: String,
    fragment: Fragment,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fragment {
    schema_version: String,
    entry_id: String,
    sequence: u64,
    content_hash: String,
    payload_sha256: String,
    payload_version: String,
    offset: usize,
    next_offset: usize,
    total_bytes: usize,
    text: String,
    fragment_sha256: String,
    eof: bool,
}

/// Restore one immutable logical source before the ingest transaction can
/// advance its cursor. Transport fragments are never independent memories.
pub(super) fn hydrate_source_page(
    response: Value,
    expected_cursor: u64,
    mut read: impl FnMut(&Value) -> Result<Value, &'static str>,
) -> Result<Value, &'static str> {
    let mut page: FormalMemorySourcePageEnvelope =
        serde_json::from_value(response).map_err(|_| INVALID)?;
    if page.schema_version != 1
        || page.source != "m01_experience_journal"
        || page.page.schema_version.as_deref() != Some("1.0")
        || page.page.cursor != expected_cursor
        || page.page.items.len() > FORMAL_MEMORY_SOURCE_PAGE_LIMIT as usize
        || page.page.next_cursor < expected_cursor
        || page.page.high_watermark < page.page.next_cursor
        || (page.page.has_more && page.page.items.is_empty())
    {
        return Err(INVALID);
    }
    let mut page_bytes = 0usize;
    for item in &mut page.page.items {
        if item.get("item_type").and_then(Value::as_str) != Some("payload_descriptor") {
            page_bytes = page_bytes
                .checked_add(serde_json::to_vec(item).map_err(|_| INVALID)?.len())
                .ok_or(INVALID)?;
        } else {
            let object = item.as_object_mut().ok_or(INVALID)?;
            let string = |key| {
                object.get(key).and_then(Value::as_str).map(str::to_owned).ok_or(INVALID)
            };
            let entry_id = string("entry_id")?;
            let content_hash = string("content_hash")?;
            let payload_sha256 = string("payload_sha256")?;
            let version = string("payload_version")?;
            let sequence = object.get("sequence").and_then(Value::as_u64).ok_or(INVALID)?;
            let total = object.get("total_bytes").and_then(Value::as_u64)
                .and_then(|size| usize::try_from(size).ok()).ok_or(INVALID)?;
            if entry_id.is_empty() || entry_id.len() > 160 || sequence <= expected_cursor
                || version != PAYLOAD_VERSION || total == 0 || total > MAX_LOGICAL_BYTES
                || object.get("schema_version").and_then(Value::as_str) != Some("1.0")
                || object.get("fragment_max_bytes").and_then(Value::as_u64) != Some(MAX_FRAGMENT_BYTES as u64)
                || object.get("hash_algorithm").and_then(Value::as_str) != Some("sha256")
                || !valid_sha256(&content_hash) || !valid_sha256(&payload_sha256)
            {
                return Err(INVALID);
            }
            page_bytes = page_bytes.checked_add(total).ok_or(INVALID)?;
            if page_bytes > MAX_PAGE_LOGICAL_BYTES { return Err(INVALID); }
            let mut bytes = Vec::with_capacity(total);
            for _ in 0..(MAX_LOGICAL_BYTES / MAX_FRAGMENT_BYTES + 1) {
                let offset = bytes.len();
                let envelope: FragmentEnvelope = serde_json::from_value(read(&json!({
                    "entry_id": entry_id, "sequence": sequence,
                    "content_hash": content_hash, "payload_sha256": payload_sha256,
                    "payload_version": version, "offset": offset, "max_bytes": MAX_FRAGMENT_BYTES,
                }))?).map_err(|_| INVALID)?;
                let fragment = envelope.fragment;
                let fragment_bytes = fragment.text.as_bytes();
                if envelope.schema_version != 1 || envelope.source != "m01_experience_journal"
                    || fragment.schema_version != "1.0"
                    || fragment.entry_id != entry_id || fragment.sequence != sequence
                    || fragment.content_hash != content_hash || fragment.payload_sha256 != payload_sha256
                    || fragment.payload_version != version || fragment.total_bytes != total
                    || fragment.offset != offset || fragment_bytes.is_empty()
                    || fragment_bytes.len() > MAX_FRAGMENT_BYTES
                    || fragment.next_offset != offset.checked_add(fragment_bytes.len()).ok_or(INVALID)?
                    || fragment.next_offset > total || fragment.eof != (fragment.next_offset == total)
                    || sha256_bytes(fragment_bytes) != fragment.fragment_sha256
                { return Err(INVALID); }
                bytes.extend_from_slice(fragment_bytes);
                if fragment.eof { break; }
            }
            if bytes.len() != total || sha256_bytes(&bytes) != payload_sha256 { return Err(INVALID); }
            let envelope: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
            if !envelope.is_object() { return Err(INVALID); }
            for field in ["item_type", "payload_version", "payload_sha256", "total_bytes", "fragment_max_bytes"] {
                object.remove(field);
            }
            object.insert("envelope".to_owned(), envelope);
        }
        if page_bytes > MAX_PAGE_LOGICAL_BYTES { return Err(INVALID); }
    }
    Ok(json!({"schema_version": page.schema_version, "source": page.source,
        "page": {"schema_version": page.page.schema_version, "items": page.page.items,
            "cursor": page.page.cursor, "next_cursor": page.page.next_cursor,
            "has_more": page.page.has_more, "high_watermark": page.page.high_watermark}}))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Value, Vec<u8>) {
        let bytes = serde_json::to_vec(&json!({"content": {"inline_snapshot": {
            "information_id": "information-large", "final_hash": "f".repeat(64),
            "text": "memory".repeat(50_000)}}})).unwrap();
        (json!({"schema_version": 1, "source": "m01_experience_journal", "page": {
            "schema_version": "1.0", "cursor": 0, "next_cursor": 1, "has_more": false,
            "high_watermark": 1, "items": [{"schema_version": "1.0", "item_type": "payload_descriptor",
                "entry_id": "entry-large", "sequence": 1, "content_hash": "a".repeat(64),
                "hash_algorithm": "sha256", "payload_version": PAYLOAD_VERSION,
                "payload_sha256": sha256_bytes(&bytes), "total_bytes": bytes.len(),
                "fragment_max_bytes": MAX_FRAGMENT_BYTES}]}}), bytes)
    }

    fn fragment(request: &Value, bytes: &[u8]) -> Value {
        let offset = request["offset"].as_u64().unwrap() as usize;
        let next = (offset + MAX_FRAGMENT_BYTES).min(bytes.len());
        let text = std::str::from_utf8(&bytes[offset..next]).unwrap();
        let mut body = request.as_object().unwrap().clone();
        body.remove("max_bytes");
        body.extend(json!({"schema_version": "1.0", "next_offset": next, "total_bytes": bytes.len(), "text": text,
            "fragment_sha256": sha256_bytes(text.as_bytes()), "eof": next == bytes.len()}).as_object().unwrap().clone());
        json!({"schema_version": 1, "source": "m01_experience_journal", "fragment": body})
    }

    #[test]
    fn segmented_source_is_reassembled_once_before_ingest() {
        let (page, bytes) = fixture();
        let mut calls = 0;
        let restored = hydrate_source_page(page, 0, |request| {
            calls += 1; Ok(fragment(request, &bytes))
        }).unwrap();
        assert_eq!(calls, 2);
        assert_eq!(restored["page"]["items"][0]["envelope"], serde_json::from_slice::<Value>(&bytes).unwrap());
        assert!(restored["page"]["items"][0].get("item_type").is_none());
    }

    #[test]
    fn segmented_source_rejects_changed_identity_gap_hash_and_false_eof() {
        for field in ["entry_id", "sequence", "offset", "next_offset", "payload_sha256", "fragment_sha256", "eof"] {
            let (page, bytes) = fixture();
            assert_eq!(hydrate_source_page(page, 0, |request| {
                let mut response = fragment(request, &bytes);
                response["fragment"][field] = json!(null);
                Ok(response)
            }).unwrap_err(), INVALID);
        }
    }

    #[test]
    fn segmented_source_rejects_resource_budget_before_dispatch() {
        let (mut page, _) = fixture();
        page["page"]["items"][0]["total_bytes"] = json!(MAX_LOGICAL_BYTES + 1);
        assert_eq!(hydrate_source_page(page, 0, |_| panic!("over budget must not dispatch")).unwrap_err(), INVALID);
    }
}
