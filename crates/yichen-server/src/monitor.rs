use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::{Client, IsolationLevel};
use yichen_contracts::{
    SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS, ServerMemberRole, ServerMemberStatus,
    ServerRegistrationDeviceType,
};

use crate::membership::{ServerMemberDeviceRecord, ServerMemberDeviceStatus, ServerMemberRecord};
use crate::registration::{
    RegistrationAnswerRecord, RegistrationApplicationRecord, row_to_application,
};
use crate::store::{ServerOwnerRecord, ServerWorkspaceRecord, ServerWorkspaceState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMonitorDeviceRecord {
    pub device: ServerMemberDeviceRecord,
    pub last_successful_interaction_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMonitorMemberRecord {
    pub member: ServerMemberRecord,
    pub devices: Vec<ServerMonitorDeviceRecord>,
    pub last_successful_interaction_at_unix_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ServerMonitorWarningKind {
    PendingApplicationSkipped,
    MemberSkipped,
    MemberDeviceSkipped,
    OrphanMemberDeviceSkipped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMonitorWarning {
    pub kind: ServerMonitorWarningKind,
    pub skipped_records: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerMonitorSnapshot {
    pub workspace: ServerWorkspaceRecord,
    pub owner: ServerOwnerRecord,
    pub pending_applications: Vec<RegistrationApplicationRecord>,
    pub members: Vec<ServerMonitorMemberRecord>,
    pub warnings: Vec<ServerMonitorWarning>,
}

#[derive(Default)]
struct MonitorWarningCollector {
    skipped_by_kind: BTreeMap<ServerMonitorWarningKind, u32>,
}

impl MonitorWarningCollector {
    fn record(&mut self, kind: ServerMonitorWarningKind) {
        self.record_many(kind, 1);
    }

    fn record_many(&mut self, kind: ServerMonitorWarningKind, skipped_records: usize) {
        if skipped_records == 0 {
            return;
        }
        let count = u32::try_from(skipped_records).unwrap_or(u32::MAX);
        let total = self.skipped_by_kind.entry(kind).or_default();
        *total = total.saturating_add(count);
    }

    fn finish(self) -> Vec<ServerMonitorWarning> {
        self.skipped_by_kind
            .into_iter()
            .map(|(kind, skipped_records)| ServerMonitorWarning {
                kind,
                skipped_records,
            })
            .collect()
    }
}

fn row_to_pending_answer(
    row: &postgres::Row,
) -> Result<RegistrationAnswerRecord, ServerMonitorError> {
    let answer = RegistrationAnswerRecord {
        field_id: row.get(1),
        title: row.get(2),
        value: row.get(3),
    };
    validate_pending_answer(&answer)?;
    Ok(answer)
}

fn attach_pending_answers(
    applications: Vec<RegistrationApplicationRecord>,
    answer_candidates: Vec<PendingAnswerCandidate>,
    warnings: &mut MonitorWarningCollector,
) -> Vec<RegistrationApplicationRecord> {
    let known_application_ids = applications
        .iter()
        .map(|application| application.application_id.clone())
        .collect::<BTreeSet<_>>();
    let mut answers_by_application = BTreeMap::<String, Vec<RegistrationAnswerRecord>>::new();
    let mut invalid_application_ids = BTreeSet::new();

    for candidate in answer_candidates {
        if !known_application_ids.contains(&candidate.application_id) {
            continue;
        }
        match candidate.answer {
            Ok(answer) => {
                answers_by_application
                    .entry(candidate.application_id)
                    .or_default()
                    .push(answer);
            }
            Err(_) => {
                invalid_application_ids.insert(candidate.application_id);
            }
        }
    }

    for (application_id, answers) in &mut answers_by_application {
        answers.sort_by(|left, right| left.field_id.cmp(&right.field_id));
        if answers
            .windows(2)
            .any(|pair| pair[0].field_id == pair[1].field_id)
        {
            invalid_application_ids.insert(application_id.clone());
        }
    }
    warnings.record_many(
        ServerMonitorWarningKind::PendingApplicationSkipped,
        invalid_application_ids.len(),
    );

    applications
        .into_iter()
        .filter_map(|mut application| {
            if invalid_application_ids.contains(&application.application_id) {
                return None;
            }
            application.answers = answers_by_application
                .remove(&application.application_id)
                .unwrap_or_default();
            Some(application)
        })
        .collect()
}

fn assemble_monitor_members(
    member_candidates: Vec<MemberCandidate>,
    mut devices_by_member: BTreeMap<String, Vec<ServerMonitorDeviceRecord>>,
    workspace: &ServerWorkspaceRecord,
    warnings: &mut MonitorWarningCollector,
) -> Vec<ServerMonitorMemberRecord> {
    let mut members = Vec::with_capacity(member_candidates.len());
    for candidate in member_candidates {
        match candidate.member {
            Ok(member)
                if member.workspace_id == workspace.workspace_id
                    && member.server_id == workspace.server_id =>
            {
                let devices = devices_by_member
                    .remove(&member.member_id)
                    .unwrap_or_default();
                let last_successful_interaction_at_unix_ms = devices
                    .iter()
                    .filter_map(|device| device.last_successful_interaction_at_unix_ms)
                    .max();
                members.push(ServerMonitorMemberRecord {
                    member,
                    devices,
                    last_successful_interaction_at_unix_ms,
                });
            }
            Ok(_) | Err(_) => {
                warnings.record(ServerMonitorWarningKind::MemberSkipped);
                if let Some(member_id) = candidate.member_id_hint {
                    let orphan_count = devices_by_member
                        .remove(&member_id)
                        .map_or(0, |devices| devices.len());
                    warnings.record_many(
                        ServerMonitorWarningKind::OrphanMemberDeviceSkipped,
                        orphan_count,
                    );
                }
            }
        }
    }
    warnings.record_many(
        ServerMonitorWarningKind::OrphanMemberDeviceSkipped,
        devices_by_member.values().map(Vec::len).sum(),
    );
    members
}

fn validate_pending_answer(answer: &RegistrationAnswerRecord) -> Result<(), ServerMonitorError> {
    if answer.field_id.is_empty()
        || answer.field_id.len() > 64
        || !answer.field_id.is_ascii()
        || !answer
            .field_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || answer.title.is_empty()
        || answer.title.chars().count() > 80
        || answer.title.chars().any(char::is_control)
        || answer.value.chars().count() > SERVER_REGISTRATION_MAX_LONG_ANSWER_CHARS
        || answer
            .value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        ));
    }
    Ok(())
}

struct PendingAnswerCandidate {
    application_id: String,
    answer: Result<RegistrationAnswerRecord, ServerMonitorError>,
}

struct MemberCandidate {
    member_id_hint: Option<String>,
    member: Result<ServerMemberRecord, ServerMonitorError>,
}

pub struct PostgresServerMonitorStore {
    client: Mutex<Client>,
}

impl PostgresServerMonitorStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerMonitorError> {
        self.client
            .into_inner()
            .map_err(|_| ServerMonitorError::new(ServerMonitorErrorKind::Unavailable))
    }

    pub fn snapshot(
        &self,
        workspace_id: &str,
        pending_limit: u32,
    ) -> Result<ServerMonitorSnapshot, ServerMonitorError> {
        validate_hex(workspace_id, 32)?;
        if pending_limit == 0 || pending_limit > 100 {
            return Err(ServerMonitorError::new(
                ServerMonitorErrorKind::InvalidInput,
            ));
        }
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerMonitorError::new(ServerMonitorErrorKind::Unavailable))?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(|_| ServerMonitorError::database())?;

        let workspace_row = transaction
            .query_opt(
                "SELECT workspace_id, server_id, display_name, server_public_key,
                        tls_certificate_sha256, license_expires_at_unix_ms,
                        created_at_unix_ms, activated_at_unix_ms
                 FROM yichen_server.workspaces
                 WHERE workspace_id = $1 AND state = 'active'",
                &[&workspace_id],
            )
            .map_err(|_| ServerMonitorError::database())?
            .ok_or_else(|| ServerMonitorError::new(ServerMonitorErrorKind::NotFound))?;
        let workspace = ServerWorkspaceRecord {
            workspace_id: workspace_row.get(0),
            server_id: workspace_row.get(1),
            display_name: workspace_row.get(2),
            server_public_key: workspace_row.get(3),
            tls_certificate_sha256: workspace_row.get(4),
            license_expires_at_unix_ms: workspace_row
                .get::<_, Option<i64>>(5)
                .map(from_i64)
                .transpose()?,
            state: ServerWorkspaceState::Active,
            created_at_unix_ms: from_i64(workspace_row.get(6))?,
            activated_at_unix_ms: Some(from_i64(workspace_row.get(7))?),
        };
        validate_workspace(&workspace)?;

        let owner_row = transaction
            .query_opt(
                "SELECT workspace_id, person_id, identity_public_key, device_id,
                        device_public_key, bound_at_unix_ms
                 FROM yichen_server.owners
                 WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerMonitorError::database())?
            .ok_or_else(|| ServerMonitorError::new(ServerMonitorErrorKind::NotFound))?;
        let owner = ServerOwnerRecord {
            workspace_id: owner_row.get(0),
            person_id: owner_row.get(1),
            identity_public_key: owner_row.get(2),
            device_id: owner_row.get(3),
            device_public_key: owner_row.get(4),
            bound_at_unix_ms: from_i64(owner_row.get(5))?,
        };
        validate_owner(&owner)?;

        let mut warnings = MonitorWarningCollector::default();

        let pending_rows = transaction
            .query(
                "SELECT application_id, workspace_id, server_id, person_id,
                        identity_public_key, display_name, device_id, device_public_key,
                        device_name, device_type, device_license_base64, client_note, status,
                        request_fingerprint, submitted_at_unix_ms, updated_at_unix_ms,
                        expires_at_unix_ms, registration_policy_revision
                 FROM yichen_server.registration_applications
                 WHERE workspace_id = $1 AND status = 'pending_review'
                 ORDER BY submitted_at_unix_ms ASC, application_id ASC
                 LIMIT $2",
                &[&workspace_id, &i64::from(pending_limit)],
            )
            .map_err(|_| ServerMonitorError::database())?;
        let mut pending_applications = Vec::with_capacity(pending_rows.len());
        for row in &pending_rows {
            match row_to_application(row) {
                Ok(application)
                    if application.workspace_id == workspace.workspace_id
                        && application.server_id == workspace.server_id =>
                {
                    pending_applications.push(application);
                }
                Ok(_) | Err(_) => {
                    warnings.record(ServerMonitorWarningKind::PendingApplicationSkipped);
                }
            }
        }
        let answer_rows = if pending_rows.is_empty() {
            Vec::new()
        } else {
            transaction
                .query(
                    "WITH pending AS (
                         SELECT application_id
                         FROM yichen_server.registration_applications
                         WHERE workspace_id = $1 AND status = 'pending_review'
                         ORDER BY submitted_at_unix_ms ASC, application_id ASC
                         LIMIT $2
                     )
                     SELECT answers.application_id, answers.field_id,
                            answers.title_snapshot, answers.answer_text
                     FROM yichen_server.registration_application_answers answers
                     INNER JOIN pending
                       ON pending.application_id = answers.application_id
                     ORDER BY answers.application_id ASC, answers.field_id ASC",
                    &[&workspace_id, &i64::from(pending_limit)],
                )
                .map_err(|_| ServerMonitorError::database())?
        };
        let answer_candidates = answer_rows
            .iter()
            .map(|row| PendingAnswerCandidate {
                application_id: row.get(0),
                answer: row_to_pending_answer(row),
            })
            .collect();
        let pending_applications =
            attach_pending_answers(pending_applications, answer_candidates, &mut warnings);

        let member_rows = transaction
            .query(
                "SELECT member_id, workspace_id, server_id, person_id, display_name, role,
                        status, group_ids_json, policy_generation, created_at_unix_ms,
                        updated_at_unix_ms, primary_role_id
                 FROM yichen_server.members
                 WHERE workspace_id = $1
                 ORDER BY display_name ASC, member_id ASC",
                &[&workspace_id],
            )
            .map_err(|_| ServerMonitorError::database())?;
        let device_rows = transaction
            .query(
                "SELECT d.workspace_id, d.member_id, d.device_id, d.device_public_key,
                        d.device_name, d.device_type, d.status, d.added_at_unix_ms,
                        d.revoked_at_unix_ms,
                        i.last_successful_interaction_at_unix_ms
                 FROM yichen_server.member_devices d
                 LEFT JOIN yichen_server.member_device_interactions i
                   ON i.workspace_id = d.workspace_id
                  AND i.member_id = d.member_id
                  AND i.device_id = d.device_id
                 WHERE d.workspace_id = $1
                 ORDER BY d.member_id ASC, d.device_id ASC",
                &[&workspace_id],
            )
            .map_err(|_| ServerMonitorError::database())?;
        let mut devices_by_member: BTreeMap<String, Vec<ServerMonitorDeviceRecord>> =
            BTreeMap::new();
        for row in &device_rows {
            match row_to_monitor_device(row) {
                Ok(device) if device.device.workspace_id == workspace.workspace_id => {
                    devices_by_member
                        .entry(device.device.member_id.clone())
                        .or_default()
                        .push(device);
                }
                Ok(_) | Err(_) => {
                    warnings.record(ServerMonitorWarningKind::MemberDeviceSkipped);
                }
            }
        }
        let member_candidates = member_rows
            .iter()
            .map(|row| MemberCandidate {
                member_id_hint: row.try_get(0).ok(),
                member: row_to_member(row),
            })
            .collect();
        let members = assemble_monitor_members(
            member_candidates,
            devices_by_member,
            &workspace,
            &mut warnings,
        );
        transaction
            .commit()
            .map_err(|_| ServerMonitorError::database())?;
        Ok(ServerMonitorSnapshot {
            workspace,
            owner,
            pending_applications,
            members,
            warnings: warnings.finish(),
        })
    }
}

fn row_to_member(row: &postgres::Row) -> Result<ServerMemberRecord, ServerMonitorError> {
    let groups_json: String = row.get(7);
    let member = ServerMemberRecord {
        member_id: row.get(0),
        workspace_id: row.get(1),
        server_id: row.get(2),
        person_id: row.get(3),
        display_name: row.get(4),
        role: parse_role(row.get(5))?,
        primary_role_id: row.get(11),
        status: parse_member_status(row.get(6))?,
        group_ids: serde_json::from_str(&groups_json)
            .map_err(|_| ServerMonitorError::new(ServerMonitorErrorKind::CorruptRecord))?,
        policy_generation: from_i64(row.get(8))?,
        created_at_unix_ms: from_i64(row.get(9))?,
        updated_at_unix_ms: from_i64(row.get(10))?,
    };
    validate_member(&member)?;
    Ok(member)
}

fn row_to_monitor_device(
    row: &postgres::Row,
) -> Result<ServerMonitorDeviceRecord, ServerMonitorError> {
    let device = ServerMemberDeviceRecord {
        workspace_id: row.get(0),
        member_id: row.get(1),
        device_id: row.get(2),
        device_public_key: row.get(3),
        device_name: row.get(4),
        device_type: parse_device_type(row.get(5))?,
        status: parse_device_status(row.get(6))?,
        added_at_unix_ms: from_i64(row.get(7))?,
        revoked_at_unix_ms: row.get::<_, Option<i64>>(8).map(from_i64).transpose()?,
    };
    validate_device(&device)?;
    Ok(ServerMonitorDeviceRecord {
        device,
        last_successful_interaction_at_unix_ms: row
            .get::<_, Option<i64>>(9)
            .map(from_i64)
            .transpose()?,
    })
}

fn parse_role(value: &str) -> Result<ServerMemberRole, ServerMonitorError> {
    match value {
        "owner" => Ok(ServerMemberRole::Owner),
        "core_administrator" => Ok(ServerMemberRole::CoreAdministrator),
        "administrator" => Ok(ServerMemberRole::Administrator),
        "member" => Ok(ServerMemberRole::Member),
        "custom" => Ok(ServerMemberRole::Custom),
        _ => Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        )),
    }
}

fn parse_member_status(value: &str) -> Result<ServerMemberStatus, ServerMonitorError> {
    match value {
        "active" => Ok(ServerMemberStatus::Active),
        "suspended" => Ok(ServerMemberStatus::Suspended),
        "removed" => Ok(ServerMemberStatus::Removed),
        _ => Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        )),
    }
}

fn parse_device_type(value: &str) -> Result<ServerRegistrationDeviceType, ServerMonitorError> {
    match value {
        "desktop" => Ok(ServerRegistrationDeviceType::Desktop),
        "laptop" => Ok(ServerRegistrationDeviceType::Laptop),
        "phone" => Ok(ServerRegistrationDeviceType::Phone),
        "tablet" => Ok(ServerRegistrationDeviceType::Tablet),
        "server" => Ok(ServerRegistrationDeviceType::Server),
        _ => Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        )),
    }
}

fn parse_device_status(value: &str) -> Result<ServerMemberDeviceStatus, ServerMonitorError> {
    match value {
        "allowed" => Ok(ServerMemberDeviceStatus::Allowed),
        "revoked" => Ok(ServerMemberDeviceStatus::Revoked),
        _ => Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        )),
    }
}

fn validate_workspace(workspace: &ServerWorkspaceRecord) -> Result<(), ServerMonitorError> {
    validate_hex(&workspace.workspace_id, 32)?;
    validate_hex(&workspace.server_id, 32)?;
    validate_hex(&workspace.server_public_key, 64)?;
    validate_hex(&workspace.tls_certificate_sha256, 64)?;
    if workspace.state != ServerWorkspaceState::Active
        || workspace.display_name.is_empty()
        || workspace.display_name.chars().count() > 128
        || workspace.display_name.chars().any(char::is_control)
        || workspace.created_at_unix_ms == 0
        || workspace
            .license_expires_at_unix_ms
            .is_some_and(|expires_at| expires_at <= workspace.created_at_unix_ms)
        || workspace.activated_at_unix_ms.is_none()
    {
        return Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        ));
    }
    Ok(())
}

fn validate_owner(owner: &ServerOwnerRecord) -> Result<(), ServerMonitorError> {
    validate_hex(&owner.workspace_id, 32)?;
    validate_hex(&owner.person_id, 64)?;
    validate_hex(&owner.identity_public_key, 64)?;
    validate_hex(&owner.device_id, 32)?;
    validate_hex(&owner.device_public_key, 64)?;
    if owner.bound_at_unix_ms == 0 {
        return Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        ));
    }
    Ok(())
}

fn validate_member(member: &ServerMemberRecord) -> Result<(), ServerMonitorError> {
    validate_hex(&member.member_id, 32)?;
    validate_hex(&member.workspace_id, 32)?;
    validate_hex(&member.server_id, 32)?;
    validate_hex(&member.person_id, 64)?;
    if member.display_name.is_empty()
        || member.display_name.chars().count() > 128
        || member.display_name.chars().any(char::is_control)
        || member.group_ids.is_empty()
        || !member
            .group_ids
            .iter()
            .any(|group| group == &member.primary_role_id)
        || member.policy_generation == 0
        || member.created_at_unix_ms == 0
        || member.updated_at_unix_ms < member.created_at_unix_ms
    {
        return Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        ));
    }
    Ok(())
}

fn validate_device(device: &ServerMemberDeviceRecord) -> Result<(), ServerMonitorError> {
    validate_hex(&device.workspace_id, 32)?;
    validate_hex(&device.member_id, 32)?;
    validate_hex(&device.device_id, 32)?;
    validate_hex(&device.device_public_key, 64)?;
    let revocation_matches = match device.status {
        ServerMemberDeviceStatus::Allowed => device.revoked_at_unix_ms.is_none(),
        ServerMemberDeviceStatus::Revoked => device
            .revoked_at_unix_ms
            .is_some_and(|revoked_at| revoked_at >= device.added_at_unix_ms),
    };
    if device.device_name.is_empty()
        || device.device_name.chars().count() > 128
        || device.device_name.chars().any(char::is_control)
        || device.added_at_unix_ms == 0
        || !revocation_matches
    {
        return Err(ServerMonitorError::new(
            ServerMonitorErrorKind::CorruptRecord,
        ));
    }
    Ok(())
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerMonitorError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerMonitorError::new(
            ServerMonitorErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn from_i64(value: i64) -> Result<u64, ServerMonitorError> {
    u64::try_from(value).map_err(|_| ServerMonitorError::new(ServerMonitorErrorKind::CorruptRecord))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerMonitorErrorKind {
    InvalidInput,
    NotFound,
    CorruptRecord,
    DatabaseFailure,
    Unavailable,
}

pub struct ServerMonitorError {
    kind: ServerMonitorErrorKind,
}

impl ServerMonitorError {
    const fn new(kind: ServerMonitorErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerMonitorErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerMonitorErrorKind {
        self.kind
    }
}

impl fmt::Debug for ServerMonitorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerMonitorError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerMonitorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "server monitor failed ({:?})", self.kind)
    }
}

impl Error for ServerMonitorError {}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_WORKSPACE_ID: &str = "11111111111111111111111111111111";
    const TEST_SERVER_ID: &str = "22222222222222222222222222222222";

    #[test]
    fn monitor_bounds_pending_projection() {
        assert!(validate_hex("1", 32).is_err());
        assert!(validate_hex("11111111111111111111111111111111", 32).is_ok());
    }

    #[test]
    fn pending_projection_batches_three_applications_and_isolates_a_bad_answer() {
        let first_id = "33333333333333333333333333333333";
        let second_id = "44444444444444444444444444444444";
        let corrupt_id = "55555555555555555555555555555555";
        let applications = vec![
            application(first_id),
            application(second_id),
            application(corrupt_id),
        ];
        let valid_answer = |application_id: &str, field_id: &str| PendingAnswerCandidate {
            application_id: application_id.to_owned(),
            answer: Ok(RegistrationAnswerRecord {
                field_id: field_id.to_owned(),
                title: "Field".to_owned(),
                value: "Value".to_owned(),
            }),
        };
        let corrupt_answer = RegistrationAnswerRecord {
            field_id: "nickname".to_owned(),
            title: "broken\nlabel".to_owned(),
            value: "Value".to_owned(),
        };
        let answer_candidates = vec![
            valid_answer(first_id, "reason"),
            valid_answer(second_id, "nickname"),
            valid_answer(second_id, "age"),
            PendingAnswerCandidate {
                application_id: corrupt_id.to_owned(),
                answer: validate_pending_answer(&corrupt_answer).map(|()| corrupt_answer),
            },
        ];
        let mut warnings = MonitorWarningCollector::default();

        let projected = attach_pending_answers(applications, answer_candidates, &mut warnings);
        let warnings = warnings.finish();

        assert_eq!(projected.len(), 2);
        assert_eq!(projected[0].application_id, first_id);
        assert_eq!(projected[1].application_id, second_id);
        assert_eq!(projected[1].answers[0].field_id, "age");
        assert_eq!(projected[1].answers[1].field_id, "nickname");
        assert_eq!(
            warnings,
            vec![ServerMonitorWarning {
                kind: ServerMonitorWarningKind::PendingApplicationSkipped,
                skipped_records: 1,
            }]
        );
        assert!(!format!("{warnings:?}").contains(corrupt_id));
    }

    #[test]
    fn member_projection_keeps_healthy_members_when_one_record_is_corrupt() {
        let healthy_id = "66666666666666666666666666666666";
        let corrupt_id = "77777777777777777777777777777777";
        let workspace = workspace();
        let healthy = member(healthy_id);
        let mut corrupt = member(corrupt_id);
        corrupt.display_name = "broken\nname".to_owned();
        let corrupt = validate_member(&corrupt).map(|()| corrupt);
        let candidates = vec![
            MemberCandidate {
                member_id_hint: Some(healthy_id.to_owned()),
                member: Ok(healthy),
            },
            MemberCandidate {
                member_id_hint: Some(corrupt_id.to_owned()),
                member: corrupt,
            },
        ];
        let devices = BTreeMap::from([
            (
                healthy_id.to_owned(),
                vec![monitor_device(
                    healthy_id,
                    "88888888888888888888888888888888",
                )],
            ),
            (
                corrupt_id.to_owned(),
                vec![monitor_device(
                    corrupt_id,
                    "99999999999999999999999999999999",
                )],
            ),
        ]);
        let mut warnings = MonitorWarningCollector::default();

        let projected = assemble_monitor_members(candidates, devices, &workspace, &mut warnings);

        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].member.member_id, healthy_id);
        assert_eq!(projected[0].devices.len(), 1);
        assert_eq!(
            warnings.finish(),
            vec![
                ServerMonitorWarning {
                    kind: ServerMonitorWarningKind::MemberSkipped,
                    skipped_records: 1,
                },
                ServerMonitorWarning {
                    kind: ServerMonitorWarningKind::OrphanMemberDeviceSkipped,
                    skipped_records: 1,
                },
            ]
        );
    }

    fn application(application_id: &str) -> RegistrationApplicationRecord {
        RegistrationApplicationRecord {
            application_id: application_id.to_owned(),
            workspace_id: TEST_WORKSPACE_ID.to_owned(),
            server_id: TEST_SERVER_ID.to_owned(),
            person_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_owned(),
            identity_public_key: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                .to_owned(),
            display_name: "Applicant".to_owned(),
            device_id: "cccccccccccccccccccccccccccccccc".to_owned(),
            device_public_key: "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
                .to_owned(),
            device_name: "Device".to_owned(),
            device_type: ServerRegistrationDeviceType::Desktop,
            device_license_base64: "license".to_owned(),
            client_note: None,
            registration_policy_revision: Some(1),
            answers: Vec::new(),
            status: yichen_contracts::ServerRegistrationApplicationStatus::PendingReview,
            request_fingerprint: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
                .to_owned(),
            submitted_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            expires_at_unix_ms: 2,
        }
    }

    fn workspace() -> ServerWorkspaceRecord {
        ServerWorkspaceRecord {
            workspace_id: TEST_WORKSPACE_ID.to_owned(),
            server_id: TEST_SERVER_ID.to_owned(),
            display_name: "Workspace".to_owned(),
            server_public_key: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_owned(),
            tls_certificate_sha256:
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
            license_expires_at_unix_ms: None,
            state: ServerWorkspaceState::Active,
            created_at_unix_ms: 1,
            activated_at_unix_ms: Some(1),
        }
    }

    fn member(member_id: &str) -> ServerMemberRecord {
        ServerMemberRecord {
            member_id: member_id.to_owned(),
            workspace_id: TEST_WORKSPACE_ID.to_owned(),
            server_id: TEST_SERVER_ID.to_owned(),
            person_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_owned(),
            display_name: "Member".to_owned(),
            role: ServerMemberRole::Member,
            primary_role_id: "member".to_owned(),
            status: ServerMemberStatus::Active,
            group_ids: vec!["member".to_owned()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    fn monitor_device(member_id: &str, device_id: &str) -> ServerMonitorDeviceRecord {
        ServerMonitorDeviceRecord {
            device: ServerMemberDeviceRecord {
                workspace_id: TEST_WORKSPACE_ID.to_owned(),
                member_id: member_id.to_owned(),
                device_id: device_id.to_owned(),
                device_public_key:
                    "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".to_owned(),
                device_name: "Device".to_owned(),
                device_type: ServerRegistrationDeviceType::Desktop,
                status: ServerMemberDeviceStatus::Allowed,
                added_at_unix_ms: 1,
                revoked_at_unix_ms: None,
            },
            last_successful_interaction_at_unix_ms: Some(2),
        }
    }
}
