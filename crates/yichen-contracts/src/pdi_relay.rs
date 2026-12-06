//! Relay selectors are wire data, never native source or database authority.

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use crate::ContractValidationError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiHostSourceRefV1 {
    pub person_id: String,
    pub device_id: String,
    pub source_workspace_id: String,
}

impl PdiHostSourceRefV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        hex_id("person_id", &self.person_id, 64)?;
        hex_id("device_id", &self.device_id, 32)?;
        source_workspace(&self.source_workspace_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiSoftwareSourceRefV1 {
    pub person_id: String,
    pub device_id: String,
    pub source_workspace_id: String,
    pub software_id: String,
}

impl PdiSoftwareSourceRefV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        hex_id("person_id", &self.person_id, 64)?;
        hex_id("device_id", &self.device_id, 32)?;
        source_workspace(&self.source_workspace_id)?;
        if self.software_id != "beichen" {
            return Err(invalid("software_id", "must identify the Beichen source"));
        }
        Ok(())
    }
}

pub const PDI_AUTHENTICATED_CONTACT_GRACE_MS: u64 = 20 * 60 * 1_000;
pub const PDI_PERSONAL_ROSTER_MAX_ENTRIES: usize = crate::PERSONAL_TRUST_MAX_DEVICE_LICENSES * 4 + 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiConnectionKeepaliveRequestV1 {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiConnectionKeepaliveAckV1 {
    pub host_source_ref: PdiHostSourceRefV1,
    pub source_ref: PdiSoftwareSourceRefV1,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_at_unix_ms: u64,
}

impl PdiConnectionKeepaliveAckV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.host_source_ref.validate()?;
        self.source_ref.validate()?;
        if self.observed_at_unix_ms == 0 || self.host_source_ref.person_id != self.source_ref.person_id {
            return Err(invalid("keepalive", "requires a same-person authenticated observation"));
        }
        Ok(())
    }

    pub fn validate_source_binding(
        &self,
        host: &PdiHostSourceRefV1,
        source: &PdiSoftwareSourceRefV1,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if &self.host_source_ref != host || &self.source_ref != source {
            return Err(invalid("source_ref", "must match the captured Host and sending source"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PdiSourceConnectionStateV1 {
    Connected,
    Disconnected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiSourceConnectionObservationV1 {
    pub connection_state: PdiSourceConnectionStateV1,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub last_authenticated_contact_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub connected_until_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_now_unix_ms: u64,
}

impl PdiSourceConnectionObservationV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let until = self.last_authenticated_contact_at_unix_ms
            .checked_add(PDI_AUTHENTICATED_CONTACT_GRACE_MS);
        if self.last_authenticated_contact_at_unix_ms == 0
            || until != Some(self.connected_until_unix_ms)
            || self.source_now_unix_ms < self.last_authenticated_contact_at_unix_ms
            || match self.connection_state {
                PdiSourceConnectionStateV1::Connected => self.source_now_unix_ms > self.connected_until_unix_ms,
                PdiSourceConnectionStateV1::Disconnected => self.source_now_unix_ms <= self.connected_until_unix_ms,
            }
        {
            return Err(invalid("connection", "requires a fixed twenty-minute source observation"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PdiPersonalRosterAudienceV1 {
    OwnerHistory,
    CurrentProjection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PdiPersonalRosterHistoryCoverageV1 {
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PdiPersonalRosterAuthorizationV1 {
    Authorized,
    Revoked,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiPersonalRosterAiV1 {
    pub actor_id: String,
    pub display_name: String,
    pub profile_revision: String,
    pub accepting: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiPersonalRosterSourceV1 {
    pub source_ref: PdiHostSourceRefV1,
    pub device_name: Option<String>,
    pub workspace_display_name: Option<String>,
    pub is_current_host: bool,
    pub authorization: PdiPersonalRosterAuthorizationV1,
    pub connection: Option<PdiSourceConnectionObservationV1>,
    pub beichen: Option<PdiPersonalRosterAiV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiPersonalRosterRequestV1 {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiPersonalRosterV1 {
    pub version: u16,
    pub host_source_ref: PdiHostSourceRefV1,
    pub audience: PdiPersonalRosterAudienceV1,
    pub history_coverage: PdiPersonalRosterHistoryCoverageV1,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_now_unix_ms: u64,
    pub entries: Vec<PdiPersonalRosterSourceV1>,
}

impl PdiPersonalRosterV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.host_source_ref.validate()?;
        if self.version != 1 || self.source_now_unix_ms == 0
            || self.entries.len() > PDI_PERSONAL_ROSTER_MAX_ENTRIES
        {
            return Err(invalid("roster", "requires a bounded version-one source roster"));
        }
        let mut previous: Option<(&str, &str)> = None;
        for entry in &self.entries {
            entry.source_ref.validate()?;
            let key = (entry.source_ref.device_id.as_str(), entry.source_ref.source_workspace_id.as_str());
            if entry.source_ref.person_id != self.host_source_ref.person_id
                || previous.is_some_and(|previous| previous >= key)
                || entry.is_current_host != (entry.source_ref == self.host_source_ref)
                || (self.audience == PdiPersonalRosterAudienceV1::CurrentProjection
                    && entry.authorization != PdiPersonalRosterAuthorizationV1::Authorized)
                || (entry.authorization != PdiPersonalRosterAuthorizationV1::Authorized
                    && entry.connection.is_some())
            {
                return Err(invalid("entries", "requires unique exact sources within the permitted audience"));
            }
            previous = Some(key);
            for name in [&entry.device_name, &entry.workspace_display_name].into_iter().flatten() {
                roster_display_name(name)?;
            }
            if let Some(connection) = &entry.connection { connection.validate()?; }
            if let Some(ai) = &entry.beichen {
                hex_id("actor_id", &ai.actor_id, 32)?;
                roster_display_name(&ai.display_name)?;
                if ai.profile_revision.is_empty() || ai.profile_revision.len() > 256
                    || ai.profile_revision.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
                    return Err(invalid("profile_revision", "requires the original bounded profile revision"));
                }
            }
        }
        if serde_json::to_vec(self).map_or(true, |bytes| bytes.len() > 160_000) {
            return Err(invalid("roster", "exceeds the original Personal response bound"));
        }
        Ok(())
    }

    pub fn validate_source_binding(
        &self,
        host: &PdiHostSourceRefV1,
        audience: PdiPersonalRosterAudienceV1,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if &self.host_source_ref != host || self.audience != audience {
            return Err(invalid("roster", "must match the captured Host and permitted audience"));
        }
        Ok(())
    }
}

fn roster_display_name(value: &str) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.chars().count() > 128 || value.chars().any(char::is_control) {
        return Err(invalid("display_name", "requires the original bounded visible name"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PdiRelayScopeV1 {
    Personal {
        workspace_id: String,
    },
    Server {
        server_id: String,
        workspace_id: String,
    },
}

impl PdiRelayScopeV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Personal { workspace_id } => source_workspace(workspace_id),
            Self::Server {
                server_id,
                workspace_id,
            } => {
                hex_id("server_id", server_id, 32)?;
                hex_id("workspace_id", workspace_id, 32)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayScopesRequestV1 {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayScopeStatusRequestV1 {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PdiRelayScopeStateV1 { Eligible, Disabled, Absent, Unavailable }

/// Observation only: neither a scope selector nor a successful status grants access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayScopeStatusV1 {
    pub state: PdiRelayScopeStateV1,
    pub scope: Option<PdiRelayScopeV1>,
    pub code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayScopeStatusSnapshotV1 {
    pub version: u16,
    pub host_source_ref: PdiHostSourceRefV1,
    pub target_source_ref: PdiSoftwareSourceRefV1,
    pub personal: PdiRelayScopeStatusV1,
    pub server: PdiRelayScopeStatusV1,
}

impl PdiRelayScopeStatusSnapshotV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.version != 1 { return Err(invalid("version", "requires scope status version one")); }
        self.host_source_ref.validate()?;
        self.target_source_ref.validate()?;
        if self.host_source_ref.person_id != self.target_source_ref.person_id {
            return Err(invalid("target_source_ref", "requires the authenticated same-person source"));
        }
        for (personal, status) in [(true, &self.personal), (false, &self.server)] {
            if let Some(scope) = &status.scope {
                scope.validate()?;
                match scope {
                    PdiRelayScopeV1::Personal { workspace_id } if personal
                        && workspace_id == &self.host_source_ref.source_workspace_id => {},
                    PdiRelayScopeV1::Server { .. } if !personal => {},
                    _ => return Err(invalid("scope", "requires the matching verified source domain")),
                }
            }
            match status.state {
                PdiRelayScopeStateV1::Eligible | PdiRelayScopeStateV1::Disabled
                    if status.scope.is_some() && status.code.is_none() => {},
                PdiRelayScopeStateV1::Absent if !personal && status.scope.is_none() && status.code.is_none() => {},
                PdiRelayScopeStateV1::Unavailable if status.code.as_deref().is_some_and(|code| matches!(code,
                    "workspace.business_unavailable" | "workspace.source_mismatch" | "workspace.access_denied"
                    | "workspace.legacy_settlement_required")) => {},
                _ => return Err(invalid("state", "requires a bounded domain status and safe error code")),
            }
        }
        Ok(())
    }

    pub fn validate_source_binding(&self, host: &PdiHostSourceRefV1, source: &PdiSoftwareSourceRefV1)
        -> Result<(), ContractValidationError> {
        self.validate()?;
        if &self.host_source_ref != host || &self.target_source_ref != source {
            return Err(invalid("source_ref", "must match the captured Host and sending source"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayScopesV1 {
    pub version: u16,
    pub host_source_ref: PdiHostSourceRefV1,
    pub target_source_ref: PdiSoftwareSourceRefV1,
    pub scopes: Vec<PdiRelayScopeV1>,
}

impl PdiRelayScopesV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.version != 1 || self.scopes.len() > 2 {
            return Err(invalid(
                "relay_scopes",
                "requires version one and at most two scopes",
            ));
        }
        self.host_source_ref.validate()?;
        self.target_source_ref.validate()?;
        let mut personal = false;
        let mut server = false;
        for (index, scope) in self.scopes.iter().enumerate() {
            scope.validate()?;
            match scope {
                PdiRelayScopeV1::Personal { workspace_id } => {
                    if personal
                        || index != 0
                        || workspace_id != &self.host_source_ref.source_workspace_id
                    {
                        return Err(invalid(
                            "scopes",
                            "requires one first Personal scope in the Host wire namespace",
                        ));
                    }
                    personal = true;
                }
                PdiRelayScopeV1::Server { .. } => {
                    if server {
                        return Err(invalid(
                            "scopes",
                            "allows at most one local Server selector",
                        ));
                    }
                    server = true;
                }
            }
        }
        Ok(())
    }

    /// Compares data with caller-supplied expectations; authenticates neither.
    /// Native callers must independently capture and reauthorize both sources.
    pub fn validate_source_binding(
        &self,
        host: &PdiHostSourceRefV1,
        target: &PdiSoftwareSourceRefV1,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if &self.host_source_ref != host || &self.target_source_ref != target {
            return Err(invalid(
                "source_ref",
                "must match the captured Host and receiving source",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiDeliveryRefV1 {
    pub scope: PdiRelayScopeV1,
    pub recipient_actor_ref: String,
    pub target_source_ref: PdiSoftwareSourceRefV1,
    pub event_id: String,
    pub event_sha256: String,
    pub origin_sha256: String,
}

impl PdiDeliveryRefV1 {
    /// Checks shape only. Issued-row lookup and digest comparison stay native.
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        self.target_source_ref.validate()?;
        hex_id("recipient_actor_ref", &self.recipient_actor_ref, 32)?;
        hex_id("event_id", &self.event_id, 32)?;
        hex_id("event_sha256", &self.event_sha256, 64)?;
        hex_id("origin_sha256", &self.origin_sha256, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayCursorV1 {
    pub version: u16,
    pub scope: PdiRelayScopeV1,
    pub after_sequence: String,
}

impl PdiRelayCursorV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        let sequence = self.after_sequence.as_bytes();
        if self.version != 1
            || sequence.is_empty()
            || (sequence.len() > 1 && sequence[0] == b'0')
            || !sequence.iter().all(u8::is_ascii_digit)
        {
            return Err(invalid(
                "cursor",
                "requires version one and canonical nonnegative decimal",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayPullV3 {
    pub scope: PdiRelayScopeV1,
    #[serde(deserialize_with = "required_nullable_cursor")]
    pub cursor: Option<PdiRelayCursorV1>,
    pub limit: u16,
}

impl PdiRelayPullV3 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.scope.validate()?;
        if !(1..=40).contains(&self.limit) {
            return Err(invalid("limit", "must be between one and forty"));
        }
        if let Some(cursor) = &self.cursor {
            cursor.validate()?;
            if cursor.scope != self.scope {
                return Err(invalid(
                    "cursor.scope",
                    "must match the requested relay scope",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiNativePrincipalBindingV1 {
    pub person_id: String,
    pub device_id: String,
    pub source_workspace_id: String,
    pub native_principal_id: String,
}

impl PdiNativePrincipalBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        hex_id("person_id", &self.person_id, 64)?;
        hex_id("device_id", &self.device_id, 32)?;
        source_workspace(&self.source_workspace_id)?;
        hex_id("native_principal_id", &self.native_principal_id, 64)?;
        let mut hash = Sha256::new();
        hash.update(b"yichen.native-device-principal.v1\0");
        hash.update(self.person_id.as_bytes());
        hash.update(b"\0");
        hash.update(self.device_id.as_bytes());
        if self.native_principal_id != format!("{:x}", hash.finalize()) {
            return Err(invalid(
                "native_principal_id",
                "must match the original native principal formula",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PdiOriginV1 {
    Personal {
        version: u16,
        workspace_id: String,
        actor_ref: String,
        #[serde(deserialize_with = "required_nullable_native")]
        native_author: Option<PdiNativePrincipalBindingV1>,
        #[serde(deserialize_with = "required_nullable_software")]
        source_ref: Option<PdiSoftwareSourceRefV1>,
    },
    Server {
        version: u16,
        server_id: String,
        workspace_id: String,
        actor_ref: String,
        #[serde(deserialize_with = "required_nullable_native")]
        verified_native_owner: Option<PdiNativePrincipalBindingV1>,
        #[serde(deserialize_with = "required_nullable_software")]
        source_ref: Option<PdiSoftwareSourceRefV1>,
    },
}

impl PdiOriginV1 {
    pub fn scope(&self) -> PdiRelayScopeV1 {
        match self {
            Self::Personal { workspace_id, .. } => PdiRelayScopeV1::Personal {
                workspace_id: workspace_id.clone(),
            },
            Self::Server {
                server_id,
                workspace_id,
                ..
            } => PdiRelayScopeV1::Server {
                server_id: server_id.clone(),
                workspace_id: workspace_id.clone(),
            },
        }
    }

    pub fn actor_ref(&self) -> &str {
        match self {
            Self::Personal { actor_ref, .. } | Self::Server { actor_ref, .. } => actor_ref,
        }
    }

    pub fn validate_actor(
        &self,
        kind: PdiRelayActorKind,
        account: &str,
    ) -> Result<(), ContractValidationError> {
        self.scope().validate()?;
        hex_id("actor_ref", self.actor_ref(), 32)?;
        let (version, native, software, personal) = match self {
            Self::Personal {
                version,
                native_author,
                source_ref,
                ..
            } => (*version, native_author, source_ref, true),
            Self::Server {
                version,
                verified_native_owner,
                source_ref,
                ..
            } => (*version, verified_native_owner, source_ref, false),
        };
        if version != 1 {
            return Err(invalid("origin.version", "must be one"));
        }
        match kind {
            PdiRelayActorKind::User => {
                if software.is_some() {
                    return Err(invalid(
                        "source_ref",
                        "a Human cannot claim a software source",
                    ));
                }
                match native {
                    Some(proof) => {
                        proof.validate()?;
                        if account != proof.person_id {
                            return Err(invalid(
                                "account_id",
                                "must equal the proved formal person",
                            ));
                        }
                    }
                    None if !personal && account == self.actor_ref() => {}
                    None => {
                        return Err(invalid(
                            "native_author",
                            "a Personal Human requires its original native proof",
                        ));
                    }
                }
            }
            PdiRelayActorKind::Bot => {
                if native.is_some() || account != self.actor_ref() {
                    return Err(invalid(
                        "account_id",
                        "a BOT retains its scoped actor and never a Human proof",
                    ));
                }
                software
                    .as_ref()
                    .ok_or_else(|| {
                        invalid(
                            "source_ref",
                            "a BOT requires its authenticated software source",
                        )
                    })?
                    .validate()?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PdiRelayActorKind {
    User,
    Bot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayEventActorV3 {
    pub kind: PdiRelayActorKind,
    pub account_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayEventConversationV3 {
    pub id: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiRelayEventV3 {
    pub event_id: String,
    pub actor: PdiRelayEventActorV3,
    pub conversation: PdiRelayEventConversationV3,
    pub text: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub timestamp_ms: u64,
    pub origin: PdiOriginV1,
}

impl PdiRelayEventV3 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        hex_id("event_id", &self.event_id, 32)?;
        hex_id("conversation.id", &self.conversation.id, 32)?;
        if !matches!(self.conversation.kind.as_str(), "direct" | "group")
            || self.actor.display_name.trim().is_empty()
            || self.actor.display_name.chars().count() > 128
            || self.actor.display_name.chars().any(char::is_control)
            || self.text.trim().is_empty()
            || self.text.len() > 16000
            || self.text.encode_utf16().count() > 4000
            || self.timestamp_ms == 0
            || self.timestamp_ms > i64::MAX as u64
        {
            return Err(invalid(
                "event",
                "requires the original bounded message and actor fields",
            ));
        }
        self.origin
            .validate_actor(self.actor.kind, &self.actor.account_id)
    }
}

/// Original sorted, compact UTF-8 JSON digest. This checks data, not authority.
pub fn pdi_relay_canonical_sha256(
    value: &impl Serialize,
) -> Result<String, ContractValidationError> {
    fn sorted(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(values) => serde_json::Value::Object(
                values
                    .into_iter()
                    .map(|(key, value)| (key, sorted(value)))
                    .collect::<std::collections::BTreeMap<_, _>>()
                    .into_iter()
                    .collect(),
            ),
            serde_json::Value::Array(values) => {
                serde_json::Value::Array(values.into_iter().map(sorted).collect())
            }
            value => value,
        }
    }
    let value = serde_json::to_value(value)
        .map_err(|_| invalid("json", "must serialize as finite JSON"))?;
    let bytes = serde_json::to_vec(&sorted(value))
        .map_err(|_| invalid("json", "must serialize as finite JSON"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiIssuedEventSourceV3 {
    pub event: PdiRelayEventV3,
    pub delivery: PdiDeliveryRefV1,
    pub directory_revision: String,
}

impl PdiIssuedEventSourceV3 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.event.validate()?;
        self.delivery.validate()?;
        if self.delivery.scope != self.event.origin.scope()
            || self.delivery.event_id != self.event.event_id
            || self.delivery.event_sha256 != pdi_relay_canonical_sha256(&self.event)?
            || self.delivery.origin_sha256 != pdi_relay_canonical_sha256(&self.event.origin)?
            || self.directory_revision.is_empty()
            || self.directory_revision.len() > 256
            || self
                .directory_revision
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(invalid(
                "issued",
                "must retain the exact event, origin and directory snapshot",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdiRelayEventsV3 {
    pub events: Vec<PdiIssuedEventSourceV3>,
    #[serde(deserialize_with = "required_nullable_cursor")]
    pub next_cursor: Option<PdiRelayCursorV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdiRelayEventSourceRequestV3 {
    pub delivery: PdiDeliveryRefV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdiRelayAckV3 {
    pub deliveries: Vec<PdiDeliveryRefV1>,
}

impl PdiRelayAckV3 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.deliveries.is_empty() || self.deliveries.len() > 40 {
            return Err(invalid(
                "deliveries",
                "requires one to forty exact deliveries",
            ));
        }
        for (index, delivery) in self.deliveries.iter().enumerate() {
            delivery.validate()?;
            if self.deliveries[..index].contains(delivery) {
                return Err(invalid(
                    "deliveries",
                    "must not contain duplicate deliveries",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdiRelayAcknowledgedV3 {
    pub acknowledged_deliveries: Vec<PdiDeliveryRefV1>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdiRelayAiPublishV3 {
    pub publication_id: String,
    pub event_id: String,
    pub conversation_id: String,
    pub output: serde_json::Value,
    pub output_sha256: String,
    pub delivery: PdiDeliveryRefV1,
}

impl PdiRelayAiPublishV3 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.delivery.validate()?;
        hex_id("conversation_id", &self.conversation_id, 32)?;
        hex_id("output_sha256", &self.output_sha256, 64)?;
        if self.publication_id.is_empty()
            || self.publication_id.len() > 256
            || self.publication_id.chars().any(char::is_control)
            || self.event_id != self.delivery.event_id
            || pdi_relay_canonical_sha256(&self.output)? != self.output_sha256
        {
            return Err(invalid(
                "publication",
                "must retain the exact delivery and public output bytes",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdiRelayAiReceiptRequestV3 {
    pub publication_id: String,
    pub delivery: PdiDeliveryRefV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PdiRelayAiReceiptV3 {
    Published {
        publication_id: String,
        receipt_id: String,
        source_workspace_id: String,
        source_device_id: String,
        event_id: String,
        conversation_id: String,
        output_sha256: String,
        delivery: PdiDeliveryRefV1,
    },
    NotFound {
        publication_id: String,
        delivery: PdiDeliveryRefV1,
    },
}

fn required_nullable_native<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PdiNativePrincipalBindingV1>, D::Error> {
    Option::<PdiNativePrincipalBindingV1>::deserialize(deserializer)
}

fn required_nullable_software<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PdiSoftwareSourceRefV1>, D::Error> {
    Option::<PdiSoftwareSourceRefV1>::deserialize(deserializer)
}

fn required_nullable_cursor<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PdiRelayCursorV1>, D::Error> {
    Option::<PdiRelayCursorV1>::deserialize(deserializer)
}

fn source_workspace(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 512
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(invalid(
            "source_workspace_id",
            "requires one to 512 UTF-8 bytes without whitespace or controls",
        ));
    }
    Ok(())
}

fn hex_id(field: &'static str, value: &str, len: usize) -> Result<(), ContractValidationError> {
    if value.len() != len
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(field, "must be canonical lower hex"));
    }
    Ok(())
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn catalog() -> PdiRelayScopesV1 {
        let fixture: Value = serde_json::from_str(include_str!(
            "fixtures/pdi/scopes-v1.json"
        ))
        .unwrap();
        serde_json::from_value(fixture["response"].clone()).unwrap()
    }

    fn contact_fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/pdi/keepalive-v1.json")).unwrap()
    }

    #[test]
    fn pdi_relay_keepalive_exact_sources_and_original_serializer_match_frozen_fixture() {
        let fixture = contact_fixture();
        let ack: PdiConnectionKeepaliveAckV1 = serde_json::from_value(fixture["ack"].clone()).unwrap();
        ack.validate_source_binding(&ack.host_source_ref,&ack.source_ref).unwrap();
        assert_eq!(serde_json::to_value(&ack).unwrap(),fixture["ack"]);
        assert!(serde_json::from_value::<PdiConnectionKeepaliveRequestV1>(json!({})).is_ok());
        assert!(serde_json::from_value::<PdiConnectionKeepaliveRequestV1>(json!({"source_ref":ack.source_ref})).is_err());
        for pointer in ["","/host_source_ref","/source_ref"] {
            let mut invalid = fixture["ack"].clone();
            invalid.pointer_mut(pointer).unwrap().as_object_mut().unwrap().insert("member_id".into(),json!("f".repeat(32)));
            assert!(serde_json::from_value::<PdiConnectionKeepaliveAckV1>(invalid).is_err());
        }
        let mut wrong = ack.source_ref.clone();
        wrong.source_workspace_id = "different-source".into();
        assert!(ack.validate_source_binding(&ack.host_source_ref,&wrong).is_err());
        let mut wrong = ack.host_source_ref.clone();
        wrong.device_id = "f".repeat(32);
        assert!(ack.validate_source_binding(&wrong,&ack.source_ref).is_err());
    }

    #[test]
    fn pdi_relay_authenticated_contact_preserves_expired_evidence_and_exact_boundary() {
        let fixture=contact_fixture();
        for key in ["connection_at_deadline","connection_after_deadline"] {
            let connection:PdiSourceConnectionObservationV1=serde_json::from_value(fixture[key].clone()).unwrap();
            connection.validate().unwrap();
            assert_eq!(serde_json::to_value(&connection).unwrap(),fixture[key]);
            let mut wrong=connection.clone();
            wrong.connected_until_unix_ms+=1;
            assert!(wrong.validate().is_err());
            let mut wrong=connection;
            wrong.connection_state=match wrong.connection_state {
                PdiSourceConnectionStateV1::Connected=>PdiSourceConnectionStateV1::Disconnected,
                PdiSourceConnectionStateV1::Disconnected=>PdiSourceConnectionStateV1::Connected,
            };
            assert!(wrong.validate().is_err());
        }
        assert!(fixture["directory_contact_without_observation"].get("source_connection").unwrap().is_null());
    }

    #[test]
    fn pdi_relay_roster_binds_exact_sources_and_keeps_owner_history_private() {
        let fixture=contact_fixture();
        let ack:PdiConnectionKeepaliveAckV1=serde_json::from_value(fixture["ack"].clone()).unwrap();
        let mut roster=PdiPersonalRosterV1 {version:1,host_source_ref:ack.host_source_ref.clone(),
            audience:PdiPersonalRosterAudienceV1::OwnerHistory,history_coverage:PdiPersonalRosterHistoryCoverageV1::Unknown,
            source_now_unix_ms:1000,entries:vec![PdiPersonalRosterSourceV1 {
                source_ref:ack.host_source_ref.clone(),device_name:Some("Host".into()),workspace_display_name:None,
                is_current_host:true,authorization:PdiPersonalRosterAuthorizationV1::Authorized,connection:None,beichen:None,
            },PdiPersonalRosterSourceV1 {
                source_ref:PdiHostSourceRefV1 {person_id:ack.source_ref.person_id.clone(),device_id:ack.source_ref.device_id.clone(),
                    source_workspace_id:ack.source_ref.source_workspace_id.clone()},device_name:Some("Phone".into()),
                workspace_display_name:None,is_current_host:false,authorization:PdiPersonalRosterAuthorizationV1::Revoked,
                connection:None,beichen:None,
            }]};
        roster.validate_source_binding(&ack.host_source_ref,PdiPersonalRosterAudienceV1::OwnerHistory).unwrap();
        roster.audience=PdiPersonalRosterAudienceV1::CurrentProjection;
        assert!(roster.validate().is_err());
        roster.entries[1].authorization=PdiPersonalRosterAuthorizationV1::Authorized;
        roster.entries[1].connection=Some(serde_json::from_value(fixture["connection_after_deadline"].clone()).unwrap());
        roster.entries[1].beichen=Some(PdiPersonalRosterAiV1 {actor_id:"d".repeat(32),display_name:"Remote Beichen".into(),
            profile_revision:"profile-1".into(),accepting:false});
        roster.validate().unwrap();
        let mut duplicated=roster.clone();
        duplicated.entries.push(duplicated.entries[1].clone());
        assert!(duplicated.validate().is_err());
        let mut reordered=roster.clone();
        reordered.entries.reverse();
        assert!(reordered.validate().is_err());
        let mut private=serde_json::to_value(&roster).unwrap();
        private["entries"][0]["admin_note"]=json!("must not cross the wire");
        assert!(serde_json::from_value::<PdiPersonalRosterV1>(private).is_err());
        let mut wrong=roster;
        wrong.entries[1].source_ref.person_id="f".repeat(64);
        assert!(wrong.validate().is_err());
    }

    #[test]
    fn pdi_relay_discovery_matches_shared_fixture_and_native_source_expectations() {
        let snapshot = catalog();
        snapshot
            .validate_source_binding(&snapshot.host_source_ref, &snapshot.target_source_ref)
            .unwrap();
        let mut host = snapshot.host_source_ref.clone();
        host.device_id = "f".repeat(32);
        assert!(
            snapshot
                .validate_source_binding(&host, &snapshot.target_source_ref)
                .is_err()
        );
        let mut target = snapshot.target_source_ref.clone();
        target.source_workspace_id = "another-source".into();
        assert!(
            snapshot
                .validate_source_binding(&snapshot.host_source_ref, &target)
                .is_err()
        );
        for scopes in [
            vec![],
            vec![snapshot.scopes[0].clone()],
            vec![snapshot.scopes[1].clone()],
        ] {
            PdiRelayScopesV1 {
                scopes,
                ..snapshot.clone()
            }
            .validate()
            .unwrap();
        }
    }

    #[test]
    fn pdi_relay_discovery_rejects_duplicates_order_and_private_scope_substitution() {
        let snapshot = catalog();
        for scopes in [
            snapshot.scopes.iter().rev().cloned().collect(),
            vec![snapshot.scopes[0].clone(); 2],
            vec![snapshot.scopes[1].clone(); 2],
            vec![snapshot.scopes[0].clone(); 3],
            vec![PdiRelayScopeV1::Personal {
                workspace_id: "d".repeat(32),
            }],
        ] {
            assert!(
                PdiRelayScopesV1 {
                    scopes,
                    ..snapshot.clone()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            PdiRelayScopesV1 {
                version: 2,
                ..snapshot
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn pdi_relay_wire_objects_reject_unknown_fields_recursively() {
        let value = serde_json::to_value(catalog()).unwrap();
        for pointer in [
            "",
            "/host_source_ref",
            "/target_source_ref",
            "/scopes/0",
            "/scopes/1",
        ] {
            let mut changed = value.clone();
            changed
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("owner".into(), json!(true));
            assert!(
                serde_json::from_value::<PdiRelayScopesV1>(changed).is_err(),
                "{pointer}"
            );
        }
        serde_json::from_value::<PdiRelayScopesRequestV1>(json!({})).unwrap();
        assert!(
            serde_json::from_value::<PdiRelayScopesRequestV1>(json!({"scope":value["scopes"][0]}))
                .is_err()
        );
    }

    #[test]
    fn pdi_relay_source_bounds_do_not_globally_narrow_to_workspace_hex() {
        let mut source = catalog().target_source_ref;
        source.source_workspace_id = "x".repeat(512);
        source.validate().unwrap();
        source.source_workspace_id.push('x');
        assert!(source.validate().is_err());
        source.source_workspace_id = "\u{661f}\u{8bc6}.source".into();
        source.validate().unwrap();
        for value in ["", "with space", "with\ncontrol"] {
            source.source_workspace_id = value.into();
            assert!(source.validate().is_err());
        }
        source.source_workspace_id = "valid".into();
        source.software_id = "SOFTWARE/beichen".into();
        assert!(source.validate().is_err());
        assert!(
            PdiRelayScopeV1::Server {
                server_id: "not-server".into(),
                workspace_id: "a".repeat(32)
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn pdi_relay_cursor_and_page_stay_on_one_scope_with_required_null() {
        let snapshot = catalog();
        let mut pull = PdiRelayPullV3 {
            scope: snapshot.scopes[0].clone(),
            cursor: None,
            limit: 40,
        };
        pull.validate().unwrap();
        let mut value = serde_json::to_value(&pull).unwrap();
        assert!(value["cursor"].is_null());
        serde_json::from_value::<PdiRelayPullV3>(value.clone()).unwrap();
        value.as_object_mut().unwrap().remove("cursor");
        assert!(serde_json::from_value::<PdiRelayPullV3>(value).is_err());
        for sequence in ["0", "1", "18446744073709551616"] {
            pull.cursor = Some(PdiRelayCursorV1 {
                version: 1,
                scope: pull.scope.clone(),
                after_sequence: sequence.into(),
            });
            pull.validate().unwrap();
        }
        for sequence in ["", "00", "01", "-1", "+1", " 1", "1.0"] {
            pull.cursor.as_mut().unwrap().after_sequence = sequence.into();
            assert!(pull.validate().is_err());
        }
        pull.cursor = Some(PdiRelayCursorV1 {
            version: 1,
            scope: snapshot.scopes[1].clone(),
            after_sequence: "0".into(),
        });
        assert!(pull.validate().is_err());
        pull.cursor = None;
        for limit in [0, 41] {
            pull.limit = limit;
            assert!(pull.validate().is_err());
        }
    }

    #[test]
    fn pdi_relay_delivery_is_strict_data_not_a_legacy_compatible_grant() {
        let source: Value = serde_json::from_str(include_str!(
            "fixtures/pdi/route-v2.json"
        ))
        .unwrap();
        let value = source["cases"][0]["message"]["delivery"].clone();
        let delivery: PdiDeliveryRefV1 = serde_json::from_value(value.clone()).unwrap();
        delivery.validate().unwrap();
        for field in [
            "scope",
            "target_source_ref",
            "recipient_actor_ref",
            "event_id",
            "event_sha256",
            "origin_sha256",
        ] {
            let mut missing = value.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<PdiDeliveryRefV1>(missing).is_err());
        }
        let mut bad = delivery.clone();
        bad.event_sha256 = "A".repeat(64);
        assert!(bad.validate().is_err());
        // A syntactically valid changed ref still needs the native issued row.
        bad.event_sha256 = "0".repeat(64);
        bad.validate().unwrap();
        assert_ne!(bad, delivery);
    }

    fn issued_fixture(index: usize) -> (PdiIssuedEventSourceV3, Value) {
        let fixture: Value = serde_json::from_str(include_str!(
            "fixtures/pdi/route-v2.json"
        ))
        .unwrap();
        let case = fixture["cases"][index].clone();
        let issued=serde_json::from_value(json!({"event":case["event"],"delivery":case["message"]["delivery"],"directory_revision":"7"})).unwrap();
        (issued, case)
    }

    #[test]
    fn pdi_relay_v3_original_shared_serializer_hashes_and_person_accounts_are_exact() {
        for index in 0..2 {
            let (issued, case) = issued_fixture(index);
            issued.validate().unwrap();
            assert_eq!(
                pdi_relay_canonical_sha256(&issued.event).unwrap(),
                issued.delivery.event_sha256
            );
            assert_eq!(
                pdi_relay_canonical_sha256(&issued.event.origin).unwrap(),
                issued.delivery.origin_sha256
            );
            let canonical_event: Value =
                serde_json::from_str(case["event_canonical_utf8"].as_str().unwrap()).unwrap();
            assert_eq!(
                serde_json::to_value(&issued.event).unwrap(),
                canonical_event
            );
            let mut changed = issued.clone();
            changed.event.text.push('x');
            assert!(changed.validate().is_err());
            let mut changed = issued.clone();
            changed.delivery.scope = PdiRelayScopeV1::Personal {
                workspace_id: "private-db-scope".into(),
            };
            assert!(changed.validate().is_err());
        }
    }

    #[test]
    fn pdi_relay_v3_origin_is_recursive_strict_and_requires_explicit_nullable_fields() {
        let (issued, _) = issued_fixture(1);
        let value = serde_json::to_value(issued).unwrap();
        for path in [
            "",
            "/event",
            "/event/actor",
            "/event/conversation",
            "/event/origin",
            "/event/origin/verified_native_owner",
            "/delivery",
            "/delivery/scope",
            "/delivery/target_source_ref",
        ] {
            let mut changed = value.clone();
            changed
                .pointer_mut(path)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("owner".into(), json!(true));
            assert!(
                serde_json::from_value::<PdiIssuedEventSourceV3>(changed).is_err(),
                "{path}"
            );
        }
        for field in ["verified_native_owner", "source_ref"] {
            let mut changed = value.clone();
            changed["event"]["origin"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(serde_json::from_value::<PdiIssuedEventSourceV3>(changed).is_err());
        }
        let mut changed = value.clone();
        changed["event"]["origin"]["version"] = json!(true);
        assert!(serde_json::from_value::<PdiIssuedEventSourceV3>(changed).is_err());
        let mut changed: PdiIssuedEventSourceV3 = serde_json::from_value(value).unwrap();
        if let PdiOriginV1::Server {
            verified_native_owner: Some(proof),
            ..
        } = &mut changed.event.origin
        {
            proof.native_principal_id = "0".repeat(64);
        }
        assert!(changed.event.validate().is_err());
    }

    #[test]
    fn pdi_relay_v3_personal_third_device_is_proved_not_host_or_bot_identity() {
        let (mut issued, _) = issued_fixture(1);
        let proof = match issued.event.origin.clone() {
            PdiOriginV1::Server {
                verified_native_owner: Some(proof),
                ..
            } => proof,
            _ => panic!(),
        };
        let mut event = issued.event;
        event.actor.account_id = proof.person_id.clone();
        event.origin = PdiOriginV1::Personal {
            version: 1,
            workspace_id: "carrying-host-wire".into(),
            actor_ref: "a".repeat(32),
            native_author: Some(proof.clone()),
            source_ref: None,
        };
        event.validate().unwrap();
        event.actor.account_id = proof.native_principal_id.clone();
        assert!(event.validate().is_err());
        event.actor.account_id = proof.person_id.clone();
        event.actor.kind = PdiRelayActorKind::Bot;
        assert!(event.validate().is_err());
        event.actor.account_id = "a".repeat(32);
        event.origin = PdiOriginV1::Personal {
            version: 1,
            workspace_id: "carrying-host-wire".into(),
            actor_ref: "a".repeat(32),
            native_author: None,
            source_ref: Some(PdiSoftwareSourceRefV1 {
                person_id: proof.person_id,
                device_id: proof.device_id,
                source_workspace_id: proof.source_workspace_id,
                software_id: "beichen".into(),
            }),
        };
        event.validate().unwrap();
        event.text = "\u{1f600}".repeat(2000);
        event.validate().unwrap();
        event.text.push('\u{1f600}');
        assert!(event.validate().is_err());
        issued.delivery.target_source_ref.software_id = "beichen:self".into();
        assert!(issued.delivery.validate().is_err());
    }

    #[test]
    fn pdi_relay_v3_ack_publish_and_receipt_never_accept_legacy_or_duplicate_refs() {
        let (issued, _) = issued_fixture(0);
        let ack = PdiRelayAckV3 {
            deliveries: vec![issued.delivery.clone()],
        };
        ack.validate().unwrap();
        assert!(
            PdiRelayAckV3 {
                deliveries: vec![issued.delivery.clone(); 2]
            }
            .validate()
            .is_err()
        );
        assert!(
            serde_json::from_value::<PdiRelayAckV3>(json!({"event_ids":[issued.event.event_id]}))
                .is_err()
        );
        let mut publication = PdiRelayAiPublishV3 {
            publication_id: "publication-v3".into(),
            event_id: issued.event.event_id.clone(),
            conversation_id: issued.event.conversation.id,
            output: json!({}),
            output_sha256: pdi_relay_canonical_sha256(&json!({})).unwrap(),
            delivery: issued.delivery,
        };
        publication.validate().unwrap();
        let mut old = serde_json::to_value(&publication).unwrap();
        old.as_object_mut().unwrap().remove("delivery");
        assert!(serde_json::from_value::<PdiRelayAiPublishV3>(old).is_err());
        publication.event_id = "f".repeat(32);
        assert!(publication.validate().is_err());
        assert!(
            serde_json::from_value::<PdiRelayAiReceiptV3>(
                json!({"status":"not_found","publication_id":"publication-v3"})
            )
            .is_err()
        );
    }
    #[test]
    fn pdi_scope_status_distinguishes_fault_disabled_and_absent_without_changing_catalog_v1() {
        let catalog=catalog();
        let mut snapshot=PdiRelayScopeStatusSnapshotV1 {version:1,host_source_ref:catalog.host_source_ref,
            target_source_ref:catalog.target_source_ref,
            personal:PdiRelayScopeStatusV1 {state:PdiRelayScopeStateV1::Eligible,scope:Some(catalog.scopes[0].clone()),code:None},
            server:PdiRelayScopeStatusV1 {state:PdiRelayScopeStateV1::Unavailable,scope:None,code:Some("workspace.business_unavailable".into())}};
        snapshot.validate_source_binding(&snapshot.host_source_ref,&snapshot.target_source_ref).unwrap();
        let wire=serde_json::to_value(&snapshot).unwrap();
        assert_eq!(wire["server"]["state"],"unavailable");
        assert!(wire["server"]["scope"].is_null());
        assert_eq!(serde_json::from_value::<PdiRelayScopeStatusSnapshotV1>(wire.clone()).unwrap(),snapshot);
        let mut unsafe_code=snapshot.clone();unsafe_code.server.code=Some("database password diagnostic".into());
        assert!(unsafe_code.validate().is_err());
        let mut wrong=snapshot.target_source_ref.clone();wrong.source_workspace_id="replaced".into();
        assert!(snapshot.validate_source_binding(&snapshot.host_source_ref,&wrong).is_err());
        snapshot.server=PdiRelayScopeStatusV1 {state:PdiRelayScopeStateV1::Absent,scope:None,code:None};
        snapshot.validate().unwrap();
        snapshot.server=PdiRelayScopeStatusV1 {state:PdiRelayScopeStateV1::Disabled,scope:Some(PdiRelayScopeV1::Server {
            server_id:"a".repeat(32),workspace_id:"b".repeat(32)}),code:None};
        snapshot.validate().unwrap();
        snapshot.personal.state=PdiRelayScopeStateV1::Absent;
        assert!(snapshot.validate().is_err());
        let mut unknown=wire;unknown["server"]["management"]=serde_json::json!(true);
        assert!(serde_json::from_value::<PdiRelayScopeStatusSnapshotV1>(unknown).is_err());
        serde_json::from_value::<PdiRelayScopeStatusRequestV1>(serde_json::json!({})).unwrap();
        assert!(serde_json::from_value::<PdiRelayScopeStatusRequestV1>(serde_json::json!({"accepting":true})).is_err());
        assert!(serde_json::from_value::<PdiRelayScopesRequestV1>(serde_json::json!({"status":true})).is_err());
    }
}
