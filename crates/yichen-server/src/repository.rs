use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use yichen_contracts::{ModRepositoryEntry, ModRepositoryKind};

pub struct PostgresServerRepositoryStore {
    client: Mutex<Client>,
}

impl PostgresServerRepositoryStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn repository_entry(
        &self,
        workspace_id: &str,
    ) -> Result<ModRepositoryEntry, ServerRepositoryError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerRepositoryError::new(ServerRepositoryErrorKind::Unavailable))?;
        let row = client
            .query_opt(
                "SELECT display_name
                 FROM yichen_server.workspaces
                 WHERE workspace_id = $1 AND state = 'active'",
                &[&workspace_id],
            )
            .map_err(|_| ServerRepositoryError::database())?
            .ok_or_else(|| ServerRepositoryError::new(ServerRepositoryErrorKind::NotFound))?;
        let display_name: String = row.get(0);
        let entry = ModRepositoryEntry {
            repository_id: joined_server_repository_id(workspace_id)?,
            kind: ModRepositoryKind::JoinedServer,
            display_name: format!("{display_name} 模组仓库"),
            enabled: true,
            workspace_id: Some(workspace_id.to_owned()),
        };
        entry
            .validate()
            .map_err(|_| ServerRepositoryError::new(ServerRepositoryErrorKind::CorruptRecord))?;
        Ok(entry)
    }

    pub fn require_owner_can_delete(
        &self,
        context: &ServerRepositoryOwnerContext,
    ) -> Result<(), ServerRepositoryError> {
        context.validate()?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerRepositoryError::new(ServerRepositoryErrorKind::Unavailable))?;
        let allowed = client
            .query_opt(
                "SELECT 1
                 FROM yichen_server.owners
                 WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3",
                &[
                    &context.workspace_id,
                    &context.actor_person_id,
                    &context.actor_device_id,
                ],
            )
            .map_err(|_| ServerRepositoryError::database())?
            .is_some();
        if allowed {
            Ok(())
        } else {
            Err(ServerRepositoryError::new(
                ServerRepositoryErrorKind::Unauthorized,
            ))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRepositoryOwnerContext {
    pub workspace_id: String,
    pub actor_person_id: String,
    pub actor_device_id: String,
}

impl ServerRepositoryOwnerContext {
    pub fn validate(&self) -> Result<(), ServerRepositoryError> {
        validate_hex(&self.workspace_id, 32)?;
        validate_hex(&self.actor_person_id, 64)?;
        validate_hex(&self.actor_device_id, 32)
    }
}

pub fn joined_server_repository_id(workspace_id: &str) -> Result<String, ServerRepositoryError> {
    validate_hex(workspace_id, 32)?;
    Ok(format!("server.{workspace_id}"))
}

fn validate_hex(value: &str, expected_len: usize) -> Result<(), ServerRepositoryError> {
    if value.len() != expected_len || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ServerRepositoryError::new(
            ServerRepositoryErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerRepositoryErrorKind {
    InvalidInput,
    Unauthorized,
    Unavailable,
    DatabaseFailure,
    NotFound,
    CorruptRecord,
}

#[derive(Debug)]
pub struct ServerRepositoryError {
    kind: ServerRepositoryErrorKind,
}

impl ServerRepositoryError {
    const fn new(kind: ServerRepositoryErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerRepositoryErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerRepositoryErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerRepositoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen server repository error: {:?}", self.kind)
    }
}

impl Error for ServerRepositoryError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_server_repository_id_is_workspace_scoped_and_not_source_tracking() {
        let workspace_id = "a".repeat(32);
        let repository_id =
            joined_server_repository_id(&workspace_id).expect("valid repository id");
        assert_eq!(repository_id, format!("server.{workspace_id}"));
        assert!(!repository_id.contains("source"));
    }

    #[test]
    fn owner_context_requires_exact_identity_and_device() {
        let context = ServerRepositoryOwnerContext {
            workspace_id: "a".repeat(32),
            actor_person_id: "b".repeat(64),
            actor_device_id: "c".repeat(32),
        };
        context.validate().expect("valid owner context");
    }
}
