use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ConversationSessionAuthorityV1 as Authority, ConversationSessionCapabilitiesV1,
    ConversationSessionCloseRequestV1, ConversationSessionCreateRequestV1,
    ConversationSessionListRequestV1, ConversationSessionMutationReceiptV1,
    ConversationSessionPageV1, ConversationSessionRefV1, ConversationSessionRenameRequestV1,
    ConversationSessionStateV1 as State, ConversationSessionSummaryV1,
    ConversationSessionTargetV1 as Target, validate_conversation_session_title,
};

const PAGE_SIZE: usize = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSessionMutationOutcome {
    pub receipt: ConversationSessionMutationReceiptV1,
    pub origin: IdempotencyResultOrigin,
}

pub(super) struct SessionOwner<'a> {
    pub authority: Authority,
    pub scope: &'a str,
    pub actor: &'a str,
    pub source: &'a str,
}

pub(super) enum SessionMutation<'a> {
    Create(&'a ConversationSessionCreateRequestV1),
    Rename(&'a ConversationSessionRenameRequestV1),
    Close(&'a ConversationSessionCloseRequestV1),
}

impl PostgresConversationStore {
    pub fn server_session_list(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationSessionListRequestV1,
        now: u64,
    ) -> Result<ConversationSessionPageV1, ServerConversationError> {
        validate_cursor(request)?;
        self.server_session_transaction(session, now, |tx, owner| list(tx, owner, request))
    }

    pub fn server_session_create(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationSessionCreateRequestV1,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.server_session_transaction(session, now, |tx, owner| {
            self.mutate_session(tx, owner, SessionMutation::Create(request), now)
        })
    }

    pub fn server_session_rename(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationSessionRenameRequestV1,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.server_session_transaction(session, now, |tx, owner| {
            self.mutate_session(tx, owner, SessionMutation::Rename(request), now)
        })
    }

    pub fn server_session_close(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationSessionCloseRequestV1,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        self.server_session_transaction(session, now, |tx, owner| {
            self.mutate_session(tx, owner, SessionMutation::Close(request), now)
        })
    }

    fn server_session_transaction<R>(
        &self,
        session: &ServerConversationSessionRequest,
        now: u64,
        operation: impl FnOnce(
            &mut Transaction<'_>,
            &SessionOwner<'_>,
        ) -> Result<R, ServerConversationError>,
    ) -> Result<R, ServerConversationError> {
        session
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if now == 0 {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut tx, session, now, true)?;
        require_server_source(&mut tx, session, now)?;
        let owner = SessionOwner {
            authority: Authority::Server,
            scope: &context.workspace_id,
            actor: &context.member_id,
            source: &context.workspace_id,
        };
        let result = operation(&mut tx, &owner)?;
        tx.commit().map_err(|_| {
            ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown)
        })?;
        Ok(result)
    }

    pub(super) fn mutate_session(
        &self,
        tx: &mut Transaction<'_>,
        owner: &SessionOwner<'_>,
        mutation: SessionMutation<'_>,
        now: u64,
    ) -> Result<ConversationSessionMutationOutcome, ServerConversationError> {
        let (id, fingerprint, operation) = match mutation {
            SessionMutation::Create(request) => {
                request
                    .validate()
                    .map_err(|_| ServerConversationError::invalid())?;
                let title = canonical_title(&request.title)?;
                let peer = owner.peer(&request.target)?;
                (
                    &request.mutation_id,
                    json!(["create", request.target, title]),
                    Change::Create { peer, title },
                )
            }
            SessionMutation::Rename(request) => {
                request
                    .validate()
                    .map_err(|_| ServerConversationError::invalid())?;
                owner.check_ref(&request.session)?;
                let title = canonical_title(&request.title)?;
                (
                    &request.mutation_id,
                    json!(["rename", request.session, request.expected_revision, title]),
                    Change::Update {
                        thread_id: &request.session.conversation_id,
                        revision: request.expected_revision,
                        title: Some(title),
                    },
                )
            }
            SessionMutation::Close(request) => {
                request
                    .validate()
                    .map_err(|_| ServerConversationError::invalid())?;
                owner.check_ref(&request.session)?;
                (
                    &request.mutation_id,
                    json!(["close", request.session, request.expected_revision]),
                    Change::Update {
                        thread_id: &request.session.conversation_id,
                        revision: request.expected_revision,
                        title: None,
                    },
                )
            }
        };
        let fingerprint = hex(&Sha256::digest(
            serde_json::to_vec(&fingerprint).map_err(|_| ServerConversationError::invalid())?,
        ));
        let key = format!(
            "conversation.session.v1:{}:{}:{id}",
            owner.scope, owner.actor
        );
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
            &[&key],
        )
        .map_err(|_| ServerConversationError::database())?;
        if let Some(row) = tx.query_opt(
            "SELECT request_fingerprint,receipt_json FROM yichen_server.conversation_session_mutations
             WHERE workspace_id=$1 AND owner_actor_id=$2 AND mutation_id=$3",
            &[&owner.scope, &owner.actor, id],
        ).map_err(|_| ServerConversationError::database())? {
            if row.get::<_, String>(0) != fingerprint {
                return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));
            }
            return Ok(ConversationSessionMutationOutcome {
                receipt: serde_json::from_str(row.get(1)).map_err(|_| ServerConversationError::corrupt())?,
                origin: IdempotencyResultOrigin::Reused,
            });
        }
        let summary = match operation {
            Change::Create { peer, title } => {
                let (low, high) = normalized_member_pair(owner.actor, peer)?;
                require_ai_admission(tx, owner.scope, peer, owner.authority == Authority::Server)?;
                let thread_id = random_hex::<16>(&self.crypto)?;
                let now_ms = to_i64(now)?;
                tx.execute(
                    "INSERT INTO yichen_server.conversation_threads
                     (workspace_id,thread_id,thread_kind,direct_member_low_id,direct_member_high_id,
                      is_default_direct_pair,created_at_unix_ms,updated_at_unix_ms)
                     VALUES ($1,$2,'direct',$3,$4,false,$5,$5)",
                    &[&owner.scope, &thread_id, &low, &high, &now_ms],
                )
                .map_err(|_| ServerConversationError::database())?;
                let thread =
                    load_thread_for_member(tx, owner.scope, &thread_id, owner.actor, true)?;
                self.check_direct_ai_send(tx, owner.scope, &thread, owner.actor)?;
                tx.execute(
                    "INSERT INTO yichen_server.conversation_session_entries
                     (workspace_id,owner_actor_id,thread_id,title,created_at_unix_ms,updated_at_unix_ms)
                     VALUES ($1,$2,$3,$4,$5,$5)",
                    &[&owner.scope, &owner.actor, &thread_id, &title, &now_ms],
                ).map_err(|_| ServerConversationError::database())?;
                get_entry(tx, owner, &thread_id)?
            }
            Change::Update {
                thread_id,
                revision,
                title,
            } => {
                let current = get_entry(tx, owner, thread_id)?;
                if current.revision != revision {
                    return Err(ServerConversationError::new(
                        ServerConversationErrorKind::SessionRevisionConflict,
                    ));
                }
                if current.state == State::Closed {
                    return Err(ServerConversationError::new(
                        ServerConversationErrorKind::SessionClosed,
                    ));
                }
                let closed = title.is_none();
                tx.execute(
                    "UPDATE yichen_server.conversation_session_entries SET title=COALESCE($4,title),closed=$5,
                        revision=revision+1,updated_at_unix_ms=GREATEST($6,updated_at_unix_ms)
                     WHERE workspace_id=$1 AND owner_actor_id=$2 AND thread_id=$3",
                    &[&owner.scope, &owner.actor, &thread_id, &title, &closed, &to_i64(now)?],
                ).map_err(|_| ServerConversationError::database())?;
                get_entry(tx, owner, thread_id)?
            }
        };
        let receipt = ConversationSessionMutationReceiptV1 {
            mutation_id: id.clone(),
            session: summary,
        };
        let encoded =
            serde_json::to_string(&receipt).map_err(|_| ServerConversationError::corrupt())?;
        tx.execute(
            "INSERT INTO yichen_server.conversation_session_mutations
             (workspace_id,owner_actor_id,mutation_id,request_fingerprint,receipt_json) VALUES ($1,$2,$3,$4,$5)",
            &[&owner.scope, &owner.actor, id, &fingerprint, &encoded],
        ).map_err(|_| ServerConversationError::database())?;
        Ok(ConversationSessionMutationOutcome {
            receipt,
            origin: IdempotencyResultOrigin::Executed,
        })
    }
}

enum Change<'a> {
    Create {
        peer: &'a str,
        title: &'a str,
    },
    Update {
        thread_id: &'a str,
        revision: u64,
        title: Option<&'a str>,
    },
}

impl SessionOwner<'_> {
    fn peer<'a>(&self, target: &'a Target) -> Result<&'a str, ServerConversationError> {
        match (self.authority, target) {
            (Authority::Personal, Target::Actor { actor_id }) => Ok(actor_id),
            (Authority::Server, Target::Member { member_id }) => Ok(member_id),
            _ => Err(ServerConversationError::invalid()),
        }
    }

    fn check_ref(&self, session: &ConversationSessionRefV1) -> Result<(), ServerConversationError> {
        if session.authority != self.authority || session.source_workspace_id != self.source {
            return Err(denied());
        }
        validate_thread_id(&session.conversation_id)
    }

    fn summary(&self, row: Row) -> Result<ConversationSessionSummaryV1, ServerConversationError> {
        let peer = row.get(6);
        let target = match self.authority {
            Authority::Personal => Target::Actor { actor_id: peer },
            Authority::Server => Target::Member { member_id: peer },
            _ => return Err(ServerConversationError::corrupt()),
        };
        let closed = row.get(2);
        Ok(ConversationSessionSummaryV1 {
            session: ConversationSessionRefV1 {
                authority: self.authority,
                source_workspace_id: self.source.to_owned(),
                conversation_id: row.get(0),
            },
            target,
            title: row.get(1),
            state: if closed { State::Closed } else { State::Open },
            revision: from_i64(row.get(3))?,
            created_at_unix_ms: from_i64(row.get(4))?,
            updated_at_unix_ms: from_i64(row.get(5))?,
            capabilities: ConversationSessionCapabilitiesV1 {
                send: !closed,
                rename: !closed,
                close: !closed,
            },
        })
    }
}

const ENTRY_QUERY: &str = "SELECT e.thread_id,e.title,e.closed,e.revision,e.created_at_unix_ms,e.updated_at_unix_ms,
    CASE WHEN t.direct_member_low_id=e.owner_actor_id THEN t.direct_member_high_id ELSE t.direct_member_low_id END
    FROM yichen_server.conversation_session_entries e JOIN yichen_server.conversation_threads t
      ON t.workspace_id=e.workspace_id AND t.thread_id=e.thread_id
    WHERE e.workspace_id=$1 AND e.owner_actor_id=$2 AND NOT t.is_default_direct_pair
      AND (t.direct_member_low_id=e.owner_actor_id OR t.direct_member_high_id=e.owner_actor_id)";

pub(super) fn validate_cursor(
    request: &ConversationSessionListRequestV1,
) -> Result<(), ServerConversationError> {
    if let Some(cursor) = &request.cursor {
        validate_thread_id(cursor)?;
    }
    Ok(())
}

pub(super) fn list(
    tx: &mut Transaction<'_>,
    owner: &SessionOwner<'_>,
    request: &ConversationSessionListRequestV1,
) -> Result<ConversationSessionPageV1, ServerConversationError> {
    let query = format!(
        "{ENTRY_QUERY} AND e.closed=$3 AND ($4::character(32) IS NULL OR e.thread_id>$4) ORDER BY e.thread_id LIMIT $5"
    );
    let rows = tx
        .query(
            &query,
            &[
                &owner.scope,
                &owner.actor,
                &(request.state == State::Closed),
                &request.cursor,
                &((PAGE_SIZE + 1) as i64),
            ],
        )
        .map_err(|_| ServerConversationError::database())?;
    let has_more = rows.len() > PAGE_SIZE;
    let sessions = rows
        .into_iter()
        .take(PAGE_SIZE)
        .map(|row| owner.summary(row))
        .collect::<Result<Vec<_>, _>>()?;
    let next_cursor = if has_more {
        sessions
            .last()
            .map(|entry| entry.session.conversation_id.clone())
    } else {
        None
    };
    Ok(ConversationSessionPageV1 {
        sessions,
        next_cursor,
    })
}

fn get_entry(
    tx: &mut Transaction<'_>,
    owner: &SessionOwner<'_>,
    thread: &str,
) -> Result<ConversationSessionSummaryV1, ServerConversationError> {
    let query = format!("{ENTRY_QUERY} AND e.thread_id=$3 FOR UPDATE OF e");
    let row = tx
        .query_opt(&query, &[&owner.scope, &owner.actor, &thread])
        .map_err(|_| ServerConversationError::database())?
        .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::NotFound))?;
    owner.summary(row)
}

pub(super) fn require_managed_send(
    tx: &mut Transaction<'_>,
    scope: &str,
    actor: &str,
    thread_id: &str,
    explicit_server: bool,
) -> Result<(), ServerConversationError> {
    let entry = tx.query_opt(
        "SELECT e.closed,CASE WHEN t.direct_member_low_id=e.owner_actor_id THEN t.direct_member_high_id ELSE t.direct_member_low_id END
         FROM yichen_server.conversation_session_entries e JOIN yichen_server.conversation_threads t
           ON t.workspace_id=e.workspace_id AND t.thread_id=e.thread_id
         WHERE e.workspace_id=$1 AND e.owner_actor_id=$2 AND e.thread_id=$3 AND NOT t.is_default_direct_pair
           AND (t.direct_member_low_id=e.owner_actor_id OR t.direct_member_high_id=e.owner_actor_id) FOR SHARE OF e",
        &[&scope, &actor, &thread_id],
    ).map_err(|_| ServerConversationError::database())?;
    let Some(entry) = entry else {
        if explicit_server || tx.query_opt(
            "SELECT 1 FROM yichen_server.conversation_threads WHERE workspace_id=$1 AND thread_id=$2 AND NOT is_default_direct_pair",
            &[&scope, &thread_id],
        ).map_err(|_| ServerConversationError::database())?.is_some() {
            return Err(ServerConversationError::new(ServerConversationErrorKind::NotFound));
        }
        return Ok(());
    };
    if entry.get::<_, bool>(0) {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::SessionClosed,
        ));
    }
    require_ai_admission(tx, scope, &entry.get::<_, String>(1), explicit_server)
}

pub(super) fn require_server_source(
    tx: &mut Transaction<'_>,
    session: &ServerConversationSessionRequest,
    now: u64,
) -> Result<(), ServerConversationError> {
    if tx.query_opt(
        "SELECT 1 FROM yichen_server.short_sessions s
         JOIN yichen_server.workspaces w ON w.workspace_id=s.workspace_id
         JOIN yichen_server.member_devices d ON d.workspace_id=s.workspace_id AND d.member_id=s.member_id
            AND d.device_id=s.device_id AND d.actor_person_id=s.person_id
         WHERE s.workspace_id=$1 AND s.member_id=$2 AND s.session_id=$3 AND w.state='active'
            AND (w.license_expires_at_unix_ms IS NULL OR w.license_expires_at_unix_ms>$4) AND d.status='allowed'
         FOR SHARE OF w,d",
        &[&session.workspace_id, &session.member_id, &session.session_id, &to_i64(now)?],
    ).map_err(|_| ServerConversationError::database())?.is_none() {
        return Err(denied());
    }
    Ok(())
}

fn require_ai_admission(
    tx: &mut Transaction<'_>,
    scope: &str,
    peer: &str,
    server: bool,
) -> Result<(), ServerConversationError> {
    let actor = tx
        .query_opt(
            "SELECT native_principal_id IS NOT NULL FROM yichen_server.conversation_actors
         WHERE workspace_id=$1 AND actor_id=$2 AND actor_kind='ai' FOR SHARE",
            &[&scope, &peer],
        )
        .map_err(|_| ServerConversationError::database())?
        .ok_or_else(denied)?;
    if actor.get::<_, bool>(0) {
        if server && !tx.query_one(
            "SELECT pdi_server_exposed FROM yichen_server.conversation_settings WHERE workspace_id=$1 FOR SHARE",
            &[&scope],
        ).map_err(|_| ServerConversationError::database())?.get::<_, bool>(0) {
            return Err(denied());
        }
        let accepting: bool = tx.query_opt(
            "SELECT accepting FROM yichen_server.conversation_native_profiles WHERE workspace_id=$1 AND actor_id=$2 FOR SHARE",
            &[&scope, &peer],
        ).map_err(|_| ServerConversationError::database())?.ok_or_else(denied)?.get(0);
        return if accepting {
            Ok(())
        } else {
            Err(ServerConversationError::new(
                ServerConversationErrorKind::TargetOffline,
            ))
        };
    }
    if !server {
        return Err(denied());
    }
    if tx.query_opt(
        "SELECT 1 FROM yichen_server.framework_connector f
         JOIN yichen_server.workspace_content_exports e ON e.workspace_id=f.workspace_id AND e.content_id='server.beichen_chat'
         WHERE f.workspace_id=$1 AND f.actor_id=$2 AND e.enabled FOR SHARE OF f,e",
        &[&scope, &peer],
    ).map_err(|_| ServerConversationError::database())?.is_some() {
        return Ok(());
    }
    if tx.query_opt(
        "SELECT 1 FROM yichen_server.conversation_guest_ai g
         JOIN yichen_server.members m ON m.workspace_id=g.workspace_id AND m.member_id=g.owner_member_id
         JOIN yichen_server.member_devices d ON d.workspace_id=g.workspace_id AND d.member_id=g.owner_member_id
             AND d.actor_person_id=g.registered_person_id AND d.device_id=g.registered_device_id
         WHERE g.workspace_id=$1 AND g.actor_id=$2 AND g.enabled AND m.status='active' AND d.status='allowed'
         FOR SHARE OF g,m,d",
        &[&scope, &peer],
    ).map_err(|_| ServerConversationError::database())?.is_some() {
        return Ok(());
    }
    Err(denied())
}

fn canonical_title(title: &str) -> Result<&str, ServerConversationError> {
    validate_conversation_session_title(title).map_err(|_| ServerConversationError::invalid())
}

fn validate_thread_id(thread_id: &str) -> Result<(), ServerConversationError> {
    ServerConversationMessageTarget::DirectThread {
        thread_id: thread_id.to_owned(),
    }
    .validate()
    .map_err(|_| ServerConversationError::invalid())
}

fn denied() -> ServerConversationError {
    ServerConversationError::new(ServerConversationErrorKind::AccessDenied)
}
