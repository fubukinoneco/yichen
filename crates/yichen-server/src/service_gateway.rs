use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use yichen_contracts::{
    WORKSPACE_SERVICE_LAUNCH_TICKET_TTL_MS, WorkspacePublishedService, WorkspaceServiceDirectory,
    WorkspaceServiceDirectoryEntry, WorkspaceServiceDirectoryRequest, WorkspaceServiceHealthState,
    WorkspaceServiceLaunchRequest, WorkspaceServiceLaunchTicket, WorkspaceServicePublishRequest,
    WorkspaceServiceScheme,
};
use yichen_identity::IdentityCrypto;

use crate::access_policy::role_is_allowed;

pub struct PostgresWorkspaceServiceStore {
    client: Mutex<Client>,
    crypto: IdentityCrypto,
}

impl PostgresWorkspaceServiceStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn publish(
        &self,
        request: &WorkspaceServicePublishRequest,
    ) -> Result<WorkspacePublishedService, WorkspaceServiceError> {
        request
            .validate()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::InvalidInput))?;
        validate_hex(&request.service_id, 32)?;
        validate_hex(&request.workspace_id, 32)?;
        validate_hex(&request.actor_person_id, 64)?;
        validate_hex(&request.actor_device_id, 32)?;

        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| WorkspaceServiceError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421105)", &[])
            .map_err(|_| WorkspaceServiceError::database())?;
        ensure_owner_can_manage_in_transaction(
            &mut transaction,
            &request.workspace_id,
            &request.actor_person_id,
            &request.actor_device_id,
        )?;
        ensure_policy_defaults_in_transaction(
            &mut transaction,
            &request.workspace_id,
            request.expected_policy_generation,
            request.updated_at_unix_ms,
        )?;
        let current_generation =
            lock_current_policy_generation(&mut transaction, &request.workspace_id)?;
        if current_generation != request.expected_policy_generation {
            return Err(WorkspaceServiceError::new(
                WorkspaceServiceErrorKind::StateConflict,
            ));
        }
        verify_roles_in_transaction(
            &mut transaction,
            &request.workspace_id,
            &request.allowed_role_ids,
        )?;
        ensure_short_code_available_in_transaction(&mut transaction, request)?;
        let next_generation = current_generation.saturating_add(1);
        let allowed_role_ids_json = serde_json::to_string(&request.allowed_role_ids)
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::InvalidInput))?;
        let short_code_normalized = request.short_code.to_ascii_lowercase();
        let health_state = if request.enabled {
            WorkspaceServiceHealthState::Unknown
        } else {
            WorkspaceServiceHealthState::Disabled
        };
        let row = transaction
            .query_opt(
                "INSERT INTO yichen_server.published_services (
                    service_id, workspace_id, display_name, short_code, short_code_normalized,
                    description, upstream_scheme, upstream_host, upstream_port,
                    upstream_base_path, enabled, health_state, created_at_unix_ms,
                    updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
                 ON CONFLICT (service_id) DO UPDATE
                 SET display_name = EXCLUDED.display_name,
                     short_code = EXCLUDED.short_code,
                     short_code_normalized = EXCLUDED.short_code_normalized,
                     description = EXCLUDED.description,
                     upstream_scheme = EXCLUDED.upstream_scheme,
                     upstream_host = EXCLUDED.upstream_host,
                     upstream_port = EXCLUDED.upstream_port,
                     upstream_base_path = EXCLUDED.upstream_base_path,
                     enabled = EXCLUDED.enabled,
                     health_state = EXCLUDED.health_state,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms
                 WHERE yichen_server.published_services.workspace_id = EXCLUDED.workspace_id
                 RETURNING created_at_unix_ms",
                &[
                    &request.service_id,
                    &request.workspace_id,
                    &request.display_name,
                    &request.short_code,
                    &short_code_normalized,
                    &request.description,
                    &scheme_as_str(request.scheme),
                    &request.upstream_host,
                    &i32::from(request.upstream_port),
                    &request.upstream_base_path,
                    &request.enabled,
                    &health_state_as_str(health_state),
                    &to_i64(request.updated_at_unix_ms)?,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| WorkspaceServiceError::database())?
            .ok_or_else(|| WorkspaceServiceError::new(WorkspaceServiceErrorKind::StateConflict))?;
        let _created_at_unix_ms = from_i64(row.get(0))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.visibility_rules (
                    workspace_id, target_kind, target_id, allowed_role_ids_json,
                    policy_generation, updated_at_unix_ms
                 ) VALUES ($1, 'service_shortcut', $2, $3, $4, $5)
                 ON CONFLICT (workspace_id, target_kind, target_id) DO UPDATE
                 SET allowed_role_ids_json = EXCLUDED.allowed_role_ids_json,
                     policy_generation = EXCLUDED.policy_generation,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &request.workspace_id,
                    &request.service_id,
                    &allowed_role_ids_json,
                    &to_i64(next_generation)?,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| WorkspaceServiceError::database())?;
        transaction
            .execute(
                "UPDATE yichen_server.policy_state
                 SET policy_generation = $2, updated_at_unix_ms = $3
                 WHERE workspace_id = $1",
                &[
                    &request.workspace_id,
                    &to_i64(next_generation)?,
                    &to_i64(request.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| WorkspaceServiceError::database())?;
        transaction
            .commit()
            .map_err(|_| WorkspaceServiceError::database())?;

        let service = WorkspacePublishedService {
            schema_version: yichen_contracts::WORKSPACE_SERVICE_SCHEMA_VERSION,
            service_id: request.service_id.clone(),
            workspace_id: request.workspace_id.clone(),
            display_name: request.display_name.clone(),
            short_code: request.short_code.clone(),
            description: request.description.clone(),
            scheme: request.scheme,
            upstream_host: request.upstream_host.clone(),
            upstream_port: request.upstream_port,
            upstream_base_path: request.upstream_base_path.clone(),
            enabled: request.enabled,
            allowed_role_ids: request.allowed_role_ids.clone(),
            health_state,
            updated_at_unix_ms: request.updated_at_unix_ms,
        };
        service
            .validate()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))?;
        Ok(service)
    }

    pub fn directory(
        &self,
        request: &WorkspaceServiceDirectoryRequest,
    ) -> Result<WorkspaceServiceDirectory, WorkspaceServiceError> {
        request
            .validate()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::InvalidInput))?;
        validate_hex(&request.workspace_id, 32)?;
        validate_hex(&request.session_id, 32)?;
        validate_hex(&request.member_id, 32)?;

        let mut client = self.lock_client()?;
        let context = load_member_context(&mut client, request)?;
        let rows = client
            .query(
                "SELECT ps.service_id, ps.workspace_id, ps.display_name, ps.short_code,
                        ps.description, ps.upstream_scheme, ps.upstream_port,
                        ps.enabled, ps.health_state, ps.updated_at_unix_ms,
                        vr.allowed_role_ids_json
                 FROM yichen_server.published_services ps
                 LEFT JOIN yichen_server.visibility_rules vr
                   ON vr.workspace_id = ps.workspace_id
                  AND vr.target_kind = 'service_shortcut'
                  AND vr.target_id = ps.service_id
                 WHERE ps.workspace_id = $1 AND ps.enabled = true
                 ORDER BY ps.short_code_normalized ASC, ps.service_id ASC",
                &[&request.workspace_id],
            )
            .map_err(|_| WorkspaceServiceError::database())?;
        let mut services = Vec::new();
        for row in rows {
            let allowed_role_ids_json: Option<String> = row.get(10);
            let allowed_role_ids = allowed_role_ids_from_rule(allowed_role_ids_json.as_deref())?;
            if !context.is_owner && !role_is_allowed(&context.primary_role_id, &allowed_role_ids) {
                continue;
            }
            services.push(service_from_row(&row, allowed_role_ids)?);
        }
        let directory = WorkspaceServiceDirectory {
            schema_version: yichen_contracts::WORKSPACE_SERVICE_SCHEMA_VERSION,
            workspace_id: request.workspace_id.clone(),
            services,
        };
        directory
            .validate()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))?;
        Ok(directory)
    }

    pub fn launch_ticket(
        &self,
        request: &WorkspaceServiceLaunchRequest,
    ) -> Result<WorkspaceServiceLaunchTicket, WorkspaceServiceError> {
        request
            .validate()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::InvalidInput))?;
        validate_hex(&request.workspace_id, 32)?;
        validate_hex(&request.session_id, 32)?;
        validate_hex(&request.member_id, 32)?;
        validate_hex(&request.service_id, 32)?;

        let mut client = self.lock_client()?;
        let context = load_launch_member_context(&mut client, request)?;
        let row = client
            .query_opt(
                "SELECT ps.service_id, ps.workspace_id, ps.display_name, ps.short_code,
                        vr.allowed_role_ids_json
                 FROM yichen_server.published_services ps
                 LEFT JOIN yichen_server.visibility_rules vr
                   ON vr.workspace_id = ps.workspace_id
                  AND vr.target_kind = 'service_shortcut'
                  AND vr.target_id = ps.service_id
                 WHERE ps.workspace_id = $1 AND ps.service_id = $2 AND ps.enabled = true",
                &[&request.workspace_id, &request.service_id],
            )
            .map_err(|_| WorkspaceServiceError::database())?
            .ok_or_else(|| WorkspaceServiceError::new(WorkspaceServiceErrorKind::NotFound))?;
        let allowed_role_ids_json: Option<String> = row.get(4);
        let allowed_role_ids = allowed_role_ids_from_rule(allowed_role_ids_json.as_deref())?;
        if !context.is_owner && !role_is_allowed(&context.primary_role_id, &allowed_role_ids) {
            return Err(WorkspaceServiceError::new(
                WorkspaceServiceErrorKind::AccessDenied,
            ));
        }
        let relay_route_id = random_hex::<16>(&self.crypto)?;
        let local_entry_path = format!(
            "/workspace/{}/service/{}/route/{}/",
            request.workspace_id, request.service_id, relay_route_id
        );
        let ticket = WorkspaceServiceLaunchTicket {
            schema_version: yichen_contracts::WORKSPACE_SERVICE_SCHEMA_VERSION,
            workspace_id: row.get(1),
            service_id: row.get(0),
            display_name: row.get(2),
            short_code: row.get(3),
            relay_route_id,
            local_entry_path,
            expires_at_unix_ms: request
                .requested_at_unix_ms
                .saturating_add(WORKSPACE_SERVICE_LAUNCH_TICKET_TTL_MS),
        };
        ticket
            .validate()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))?;
        Ok(ticket)
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, WorkspaceServiceError> {
        self.client
            .lock()
            .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::Unavailable))
    }
}

struct ServiceMemberContext {
    is_owner: bool,
    primary_role_id: String,
}

fn load_member_context(
    client: &mut Client,
    request: &WorkspaceServiceDirectoryRequest,
) -> Result<ServiceMemberContext, WorkspaceServiceError> {
    let row = client
        .query_opt(
            "SELECT s.state, s.policy_generation, m.status, m.role, m.primary_role_id,
                    p.policy_generation
             FROM yichen_server.short_sessions s
             JOIN yichen_server.members m
               ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
             JOIN yichen_server.policy_state p
               ON p.workspace_id = s.workspace_id
             WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3",
            &[
                &request.workspace_id,
                &request.session_id,
                &request.member_id,
            ],
        )
        .map_err(|_| WorkspaceServiceError::database())?
        .ok_or_else(|| WorkspaceServiceError::new(WorkspaceServiceErrorKind::NotFound))?;
    let session_state: String = row.get(0);
    let session_generation = from_i64(row.get(1))?;
    let member_status: String = row.get(2);
    let member_role: String = row.get(3);
    let primary_role_id: String = row.get(4);
    let current_generation = from_i64(row.get(5))?;
    if session_state != "active" || member_status != "active" {
        return Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::AccessDenied,
        ));
    }
    if session_generation != current_generation {
        return Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::StalePolicy,
        ));
    }
    Ok(ServiceMemberContext {
        is_owner: member_role == "owner",
        primary_role_id,
    })
}

fn load_launch_member_context(
    client: &mut Client,
    request: &WorkspaceServiceLaunchRequest,
) -> Result<ServiceMemberContext, WorkspaceServiceError> {
    load_member_context(
        client,
        &WorkspaceServiceDirectoryRequest {
            workspace_id: request.workspace_id.clone(),
            session_id: request.session_id.clone(),
            member_id: request.member_id.clone(),
        },
    )
}

fn service_from_row(
    row: &postgres::Row,
    allowed_role_ids: Vec<String>,
) -> Result<WorkspaceServiceDirectoryEntry, WorkspaceServiceError> {
    let service = WorkspaceServiceDirectoryEntry {
        service_id: row.get(0),
        workspace_id: row.get(1),
        display_name: row.get(2),
        short_code: row.get(3),
        description: row.get(4),
        enabled: row.get(7),
        health_state: parse_health(row.get(8))?,
        updated_at_unix_ms: from_i64(row.get(9))?,
        allowed_role_ids,
    };
    let _ = parse_scheme(row.get(5))?;
    let _upstream_port = u16::try_from(row.get::<_, i32>(6))
        .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))?;
    service
        .validate()
        .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))?;
    Ok(service)
}

fn ensure_owner_can_manage_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    actor_person_id: &str,
    actor_device_id: &str,
) -> Result<(), WorkspaceServiceError> {
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.owners
             WHERE workspace_id = $1 AND person_id = $2 AND device_id = $3",
            &[&workspace_id, &actor_person_id, &actor_device_id],
        )
        .map_err(|_| WorkspaceServiceError::database())?;
    if exists.is_some() {
        Ok(())
    } else {
        Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::AccessDenied,
        ))
    }
}

fn ensure_policy_defaults_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    policy_generation: u64,
    now_unix_ms: u64,
) -> Result<(), WorkspaceServiceError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.policy_state (
                workspace_id, policy_generation, updated_at_unix_ms
             ) VALUES ($1, $2, $3)
             ON CONFLICT (workspace_id) DO NOTHING",
            &[
                &workspace_id,
                &to_i64(policy_generation)?,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| WorkspaceServiceError::database())?;
    Ok(())
}

fn lock_current_policy_generation(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
) -> Result<u64, WorkspaceServiceError> {
    let row = transaction
        .query_opt(
            "SELECT policy_generation
             FROM yichen_server.policy_state
             WHERE workspace_id = $1
             FOR UPDATE",
            &[&workspace_id],
        )
        .map_err(|_| WorkspaceServiceError::database())?
        .ok_or_else(|| WorkspaceServiceError::new(WorkspaceServiceErrorKind::NotFound))?;
    from_i64(row.get(0))
}

fn verify_roles_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    role_ids: &[String],
) -> Result<(), WorkspaceServiceError> {
    for role_id in role_ids {
        let exists = transaction
            .query_opt(
                "SELECT 1 FROM yichen_server.server_roles
                 WHERE workspace_id = $1 AND role_id = $2",
                &[&workspace_id, role_id],
            )
            .map_err(|_| WorkspaceServiceError::database())?;
        if exists.is_none() {
            return Err(WorkspaceServiceError::new(
                WorkspaceServiceErrorKind::InvalidInput,
            ));
        }
    }
    Ok(())
}

fn ensure_short_code_available_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    request: &WorkspaceServicePublishRequest,
) -> Result<(), WorkspaceServiceError> {
    let short_code_normalized = request.short_code.to_ascii_lowercase();
    let row = transaction
        .query_opt(
            "SELECT service_id
             FROM yichen_server.published_services
             WHERE workspace_id = $1 AND short_code_normalized = $2 AND service_id <> $3",
            &[
                &request.workspace_id,
                &short_code_normalized,
                &request.service_id,
            ],
        )
        .map_err(|_| WorkspaceServiceError::database())?;
    if row.is_some() {
        Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::StateConflict,
        ))
    } else {
        Ok(())
    }
}

fn allowed_role_ids_from_rule(value: Option<&str>) -> Result<Vec<String>, WorkspaceServiceError> {
    let Some(value) = value else {
        return Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::CorruptRecord,
        ));
    };
    serde_json::from_str(value)
        .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))
}

fn scheme_as_str(value: WorkspaceServiceScheme) -> &'static str {
    match value {
        WorkspaceServiceScheme::Http => "http",
        WorkspaceServiceScheme::Https => "https",
    }
}

fn parse_scheme(value: &str) -> Result<WorkspaceServiceScheme, WorkspaceServiceError> {
    match value {
        "http" => Ok(WorkspaceServiceScheme::Http),
        "https" => Ok(WorkspaceServiceScheme::Https),
        _ => Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::CorruptRecord,
        )),
    }
}

fn health_state_as_str(value: WorkspaceServiceHealthState) -> &'static str {
    match value {
        WorkspaceServiceHealthState::Unknown => "unknown",
        WorkspaceServiceHealthState::Available => "available",
        WorkspaceServiceHealthState::Unreachable => "unreachable",
        WorkspaceServiceHealthState::Disabled => "disabled",
        WorkspaceServiceHealthState::Degraded => "degraded",
    }
}

fn parse_health(value: &str) -> Result<WorkspaceServiceHealthState, WorkspaceServiceError> {
    match value {
        "unknown" => Ok(WorkspaceServiceHealthState::Unknown),
        "available" => Ok(WorkspaceServiceHealthState::Available),
        "unreachable" => Ok(WorkspaceServiceHealthState::Unreachable),
        "disabled" => Ok(WorkspaceServiceHealthState::Disabled),
        "degraded" => Ok(WorkspaceServiceHealthState::Degraded),
        _ => Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::CorruptRecord,
        )),
    }
}

fn validate_hex(value: &str, length: usize) -> Result<(), WorkspaceServiceError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(WorkspaceServiceError::new(
            WorkspaceServiceErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn to_i64(value: u64) -> Result<i64, WorkspaceServiceError> {
    i64::try_from(value)
        .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, WorkspaceServiceError> {
    u64::try_from(value)
        .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CorruptRecord))
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, WorkspaceServiceError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| WorkspaceServiceError::new(WorkspaceServiceErrorKind::CryptoFailed))
}

fn hex(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(ALPHABET[(byte >> 4) as usize] as char);
        output.push(ALPHABET[(byte & 0x0f) as usize] as char);
    }
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceServiceErrorKind {
    InvalidInput,
    Unavailable,
    DatabaseFailure,
    NotFound,
    AccessDenied,
    StalePolicy,
    StateConflict,
    CorruptRecord,
    CryptoFailed,
}

#[derive(Debug)]
pub struct WorkspaceServiceError {
    kind: WorkspaceServiceErrorKind,
}

impl WorkspaceServiceError {
    const fn new(kind: WorkspaceServiceErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(WorkspaceServiceErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> WorkspaceServiceErrorKind {
        self.kind
    }
}

impl fmt::Display for WorkspaceServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen workspace service error: {:?}", self.kind)
    }
}

impl Error for WorkspaceServiceError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_health_storage_names_are_stable() {
        assert_eq!(
            health_state_as_str(WorkspaceServiceHealthState::Unknown),
            "unknown"
        );
        assert_eq!(
            parse_health("disabled").expect("health"),
            WorkspaceServiceHealthState::Disabled
        );
    }

    #[test]
    fn service_targets_do_not_accept_transport_urls_as_hosts() {
        assert!(parse_scheme("tcp").is_err());
    }
}
