use super::{PostgresConversationStore, ServerConversationError, to_i64};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use yichen_contracts::ServerConversationThreadKind;

pub const REMOTE_HUMAN_DISPLAY_CACHE_MAX_MESSAGES: usize = 160;
pub const REMOTE_HUMAN_DISPLAY_CACHE_MAX_CONVERSATIONS: usize = 8;
pub const REMOTE_HUMAN_DISPLAY_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteHumanDisplayCacheKind {
    Personal,
    Server,
}

impl RemoteHumanDisplayCacheKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Server => "server",
        }
    }
}

/// Constructed from the native unlocked profile and its persisted source binding.
/// This key does not grant access to source history, media or a remote account.
pub struct RemoteHumanDisplayCacheKey {
    owner_principal_id: String,
    source_kind: RemoteHumanDisplayCacheKind,
    source_namespace: String,
    conversation_id: String,
}

impl RemoteHumanDisplayCacheKey {
    pub fn from_native_scope(
        owner_principal_id: String,
        source_kind: RemoteHumanDisplayCacheKind,
        source_namespace: String,
        conversation_id: String,
    ) -> Result<Self, ServerConversationError> {
        if !lower_hex(&owner_principal_id, 64)
            || !lower_hex(&source_namespace, 64)
            || !lower_hex(&conversation_id, 32)
        {
            return Err(ServerConversationError::invalid());
        }
        Ok(Self {
            owner_principal_id,
            source_kind,
            source_namespace,
            conversation_id,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteHumanDisplayCacheSnapshot {
    pub version: u16,
    pub messages: Vec<Value>,
    pub anchor_message_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteHumanDisplayCacheMetadata {
    pub display_title: String,
    pub conversation_kind: ServerConversationThreadKind,
}

impl RemoteHumanDisplayCacheMetadata {
    fn validate(&self) -> Result<(), ServerConversationError> {
        if self.display_title.trim().is_empty()
            || self.display_title.chars().count() > 128
            || self.display_title.chars().any(char::is_control)
        {
            return Err(ServerConversationError::invalid());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteHumanDisplayCacheEntry {
    pub conversation_id: String,
    pub display_title: String,
    pub conversation_kind: ServerConversationThreadKind,
    pub updated_at_unix_ms: u64,
}

impl RemoteHumanDisplayCacheSnapshot {
    pub fn empty() -> Self {
        Self {
            version: 1,
            messages: Vec::new(),
            anchor_message_id: None,
        }
    }

    fn from_messages(messages: Vec<Value>) -> Self {
        let anchor_message_id = messages
            .last()
            .and_then(|message| message.get("message_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Self {
            version: 1,
            messages,
            anchor_message_id,
        }
    }
}

impl PostgresConversationStore {
    /// This bounded index is display metadata, not a remote directory or roster.
    pub fn remote_human_display_cache_list(
        &self,
        source: &RemoteHumanDisplayCacheKey,
    ) -> Result<Vec<RemoteHumanDisplayCacheEntry>, ServerConversationError> {
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        cache_transaction(&mut tx, source)?;
        let kind = source.source_kind.as_str();
        let rows = tx
            .query(
                "SELECT conversation_id, display_metadata_json, updated_at_unix_ms
             FROM yichen_server.remote_human_display_cache
             WHERE owner_principal_id=$1 AND source_kind=$2 AND source_namespace=$3
             ORDER BY last_used_at_unix_ms DESC, conversation_id LIMIT 8",
                &[&source.owner_principal_id, &kind, &source.source_namespace],
            )
            .map_err(|_| ServerConversationError::database())?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let conversation_id: String = row
                .try_get(0)
                .map_err(|_| ServerConversationError::database())?;
            let text: String = row
                .try_get(1)
                .map_err(|_| ServerConversationError::database())?;
            let updated_at: i64 = row
                .try_get(2)
                .map_err(|_| ServerConversationError::database())?;
            let slot = RemoteHumanDisplayCacheKey {
                owner_principal_id: source.owner_principal_id.clone(),
                source_kind: source.source_kind,
                source_namespace: source.source_namespace.clone(),
                conversation_id: conversation_id.clone(),
            };
            let Some(metadata) =
                read_metadata(&text).filter(|_| lower_hex(&conversation_id, 32) && updated_at > 0)
            else {
                delete_slot(&mut tx, &slot)?;
                continue;
            };
            entries.push(RemoteHumanDisplayCacheEntry {
                conversation_id,
                display_title: metadata.display_title,
                conversation_kind: metadata.conversation_kind,
                updated_at_unix_ms: updated_at as u64,
            });
        }
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(entries)
    }

    pub fn remote_human_display_cache_read(
        &self,
        key: &RemoteHumanDisplayCacheKey,
        now_unix_ms: u64,
    ) -> Result<RemoteHumanDisplayCacheSnapshot, ServerConversationError> {
        let now = cache_time(now_unix_ms)?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        cache_transaction(&mut tx, key)?;
        let kind = key.source_kind.as_str();
        let row = tx.query_opt(
            "SELECT messages_json, display_metadata_json FROM yichen_server.remote_human_display_cache
             WHERE owner_principal_id=$1 AND source_kind=$2 AND source_namespace=$3
               AND conversation_id=$4 FOR UPDATE",
            &[&key.owner_principal_id, &kind, &key.source_namespace, &key.conversation_id],
        ).map_err(|_| ServerConversationError::database())?;
        let snapshot = match row {
            None => RemoteHumanDisplayCacheSnapshot::empty(),
            Some(row) => {
                let text: String = row
                    .try_get(0)
                    .map_err(|_| ServerConversationError::database())?;
                let metadata: String = row
                    .try_get(1)
                    .map_err(|_| ServerConversationError::database())?;
                match read_snapshot(key, &text).filter(|_| {
                    read_metadata(&metadata).is_some()
                        && text.len() + metadata.len() <= REMOTE_HUMAN_DISPLAY_CACHE_MAX_BYTES
                }) {
                    Some(snapshot) => {
                        tx.execute(
                            "UPDATE yichen_server.remote_human_display_cache SET last_used_at_unix_ms=$5
                             WHERE owner_principal_id=$1 AND source_kind=$2 AND source_namespace=$3
                               AND conversation_id=$4",
                            &[&key.owner_principal_id, &kind, &key.source_namespace, &key.conversation_id, &now],
                        ).map_err(|_| ServerConversationError::database())?;
                        snapshot
                    }
                    None => {
                        delete_slot(&mut tx, key)?;
                        RemoteHumanDisplayCacheSnapshot::empty()
                    }
                }
            }
        };
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(snapshot)
    }

    /// Replaces only a display slot. Message order is the source order supplied
    /// by the existing UI merge; local timestamps are used only for eviction.
    pub fn remote_human_display_cache_write(
        &self,
        key: &RemoteHumanDisplayCacheKey,
        messages: Vec<Value>,
        metadata: &RemoteHumanDisplayCacheMetadata,
        now_unix_ms: u64,
    ) -> Result<RemoteHumanDisplayCacheSnapshot, ServerConversationError> {
        let now = cache_time(now_unix_ms)?;
        metadata.validate()?;
        let metadata_text =
            serde_json::to_string(metadata).map_err(|_| ServerConversationError::invalid())?;
        let (snapshot, text) = bounded_snapshot(key, messages, metadata_text.len())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        cache_transaction(&mut tx, key)?;
        let kind = key.source_kind.as_str();
        if snapshot.messages.is_empty() {
            delete_slot(&mut tx, key)?;
        } else {
            tx.execute(
                "INSERT INTO yichen_server.remote_human_display_cache
                    (owner_principal_id, source_kind, source_namespace, conversation_id,
                     messages_json, display_metadata_json, updated_at_unix_ms, last_used_at_unix_ms)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$7)
                 ON CONFLICT (owner_principal_id, source_kind, source_namespace, conversation_id)
                 DO UPDATE SET messages_json=EXCLUDED.messages_json,
                    display_metadata_json=EXCLUDED.display_metadata_json,
                    updated_at_unix_ms=EXCLUDED.updated_at_unix_ms,
                    last_used_at_unix_ms=EXCLUDED.last_used_at_unix_ms",
                &[
                    &key.owner_principal_id,
                    &kind,
                    &key.source_namespace,
                    &key.conversation_id,
                    &text,
                    &metadata_text,
                    &now,
                ],
            )
            .map_err(|_| ServerConversationError::database())?;
        }
        evict_other_slots(&mut tx, key)?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(snapshot)
    }

    pub fn remote_human_display_cache_drop(
        &self,
        key: &RemoteHumanDisplayCacheKey,
    ) -> Result<bool, ServerConversationError> {
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        cache_transaction(&mut tx, key)?;
        let dropped = delete_slot(&mut tx, key)?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(dropped)
    }
}

fn cache_time(value: u64) -> Result<i64, ServerConversationError> {
    if value == 0 {
        return Err(ServerConversationError::invalid());
    }
    to_i64(value)
}

fn cache_transaction(
    tx: &mut postgres::Transaction<'_>,
    key: &RemoteHumanDisplayCacheKey,
) -> Result<(), ServerConversationError> {
    tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
        .map_err(|_| ServerConversationError::database())?;
    // All instances of the existing store share the same small owner-local budget.
    let lock = format!(
        "yichen.remote-human-display-cache.v1:{}",
        key.owner_principal_id
    );
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[&lock],
    )
    .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn delete_slot(
    tx: &mut postgres::Transaction<'_>,
    key: &RemoteHumanDisplayCacheKey,
) -> Result<bool, ServerConversationError> {
    let kind = key.source_kind.as_str();
    tx.execute(
        "DELETE FROM yichen_server.remote_human_display_cache
         WHERE owner_principal_id=$1 AND source_kind=$2 AND source_namespace=$3
           AND conversation_id=$4",
        &[
            &key.owner_principal_id,
            &kind,
            &key.source_namespace,
            &key.conversation_id,
        ],
    )
    .map(|count| count > 0)
    .map_err(|_| ServerConversationError::database())
}

fn evict_other_slots(
    tx: &mut postgres::Transaction<'_>,
    key: &RemoteHumanDisplayCacheKey,
) -> Result<(), ServerConversationError> {
    let kind = key.source_kind.as_str();
    let rows = tx
        .query(
            "SELECT source_kind, source_namespace, conversation_id,
                (octet_length(messages_json) + octet_length(display_metadata_json))::bigint
         FROM yichen_server.remote_human_display_cache WHERE owner_principal_id=$1
         ORDER BY (source_kind=$2 AND source_namespace=$3 AND conversation_id=$4) DESC,
                  last_used_at_unix_ms DESC, source_kind, source_namespace, conversation_id",
            &[
                &key.owner_principal_id,
                &kind,
                &key.source_namespace,
                &key.conversation_id,
            ],
        )
        .map_err(|_| ServerConversationError::database())?;
    let mut count = 0;
    let mut bytes = 0;
    for row in rows {
        let size: i64 = row
            .try_get(3)
            .map_err(|_| ServerConversationError::database())?;
        let size = usize::try_from(size).map_err(|_| ServerConversationError::corrupt())?;
        if count < REMOTE_HUMAN_DISPLAY_CACHE_MAX_CONVERSATIONS
            && size <= REMOTE_HUMAN_DISPLAY_CACHE_MAX_BYTES.saturating_sub(bytes)
        {
            count += 1;
            bytes += size;
            continue;
        }
        let source_kind: String = row
            .try_get(0)
            .map_err(|_| ServerConversationError::database())?;
        let source_namespace: String = row
            .try_get(1)
            .map_err(|_| ServerConversationError::database())?;
        let conversation_id: String = row
            .try_get(2)
            .map_err(|_| ServerConversationError::database())?;
        tx.execute(
            "DELETE FROM yichen_server.remote_human_display_cache
             WHERE owner_principal_id=$1 AND source_kind=$2 AND source_namespace=$3 AND conversation_id=$4",
            &[&key.owner_principal_id, &source_kind, &source_namespace, &conversation_id],
        ).map_err(|_| ServerConversationError::database())?;
    }
    Ok(())
}

fn bounded_snapshot(
    key: &RemoteHumanDisplayCacheKey,
    messages: Vec<Value>,
    metadata_bytes: usize,
) -> Result<(RemoteHumanDisplayCacheSnapshot, String), ServerConversationError> {
    let first = messages
        .len()
        .saturating_sub(REMOTE_HUMAN_DISPLAY_CACHE_MAX_MESSAGES);
    let mut messages: Vec<_> = messages.into_iter().skip(first).collect();
    check_message_slots(key, &messages)?;
    for message in &mut messages {
        if let Some(avatar) = message
            .get_mut("author")
            .and_then(|author| author.get_mut("avatar_data_url"))
        {
            *avatar = Value::Null;
        }
    }
    let mut envelope = RemoteHumanDisplayCacheSnapshot::empty();
    envelope.anchor_message_id = messages
        .last()
        .and_then(|row| row.get("message_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let overhead = serde_json::to_string(&envelope)
        .map_err(|_| ServerConversationError::invalid())?
        .len();
    let budget = REMOTE_HUMAN_DISPLAY_CACHE_MAX_BYTES.saturating_sub(metadata_bytes + overhead);
    let mut size = 0;
    let mut first_kept = messages.len();
    for index in (0..messages.len()).rev() {
        let row_bytes = serde_json::to_vec(&messages[index])
            .map_err(|_| ServerConversationError::invalid())?
            .len();
        let additional = row_bytes + usize::from(first_kept < messages.len());
        if additional > budget.saturating_sub(size) {
            break;
        }
        size += additional;
        first_kept = index;
    }
    messages.drain(..first_kept);
    let snapshot = RemoteHumanDisplayCacheSnapshot::from_messages(messages);
    let text = serde_json::to_string(&snapshot).map_err(|_| ServerConversationError::invalid())?;
    Ok((snapshot, text))
}

fn read_metadata(text: &str) -> Option<RemoteHumanDisplayCacheMetadata> {
    if text.len() > 1024 {
        return None;
    }
    let metadata: RemoteHumanDisplayCacheMetadata = serde_json::from_str(text).ok()?;
    metadata.validate().ok()?;
    Some(metadata)
}

fn read_snapshot(
    key: &RemoteHumanDisplayCacheKey,
    text: &str,
) -> Option<RemoteHumanDisplayCacheSnapshot> {
    if text.len() > REMOTE_HUMAN_DISPLAY_CACHE_MAX_BYTES {
        return None;
    }
    let snapshot: RemoteHumanDisplayCacheSnapshot = serde_json::from_str(text).ok()?;
    if snapshot.version != 1 || snapshot.messages.len() > REMOTE_HUMAN_DISPLAY_CACHE_MAX_MESSAGES {
        return None;
    }
    check_message_slots(key, &snapshot.messages).ok()?;
    let last_message_id = snapshot
        .messages
        .last()
        .and_then(|message| message.get("message_id"))
        .and_then(Value::as_str);
    (snapshot.anchor_message_id.as_deref() == last_message_id).then_some(snapshot)
}

fn check_message_slots(
    key: &RemoteHumanDisplayCacheKey,
    messages: &[Value],
) -> Result<(), ServerConversationError> {
    let mut ids = BTreeSet::new();
    let conversation_field = match key.source_kind {
        RemoteHumanDisplayCacheKind::Personal => "conversation_id",
        RemoteHumanDisplayCacheKind::Server => "thread_id",
    };
    for message in messages {
        let message_id = message
            .get("message_id")
            .and_then(Value::as_str)
            .ok_or_else(ServerConversationError::invalid)?;
        if !lower_hex(message_id, 32)
            || message.get(conversation_field).and_then(Value::as_str)
                != Some(key.conversation_id.as_str())
            || !ids.insert(message_id)
        {
            return Err(ServerConversationError::invalid());
        }
    }
    Ok(())
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(kind: RemoteHumanDisplayCacheKind) -> RemoteHumanDisplayCacheKey {
        RemoteHumanDisplayCacheKey::from_native_scope(
            "1".repeat(64),
            kind,
            "2".repeat(64),
            "3".repeat(32),
        )
        .unwrap()
    }

    fn message(index: usize) -> Value {
        json!({"message_id":format!("{index:032x}"),"conversation_id":"3".repeat(32),
            "body":"text","created_at_ms":index + 1,"author":{"actor_id":"4".repeat(64),
            "actor_kind":"human","display_name":"Human","source_device_id":"5".repeat(32),
            "source_workspace_id":"6".repeat(32),"avatar_data_url":"data:image/png;base64,bytes"}})
    }

    #[test]
    fn cache_keeps_latest_source_order_and_anchor_not_a_clock_watermark() {
        let mut messages: Vec<_> = (1..=170).map(message).collect();
        messages.last_mut().unwrap()["created_at_ms"] = json!(1);
        let (snapshot, text) =
            bounded_snapshot(&key(RemoteHumanDisplayCacheKind::Personal), messages, 100).unwrap();
        assert_eq!(snapshot.messages.len(), 160);
        assert_eq!(snapshot.messages[0]["message_id"], format!("{:032x}", 11));
        assert_eq!(
            snapshot.anchor_message_id.as_deref(),
            Some(format!("{:032x}", 170).as_str())
        );
        assert!(!text.contains("data:image"));
        assert!(read_snapshot(&key(RemoteHumanDisplayCacheKind::Personal), &text).is_some());
    }

    #[test]
    fn cache_bounds_serialized_utf8_bytes_and_drops_bad_snapshots_only_as_a_miss() {
        let mut messages = vec![message(1), message(2), message(3)];
        for row in &mut messages {
            row["body"] = json!("x".repeat(900_000));
        }
        let key = key(RemoteHumanDisplayCacheKind::Personal);
        let (snapshot, text) = bounded_snapshot(&key, messages, 100).unwrap();
        assert_eq!(snapshot.messages.len(), 2);
        assert!(text.len() <= REMOTE_HUMAN_DISPLAY_CACHE_MAX_BYTES);
        assert!(read_snapshot(&key, "{broken").is_none());
        let mut invalid = snapshot.clone();
        invalid.anchor_message_id = Some("f".repeat(32));
        assert!(read_snapshot(&key, &serde_json::to_string(&invalid).unwrap()).is_none());
    }

    #[test]
    fn cache_checks_slot_boundaries_without_reinterpreting_display_rows() {
        let key = key(RemoteHumanDisplayCacheKind::Personal);
        let mut row = message(1);
        row["body"] = json!("C:/source/file.rs\n{\"code\":\"let value = 1;\"}");
        row["content"] = json!({"version":1,"parts":[{"kind":"text","part_id":"text","text":"body"}],
            "display_hint":"future UI field"});
        row["files"] = json!([{"file_ref":{"version":1,"file_id":"7".repeat(32),
            "sha256":"8".repeat(64),"byte_length":0,"mime_type":"application/octet-stream"},
            "display_name":"empty.txt"}]);
        row["display_hint"] = json!({"future":true});
        let (snapshot, text) = bounded_snapshot(&key, vec![row.clone()], 100).unwrap();
        for field in ["body", "content", "files", "display_hint"] {
            assert_eq!(snapshot.messages[0][field], row[field]);
        }
        assert!(read_snapshot(&key, &text).is_some());
        let mut row = message(1);
        row["conversation_id"] = json!("a".repeat(32));
        assert!(bounded_snapshot(&key, vec![row], 100).is_err());
        assert!(bounded_snapshot(&key, vec![message(1), message(1)], 100).is_err());
    }
}
