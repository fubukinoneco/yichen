//! Ephemeral evidence of the original canonical stage readback. No proof is
//! deserialized or restored: a new sink must read its own complete byte range.
use super::*;

pub(super) struct StageReadVerification {
    digest: Sha256,
    next: u64,
    pending: bool,
    invalid: bool,
    versions: BTreeMap<usize, StoredSnapshot>,
}

impl Default for StageReadVerification {
    fn default() -> Self {
        Self {
            digest: Sha256::new(),
            next: 0,
            pending: false,
            invalid: false,
            versions: BTreeMap::new(),
        }
    }
}

impl StageReadVerification {
    pub(super) fn invalidate(&mut self) {
        self.invalid = true;
    }

    pub(super) fn begin(&mut self, offset: u64) -> Result<(), FileError> {
        if offset == 0 {
            *self = Self::default();
        }
        if self.invalid || self.pending || offset != self.next {
            self.invalidate();
            return Err(FileError::Conflict);
        }
        // An interrupted read remains pending and cannot authorize metadata.
        self.pending = true;
        Ok(())
    }

    pub(super) fn complete(
        &mut self,
        offset: u64,
        bytes: &[u8],
        versions: &[(usize, StoredSnapshot, StoredSnapshot)],
    ) -> Result<(), FileError> {
        if self.invalid || !self.pending || offset != self.next || bytes.len() > 1_048_576 {
            self.invalidate();
            return Err(FileError::Conflict);
        }
        for &(node, before, after) in versions {
            if node >= 2048
                || before.directory
                || before != after
                || self.versions.get(&node).is_some_and(|old| *old != before)
            {
                self.invalidate();
                return Err(FileError::Conflict);
            }
            self.versions.insert(node, after);
        }
        self.next = self
            .next
            .checked_add(bytes.len() as u64)
            .ok_or(FileError::LimitExceeded)?;
        self.digest.update(bytes);
        self.pending = false;
        Ok(())
    }

    pub(super) fn require_complete(&self, total: u64, sha256: &str) -> Result<(), FileError> {
        validate_transfer_sha256(sha256).map_err(|_| FileError::InvalidRequest)?;
        if self.invalid
            || self.pending
            || self.next != total
            || hex(&self.digest.clone().finalize()) != sha256
        {
            return Err(FileError::Conflict);
        }
        Ok(())
    }

    pub(super) fn require_current(
        &self,
        node: usize,
        total: u64,
        current: StoredSnapshot,
    ) -> Result<(), FileError> {
        if self.invalid || self.pending || current.directory {
            return Err(FileError::Conflict);
        }
        match self.versions.get(&node) {
            Some(version) if *version == current => Ok(()),
            // No byte read exists for an empty aggregate. The native metadata
            // phase still requires the exact original zero-length stream set.
            None if total == 0 && current.length == 0 => Ok(()),
            _ => Err(FileError::Conflict),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: u8) -> StoredSnapshot {
        StoredSnapshot {
            identity: StoredIdentity::WindowsFileId128 {
                volume: 7,
                file_id: [id; 16],
            },
            directory: false,
            length: 6,
            creation_time: 10,
            last_write_time: 11,
            change_time: 12,
            attributes: 0x20,
        }
    }

    #[test]
    fn canonical_readback_requires_contiguous_actual_bytes_and_unchanged_entities() {
        let original = snapshot(1);
        let second = snapshot(2);
        let digest = hex(&Sha256::digest(b"abcdef"));
        let mut proof = StageReadVerification::default();
        assert_eq!(proof.require_complete(6, &digest), Err(FileError::Conflict));
        proof.begin(0).unwrap();
        proof
            .complete(0, b"abc", &[(1, original, original)])
            .unwrap();
        proof.begin(3).unwrap();
        proof
            .complete(3, b"def", &[(1, original, original), (2, second, second)])
            .unwrap();
        proof.require_complete(6, &digest).unwrap();
        proof.require_current(1, 6, original).unwrap();
        assert_eq!(
            proof.require_current(1, 6, second),
            Err(FileError::Conflict)
        );
        let mut changed = original;
        changed.change_time += 1;
        assert_eq!(
            proof.require_current(1, 6, changed),
            Err(FileError::Conflict)
        );
        assert_eq!(
            proof.require_complete(6, &"a".repeat(64)),
            Err(FileError::Conflict)
        );
        assert_eq!(proof.require_complete(7, &digest), Err(FileError::Conflict));
        proof.invalidate();
        assert_eq!(proof.require_complete(6, &digest), Err(FileError::Conflict));
    }

    #[test]
    fn interrupted_noncontiguous_and_same_length_changes_invalidate_readback() {
        let original = snapshot(1);
        for case in 0..4 {
            let mut proof = StageReadVerification::default();
            proof.begin(0).unwrap();
            proof
                .complete(0, b"abc", &[(1, original, original)])
                .unwrap();
            match case {
                0 => proof.begin(3).unwrap(), // no complete: interrupted/cancelled IO
                1 => assert_eq!(proof.begin(4), Err(FileError::Conflict)),
                2 => {
                    proof.begin(3).unwrap();
                    let mut changed = original;
                    changed.last_write_time += 1;
                    assert_eq!(
                        proof.complete(3, b"def", &[(1, changed, changed)]),
                        Err(FileError::Conflict)
                    );
                }
                _ => {
                    proof.begin(3).unwrap();
                    let mut changed = original;
                    changed.change_time += 1;
                    assert_eq!(
                        proof.complete(3, b"def", &[(1, original, changed)]),
                        Err(FileError::Conflict)
                    );
                }
            }
            assert_eq!(
                proof.require_complete(6, &hex(&Sha256::digest(b"abcdef"))),
                Err(FileError::Conflict)
            );
        }
    }

    #[test]
    fn restored_sink_rebuilds_missing_witness_with_one_complete_original_stage_read() {
        let original = snapshot(1);
        let digest = hex(&Sha256::digest(b"abcdef"));
        let mut restored = StageReadVerification::default();
        // A persisted verified SHA or sparse checkpoint disclosure is not a
        // read made by this sink. The existing restore path verifies again.
        restored.invalidate();
        assert_eq!(
            restored.require_complete(6, &digest),
            Err(FileError::Conflict)
        );
        restored.begin(0).unwrap();
        restored
            .complete(0, b"abc", &[(0, original, original)])
            .unwrap();
        restored.begin(3).unwrap();
        restored
            .complete(3, b"def", &[(0, original, original)])
            .unwrap();
        restored.require_complete(6, &digest).unwrap();
        restored.require_current(0, 6, original).unwrap();
    }

    #[test]
    fn empty_aggregate_has_no_fabricated_read_and_still_requires_zero_layout() {
        let proof = StageReadVerification::default();
        let digest = hex(&Sha256::digest([]));
        proof.require_complete(0, &digest).unwrap();
        let mut empty = snapshot(1);
        empty.length = 0;
        proof.require_current(0, 0, empty).unwrap();
        assert_eq!(
            proof.require_current(0, 0, snapshot(1)),
            Err(FileError::Conflict)
        );
        assert_eq!(proof.require_current(0, 6, empty), Err(FileError::Conflict));
    }
}
