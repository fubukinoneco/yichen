use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use yichen_contracts::ConversationGuestPublicationPartId;

pub type ConversationMessageParts = BTreeMap<String, ConversationMessagePart>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationMessagePart {
    pub response_id: String,
    pub response_ordinal: u16,
    pub response_segment_count: u16,
    pub response_delivery_status: String,
}

impl ConversationMessagePart {
    pub fn is_valid(&self) -> bool {
        self.response_id.len() == 32
            && self.response_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && (2..=40).contains(&self.response_segment_count)
            && self.response_ordinal < self.response_segment_count
            && self.response_delivery_status == "delivered"
    }
}

/// This is called inside the publication transaction, never on a later read
/// or a replay. Use a fresh group key, not an upstream id or a possibly hidden
/// first message id. Single-row publications cost no extra query.
pub(super) fn record(
    tx: &mut Transaction<'_>,
    crypto: &IdentityCrypto,
    workspace: &str,
    thread: &str,
    author: &str,
    ids: &[String],
) -> Result<(), ServerConversationError> {
    match ids.len() {
        1 => return Ok(()),
        2..=40 => (),
        _ => return Err(ServerConversationError::invalid()),
    }
    let response = random_hex::<16>(crypto)?;
    let changed = tx.execute(
        "INSERT INTO yichen_server.conversation_publication_parts
            (workspace_id, message_id, response_id, response_ordinal, response_segment_count)
         SELECT m.workspace_id, m.message_id, $4, (s.n - 1)::smallint, cardinality($5)::smallint
         FROM unnest($5::character(32)[]) WITH ORDINALITY AS s(id, n)
         JOIN yichen_server.conversation_messages m ON m.workspace_id = $1 AND m.message_id = s.id
         WHERE m.thread_id = $2 AND m.author_member_id = $3 AND m.author_kind = 'ai'",
        &[&workspace, &thread, &author, &response, &ids],
    ).map_err(|_| ServerConversationError::database())?;
    if changed != ids.len() as u64 {
        return Err(ServerConversationError::corrupt());
    }
    Ok(())
}

/// The receipt frontier is the write authority. Partial or out-of-order sends
/// remain individual messages, and history reads never synthesize this group.
pub(super) fn record_guest_batch(
    tx: &mut Transaction<'_>,
    crypto: &IdentityCrypto,
    workspace: &str,
    thread: &str,
    actor: &str,
    publication_id: &str,
) -> Result<(), ServerConversationError> {
    let Some(part) = ConversationGuestPublicationPartId::parse(publication_id) else {
        return Ok(());
    };
    if !part.is_final() {
        return Ok(());
    }
    let publication_ids: Vec<_> = part.batch_ids().collect();
    let rows = tx.query(
        "SELECT m.message_id, m.thread_sequence
         FROM unnest($4::text[]) WITH ORDINALITY AS expected(publication_id, ordinal)
         JOIN yichen_server.conversation_guest_ai_reply_receipts r
           ON r.workspace_id=$1 AND r.actor_id=$3 AND r.publication_id=expected.publication_id
         JOIN yichen_server.conversation_messages m USING (workspace_id, message_id)
         JOIN yichen_server.conversation_message_content c USING (workspace_id, message_id)
         WHERE m.thread_id=$2 AND m.author_member_id=$3 AND m.author_kind='ai'
           AND m.author_role_id='guest_framework' AND r.relay_version=2
           AND r.request_fingerprint IS NULL AND r.publication_receipt_json IS NULL
         ORDER BY expected.ordinal",
        &[&workspace, &thread, &actor, &publication_ids],
    ).map_err(|_| ServerConversationError::database())?;
    if rows.len() != publication_ids.len()
        || rows.windows(2).any(|pair| pair[0].get::<_, i64>(1) >= pair[1].get::<_, i64>(1))
    {
        return Ok(());
    }
    let message_ids: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    record(tx, crypto, workspace, thread, actor, &message_ids)
}

/// Restrict the overlay to the page already admitted by the conversation.
/// In particular this query never follows the group key to other rows.
pub(super) fn load_message_parts(
    tx: &mut Transaction<'_>,
    workspace: &str,
    thread: &str,
    ids: &[String],
) -> Result<ConversationMessageParts, ServerConversationError> {
    let mut result = BTreeMap::new();
    if ids.is_empty() {
        return Ok(result);
    }
    let rows = tx.query(
        "SELECT p.message_id, p.response_id, p.response_ordinal, p.response_segment_count
         FROM yichen_server.conversation_publication_parts p
         JOIN yichen_server.conversation_messages m USING (workspace_id, message_id)
         WHERE p.workspace_id = $1 AND m.thread_id = $2 AND m.author_kind = 'ai'
           AND p.message_id = ANY($3::character(32)[])",
        &[&workspace, &thread, &ids],
    ).map_err(|_| ServerConversationError::database())?;
    for row in rows {
        let part = ConversationMessagePart {
            response_id: row.get(1),
            response_ordinal: row.get::<_, i16>(2) as u16,
            response_segment_count: row.get::<_, i16>(3) as u16,
            response_delivery_status: "delivered".into(),
        };
        if !part.is_valid() || result.insert(row.get(0), part).is_some() {
            return Err(ServerConversationError::corrupt());
        }
    }
    Ok(result)
}
