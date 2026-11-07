use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::canonical::canonical_sha256;

pub const MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE: &str = "migration_memory_replace";

pub fn migration_target_request_sha256(action: &str, arguments: &serde_json::Value) -> Result<String, &'static str> {
    canonical_sha256(&json!({"action":action,"arguments":arguments})).map_err(|_|"xingshi.migration.request_invalid")
}

/// Native-created candidate, never an authority supplied by a package or tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationMemoryCandidate {
    pub operation_id: String,
    pub package_id: String,
    pub inventory_sha256: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_workspace_id: Option<String>,
    pub owner_person_id: String,
    pub actor_person_id: String,
    pub captured_scope_sha256: String,
    pub candidate_revision: u64,
    pub target_history_scope: String,
    pub expected_target_generation: u64,
    pub imported_history_sha256: String,
    pub expected_target_history_sha256: String,
}

impl MigrationMemoryCandidate {
    /// Legacy v2 is readable only for original receipts; new effects require v3.
    pub fn formal_workspace_id(&self) -> &str {
        self.database_workspace_id.as_deref().unwrap_or(&self.workspace_id)
    }

    pub fn sha256(&self) -> Result<String, &'static str> {
        for hash in [&self.operation_id, &self.package_id, &self.inventory_sha256,
            &self.captured_scope_sha256, &self.imported_history_sha256,
            &self.expected_target_history_sha256] {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return Err("xingshi.migration.candidate_invalid");
            }
        }
        if self.candidate_revision == 0
            || self.target_history_scope != "active_generation_until_cutover"
            || [&self.workspace_id, &self.owner_person_id, &self.actor_person_id].iter()
            .any(|value| value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)) {
            return Err("xingshi.migration.candidate_invalid");
        }
        if self.database_workspace_id.as_deref().is_some_and(|value| value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)) {
            return Err("xingshi.migration.candidate_invalid");
        }
        let contract = if self.database_workspace_id.is_some() { "yichen.xingshi.migration.memory-candidate.v3" }
            else { "yichen.xingshi.migration.memory-candidate.v2" };
        canonical_sha256(&json!({"contract": contract, "candidate": self}))
            .map_err(|_| "xingshi.migration.candidate_invalid")
    }

    pub fn proposal_id(&self) -> String { format!("migration:{}", self.operation_id) }
}

/// A trusted in-process receipt. No Deserialize path can mint this authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerifiedMigrationMemoryReplaceReauth {
    pub receipt_id: String,
    pub actor_person_id: String,
    pub proposal_id: String,
    pub candidate_sha256: String,
    pub purpose: String,
    pub credential_revision: u64,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

impl VerifiedMigrationMemoryReplaceReauth {
    pub fn validate_for(&self, candidate: &MigrationMemoryCandidate,
        current_scope_sha256: &str, current_credential_revision: u64,
        now_ms: u64) -> Result<(), &'static str> {
        if self.receipt_id.is_empty() || self.receipt_id.len() > 256
            || self.actor_person_id != candidate.actor_person_id
            || self.proposal_id != candidate.proposal_id()
            || self.candidate_sha256 != candidate.sha256()?
            || self.purpose != MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE
            || candidate.captured_scope_sha256 != current_scope_sha256
            || self.credential_revision == 0 || self.credential_revision != current_credential_revision
            || self.issued_at_unix_ms == 0 || self.issued_at_unix_ms > now_ms
            || self.expires_at_unix_ms <= now_ms || self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err("xingshi.migration.memory_authorization_invalid");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exceptional_receipt_is_exact_candidate_scope_revision_and_expiry_bound() {
        let candidate = MigrationMemoryCandidate { operation_id: "a".repeat(64), package_id: "b".repeat(64),
            inventory_sha256: "c".repeat(64), workspace_id: "target-workspace".into(), owner_person_id: "local-core".into(),
            database_workspace_id: Some("target-database".into()),
            actor_person_id: "formal-core-pid".into(), captured_scope_sha256: "d".repeat(64), candidate_revision: 1,
            imported_history_sha256: "e".repeat(64), expected_target_history_sha256: "f".repeat(64),
            target_history_scope: "active_generation_until_cutover".into(), expected_target_generation: 0 };
        let receipt = VerifiedMigrationMemoryReplaceReauth { receipt_id: "native-receipt".into(),
            actor_person_id: candidate.actor_person_id.clone(), proposal_id: candidate.proposal_id(),
            candidate_sha256: candidate.sha256().unwrap(), purpose: MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE.into(),
            credential_revision: 2, issued_at_unix_ms: 100, expires_at_unix_ms: 200 };
        receipt.validate_for(&candidate, &candidate.captured_scope_sha256, 2, 150).unwrap();
        let exact_set_v1 = VerifiedMigrationMemoryReplaceReauth {
            candidate_sha256: canonical_sha256(&json!({
                "contract": "yichen.xingshi.migration.memory-candidate.v1", "candidate": candidate,
            })).unwrap(),
            ..receipt.clone()
        };
        assert!(exact_set_v1.validate_for(&candidate, &candidate.captured_scope_sha256, 2, 150).is_err());
        for altered in [
            MigrationMemoryCandidate { package_id: "0".repeat(64), ..candidate.clone() },
            MigrationMemoryCandidate { workspace_id: "another-target".into(), ..candidate.clone() },
            MigrationMemoryCandidate { database_workspace_id: Some("another-database".into()), ..candidate.clone() },
            MigrationMemoryCandidate { database_workspace_id: None, ..candidate.clone() },
            MigrationMemoryCandidate { imported_history_sha256: "0".repeat(64), ..candidate.clone() },
            MigrationMemoryCandidate { expected_target_history_sha256: "0".repeat(64), ..candidate.clone() },
            MigrationMemoryCandidate { candidate_revision: 2, ..candidate.clone() },
            MigrationMemoryCandidate { target_history_scope: "exact_set".into(), ..candidate.clone() },
            MigrationMemoryCandidate { expected_target_generation: 1, ..candidate.clone() },
        ] { assert!(receipt.validate_for(&altered, &candidate.captured_scope_sha256, 2, 150).is_err()); }
        assert!(receipt.validate_for(&candidate, &"0".repeat(64), 2, 150).is_err());
        assert!(receipt.validate_for(&candidate, &candidate.captured_scope_sha256, 3, 150).is_err());
        assert!(receipt.validate_for(&candidate, &candidate.captured_scope_sha256, 2, 200).is_err());
        assert!(receipt.validate_for(&candidate, &candidate.captured_scope_sha256, 2, 99).is_err());
        let ordinary = VerifiedMigrationMemoryReplaceReauth { purpose: "memory_privileged_maintain".into(), ..receipt };
        assert!(ordinary.validate_for(&candidate, &candidate.captured_scope_sha256, 2, 150).is_err());
        let legacy = MigrationMemoryCandidate { database_workspace_id: None, ..candidate.clone() };
        let mut old_json = serde_json::to_value(&legacy).unwrap();
        old_json.as_object_mut().unwrap().remove("database_workspace_id");
        assert_eq!(legacy.sha256().unwrap(), canonical_sha256(&json!({"contract":"yichen.xingshi.migration.memory-candidate.v2","candidate":old_json})).unwrap());
        assert_eq!(serde_json::from_value::<MigrationMemoryCandidate>(old_json).unwrap(), legacy);
    }
}
