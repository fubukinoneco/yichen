use super::*;
use base64ct::{Base64, Encoding};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use yichen_contracts::{
    ConversationSessionAuthorityV1, ConversationSessionCloseRequestV1,
    ConversationSessionCreateRequestV1, ConversationSessionListRequestV1,
    ConversationSessionPageV1,
    ConversationSessionRenameRequestV1,
};
use super::sessions::{self, SessionMutation, SessionOwner};

const PERSONAL_PAGE_BYTES: usize = 160_000;

#[path = "conversation_personal_relay.rs"]
mod relay;
pub use relay::*;

#[path = "conversation_pdi_relay.rs"]
mod pdi_relay;
pub use pdi_relay::*;

#[path = "conversation_media.rs"]
mod media;
pub use media::*;

#[path = "conversation_content_personal.rs"]
mod content_personal;
pub use content_personal::*;
#[path = "conversation_files_personal.rs"]
mod file_personal;
pub use file_personal::*;

#[path = "conversation_personal_groups.rs"]
mod groups;
pub use groups::*;

/// Captured by native identity/database selection, never deserialized from wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalConversationHostBinding {
    person_id: String,
    device_id: String,
    source_workspace_id: String,
    database_binding: String,
}

impl PersonalConversationHostBinding {
    pub fn from_native_profile(
        person_id: String,
        device_id: String,
        source_workspace_id: String,
        database_binding: String,
    ) -> Result<Self, ServerConversationError> {
        if !lower_hex(&person_id, 64)
            || !lower_hex(&device_id, 32)
            || !identifier(&source_workspace_id, 512)
            || !identifier(&database_binding, 512)
        {
            return Err(ServerConversationError::invalid());
        }
        Ok(Self {
            person_id,
            device_id,
            source_workspace_id,
            database_binding,
        })
    }

    #[must_use]
    pub fn database_binding(&self) -> &str {
        &self.database_binding
    }
    #[must_use]
    pub fn person_id(&self) -> &str {
        &self.person_id
    }
    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.device_id
    }
    #[must_use]
    pub fn source_workspace_id(&self) -> &str {
        &self.source_workspace_id
    }
}

/// This is a native authority argument, not an authentication assertion in a
/// request. The caller must retain a current native/trust fence via Admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalConversationPrincipal {
    host: PersonalConversationHostBinding,
    person_id: String,
    device_id: String,
    source_workspace_id: String,
    native_principal_id: String,
    identity_epoch: String,
    trust_generation: u64,
}

impl PersonalConversationPrincipal {
    #[allow(clippy::too_many_arguments)]
    pub fn from_native_authority(
        host: PersonalConversationHostBinding,
        person_id: String,
        device_id: String,
        source_workspace_id: String,
        native_principal_id: String,
        identity_epoch: String,
        trust_generation: u64,
    ) -> Result<Self, ServerConversationError> {
        if person_id != host.person_id
            || !lower_hex(&person_id, 64)
            || !lower_hex(&device_id, 32)
            || !identifier(&source_workspace_id, 512)
            || !lower_hex(&native_principal_id, 64)
            || !lower_hex(&identity_epoch, 32)
            || trust_generation == 0
        {
            return Err(personal_denied());
        }
        Ok(Self {
            host,
            person_id,
            device_id,
            source_workspace_id,
            native_principal_id,
            identity_epoch,
            trust_generation,
        })
    }
    #[must_use]
    pub fn host(&self) -> &PersonalConversationHostBinding {
        &self.host
    }
    #[must_use]
    pub fn person_id(&self) -> &str {
        &self.person_id
    }
    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.device_id
    }
    #[must_use]
    pub fn source_workspace_id(&self) -> &str {
        &self.source_workspace_id
    }
    #[must_use]
    pub fn native_principal_id(&self) -> &str {
        &self.native_principal_id
    }
    #[must_use]
    pub fn identity_epoch(&self) -> &str {
        &self.identity_epoch
    }
    #[must_use]
    pub const fn trust_generation(&self) -> u64 {
        self.trust_generation
    }
}

/// Implemented only by the native adapter. The guard must prevent identity
/// switch/revocation from crossing the DB admission/commit linearization point.
/// No network, model work, or long polling is performed while it is held.
pub trait PersonalConversationAdmission {
    type Guard<'a>
    where
        Self: 'a;
    fn enter<'a>(
        &'a self,
        principal: &PersonalConversationPrincipal,
    ) -> Result<Self::Guard<'a>, ServerConversationError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalConversationActorKind {
    Human,
    Ai,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationAuthor {
    pub actor_id: String,
    pub actor_kind: PersonalConversationActorKind,
    pub display_name: String,
    pub source_device_id: String,
    pub source_workspace_id: String,
    pub avatar_data_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationMessage {
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutation_id: Option<String>,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    pub body: String,
    pub created_at_ms: u64,
    pub author: PersonalConversationAuthor,
}

impl PersonalConversationMessage {
    pub fn has_valid_reply_target_id(&self) -> bool {
        self.reply_to_message_id
            .as_deref()
            .is_none_or(|id| lower_hex(id, 32) && id != self.message_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationPublish {
    pub conversation_id: String,
    pub mutation_id: String,
    pub body: String,
    pub author: PersonalConversationAuthor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
}

impl PersonalConversationPublish {
    pub fn request_fingerprint(&self) -> Result<String, ServerConversationError> {
        canonical_fingerprint(
            &serde_json::to_value(self).map_err(|_| ServerConversationError::invalid())?,
        )
    }

    pub fn matches_message(&self, message: &PersonalConversationMessage) -> bool {
        message.mutation_id.as_deref() == Some(self.mutation_id.as_str())
            && message.conversation_id == self.conversation_id
            && message.reply_to_message_id == self.reply_to_message_id
            && message.body == self.body
            && message.author == self.author
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersonalConversationReceipt {
    Published {
        mutation_id: String,
        message: PersonalConversationMessage,
    },
    NotFound {
        mutation_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationContact {
    pub actor_id: String,
    pub actor_kind: PersonalConversationActorKind,
    pub display_name: String,
    pub source_device_id: String,
    pub source_workspace_id: String,
    pub conversation_id: String,
    pub profile_revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationDirectory {
    pub public_conversation_id: String,
    pub directory_revision: String,
    pub contacts: Vec<PersonalConversationContact>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationHistory {
    pub messages: Vec<PersonalConversationMessage>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationProfilePublish {
    pub revision: String,
    pub display_name: String,
    pub avatar_data_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationProfileRegistered {
    pub revision: String,
    pub registered: bool,
    pub actor_id: String,
    pub source_device_id: String,
    pub source_workspace_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationProfile {
    pub actor_id: String,
    pub source_device_id: String,
    pub source_workspace_id: String,
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_modified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    // Deliberately serialize null on a clear. Old message snapshots never read
    // this current-profile field as a historical avatar fallback.
    pub avatar_data_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalConversationRosterProfile {
    pub source_device_id: String,
    pub source_workspace_id: String,
    pub profile: yichen_contracts::PdiPersonalRosterAiV1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationScope {
    pub scope_id: String,
    pub public_conversation_id: String,
    pub human_actor_id: String,
}

struct PersonalContext {
    scope_id: String,
    human_actor_id: String,
}

#[cfg(test)]
#[path = "conversation_personal_live_tests.rs"]
mod live_owner_tests;

impl PostgresConversationStore {
    /// Reads existing source profiles without creating a scope, actor or thread.
    pub fn personal_roster_profiles<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
    ) -> Result<Vec<PersonalConversationRosterProfile>, ServerConversationError> {
        let mut client = self.lock_client()?;
        let mut tx = client.build_transaction().read_only(true)
            .isolation_level(postgres::IsolationLevel::RepeatableRead).start()
            .map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        let host = principal.host();
        let rows = tx.query(
            "SELECT a.native_device_id,a.native_source_workspace_id,a.actor_id,p.display_name,p.profile_revision,p.accepting
             FROM yichen_server.conversation_scopes s
             JOIN yichen_server.conversation_actors a ON a.workspace_id=s.workspace_id
             JOIN yichen_server.conversation_native_profiles p ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
             WHERE s.scope_kind='personal' AND s.host_person_id=$1 AND s.host_device_id=$2
               AND s.host_source_workspace_id=$3 AND s.host_database_binding=$4
               AND a.actor_kind='ai' AND a.native_person_id=$1
             ORDER BY a.native_device_id,a.native_source_workspace_id LIMIT $5",
            &[&host.person_id(),&host.device_id(),&host.source_workspace_id(),&host.database_binding(),
                &((yichen_contracts::PDI_PERSONAL_ROSTER_MAX_ENTRIES + 1) as i64)],
        ).map_err(|_| ServerConversationError::database())?;
        if rows.len() > yichen_contracts::PDI_PERSONAL_ROSTER_MAX_ENTRIES {
            return Err(ServerConversationError::corrupt());
        }
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            let profile = PersonalConversationRosterProfile {
                source_device_id: row.get(0), source_workspace_id: row.get(1),
                profile: yichen_contracts::PdiPersonalRosterAiV1 {
                    actor_id: row.get(2), display_name: row.get(3), profile_revision: row.get(4), accepting: row.get(5),
                },
            };
            if !lower_hex(&profile.source_device_id,32) || !identifier(&profile.source_workspace_id,512)
                || !lower_hex(&profile.profile.actor_id,32) || !display_name(&profile.profile.display_name)
                || !identifier(&profile.profile.profile_revision,256)
                || result.last().is_some_and(|previous: &PersonalConversationRosterProfile|
                    previous.source_device_id == profile.source_device_id
                        && previous.source_workspace_id == profile.source_workspace_id) {
                return Err(ServerConversationError::corrupt());
            }
            result.push(profile);
        }
        let _guard = admission.enter(principal)?;
        tx.commit().map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    fn personal_transaction<A: PersonalConversationAdmission, R>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        now: u64,
        operation: impl FnOnce(
            &mut Transaction<'_>,
            &PersonalContext,
        ) -> Result<R, ServerConversationError>,
    ) -> Result<R, ServerConversationError> {
        if now == 0 {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        // The supported owner runtime is PostgreSQL 17. The whole transaction,
        // not merely each individual query, has an absolute execution bound.
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        let context = ensure_personal_context(&self.crypto, &mut tx, principal, now)?;
        let result = operation(&mut tx, &context)?;
        let _guard = admission.enter(principal)?;
        tx.commit().map_err(|_| {
            ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown)
        })?;
        Ok(result)
    }

    pub fn personal_initialize<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        now: u64,
    ) -> Result<PersonalConversationScope, ServerConversationError> {
        self.personal_transaction(principal, admission, now, |tx, context| {
            Ok(PersonalConversationScope {
                scope_id: context.scope_id.clone(),
                human_actor_id: context.human_actor_id.clone(),
                public_conversation_id: ensure_public_thread(
                    &self.crypto,
                    tx,
                    &context.scope_id,
                    now,
                )?,
            })
        })
    }

    pub fn personal_directory<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationDirectory, ServerConversationError> {
        validate_page(cursor, limit, true)?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            let public_conversation_id = ensure_public_thread(&self.crypto, tx, &context.scope_id, now)?;
            let revision: i64 = tx.query_one(
                "SELECT directory_revision FROM yichen_server.conversation_scopes WHERE workspace_id=$1",
                &[&context.scope_id],
            ).map_err(|_| ServerConversationError::database())?.get(0);
            let rows = tx.query(
                "SELECT a.actor_id,a.native_device_id,a.native_source_workspace_id,p.display_name,p.profile_revision
                 FROM yichen_server.conversation_actors a JOIN yichen_server.conversation_native_profiles p
                   ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
                 WHERE a.workspace_id=$1 AND a.actor_kind='ai'
                   AND ($2::character(32) IS NULL OR a.actor_id>$2)
                 ORDER BY a.actor_id LIMIT $3",
                &[&context.scope_id, &cursor, &(i64::from(limit)+1)],
            ).map_err(|_| ServerConversationError::database())?;
            let has_more = rows.len() > usize::from(limit);
            let mut result = PersonalConversationDirectory { public_conversation_id,
                directory_revision: revision.to_string(), contacts: vec![], next_cursor: None };
            for row in rows.into_iter().take(usize::from(limit)) {
                let actor_id: String = row.get(0);
                let conversation_id = ensure_direct_thread(&self.crypto, tx, &context.scope_id,
                    &context.human_actor_id, &actor_id, now)?;
                result.contacts.push(PersonalConversationContact { actor_id,
                    actor_kind: PersonalConversationActorKind::Ai, source_device_id: row.get(1),
                    source_workspace_id: row.get(2), display_name: row.get(3), profile_revision: row.get(4),
                    conversation_id });
            }
            if has_more { result.next_cursor = result.contacts.last().map(|contact| contact.actor_id.clone()); }
            fit_directory(&mut result)?;
            Ok(result)
        })
    }

    pub fn personal_session_list<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &ConversationSessionListRequestV1,
        now: u64,
    ) -> Result<ConversationSessionPageV1, ServerConversationError> {
        sessions::validate_cursor(request)?;
        if now == 0 {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        let page = if let Some(context) = find_personal_context(&mut tx, principal)? {
            sessions::list(&mut tx, &personal_session_owner(&context, principal), request)?
        } else {
            ConversationSessionPageV1 { sessions: vec![], next_cursor: None }
        };
        let _guard = admission.enter(principal)?;
        tx.commit().map_err(|_| ServerConversationError::database())?;
        Ok(page)
    }

    pub fn personal_session_create<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &ConversationSessionCreateRequestV1,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.personal_session_mutation(principal, admission, SessionMutation::Create(request), now)
    }

    pub fn personal_session_rename<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &ConversationSessionRenameRequestV1,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.personal_session_mutation(principal, admission, SessionMutation::Rename(request), now)
    }

    pub fn personal_session_close<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &ConversationSessionCloseRequestV1,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.personal_session_mutation(principal, admission, SessionMutation::Close(request), now)
    }

    fn personal_session_mutation<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        mutation: SessionMutation<'_>,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.personal_transaction(principal, admission, now, |tx, context| {
            self.mutate_session(tx, &personal_session_owner(context, principal), mutation, now)
        })
    }

    pub fn personal_history<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationHistory, ServerConversationError> {
        let before = personal_history_cursor(conversation_id, cursor, limit)?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            let (mut entries, mut has_more) =
                load_personal_history_rows(tx, context, conversation_id, before, limit)?;
            // Existing consumers deny unknown fields. Only the negotiated page
            // projects reply metadata; the legacy page retains its wire shape.
            for (message, _) in &mut entries {
                message.reply_to_message_id = None;
            }
            // Keep a descending prefix. Its final sequence is the exact next
            // cursor even when byte budget, not row count, determines the page.
            loop {
                let page = PersonalConversationHistory {
                    messages: entries.iter().rev().map(|entry| entry.0.clone()).collect(),
                    next_cursor: has_more.then(|| entries.last().map(|entry| entry.1.to_string())).flatten(),
                };
                if serialized_len(&page)? <= PERSONAL_PAGE_BYTES { return Ok(page); }
                entries.pop(); has_more = true;
                if entries.is_empty() { return Err(ServerConversationError::corrupt()); }
            }
        })
    }

    /// Live-only read of an existing exact thread. No scope, actor or history is created.
    pub fn personal_live_poll<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation_id: &str,
        epoch: &str,
        now: u64,
    ) -> Result<yichen_contracts::ConversationLivePollResult, ServerConversationError> {
        if now == 0 || !lower_hex(conversation_id,32) || !crate::live_conversation::valid_live_epoch(epoch) {
            return Err(ServerConversationError::invalid());
        }
        let scope_key = self.personal_live_read_fence(principal,admission,conversation_id)?;
        let result = crate::live_conversation::poll_live_body(&scope_key,conversation_id,epoch,std::time::Duration::from_secs(6))
            .map_err(|_| ServerConversationError::new(ServerConversationErrorKind::Unavailable))?;
        if self.personal_live_read_fence(principal,admission,conversation_id)? != scope_key {
            return Err(personal_denied());
        }
        Ok(result)
    }

    fn personal_live_read_fence<A: PersonalConversationAdmission>(
        &self, principal:&PersonalConversationPrincipal, admission:&A, conversation_id:&str,
    ) -> Result<String,ServerConversationError> {
        let mut client=self.lock_client()?;
        let mut tx=client.transaction().map_err(|_|ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_|ServerConversationError::database())?;
        let context=existing_personal_context(&mut tx,principal)?;
        load_personal_thread(&mut tx,&context,conversation_id,false)?;
        let key=personal_live_scope_key(&principal.host,&context.scope_id)?;
        let _guard=admission.enter(principal)?;
        tx.commit().map_err(|_|ServerConversationError::database())?;
        Ok(key)
    }

    pub fn personal_publish<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationPublish,
        now: u64,
    ) -> Result<PersonalConversationReceipt, ServerConversationError> {
        self.personal_publish_with_files(principal,admission,request,now,None)
    }

    fn personal_publish_with_files<A: PersonalConversationAdmission>(
        &self, principal: &PersonalConversationPrincipal, admission: &A,
        request: &PersonalConversationPublish, now: u64,
        files: Option<&[yichen_contracts::ConversationFileAttachmentV1]>,
    ) -> Result<PersonalConversationReceipt, ServerConversationError> {
        validate_human_publish(principal, request)?;
        let fingerprint = if let Some(files)=files {
            file_personal::personal_file_fingerprint(request,files)?
        }else{request.request_fingerprint()?};
        let mut live = None;
        let result = self.personal_transaction(principal, admission, now, |tx, context| {
            lock_personal_mutation(tx, context, "human", &request.mutation_id)?;
            if let Some((stored_fingerprint, message)) = personal_human_receipt(tx, context, principal, &request.mutation_id)? {
                if fingerprint != stored_fingerprint || !request.matches_message(&message) { return Err(personal_conflict()); }
                return Ok(PersonalConversationReceipt::Published { mutation_id: request.mutation_id.clone(), message });
            }
            sessions::require_managed_send(tx, &context.scope_id, &context.human_actor_id, &request.conversation_id, false)?;
            let thread = load_personal_thread(tx, context, &request.conversation_id, true)?;
            if files.is_some(){super::files::reject_ai_file_target(tx,&context.scope_id,&thread,&context.human_actor_id)?;}
            self.check_direct_ai_send(tx,&context.scope_id,&thread,&context.human_actor_id)?;
            if let Some(reply_to) = &request.reply_to_message_id {
                ensure_reply_in_thread(tx, &thread.thread_id, reply_to)?;
            }
            let previous_name=tx.query_opt(
                "SELECT author_display_name FROM yichen_server.conversation_messages
                 WHERE workspace_id=$1 AND author_member_id=$2
                 ORDER BY workspace_event_sequence DESC LIMIT 1",
                &[&context.scope_id,&context.human_actor_id],
            ).map_err(|_|ServerConversationError::database())?.map(|row|row.get::<_,String>(0));
            if previous_name.as_deref()!=Some(request.author.display_name.as_str()) {
                tx.execute("UPDATE yichen_server.conversation_scopes SET directory_revision=directory_revision+1 WHERE workspace_id=$1",
                    &[&context.scope_id]).map_err(|_|ServerConversationError::database())?;
            }
            let message = insert_conversation_message(&self.crypto, tx, ConversationAuthorSnapshot {
                scope_id: context.scope_id.clone(), actor_id: context.human_actor_id.clone(),
                kind: "human".into(), display_name: request.author.display_name.clone(), role: None,
                native_principal_id: Some(principal.native_principal_id.clone()),
                source_device_id: Some(principal.device_id.clone()),
                source_workspace_id: Some(principal.source_workspace_id.clone()),
                avatar_data_url: request.author.avatar_data_url.clone(),
            }, &thread, request.reply_to_message_id.clone(), request.body.clone(), now)?;
            if let Some(files)=files {
                super::files::pin_files(tx,&context.scope_id,&context.human_actor_id,&thread.thread_id,
                    &message.message_id,&yichen_contracts::ConversationMediaPublicationV1::Human {mutation_id:request.mutation_id.clone()},files)?;
            }
            tx.execute(
                "INSERT INTO yichen_server.conversation_mutation_receipts
                 (workspace_id,actor_id,native_source_workspace_id,native_principal_id,mutation_id,request_fingerprint,message_id)
                 VALUES ($1,$2,$3,$4,$5,$6,$7)",
                &[&context.scope_id,&context.human_actor_id,&principal.source_workspace_id,
                  &principal.native_principal_id,&request.mutation_id,&fingerprint,&message.message_id],
            ).map_err(|_| ServerConversationError::database())?;
            let live_key=personal_live_scope_key(&principal.host,&context.scope_id)?;
            live = message.live_body(&principal.host.source_workspace_id,
                yichen_contracts::BeichenActivityChannel::PersonalFramework)
                .map(|body| (live_key,body));
            Ok(PersonalConversationReceipt::Published { mutation_id: request.mutation_id.clone(),
                message: stored_personal_message(message, Some(request.mutation_id.clone()))? })
        })?;
        if let Some((key,body))=live { crate::live_conversation::publish_committed_body(&key,body); }
        Ok(result)
    }

    pub fn personal_receipt<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        mutation_id: &str,
        now: u64,
    ) -> Result<PersonalConversationReceipt, ServerConversationError> {
        if !identifier(mutation_id, 256) {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            Ok(
                match personal_human_receipt(tx, context, principal, mutation_id)? {
                    Some((_, message)) => PersonalConversationReceipt::Published {
                        mutation_id: mutation_id.into(),
                        message,
                    },
                    None => PersonalConversationReceipt::NotFound {
                        mutation_id: mutation_id.into(),
                    },
                },
            )
        })
    }

    pub fn personal_profile_publish<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationProfilePublish,
        now: u64,
    ) -> Result<PersonalConversationProfileRegistered, ServerConversationError> {
        if !identifier(&request.revision, 256) || !display_name(&request.display_name) {
            return Err(ServerConversationError::invalid());
        }
        validate_avatar(request.avatar_data_url.as_deref())?;
        let fingerprint = canonical_fingerprint(
            &serde_json::to_value(request).map_err(|_| ServerConversationError::invalid())?,
        )?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            let actor_id = ensure_personal_ai(&self.crypto, tx, context, principal)?;
            if let Some(row) = tx.query_opt(
                "SELECT profile_fingerprint FROM yichen_server.conversation_native_profile_revisions
                 WHERE workspace_id=$1 AND actor_id=$2 AND profile_revision=$3",
                &[&context.scope_id,&actor_id,&request.revision],
            ).map_err(|_| ServerConversationError::database())? {
                if row.get::<_,String>(0) != fingerprint { return Err(personal_conflict()); }
            }
            let old = tx.query_opt(
                "SELECT profile_revision,profile_fingerprint FROM yichen_server.conversation_native_profiles
                 WHERE workspace_id=$1 AND actor_id=$2 FOR UPDATE", &[&context.scope_id,&actor_id],
            ).map_err(|_| ServerConversationError::database())?;
            let changed = match old {
                Some(row) if row.get::<_,String>(0) == request.revision => {
                    if row.get::<_,String>(1) != fingerprint { return Err(personal_conflict()); }
                    false
                }
                _ => true,
            };
            if changed {
                tx.execute("INSERT INTO yichen_server.conversation_native_profile_revisions
                    (workspace_id,actor_id,profile_revision,profile_fingerprint) VALUES ($1,$2,$3,$4)
                    ON CONFLICT DO NOTHING", &[&context.scope_id,&actor_id,&request.revision,&fingerprint])
                    .map_err(|_| ServerConversationError::database())?;
                tx.execute(
                    "INSERT INTO yichen_server.conversation_native_profiles
                     (workspace_id,actor_id,profile_revision,profile_fingerprint,display_name,avatar_data_url,updated_at_unix_ms)
                     VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (workspace_id,actor_id) DO UPDATE
                     SET profile_revision=EXCLUDED.profile_revision,profile_fingerprint=EXCLUDED.profile_fingerprint,
                         display_name=EXCLUDED.display_name,avatar_data_url=EXCLUDED.avatar_data_url,
                         updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                    &[&context.scope_id,&actor_id,&request.revision,&fingerprint,&request.display_name,
                      &request.avatar_data_url,&to_i64(now)?],
                ).map_err(|_| ServerConversationError::database())?;
                tx.execute("UPDATE yichen_server.conversation_scopes SET directory_revision=directory_revision+1 WHERE workspace_id=$1",
                    &[&context.scope_id]).map_err(|_| ServerConversationError::database())?;
            }
            Ok(PersonalConversationProfileRegistered { revision: request.revision.clone(), registered: true,
                actor_id, source_device_id: principal.device_id.clone(), source_workspace_id: principal.source_workspace_id.clone() })
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn personal_profile<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        actor_id: &str,
        source_device_id: &str,
        source_workspace_id: &str,
        revision: Option<&str>,
        now: u64,
    ) -> Result<PersonalConversationProfile, ServerConversationError> {
        if !lower_hex(actor_id, 32)
            || !lower_hex(source_device_id, 32)
            || !identifier(source_workspace_id, 512)
            || revision.is_some_and(|value| !identifier(value, 256))
        {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            let row = tx.query_opt(
                "SELECT p.profile_revision,p.display_name,p.avatar_data_url
                 FROM yichen_server.conversation_native_profiles p JOIN yichen_server.conversation_actors a
                 ON a.workspace_id=p.workspace_id AND a.actor_id=p.actor_id
                 WHERE a.workspace_id=$1 AND a.actor_id=$2 AND a.actor_kind='ai'
                   AND a.native_device_id=$3 AND a.native_source_workspace_id=$4",
                &[&context.scope_id,&actor_id,&source_device_id,&source_workspace_id],
            ).map_err(|_| ServerConversationError::database())?.ok_or_else(personal_denied)?;
            let current: String = row.get(0);
            let not_modified = revision == Some(current.as_str());
            Ok(PersonalConversationProfile { actor_id: actor_id.into(), source_device_id: source_device_id.into(),
                source_workspace_id: source_workspace_id.into(), revision: current,
                not_modified: not_modified.then_some(true), display_name: (!not_modified).then(|| row.get(1)),
                avatar_data_url: if not_modified { None } else { row.get(2) } })
        })
    }
}

fn personal_live_scope_key(host:&PersonalConversationHostBinding,scope_id:&str)->Result<String,ServerConversationError> {
    canonical_fingerprint(&json!(["conversation.personal.live.v1",host.person_id,host.device_id,
        host.source_workspace_id,host.database_binding,scope_id]))
}

fn existing_personal_context(tx:&mut Transaction<'_>,principal:&PersonalConversationPrincipal)
    -> Result<PersonalContext,ServerConversationError> {
    find_personal_context(tx, principal)?.ok_or_else(personal_denied)
}

fn find_personal_context(tx:&mut Transaction<'_>,principal:&PersonalConversationPrincipal)
    -> Result<Option<PersonalContext>,ServerConversationError> {
    let host=&principal.host;
    let row=tx.query_opt("SELECT s.workspace_id,a.actor_id FROM yichen_server.conversation_scopes s
        JOIN yichen_server.conversation_actors a ON a.workspace_id=s.workspace_id AND a.actor_kind='human'
        WHERE s.scope_kind='personal' AND s.host_person_id=$1 AND s.host_device_id=$2
          AND s.host_source_workspace_id=$3 AND s.host_database_binding=$4
          AND a.native_person_id=$5 AND a.native_device_id=$6 AND a.native_source_workspace_id=$7
          AND a.native_principal_id=$8 FOR SHARE OF s,a",
        &[&host.person_id,&host.device_id,&host.source_workspace_id,&host.database_binding,
            &principal.person_id,&principal.device_id,&principal.source_workspace_id,&principal.native_principal_id])
        .map_err(|_|ServerConversationError::database())?;
    Ok(row.map(|row| PersonalContext {scope_id:row.get(0),human_actor_id:row.get(1)}))
}

fn personal_session_owner<'a>(context: &'a PersonalContext, principal: &'a PersonalConversationPrincipal) -> SessionOwner<'a> {
    SessionOwner {
        authority: ConversationSessionAuthorityV1::Personal,
        scope: &context.scope_id,
        actor: &context.human_actor_id,
        source: principal.host().source_workspace_id(),
    }
}

fn ensure_personal_context(
    crypto: &IdentityCrypto,
    tx: &mut Transaction<'_>,
    principal: &PersonalConversationPrincipal,
    now: u64,
) -> Result<PersonalContext, ServerConversationError> {
    let host = &principal.host;
    let binding = canonical_fingerprint(&json!([
        "conversation.personal.host.v1",
        host.person_id,
        host.device_id,
        host.source_workspace_id,
        host.database_binding
    ]))?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[&binding],
    )
    .map_err(|_| ServerConversationError::database())?;
    let scope = tx
        .query_opt(
            "SELECT workspace_id FROM yichen_server.conversation_scopes
         WHERE scope_kind='personal' AND host_person_id=$1 AND host_device_id=$2
           AND host_source_workspace_id=$3 AND host_database_binding=$4",
            &[
                &host.person_id,
                &host.device_id,
                &host.source_workspace_id,
                &host.database_binding,
            ],
        )
        .map_err(|_| ServerConversationError::database())?;
    let scope_id = match scope {
        Some(row) => row.get(0),
        None => {
            let id = random_hex::<16>(crypto)?;
            tx.execute(
                "INSERT INTO yichen_server.conversation_scopes
                 (workspace_id,scope_kind,host_person_id,host_device_id,host_source_workspace_id,host_database_binding,created_at_unix_ms)
                 VALUES ($1,'personal',$2,$3,$4,$5,$6)",
                &[&id,&host.person_id,&host.device_id,&host.source_workspace_id,&host.database_binding,&to_i64(now)?],
            ).map_err(|_| ServerConversationError::database())?;
            tx.execute("INSERT INTO yichen_server.conversation_settings (workspace_id,public_history_visibility,updated_at_unix_ms)
                VALUES ($1,'all_active_members',$2)", &[&id,&to_i64(now)?])
                .map_err(|_| ServerConversationError::database())?;
            id
        }
    };
    let actor = tx
        .query_opt(
            "SELECT actor_id FROM yichen_server.conversation_actors
         WHERE workspace_id=$1 AND actor_kind='human' AND native_person_id=$2
           AND native_device_id=$3 AND native_source_workspace_id=$4 AND native_principal_id=$5",
            &[
                &scope_id,
                &principal.person_id,
                &principal.device_id,
                &principal.source_workspace_id,
                &principal.native_principal_id,
            ],
        )
        .map_err(|_| ServerConversationError::database())?;
    let human_actor_id = match actor {
        Some(row) => row.get(0),
        None => {
            let id = random_hex::<16>(crypto)?;
            tx.execute("INSERT INTO yichen_server.conversation_actors
                (workspace_id,actor_id,actor_kind,native_person_id,native_device_id,native_source_workspace_id,native_principal_id)
                VALUES ($1,$2,'human',$3,$4,$5,$6)",
                &[&scope_id,&id,&principal.person_id,&principal.device_id,&principal.source_workspace_id,&principal.native_principal_id])
                .map_err(|_| ServerConversationError::database())?;
            tx.execute("UPDATE yichen_server.conversation_scopes SET directory_revision=directory_revision+1 WHERE workspace_id=$1",
                &[&scope_id]).map_err(|_|ServerConversationError::database())?;
            id
        }
    };
    Ok(PersonalContext {
        scope_id,
        human_actor_id,
    })
}

fn ensure_personal_ai(
    crypto: &IdentityCrypto,
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    principal: &PersonalConversationPrincipal,
) -> Result<String, ServerConversationError> {
    if let Some(row) = tx
        .query_opt(
            "SELECT actor_id FROM yichen_server.conversation_actors
         WHERE workspace_id=$1 AND actor_kind='ai' AND native_device_id=$2
           AND native_source_workspace_id=$3 AND native_person_id=$4",
            &[
                &context.scope_id,
                &principal.device_id,
                &principal.source_workspace_id,
                &principal.person_id,
            ],
        )
        .map_err(|_| ServerConversationError::database())?
    {
        return Ok(row.get(0));
    }
    let id = random_hex::<16>(crypto)?;
    tx.execute("INSERT INTO yichen_server.conversation_actors
        (workspace_id,actor_id,actor_kind,native_person_id,native_device_id,native_source_workspace_id,native_principal_id)
        VALUES ($1,$2,'ai',$3,$4,$5,$6)",
        &[&context.scope_id,&id,&principal.person_id,&principal.device_id,&principal.source_workspace_id,&id])
        .map_err(|_| ServerConversationError::database())?;
    Ok(id)
}

fn load_personal_thread(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    thread_id: &str,
    update: bool,
) -> Result<ThreadRecord, ServerConversationError> {
    let thread = load_thread_for_member(
        tx,
        &context.scope_id,
        thread_id,
        &context.human_actor_id,
        update,
    )?;
    if thread.kind == ServerConversationThreadKind::Direct {
        let peer = if thread.direct_member_low_id.as_deref() == Some(&context.human_actor_id) {
            thread.direct_member_high_id.as_deref()
        } else {
            thread.direct_member_low_id.as_deref()
        }
        .ok_or_else(personal_denied)?;
        if tx.query_opt("SELECT 1 FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2 AND actor_kind='ai'",
            &[&context.scope_id,&peer]).map_err(|_| ServerConversationError::database())?.is_none() { return Err(personal_denied()); }
    }
    Ok(thread)
}

type PersonalHistoryEntry = (PersonalConversationMessage, i64);

fn personal_history_cursor(
    conversation_id: &str,
    cursor: Option<&str>,
    limit: u16,
) -> Result<Option<i64>, ServerConversationError> {
    validate_page(cursor, limit, false)?;
    if !lower_hex(conversation_id, 32) {
        return Err(ServerConversationError::invalid());
    }
    cursor
        .map(|value| value.parse::<i64>().map_err(|_| ServerConversationError::invalid()))
        .transpose()
}

fn load_personal_history_rows(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    conversation_id: &str,
    before: Option<i64>,
    limit: u16,
) -> Result<(Vec<PersonalHistoryEntry>, bool), ServerConversationError> {
    load_personal_thread(tx, context, conversation_id, false)?;
    let rows = tx.query(&format!(
        "SELECT {PERSONAL_MESSAGE_COLUMNS},m.thread_sequence
         FROM yichen_server.conversation_messages m
         LEFT JOIN yichen_server.conversation_mutation_receipts r
           ON r.workspace_id=m.workspace_id AND r.message_id=m.message_id
         WHERE m.workspace_id=$1 AND m.thread_id=$2 AND ($3::bigint IS NULL OR m.thread_sequence<$3)
         ORDER BY m.thread_sequence DESC LIMIT $4"),
        &[&context.scope_id, &conversation_id, &before, &(i64::from(limit)+1)],
    ).map_err(|_| ServerConversationError::database())?;
    let has_more = rows.len() > usize::from(limit);
    let entries = rows.into_iter().take(usize::from(limit))
        .map(|row| Ok((personal_message(&row)?, row.get::<_, i64>(12))))
        .collect::<Result<Vec<_>, ServerConversationError>>()?;
    Ok((entries, has_more))
}

const PERSONAL_MESSAGE_COLUMNS: &str = "m.message_id,m.thread_id,m.body_text,m.created_at_unix_ms,
    m.author_native_principal_id,m.author_kind,m.author_display_name,m.author_source_device_id,
    m.author_source_workspace_id,m.author_avatar_data_url,r.mutation_id,m.reply_to_message_id";

fn personal_message(row: &Row) -> Result<PersonalConversationMessage, ServerConversationError> {
    let kind: String = row.get(5);
    let message = PersonalConversationMessage {
        message_id: row.get(0),
        conversation_id: row.get(1),
        reply_to_message_id: row.get(11),
        body: row.get(2),
        created_at_ms: from_i64(row.get(3))?,
        mutation_id: row.get(10),
        author: PersonalConversationAuthor {
            actor_id: row
                .get::<_, Option<String>>(4)
                .ok_or_else(ServerConversationError::corrupt)?,
            actor_kind: match kind.as_str() {
                "human" => PersonalConversationActorKind::Human,
                "ai" => PersonalConversationActorKind::Ai,
                _ => return Err(ServerConversationError::corrupt()),
            },
            display_name: row.get(6),
            source_device_id: row
                .get::<_, Option<String>>(7)
                .ok_or_else(ServerConversationError::corrupt)?,
            source_workspace_id: row
                .get::<_, Option<String>>(8)
                .ok_or_else(ServerConversationError::corrupt)?,
            avatar_data_url: row.get(9),
        },
    };
    if !message.has_valid_reply_target_id() {
        return Err(ServerConversationError::corrupt());
    }
    Ok(message)
}

fn stored_personal_message(
    message: ConversationStoredMessage,
    mutation_id: Option<String>,
) -> Result<PersonalConversationMessage, ServerConversationError> {
    Ok(PersonalConversationMessage {
        message_id: message.message_id,
        mutation_id,
        conversation_id: message.thread_id,
        reply_to_message_id: message.reply_to_message_id,
        body: message.body,
        created_at_ms: message.created_at_ms,
        author: PersonalConversationAuthor {
            actor_id: message
                .author
                .native_principal_id
                .ok_or_else(ServerConversationError::corrupt)?,
            actor_kind: match message.author.kind.as_str() {
                "human" => PersonalConversationActorKind::Human,
                "ai" => PersonalConversationActorKind::Ai,
                _ => return Err(ServerConversationError::corrupt()),
            },
            display_name: message.author.display_name,
            source_device_id: message
                .author
                .source_device_id
                .ok_or_else(ServerConversationError::corrupt)?,
            source_workspace_id: message
                .author
                .source_workspace_id
                .ok_or_else(ServerConversationError::corrupt)?,
            avatar_data_url: message.author.avatar_data_url,
        },
    })
}

fn personal_human_receipt(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    principal: &PersonalConversationPrincipal,
    mutation_id: &str,
) -> Result<Option<(String, PersonalConversationMessage)>, ServerConversationError> {
    tx.query_opt(&format!("SELECT {PERSONAL_MESSAGE_COLUMNS},r.request_fingerprint,r.mutation_operation
        FROM yichen_server.conversation_mutation_receipts r LEFT JOIN yichen_server.conversation_messages m
        ON m.workspace_id=r.workspace_id AND m.message_id=r.message_id
        WHERE r.workspace_id=$1 AND r.actor_id=$2 AND r.native_source_workspace_id=$3
          AND r.native_principal_id=$4 AND r.mutation_id=$5"),
        &[&context.scope_id,&context.human_actor_id,&principal.source_workspace_id,&principal.native_principal_id,&mutation_id])
        .map_err(|_| ServerConversationError::database())?
        .map(|row| {
            if row.get::<_, String>(13) != "message.publish" { return Err(personal_conflict()); }
            Ok((row.get(12), personal_message(&row)?))
        }).transpose()
}

fn lock_personal_mutation(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    kind: &str,
    id: &str,
) -> Result<(), ServerConversationError> {
    let key = canonical_fingerprint(&json!([
        "conversation.mutation.v1",
        context.scope_id,
        context.human_actor_id,
        kind,
        id
    ]))?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[&key],
    )
    .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn validate_human_publish(
    principal: &PersonalConversationPrincipal,
    request: &PersonalConversationPublish,
) -> Result<(), ServerConversationError> {
    if request.reply_to_message_id.as_deref().is_some_and(|id| !lower_hex(id, 32)) {
        return Err(ServerConversationError::invalid());
    }
    if !lower_hex(&request.conversation_id, 32)
        || !identifier(&request.mutation_id, 256)
        || request.body.trim().is_empty()
        || request.body.encode_utf16().count() > 4000
        || request.body.len() > 16000
        || request.author.actor_kind != PersonalConversationActorKind::Human
        || request.author.actor_id != principal.native_principal_id
        || request.author.source_device_id != principal.device_id
        || request.author.source_workspace_id != principal.source_workspace_id
        || !display_name(&request.author.display_name)
    {
        return Err(personal_denied());
    }
    validate_avatar(request.author.avatar_data_url.as_deref())
}

fn validate_avatar(value: Option<&str>) -> Result<(), ServerConversationError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.len() > 43720 {
        return Err(ServerConversationError::invalid());
    }
    let (prefix, body) = value
        .split_once(',')
        .ok_or_else(ServerConversationError::invalid)?;
    let format = match prefix {
        "data:image/png;base64" => image::ImageFormat::Png,
        "data:image/jpeg;base64" => image::ImageFormat::Jpeg,
        "data:image/webp;base64" => image::ImageFormat::WebP,
        _ => return Err(ServerConversationError::invalid()),
    };
    let bytes = Base64::decode_vec(body).map_err(|_| ServerConversationError::invalid())?;
    if bytes.is_empty() || bytes.len() > 32768 || image::guess_format(&bytes).ok() != Some(format) {
        return Err(ServerConversationError::invalid());
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(128);
    limits.max_image_height = Some(128);
    limits.max_alloc = Some(262144);
    reader.limits(limits);
    let raster = reader
        .decode()
        .map_err(|_| ServerConversationError::invalid())?;
    if raster.width() == 0 || raster.height() == 0 || raster.width() > 128 || raster.height() > 128
    {
        return Err(ServerConversationError::invalid());
    }
    Ok(())
}

fn canonical_fingerprint(value: &Value) -> Result<String, ServerConversationError> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys = map.keys().collect::<Vec<_>>();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&map[key])))
                        .collect(),
                )
            }
            Value::Array(values) => Value::Array(values.iter().map(sorted).collect()),
            _ => value.clone(),
        }
    }
    let bytes =
        serde_json::to_vec(&sorted(value)).map_err(|_| ServerConversationError::invalid())?;
    Ok(hex(&Sha256::digest(bytes)))
}

fn identifier(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn display_name(value: &str) -> bool {
    !value.trim().is_empty()
        && value.encode_utf16().count() <= 128
        && !value.chars().any(char::is_control)
}
fn personal_denied() -> ServerConversationError {
    ServerConversationError::new(ServerConversationErrorKind::AccessDenied)
}
fn personal_conflict() -> ServerConversationError {
    ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict)
}
fn serialized_len(value: &impl Serialize) -> Result<usize, ServerConversationError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| ServerConversationError::corrupt())
}
fn validate_page(
    cursor: Option<&str>,
    limit: u16,
    actor_cursor: bool,
) -> Result<(), ServerConversationError> {
    if !(1..=40).contains(&limit)
        || cursor.is_some_and(|value| {
            if actor_cursor {
                !lower_hex(value, 32)
            } else {
                value.is_empty()
                    || value.len() > 19
                    || value.parse::<i64>().is_err()
                    || value.parse::<i64>().is_ok_and(|number| number <= 0)
            }
        })
    {
        return Err(ServerConversationError::invalid());
    }
    Ok(())
}
fn fit_directory(page: &mut PersonalConversationDirectory) -> Result<(), ServerConversationError> {
    while serialized_len(page)? > PERSONAL_PAGE_BYTES {
        page.contacts.pop();
        page.next_cursor = page.contacts.last().map(|contact| contact.actor_id.clone());
        if page.contacts.is_empty() {
            return Err(ServerConversationError::corrupt());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal() -> PersonalConversationPrincipal {
        PersonalConversationPrincipal::from_native_authority(
            PersonalConversationHostBinding::from_native_profile(
                "a".repeat(64),
                "b".repeat(32),
                "local".into(),
                "native_database".into(),
            )
            .unwrap(),
            "a".repeat(64),
            "c".repeat(32),
            "phone-local".into(),
            "d".repeat(64),
            "f".repeat(32),
            2,
        )
        .unwrap()
    }

    #[test]
    fn native_principal_retains_full_source_and_cannot_mix_roots() {
        let principal = principal();
        assert_eq!(principal.native_principal_id(), "d".repeat(64));
        assert_eq!(principal.source_workspace_id(), "phone-local");
        assert!(
            PersonalConversationPrincipal::from_native_authority(
                principal.host().clone(),
                "e".repeat(64),
                "c".repeat(32),
                "local".into(),
                "d".repeat(64),
                "f".repeat(32),
                2
            )
            .is_err()
        );
        assert!(serde_json::from_value::<PersonalConversationPublish>(json!({
            "conversation_id":"a".repeat(32),"mutation_id":"m","body":"text","authenticated":true,
            "author":{"actor_id":"d".repeat(64),"actor_kind":"human","display_name":"Owner",
                "source_device_id":"c".repeat(32),"source_workspace_id":"phone-local","avatar_data_url":null}
        })).is_err());
    }

    #[test]
    fn human_author_and_raster_are_validated_before_admission() {
        let principal = principal();
        let mut request = PersonalConversationPublish {
            conversation_id: "1".repeat(32),
            mutation_id: "full-long-id".into(),
            body: "hello".into(),
            reply_to_message_id: None,
            author: PersonalConversationAuthor {
                actor_id: principal.native_principal_id.clone(),
                actor_kind: PersonalConversationActorKind::Human,
                display_name: "Owner".into(),
                source_device_id: principal.device_id.clone(),
                source_workspace_id: principal.source_workspace_id.clone(),
                avatar_data_url: None,
            },
        };
        validate_human_publish(&principal, &request).unwrap();
        request.author.actor_id = "d".repeat(32);
        assert!(validate_human_publish(&principal, &request).is_err());
        assert!(validate_avatar(Some("https://example.test/avatar.png")).is_err());
        assert!(validate_avatar(Some("data:image/png;base64,YWJj")).is_err());
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(128, 128)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let avatar = format!(
            "data:image/png;base64,{}",
            Base64::encode_string(bytes.get_ref())
        );
        validate_avatar(Some(&avatar)).unwrap();
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(129, 128)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let avatar = format!(
            "data:image/png;base64,{}",
            Base64::encode_string(bytes.get_ref())
        );
        assert!(validate_avatar(Some(&avatar)).is_err());
    }

    #[test]
    fn canonical_fingerprint_matches_recursively_sorted_utf8_json() {
        let left = json!({"z": [{"b":2,"a":"native"}],"a":null});
        let right: Value =
            serde_json::from_str(r#"{"a":null,"z":[{"a":"native","b":2}]}"#).unwrap();
        assert_eq!(
            canonical_fingerprint(&left).unwrap(),
            canonical_fingerprint(&right).unwrap()
        );
        assert_eq!(
            canonical_fingerprint(&left).unwrap(),
            hex(&Sha256::digest(br#"{"a":null,"z":[{"a":"native","b":2}]}"#))
        );
    }

    #[test]
    fn personal_reply_v1_matches_golden_fingerprints_and_keeps_old_forms() {
        let fixture: Value = serde_json::from_str(include_str!("../tests/fixtures/pdi_personal_reply_v1.json")).unwrap();
        let base: PersonalConversationPublish = serde_json::from_value(fixture["base_request"].clone()).unwrap();
        let mut explicit_null = fixture["base_request"].clone();
        explicit_null["reply_to_message_id"] = Value::Null;
        assert_eq!(serde_json::from_value::<PersonalConversationPublish>(explicit_null).unwrap(), base);
        assert_eq!(serde_json::to_value(&base).unwrap(), fixture["base_request"]);

        let content: yichen_contracts::ConversationContentV1 = serde_json::from_value(fixture["content_v1"].clone()).unwrap();
        let files: Vec<yichen_contracts::ConversationFileAttachmentV1> = serde_json::from_value(fixture["files_v1"].clone()).unwrap();
        content.validate_message().unwrap();
        assert_eq!(content.legacy_body(), fixture["content_request_body"].as_str().unwrap());
        let file_body = yichen_contracts::conversation_file_legacy_body("Hello", &files).unwrap();
        assert_eq!(file_body, fixture["file_request_body"].as_str().unwrap());

        for (form, reply_to_message_id) in [
            ("without_reply", None),
            ("with_reply", Some(fixture["reply_to_message_id"].as_str().unwrap().to_owned())),
        ] {
            let request = PersonalConversationPublish { reply_to_message_id, ..base.clone() };
            validate_human_publish(&principal(), &request).unwrap();
            let expected = &fixture["request_fingerprints"][form];
            assert_eq!(request.request_fingerprint().unwrap(), expected["text"].as_str().unwrap());
            let content_publish = PersonalConversationContentPublishV1 {
                version: 1,
                request: PersonalConversationPublish { body: content.legacy_body(), ..request.clone() },
                content: content.clone(),
            };
            assert_eq!(yichen_contracts::pdi_relay_canonical_sha256(&content_publish).unwrap(), expected["content"].as_str().unwrap());
            let file_publish = PersonalConversationFilePublishV1 {
                version: 1,
                request: PersonalConversationPublish { body: file_body.clone(), ..request },
                files: files.clone(),
            };
            assert_eq!(file_publish.request_fingerprint().unwrap(), expected["files"].as_str().unwrap());
        }

        for invalid in [String::new(), "A".repeat(32), "1".repeat(31)] {
            let request = PersonalConversationPublish { reply_to_message_id: Some(invalid), ..base.clone() };
            assert_eq!(validate_human_publish(&principal(), &request).unwrap_err().kind(), ServerConversationErrorKind::InvalidInput);
        }
    }

    #[test]
    fn canonical_fingerprint_matches_actual_android_jvm_v1_goldens() {
        // Actual Kotlin/JVM WorkspaceProtocol output, not another Rust encoder.
        let cases = [
            (json!({"body":"\u{6c49}\u{5b57}\u{1f600}"}), "67b4c2a6f758015f355b3e39ac106782b8d033c6bf2f366ef73e932d8a3ec7ad"),
            (json!({"body":"</script>"}), "caf189310d67e9558146e391b267bd90982fd30c8dcc2119f74763262bb6af52"),
            (json!({"body":"\u{2028}\u{2029}\u{85}\u{200d}"}), "65fb01e742dc13a979c23c2bb85ab610db3a907008d95f8c6c43fd04855e1835"),
            (json!({"body":"\"\\\u{8}\u{c}\n\r\t\0/"}), "7c890c310a0db44dfdf3e10e244470013460386e88ce86c39a0db6b94cce2bd4"),
            (json!({"z":i64::MAX,"a":-17}), "e76cbaf735850d9e82b478ae33fb15e52e2ea3a9e18c03bb282446838aa6399a"),
            (json!({"z":[true,null,7],"a":{"sequence":9}}), "398221b6adb88acabb89663d48938bce51508cde1eb06e456c176acdf53c0dc5"),
            (json!({"\u{e000}":1,"\u{1f600}":2}), "871954531859c7572c6279f90eb83a594ddc3a289e8bdc28d2a84ffb8c1a1703"),
        ];
        for (index, (value, expected)) in cases.into_iter().enumerate() {
            assert_eq!(canonical_fingerprint(&value).unwrap(), expected, "Android golden {index}");
        }
    }
}
