use crate::{FileError, PostgresLocalFileStore, storage::db};

pub(crate) const SQL: &str = r#"
CREATE TABLE yichen_local_files.native_source_preparations (
 actor_binding text NOT NULL, operation_id text NOT NULL,
 proof_kind text NOT NULL CHECK(proof_kind IN ('native_owner_selection','published_bound_source')),
 selection_digest text NOT NULL CHECK(selection_digest ~ '^[0-9a-f]{64}$'),
 proof_json jsonb NOT NULL CHECK(jsonb_typeof(proof_json)='object'),
 created_at bigint NOT NULL CHECK(created_at>=0),
 PRIMARY KEY(actor_binding,operation_id)
);
"#;

pub(crate) struct StoredNativeSourcePreparation {
    pub kind: SourcePreparationKind,
    pub selection_digest: String,
    pub proof: serde_json::Value,
    pub created_at: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourcePreparationKind {
    NativeOwnerSelection,
    PublishedBoundSource,
}
impl SourcePreparationKind {
    fn name(self) -> &'static str {
        match self {
            Self::NativeOwnerSelection => "native_owner_selection",
            Self::PublishedBoundSource => "published_bound_source",
        }
    }
    fn parse(name: &str) -> Result<Self, FileError> {
        match name {
            "native_owner_selection" => Ok(Self::NativeOwnerSelection),
            "published_bound_source" => Ok(Self::PublishedBoundSource),
            _ => Err(FileError::StorageIntegrity),
        }
    }
}

impl PostgresLocalFileStore {
    pub(crate) fn native_source_preparation(
        &self,
        actor: &str,
        operation: &str,
    ) -> Result<Option<StoredNativeSourcePreparation>, FileError> {
        self.client()?.query_opt(
            "SELECT selection_digest,proof_json,created_at,proof_kind FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2",
            &[&actor, &operation]).map_err(db)?.map(decode).transpose()
    }

    /// The proof is immutable. A repeated selection can return only the first
    /// object's evidence, never replace it or allocate a second file effect.
    pub(crate) fn save_native_source_preparation(
        &self,
        actor: &str,
        operation: &str,
        kind: SourcePreparationKind,
        digest: &str,
        proof: &serde_json::Value,
        now: u64,
    ) -> Result<StoredNativeSourcePreparation, FileError> {
        let now = i64::try_from(now).map_err(|_| FileError::InvalidRequest)?;
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        crate::storage::operation_namespace_lock(&mut tx, actor)?;
        if let Some(row) = tx.query_opt(
            "SELECT selection_digest,proof_json,created_at,proof_kind FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
            &[&actor, &operation]).map_err(db)? {
            let stored = decode(row)?;
            return if stored.kind == kind && stored.selection_digest == digest { Ok(stored) }
                else { Err(FileError::Conflict) };
        }
        // Ordinary source operations remain exclusive. Only this personal
        // Download's exact original Prepared receiver may share its operation.
        if tx.query_opt("SELECT 1 FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2",
            &[&actor, &operation]).map_err(db)?.is_some()
            || tx.query_opt("SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND retirement_effect_id=$2",
                &[&actor, &operation]).map_err(db)?.is_some() {
            return Err(FileError::Conflict);
        }
        if let Some(receiver) = crate::receiver_preparation::load_original(&mut tx, actor, operation)? {
            let original_source = StoredNativeSourcePreparation { kind, selection_digest: digest.into(),
                proof: proof.clone(), created_at: now as u64 };
            crate::domain::check_personal_download_pair(actor, operation, &receiver, &original_source)?;
        }
        tx.execute("INSERT INTO yichen_local_files.native_source_preparations(actor_binding,operation_id,proof_kind,selection_digest,proof_json,created_at) VALUES($1,$2,$3,$4,$5,$6)",
            &[&actor, &operation, &kind.name(), &digest, proof, &now]).map_err(db)?;
        tx.commit().map_err(|_| FileError::IntakeUncertain)?;
        Ok(StoredNativeSourcePreparation {
            kind,
            selection_digest: digest.into(),
            proof: proof.clone(),
            created_at: now as u64,
        })
    }
}

pub(crate) fn load_original(client: &mut impl postgres::GenericClient, actor: &str, operation: &str)
    -> Result<Option<StoredNativeSourcePreparation>, FileError> {
    client.query_opt("SELECT selection_digest,proof_json,created_at,proof_kind FROM yichen_local_files.native_source_preparations WHERE actor_binding=$1 AND operation_id=$2 FOR UPDATE",
        &[&actor, &operation]).map_err(db)?.map(decode).transpose()
}

fn decode(row: postgres::Row) -> Result<StoredNativeSourcePreparation, FileError> {
    Ok(StoredNativeSourcePreparation {
        selection_digest: row.get(0),
        proof: row.get(1),
        created_at: u64::try_from(row.get::<_, i64>(2)).map_err(|_| FileError::StorageIntegrity)?,
        kind: SourcePreparationKind::parse(row.get(3))?,
    })
}
