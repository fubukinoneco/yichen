use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationParticipantRef {
    pub actor_kind: PersonalConversationActorKind,
    pub actor_id: String,
    pub source_device_id: String,
    pub source_workspace_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationParticipant {
    pub participant: PersonalConversationParticipantRef,
    pub display_name: Option<String>,
    pub accepting: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationParticipantsPage {
    pub participants: Vec<PersonalConversationParticipant>,
    pub directory_revision: String,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationGroupSummary {
    pub conversation_id: String,
    pub display_name: String,
    pub creator: PersonalConversationParticipantRef,
    pub member_count: u32,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationGroupsPage {
    pub groups: Vec<PersonalConversationGroupSummary>,
    pub directory_revision: String,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationGroupMembersPage {
    pub conversation_id: String,
    pub creator: PersonalConversationParticipantRef,
    pub participants: Vec<PersonalConversationParticipant>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationGroupCreate {
    pub mutation_id: String,
    pub display_name: String,
    pub participants: Vec<PersonalConversationParticipantRef>,
}

impl PersonalConversationGroupCreate {
    pub fn request_fingerprint(&self) -> Result<String, ServerConversationError> {
        canonical_fingerprint(
            &serde_json::to_value(self).map_err(|_| ServerConversationError::invalid())?,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationGroupDissolve {
    pub mutation_id: String,
    pub conversation_id: String,
}

impl PersonalConversationGroupDissolve {
    pub fn request_fingerprint(&self) -> Result<String, ServerConversationError> {
        canonical_fingerprint(
            &serde_json::to_value(self).map_err(|_| ServerConversationError::invalid())?,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersonalConversationGroupReceipt {
    Created {
        mutation_id: String,
        group: PersonalConversationGroupSummary,
    },
    Dissolved {
        mutation_id: String,
        conversation_id: String,
        dissolved_at_ms: u64,
    },
    NotFound {
        mutation_id: String,
    },
}

/// Native dispatch selects LocalHost; it is never an authenticated JSON flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonalConversationGroupAuthority {
    Creator,
    LocalHost,
}

const GROUP_COLUMNS: &str = "g.thread_id,g.display_name,creator.native_principal_id,
    creator.native_device_id,creator.native_source_workspace_id,
    (SELECT count(*) FROM yichen_server.conversation_group_members gm
     WHERE gm.workspace_id=g.workspace_id AND gm.thread_id=g.thread_id),
    g.created_at_unix_ms,g.dissolved_at_unix_ms,g.creator_member_id";

const PARTICIPANT_COLUMNS: &str = "a.actor_kind,a.native_principal_id,a.native_device_id,
    a.native_source_workspace_id,
    CASE WHEN a.actor_kind='ai' THEN p.display_name ELSE
      (SELECT m.author_display_name FROM yichen_server.conversation_messages m
       WHERE m.workspace_id=a.workspace_id AND m.author_member_id=a.actor_id
       ORDER BY m.workspace_event_sequence DESC LIMIT 1) END,
    CASE WHEN a.actor_kind='ai' THEN p.accepting ELSE NULL END,a.actor_id";

impl PostgresConversationStore {
    pub fn personal_participants<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationParticipantsPage, ServerConversationError> {
        validate_page(cursor, limit, true)?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            let rows = tx
                .query(
                    &format!(
                        "SELECT {PARTICIPANT_COLUMNS} FROM yichen_server.conversation_actors a
                 LEFT JOIN yichen_server.conversation_native_profiles p
                   ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
                 WHERE a.workspace_id=$1 AND a.native_principal_id IS NOT NULL
                   AND (a.actor_kind='human' OR p.actor_id IS NOT NULL)
                   AND ($2::character(32) IS NULL OR a.actor_id>$2)
                 ORDER BY a.actor_id LIMIT $3"
                    ),
                    &[&context.scope_id, &cursor, &(i64::from(limit) + 1)],
                )
                .map_err(|_| ServerConversationError::database())?;
            let has_more = rows.len() > usize::from(limit);
            let selected = rows.iter().take(usize::from(limit)).collect::<Vec<_>>();
            Ok(PersonalConversationParticipantsPage {
                participants: selected
                    .iter()
                    .map(|row| participant_from_row(row))
                    .collect::<Result<_, _>>()?,
                directory_revision: group_directory_revision(tx, context)?,
                next_cursor: if has_more {
                    selected.last().map(|row| row.get(6))
                } else {
                    None
                },
            })
        })
    }

    pub fn personal_groups<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationGroupsPage, ServerConversationError> {
        self.list_personal_groups(principal, admission, cursor, limit, false, now)
    }

    /// Metadata only; this never grants access to another group's messages.
    pub fn personal_manage_groups<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationGroupsPage, ServerConversationError> {
        require_personal_native_host(principal)?;
        self.list_personal_groups(principal, admission, cursor, limit, true, now)
    }

    fn list_personal_groups<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        cursor: Option<&str>,
        limit: u16,
        manage: bool,
        now: u64,
    ) -> Result<PersonalConversationGroupsPage, ServerConversationError> {
        validate_page(cursor, limit, true)?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            let rows = tx.query(&format!(
                "SELECT {GROUP_COLUMNS} FROM yichen_server.conversation_groups g
                 JOIN yichen_server.conversation_actors creator
                   ON creator.workspace_id=g.workspace_id AND creator.actor_id=g.creator_member_id
                 WHERE g.workspace_id=$1 AND g.dissolved_at_unix_ms IS NULL
                   AND ($2::character(32) IS NULL OR g.thread_id>$2)
                   AND ($3 OR EXISTS (SELECT 1 FROM yichen_server.conversation_group_members gm
                     WHERE gm.workspace_id=g.workspace_id AND gm.thread_id=g.thread_id AND gm.actor_id=$4))
                 ORDER BY g.thread_id LIMIT $5"),
                &[&context.scope_id,&cursor,&manage,&context.human_actor_id,&(i64::from(limit)+1)],
            ).map_err(|_| ServerConversationError::database())?;
            let has_more = rows.len() > usize::from(limit);
            let groups = rows.iter().take(usize::from(limit)).map(group_from_row)
                .collect::<Result<Vec<_>,_>>()?;
            Ok(PersonalConversationGroupsPage {
                next_cursor: if has_more { groups.last().map(|g|g.conversation_id.clone()) } else { None },
                groups,
                directory_revision: group_directory_revision(tx, context)?,
            })
        })
    }

    pub fn personal_group_members<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationGroupMembersPage, ServerConversationError> {
        validate_page(cursor, limit, true)?;
        if !lower_hex(conversation_id, 32) {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            let thread = load_personal_thread(tx, context, conversation_id, false)?;
            if thread.kind != ServerConversationThreadKind::Group {
                return Err(personal_denied());
            }
            let group = lock_personal_group(tx, context, conversation_id, false)?;
            if group.get::<_, Option<i64>>(7).is_some() {
                return Err(personal_denied());
            }
            let rows = tx
                .query(
                    &format!(
                "SELECT {PARTICIPANT_COLUMNS} FROM yichen_server.conversation_group_members gm
                 JOIN yichen_server.conversation_actors a
                   ON a.workspace_id=gm.workspace_id AND a.actor_id=gm.actor_id
                 LEFT JOIN yichen_server.conversation_native_profiles p
                   ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
                 WHERE gm.workspace_id=$1 AND gm.thread_id=$2
                   AND ($3::character(32) IS NULL OR a.actor_id>$3)
                 ORDER BY a.actor_id LIMIT $4"),
                    &[
                        &context.scope_id,
                        &conversation_id,
                        &cursor,
                        &(i64::from(limit) + 1),
                    ],
                )
                .map_err(|_| ServerConversationError::database())?;
            let has_more = rows.len() > usize::from(limit);
            let selected = rows.iter().take(usize::from(limit)).collect::<Vec<_>>();
            Ok(PersonalConversationGroupMembersPage {
                conversation_id: conversation_id.into(),
                creator: group_from_row(&group)?.creator,
                participants: selected
                    .iter()
                    .map(|row| participant_from_row(row))
                    .collect::<Result<_, _>>()?,
                next_cursor: if has_more {
                    selected.last().map(|row| row.get(6))
                } else {
                    None
                },
            })
        })
    }

    pub fn personal_create_group<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationGroupCreate,
        now: u64,
    ) -> Result<PersonalConversationGroupReceipt, ServerConversationError> {
        validate_group_create(request)?;
        let fingerprint = request.request_fingerprint()?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            lock_personal_mutation(tx, context, "human", &request.mutation_id)?;
            if let Some((operation, stored, receipt)) =
                load_group_mutation(tx, context, principal, &request.mutation_id)?
            {
                if operation != "group.create" || stored != fingerprint {
                    return Err(personal_conflict());
                }
                return Ok(receipt);
            }
            let mut actors = vec![context.human_actor_id.clone()];
            for participant in &request.participants {
                let row = tx
                    .query_opt(
                        "SELECT a.actor_id,a.actor_kind,p.accepting
                     FROM yichen_server.conversation_actors a
                     LEFT JOIN yichen_server.conversation_native_profiles p
                       ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
                     WHERE a.workspace_id=$1 AND a.native_principal_id=$2
                       AND a.native_device_id=$3 AND a.native_source_workspace_id=$4
                       AND a.actor_kind=$5 FOR SHARE OF a",
                        &[
                            &context.scope_id,
                            &participant.actor_id,
                            &participant.source_device_id,
                            &participant.source_workspace_id,
                            &participant_kind(participant.actor_kind),
                        ],
                    )
                    .map_err(|_| ServerConversationError::database())?
                    .ok_or_else(personal_denied)?;
                let actor_id: String = row.get(0);
                if actors.contains(&actor_id) {
                    return Err(ServerConversationError::invalid());
                }
                if row.get::<_, String>(1) == "ai" && row.get::<_, Option<bool>>(2) != Some(true) {
                    return Err(personal_denied());
                }
                actors.push(actor_id);
            }
            actors.sort();
            let conversation_id = insert_conversation_group(
                &self.crypto,
                tx,
                &context.scope_id,
                &context.human_actor_id,
                request.display_name.trim(),
                &actors,
                now,
            )?;
            bump_group_directory(tx, context)?;
            let receipt = PersonalConversationGroupReceipt::Created {
                mutation_id: request.mutation_id.clone(),
                group: PersonalConversationGroupSummary {
                    conversation_id: conversation_id.clone(),
                    display_name: request.display_name.trim().into(),
                    creator: principal_participant(principal),
                    member_count: actors.len() as u32,
                    created_at_ms: now,
                },
            };
            insert_group_mutation(
                tx,
                context,
                principal,
                &request.mutation_id,
                "group.create",
                &fingerprint,
                &conversation_id,
                &receipt,
            )?;
            Ok(receipt)
        })
    }

    pub fn personal_dissolve_group<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationGroupDissolve,
        authority: PersonalConversationGroupAuthority,
        now: u64,
    ) -> Result<PersonalConversationGroupReceipt, ServerConversationError> {
        if !identifier(&request.mutation_id, 256) || !lower_hex(&request.conversation_id, 32) {
            return Err(ServerConversationError::invalid());
        }
        if authority == PersonalConversationGroupAuthority::LocalHost {
            require_personal_native_host(principal)?;
        }
        let fingerprint = request.request_fingerprint()?;
        self.personal_transaction(principal, admission, now, |tx, context| {
            lock_personal_mutation(tx, context, "human", &request.mutation_id)?;
            if let Some((operation, stored, receipt)) =
                load_group_mutation(tx, context, principal, &request.mutation_id)?
            {
                if operation != "group.dissolve" || stored != fingerprint {
                    return Err(personal_conflict());
                }
                return Ok(receipt);
            }
            let group = lock_personal_group(tx, context, &request.conversation_id, true)?;
            if authority == PersonalConversationGroupAuthority::Creator
                && group.get::<_, String>(8) != context.human_actor_id
            {
                return Err(personal_denied());
            }
            let dissolved_at_ms =
                match group.get::<_, Option<i64>>(7) {
                    Some(value) => from_i64(value)?,
                    None => {
                        let timestamp = now.max(from_i64(group.get(6))?);
                        let changed=tx.execute(
                        "UPDATE yichen_server.conversation_groups SET dissolved_at_unix_ms=$3
                         WHERE workspace_id=$1 AND thread_id=$2 AND dissolved_at_unix_ms IS NULL",
                        &[&context.scope_id,&request.conversation_id,&to_i64(timestamp)?],
                    ).map_err(|_|ServerConversationError::database())?;
                        if changed != 1 {
                            return Err(ServerConversationError::corrupt());
                        }
                        next_workspace_event_sequence(tx, &context.scope_id)?;
                        bump_group_directory(tx, context)?;
                        timestamp
                    }
                };
            let receipt = PersonalConversationGroupReceipt::Dissolved {
                mutation_id: request.mutation_id.clone(),
                conversation_id: request.conversation_id.clone(),
                dissolved_at_ms,
            };
            insert_group_mutation(
                tx,
                context,
                principal,
                &request.mutation_id,
                "group.dissolve",
                &fingerprint,
                &request.conversation_id,
                &receipt,
            )?;
            Ok(receipt)
        })
    }

    pub fn personal_group_receipt<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        mutation_id: &str,
        expected_request_fingerprint: Option<&str>,
        now: u64,
    ) -> Result<PersonalConversationGroupReceipt, ServerConversationError> {
        if !identifier(mutation_id, 256)
            || expected_request_fingerprint.is_some_and(|value| !lower_hex(value, 64))
        {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            Ok(
                match load_group_mutation(tx, context, principal, mutation_id)? {
                    Some((_, fingerprint, receipt)) => {
                        if expected_request_fingerprint
                            .is_some_and(|expected| expected != fingerprint)
                        {
                            return Err(personal_conflict());
                        }
                        receipt
                    }
                    None => PersonalConversationGroupReceipt::NotFound {
                        mutation_id: mutation_id.into(),
                    },
                },
            )
        })
    }
}

fn participant_kind(kind: PersonalConversationActorKind) -> &'static str {
    match kind {
        PersonalConversationActorKind::Human => "human",
        PersonalConversationActorKind::Ai => "ai",
    }
}

fn principal_participant(
    principal: &PersonalConversationPrincipal,
) -> PersonalConversationParticipantRef {
    PersonalConversationParticipantRef {
        actor_kind: PersonalConversationActorKind::Human,
        actor_id: principal.native_principal_id.clone(),
        source_device_id: principal.device_id.clone(),
        source_workspace_id: principal.source_workspace_id.clone(),
    }
}

fn participant_from_row(
    row: &Row,
) -> Result<PersonalConversationParticipant, ServerConversationError> {
    let actor_kind = match row.get::<_, String>(0).as_str() {
        "human" => PersonalConversationActorKind::Human,
        "ai" => PersonalConversationActorKind::Ai,
        _ => return Err(ServerConversationError::corrupt()),
    };
    let participant = PersonalConversationParticipantRef {
        actor_kind,
        actor_id: row
            .get::<_, Option<String>>(1)
            .ok_or_else(ServerConversationError::corrupt)?,
        source_device_id: row
            .get::<_, Option<String>>(2)
            .ok_or_else(ServerConversationError::corrupt)?,
        source_workspace_id: row
            .get::<_, Option<String>>(3)
            .ok_or_else(ServerConversationError::corrupt)?,
    };
    validate_participant(&participant).map_err(|_| ServerConversationError::corrupt())?;
    Ok(PersonalConversationParticipant {
        participant,
        display_name: row.get(4),
        accepting: row.get(5),
    })
}

fn group_from_row(row: &Row) -> Result<PersonalConversationGroupSummary, ServerConversationError> {
    let creator = PersonalConversationParticipantRef {
        actor_kind: PersonalConversationActorKind::Human,
        actor_id: row
            .get::<_, Option<String>>(2)
            .ok_or_else(ServerConversationError::corrupt)?,
        source_device_id: row
            .get::<_, Option<String>>(3)
            .ok_or_else(ServerConversationError::corrupt)?,
        source_workspace_id: row
            .get::<_, Option<String>>(4)
            .ok_or_else(ServerConversationError::corrupt)?,
    };
    validate_participant(&creator).map_err(|_| ServerConversationError::corrupt())?;
    Ok(PersonalConversationGroupSummary {
        conversation_id: row.get(0),
        display_name: row.get(1),
        creator,
        member_count: u32::try_from(row.get::<_, i64>(5))
            .map_err(|_| ServerConversationError::corrupt())?,
        created_at_ms: from_i64(row.get(6))?,
    })
}

fn lock_personal_group(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    conversation_id: &str,
    update: bool,
) -> Result<Row, ServerConversationError> {
    let suffix = if update {
        " FOR UPDATE OF t,g"
    } else {
        " FOR SHARE OF t,g"
    };
    tx.query_opt(&format!(
        "SELECT {GROUP_COLUMNS} FROM yichen_server.conversation_groups g
         JOIN yichen_server.conversation_threads t ON t.workspace_id=g.workspace_id AND t.thread_id=g.thread_id
         JOIN yichen_server.conversation_actors creator ON creator.workspace_id=g.workspace_id
           AND creator.actor_id=g.creator_member_id
         WHERE g.workspace_id=$1 AND g.thread_id=$2 AND t.thread_kind='group'{suffix}"),
        &[&context.scope_id,&conversation_id],
    ).map_err(|_|ServerConversationError::database())?.ok_or_else(personal_denied)
}

fn group_directory_revision(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
) -> Result<String, ServerConversationError> {
    let revision:i64=tx.query_one("SELECT directory_revision FROM yichen_server.conversation_scopes WHERE workspace_id=$1",
        &[&context.scope_id]).map_err(|_|ServerConversationError::database())?.get(0);
    Ok(revision.to_string())
}

fn bump_group_directory(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
) -> Result<(), ServerConversationError> {
    tx.execute("UPDATE yichen_server.conversation_scopes SET directory_revision=directory_revision+1 WHERE workspace_id=$1",
        &[&context.scope_id]).map_err(|_|ServerConversationError::database())?;
    Ok(())
}

fn require_personal_native_host(
    principal: &PersonalConversationPrincipal,
) -> Result<(), ServerConversationError> {
    if principal.person_id != principal.host.person_id
        || principal.device_id != principal.host.device_id
        || principal.source_workspace_id != principal.host.source_workspace_id
    {
        return Err(personal_denied());
    }
    Ok(())
}

fn validate_participant(
    participant: &PersonalConversationParticipantRef,
) -> Result<(), ServerConversationError> {
    if !lower_hex(
        &participant.actor_id,
        if participant.actor_kind == PersonalConversationActorKind::Human {
            64
        } else {
            32
        },
    ) || !lower_hex(&participant.source_device_id, 32)
        || !identifier(&participant.source_workspace_id, 512)
    {
        return Err(ServerConversationError::invalid());
    }
    Ok(())
}

fn validate_group_create(
    request: &PersonalConversationGroupCreate,
) -> Result<(), ServerConversationError> {
    if !identifier(&request.mutation_id, 256)
        || request.display_name.trim().is_empty()
        || request.display_name.chars().count() > 128
        || request.display_name.chars().any(char::is_control)
        || request.participants.is_empty()
        || request.participants.len() > 99
    {
        return Err(ServerConversationError::invalid());
    }
    for (index, participant) in request.participants.iter().enumerate() {
        validate_participant(participant)?;
        if request.participants[..index].contains(participant) {
            return Err(ServerConversationError::invalid());
        }
    }
    Ok(())
}

fn load_group_mutation(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    principal: &PersonalConversationPrincipal,
    mutation_id: &str,
) -> Result<Option<(String, String, PersonalConversationGroupReceipt)>, ServerConversationError> {
    let Some(row) = tx
        .query_opt(
            "SELECT mutation_operation,request_fingerprint,mutation_result_json,group_thread_id
         FROM yichen_server.conversation_mutation_receipts
         WHERE workspace_id=$1 AND actor_id=$2 AND native_source_workspace_id=$3
           AND native_principal_id=$4 AND mutation_id=$5",
            &[
                &context.scope_id,
                &context.human_actor_id,
                &principal.source_workspace_id,
                &principal.native_principal_id,
                &mutation_id,
            ],
        )
        .map_err(|_| ServerConversationError::database())?
    else {
        return Ok(None);
    };
    let operation: String = row.get(0);
    if operation == "message.publish" {
        return Err(personal_conflict());
    }
    let receipt: PersonalConversationGroupReceipt = serde_json::from_str(
        &row.get::<_, Option<String>>(2)
            .ok_or_else(ServerConversationError::corrupt)?,
    )
    .map_err(|_| ServerConversationError::corrupt())?;
    let thread_id: String = row
        .get::<_, Option<String>>(3)
        .ok_or_else(ServerConversationError::corrupt)?;
    let valid = match &receipt {
        PersonalConversationGroupReceipt::Created {
            mutation_id: saved,
            group,
        } => {
            operation == "group.create"
                && saved == mutation_id
                && group.conversation_id == thread_id
        }
        PersonalConversationGroupReceipt::Dissolved {
            mutation_id: saved,
            conversation_id,
            ..
        } => operation == "group.dissolve" && saved == mutation_id && conversation_id == &thread_id,
        PersonalConversationGroupReceipt::NotFound { .. } => false,
    };
    if !valid {
        return Err(ServerConversationError::corrupt());
    }
    Ok(Some((operation, row.get(1), receipt)))
}

fn insert_group_mutation(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    principal: &PersonalConversationPrincipal,
    mutation_id: &str,
    operation: &str,
    fingerprint: &str,
    conversation_id: &str,
    receipt: &PersonalConversationGroupReceipt,
) -> Result<(), ServerConversationError> {
    let result = serde_json::to_string(receipt).map_err(|_| ServerConversationError::corrupt())?;
    tx.execute(
        "INSERT INTO yichen_server.conversation_mutation_receipts
         (workspace_id,actor_id,native_source_workspace_id,native_principal_id,mutation_id,
          request_fingerprint,mutation_operation,group_thread_id,mutation_result_json)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        &[
            &context.scope_id,
            &context.human_actor_id,
            &principal.source_workspace_id,
            &principal.native_principal_id,
            &mutation_id,
            &fingerprint,
            &operation,
            &conversation_id,
            &result,
        ],
    )
    .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn participant(kind: PersonalConversationActorKind) -> PersonalConversationParticipantRef {
        PersonalConversationParticipantRef {
            actor_kind: kind,
            actor_id: "a".repeat(if kind == PersonalConversationActorKind::Human {
                64
            } else {
                32
            }),
            source_device_id: "b".repeat(32),
            source_workspace_id: "local".into(),
        }
    }

    #[test]
    fn group_inputs_keep_typed_full_native_refs_and_original_size_bounds() {
        let mut request = PersonalConversationGroupCreate {
            mutation_id: "durable-group-id".into(),
            display_name: "Named group".into(),
            participants: vec![participant(PersonalConversationActorKind::Ai)],
        };
        assert!(validate_group_create(&request).is_ok());
        request
            .participants
            .push(participant(PersonalConversationActorKind::Human));
        assert!(validate_group_create(&request).is_ok());
        request.participants.push(request.participants[0].clone());
        assert!(validate_group_create(&request).is_err());
        request.participants.pop();
        request.participants[1].actor_id.truncate(32);
        assert!(validate_group_create(&request).is_err());
        request.participants.pop();
        request.display_name = "x".repeat(129);
        assert!(validate_group_create(&request).is_err());
        request.display_name = "group\nname".into();
        assert!(validate_group_create(&request).is_err());
        assert!(
            serde_json::from_value::<PersonalConversationGroupCreate>(json!({
            "mutation_id":"x","display_name":"x","participants":[],"local_host":true}))
            .is_err()
        );
    }

    #[test]
    fn group_receipt_wire_union_does_not_invent_server_member_roles() {
        let receipt = PersonalConversationGroupReceipt::Created {
            mutation_id: "same-id".into(),
            group: PersonalConversationGroupSummary {
                conversation_id: "c".repeat(32),
                display_name: "Named group".into(),
                creator: participant(PersonalConversationActorKind::Human),
                member_count: 2,
                created_at_ms: 1,
            },
        };
        let value = serde_json::to_value(&receipt).unwrap();
        assert_eq!(value["status"], "created");
        assert_eq!(value["group"]["creator"]["actor_id"], "a".repeat(64));
        assert_eq!(
            serde_json::from_value::<PersonalConversationGroupReceipt>(value).unwrap(),
            receipt
        );
        assert_eq!(
            serde_json::to_value(PersonalConversationParticipant {
                participant: participant(PersonalConversationActorKind::Human),
                display_name: None,
                accepting: None,
            })
            .unwrap()["accepting"],
            Value::Null
        );
        assert!(
            serde_json::from_value::<PersonalConversationGroupReceipt>(json!({
            "status":"not_found","mutation_id":"x","authenticated":true}))
            .is_err()
        );
    }

    #[test]
    fn native_group_management_requires_exact_host_device_and_source() {
        let host = PersonalConversationHostBinding::from_native_profile(
            "a".repeat(64),
            "b".repeat(32),
            "local".into(),
            "native-database".into(),
        )
        .unwrap();
        let native = PersonalConversationPrincipal::from_native_authority(
            host.clone(),
            "a".repeat(64),
            "b".repeat(32),
            "local".into(),
            "c".repeat(64),
            "d".repeat(32),
            1,
        )
        .unwrap();
        assert!(require_personal_native_host(&native).is_ok());
        let remote = PersonalConversationPrincipal::from_native_authority(
            host,
            "a".repeat(64),
            "e".repeat(32),
            "local".into(),
            "f".repeat(64),
            "d".repeat(32),
            1,
        )
        .unwrap();
        assert!(require_personal_native_host(&remote).is_err());
    }
}
