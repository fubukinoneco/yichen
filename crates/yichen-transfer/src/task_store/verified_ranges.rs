use super::*;
use yichen_contracts::{TransferDirection, TransferVerifiedRangesPage, TRANSFER_VERIFIED_RANGES_PAGE_MAX};

impl PostgresTransferStore {
    /// The caller qualifies the real held sink before and after this read.
    /// No file/A1 lock is held while this journal row is locked.
    pub fn verified_canonical_chunks_page(
        &self,
        identity: &UnifiedTransferIdentity,
        actor: &TransferActor,
        expected_revision: u64,
        after_offset: Option<u64>,
        limit: u32,
    ) -> Result<Option<TransferVerifiedRangesPage>, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        actor.validate().map_err(|_| CoreError::InvalidContract)?;
        if expected_revision == 0 || limit == 0 || limit > TRANSFER_VERIFIED_RANGES_PAGE_MAX {
            return Err(CoreError::InvalidContract);
        }
        let after = after_offset.map(database_offset).transpose()?;
        let mut client = self.client.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let Some(row) = tx.query_opt(
            "SELECT * FROM yichen_transfer.canonical_tasks
             WHERE source_id=$1 AND transfer_id=$2 FOR SHARE",
            &[&identity.source_id, &identity.transfer_id],
        ).map_err(storage_error)? else { return Ok(None); };
        let task = parse_task(row)?;
        validate_page_task(&task, identity, actor, expected_revision, after_offset)?;
        let rows = tx.query(
            "SELECT chunk_offset,chunk_length,sha256 FROM yichen_transfer.canonical_verified_chunks
             WHERE source_id=$1 AND transfer_id=$2 AND ($3::bigint IS NULL OR chunk_offset>$3)
             ORDER BY chunk_offset LIMIT $4",
            &[&identity.source_id, &identity.transfer_id, &after, &(i64::from(limit) + 1)],
        ).map_err(storage_error)?;
        let chunks = rows.into_iter().map(parse_chunk).collect::<Result<Vec<_>, _>>()?;
        let page = make_page(&task, chunks, after_offset, limit)?;
        tx.commit().map_err(storage_error)?;
        Ok(Some(page))
    }
}

fn validate_page_task(
    task: &CanonicalTransferTask,
    identity: &UnifiedTransferIdentity,
    actor: &TransferActor,
    expected_revision: u64,
    after_offset: Option<u64>,
) -> Result<(), CoreError> {
    if task.descriptor.identity != *identity || task.revision != expected_revision {
        return Err(CoreError::Conflict);
    }
    if task.actor != *actor {
        return Err(CoreError::AuthorizationDenied);
    }
    if task.descriptor.direction != TransferDirection::Upload
        || task.receiver_acceptance.is_some()
        || matches!(task.progress.state, UnifiedTransferState::Completed | UnifiedTransferState::Cancelled
            | UnifiedTransferState::Failed | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Revoked)
    {
        return Err(CoreError::InvalidState);
    }
    if let Some(offset) = after_offset {
        task.descriptor.chunk_length(offset).map_err(|_| CoreError::InvalidContract)?;
    }
    Ok(())
}

fn make_page(
    task: &CanonicalTransferTask,
    mut chunks: Vec<VerifiedTransferChunk>,
    after_offset: Option<u64>,
    limit: u32,
) -> Result<TransferVerifiedRangesPage, CoreError> {
    if chunks.len() > limit as usize + 1 {
        return Err(CoreError::LimitExceeded);
    }
    for chunk in &chunks {
        validate_chunk(&task.descriptor, chunk)?;
        if after_offset.is_some_and(|after| chunk.offset <= after) {
            return Err(CoreError::Conflict);
        }
    }
    let has_more = chunks.len() > limit as usize;
    if has_more { chunks.pop(); }
    let next_after_offset = has_more.then(|| chunks.last().expect("nonzero page limit").offset);
    let page = TransferVerifiedRangesPage {
        identity: task.descriptor.identity.clone(), revision: task.revision, chunks, next_after_offset,
    };
    page.validate().map_err(|_| CoreError::InvalidContract)?;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferChecksumAlgorithm, TransferObjectRef};

    fn task() -> CanonicalTransferTask {
        CanonicalTransferTask {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
                    transfer_id: "task".into(), idempotency_key: "operation".into() },
                direction: TransferDirection::Upload,
                source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(), binding_generation: 1 },
                sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "sink".into(), version: "1".into(), binding_generation: 1 },
                total_bytes: 20, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
            },
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            request_sha256: "a".repeat(64), purpose: None, receiver_intent: None, receiver_acceptance: None,
            staging_id: "stage".into(), expires_at_unix_ms: 1000,
            progress: TransferSessionProgress { state: UnifiedTransferState::Paused, verified_bytes: 8,
                verified_chunk_count: 2, verified_sha256: None }, visibility: TaskVisibility::Shared,
            display_name: None, accepted_sequence: 1, revision: 4, sent_bytes: 0, receipt: None,
            userdata_finalization: None,
            created_at_unix_ms: 1, updated_at_unix_ms: 2,
            disconnected_at_unix_ms: None, terminal_reason: None, cache_retired_at_unix_ms: None,
            last_activity_at_unix_ms: 1,
        }
    }

    fn chunk(offset: u64) -> VerifiedTransferChunk {
        VerifiedTransferChunk { offset, length: 4, sha256: "b".repeat(64) }
    }

    #[test]
    fn sparse_verified_page_preserves_exact_offsets_and_checks_actor_and_revision() {
        let task = task();
        task.descriptor.validate().expect("original descriptor contract");
        task.actor.validate().expect("original actor contract");
        assert!(validate_page_task(&task, &task.descriptor.identity, &task.actor, 4, None).is_ok());
        let other = TransferActor::ServerMember { member_id: "member".into(), device_id: "other".into() };
        assert_eq!(validate_page_task(&task, &task.descriptor.identity, &other, 4, None), Err(CoreError::AuthorizationDenied));
        assert_eq!(validate_page_task(&task, &task.descriptor.identity, &task.actor, 3, None), Err(CoreError::Conflict));
        assert_eq!(validate_page_task(&task, &task.descriptor.identity, &task.actor, 4, Some(3)), Err(CoreError::InvalidContract));
        let first = make_page(&task, vec![chunk(0), chunk(12)], None, 1).unwrap();
        assert_eq!(first.chunks, vec![chunk(0)]);
        assert_eq!(first.next_after_offset, Some(0));
        let final_page = make_page(&task, vec![chunk(12)], Some(0), 1).unwrap();
        assert_eq!(final_page.chunks, vec![chunk(12)]);
        assert_eq!(final_page.next_after_offset, None);
        assert!(make_page(&task, vec![chunk(0)], Some(0), 1).is_err());
        assert!(make_page(&task, vec![chunk(12), chunk(0)], None, 2).is_err());
        let mut download = task.clone();
        download.descriptor.direction = TransferDirection::Download;
        assert_eq!(validate_page_task(&download, &download.descriptor.identity, &download.actor, 4, None), Err(CoreError::InvalidState));
    }
}
