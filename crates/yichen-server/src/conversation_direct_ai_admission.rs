//! A narrow new-send check. Receipts and accepted deliveries are owned by the
//! original senders; they invoke this only after receipt recovery has returned.
use super::*;
use yichen_contracts::{
    PdiSoftwareSourceRefV1, PdiSourceConnectionObservationV1, PdiSourceConnectionStateV1,
};

/// Resolved from the current conversation authority, never from wire input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectAiTarget {
    HostFramework,
    NativeSoftware {
        source_ref: PdiSoftwareSourceRefV1,
    },
    GuestAi {
        owner_member_id: String,
        source_workspace_id: String,
        connection: Option<PdiSourceConnectionObservationV1>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectAiReadiness {
    Ready,
    KnownOffline,
    Unknown,
}

impl PostgresConversationStore {
    pub(super) fn check_direct_ai_send(
        &self,
        tx: &mut impl GenericClient,
        scope: &str,
        thread: &ThreadRecord,
        sender: &str,
    ) -> Result<(), ServerConversationError> {
        let Some(peer) = direct_peer(thread, sender) else {
            return Ok(());
        };
        let Some(target) = load_human_direct_ai_target(tx, scope, sender, peer)? else {
            return Ok(());
        };
        match &self.direct_ai_availability {
            Some(check) => require_new_send_readiness(check(&target)),
            None => Ok(()),
        }
    }
}

fn direct_peer<'a>(thread: &'a ThreadRecord, sender: &str) -> Option<&'a str> {
    if thread.kind != ServerConversationThreadKind::Direct {
        return None;
    }
    match (
        thread.direct_member_low_id.as_deref(),
        thread.direct_member_high_id.as_deref(),
    ) {
        (Some(low), Some(high)) if low == sender && high != sender => Some(high),
        (Some(low), Some(high)) if high == sender && low != sender => Some(low),
        _ => None,
    }
}

fn load_human_direct_ai_target(
    tx: &mut impl GenericClient,
    scope: &str,
    sender: &str,
    peer: &str,
) -> Result<Option<DirectAiTarget>, ServerConversationError> {
    let Some(row) = tx
        .query_opt(
            "SELECT a.native_person_id::text,a.native_device_id::text,a.native_source_workspace_id,
                g.owner_member_id::text,g.source_workspace_id::text,f.actor_id::text,p.accepting
         FROM yichen_server.conversation_actors a
         LEFT JOIN yichen_server.conversation_guest_ai g
           ON g.workspace_id=a.workspace_id AND g.actor_id=a.actor_id
         LEFT JOIN yichen_server.framework_connector f
           ON f.workspace_id=a.workspace_id AND f.actor_id=a.actor_id
         LEFT JOIN yichen_server.conversation_native_profiles p
           ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
         WHERE a.workspace_id=$1 AND a.actor_id=$3 AND a.actor_kind='ai'
           AND EXISTS (SELECT 1 FROM yichen_server.conversation_actors sender
                       WHERE sender.workspace_id=a.workspace_id AND sender.actor_id=$2
                         AND sender.actor_kind='human')",
            &[&scope, &sender, &peer],
        )
        .map_err(|_| ServerConversationError::database())?
    else {
        return Ok(None);
    };
    if row.get::<_, Option<bool>>(6) == Some(false) {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::TargetOffline,
        ));
    }
    let person: Option<String> = row.get(0);
    let device: Option<String> = row.get(1);
    let workspace: Option<String> = row.get(2);
    if let (Some(person_id), Some(device_id), Some(source_workspace_id)) =
        (person, device, workspace)
    {
        let source_ref = PdiSoftwareSourceRefV1 {
            person_id,
            device_id,
            source_workspace_id,
            software_id: "beichen".into(),
        };
        source_ref
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        return Ok(Some(DirectAiTarget::NativeSoftware { source_ref }));
    }
    if let (Some(owner_member_id), Some(source_workspace_id)) = (
        row.get::<_, Option<String>>(3),
        row.get::<_, Option<String>>(4),
    ) {
        let connection = guest_connection(tx, scope, &owner_member_id)?;
        return Ok(Some(DirectAiTarget::GuestAi {
            owner_member_id,
            source_workspace_id,
            connection,
        }));
    }
    Ok(row
        .get::<_, Option<String>>(5)
        .map(|_| DirectAiTarget::HostFramework))
}

fn guest_connection(
    tx: &mut impl GenericClient,
    scope: &str,
    member: &str,
) -> Result<Option<PdiSourceConnectionObservationV1>, ServerConversationError> {
    // This is the original roster/workspace connection evidence, including
    // its existing disconnect grace. No profile flag becomes an online proof.
    let row = tx.query_one(
        "WITH observed_clock AS MATERIALIZED (
             SELECT FLOOR(EXTRACT(EPOCH FROM clock_timestamp())*1000)::bigint AS now_ms
         ) SELECT (SELECT MAX(i.last_successful_interaction_at_unix_ms)
                   FROM yichen_server.member_device_interactions i
                   JOIN yichen_server.member_devices d ON d.workspace_id=i.workspace_id
                     AND d.member_id=i.member_id AND d.device_id=i.device_id
                   JOIN yichen_server.members m ON m.workspace_id=i.workspace_id AND m.member_id=i.member_id
                   WHERE i.workspace_id=$1 AND i.member_id=$2 AND m.status='active'
                     AND d.status='allowed' AND d.revoked_at_unix_ms IS NULL
                     AND i.last_successful_interaction_at_unix_ms>0
                     AND i.last_successful_interaction_at_unix_ms<=clock.now_ms),clock.now_ms
         FROM observed_clock clock",
        &[&scope, &member],
    ).map_err(|_| ServerConversationError::database())?;
    let Some(last) = row.get::<_, Option<i64>>(0) else {
        return Ok(None);
    };
    let last = from_i64(last)?;
    let now = from_i64(row.get(1))?;
    let connection = PdiSourceConnectionObservationV1 {
        connection_state: if crate::workspace_liveness::workspace_connection_is_live(last, now) {
            PdiSourceConnectionStateV1::Connected
        } else {
            PdiSourceConnectionStateV1::Disconnected
        },
        last_authenticated_contact_at_unix_ms: last,
        connected_until_unix_ms: last
            .checked_add(crate::workspace_liveness::WORKSPACE_DISCONNECT_GRACE_MS)
            .ok_or_else(ServerConversationError::corrupt)?,
        source_now_unix_ms: now,
    };
    connection
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(Some(connection))
}

fn require_new_send_readiness(readiness: DirectAiReadiness) -> Result<(), ServerConversationError> {
    match readiness {
        DirectAiReadiness::KnownOffline => Err(ServerConversationError::new(
            ServerConversationErrorKind::TargetOffline,
        )),
        DirectAiReadiness::Ready | DirectAiReadiness::Unknown => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(kind: ServerConversationThreadKind) -> ThreadRecord {
        ThreadRecord {
            thread_id: "thread".into(),
            kind,
            direct_member_low_id: Some("human".into()),
            direct_member_high_id: Some("ai".into()),
            latest_thread_sequence: 0,
            public_history_visibility: None,
            group_display_name: None,
        }
    }

    #[test]
    fn only_the_exact_other_side_of_a_direct_thread_is_considered() {
        let direct = thread(ServerConversationThreadKind::Direct);
        assert_eq!(direct_peer(&direct, "human"), Some("ai"));
        assert_eq!(direct_peer(&direct, "ai"), Some("human"));
        assert_eq!(direct_peer(&direct, "other"), None);
        assert_eq!(
            direct_peer(&thread(ServerConversationThreadKind::Group), "human"),
            None
        );
        assert_eq!(
            direct_peer(&thread(ServerConversationThreadKind::PublicRoom), "human"),
            None
        );
    }

    #[test]
    fn only_positive_offline_evidence_refuses_a_new_send() {
        assert!(require_new_send_readiness(DirectAiReadiness::Ready).is_ok());
        assert!(require_new_send_readiness(DirectAiReadiness::Unknown).is_ok());
        assert_eq!(
            require_new_send_readiness(DirectAiReadiness::KnownOffline)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::TargetOffline
        );
    }
}
