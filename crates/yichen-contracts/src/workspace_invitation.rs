use serde::{Deserialize, Serialize};
use std::fmt;

use crate::validation::validate_identifier;
use crate::{ContractValidationError, SERVER_LICENSE_MAX_CERTIFICATE_BASE64_BYTES, ServerLicense};

pub const WORKSPACE_INVITATION_SCHEMA_VERSION: u16 = 1;
pub const TRUSTED_DEVICE_INVITATION_SCHEMA_VERSION: u16 = 1;
pub const PERSONAL_DEVICE_LINK_INVITATION_SCHEMA_VERSION: u16 = 2;
pub const WORKSPACE_INVITATION_CODE_PREFIX: &str = "yichen1.";
pub const WORKSPACE_INVITATION_MAX_CODE_CHARS: usize = 512 * 1024;
pub const TRUSTED_DEVICE_INVITATION_MAX_ADDRESSES: usize = 8;
pub const TRUSTED_DEVICE_INVITATION_MAX_DEVICE_LICENSE_BASE64_BYTES: usize = 96 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PersonalDeviceLinkPurpose {
    SameHumanPersonalDevice,
}

/// A one-time capability secret. It is serializable only because the invitation code is its
/// transport; `Debug` is deliberately redacted so diagnostics cannot disclose it accidentally.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(transparent)]
pub struct PersonalDeviceLinkSecret(String);

impl PersonalDeviceLinkSecret {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractValidationError> {
        let value = value.into();
        validate_lower_hex("invitation_secret", &value, 64)?;
        Ok(Self(value))
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PersonalDeviceLinkSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PersonalDeviceLinkSecret([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkInvitationClaims {
    pub schema_version: u16,
    pub purpose: PersonalDeviceLinkPurpose,
    pub invitation_id: String,
    pub link_id: String,
    pub host_person_id: String,
    pub host_identity_public_key: String,
    pub host_device_id: String,
    pub host_device_public_key: String,
    pub host_workspace_id: String,
    pub display_name: String,
    pub candidate_addresses: Vec<String>,
    pub tls_certificate_der_base64: String,
    pub tls_certificate_sha256: String,
    pub host_device_license_base64: String,
    pub invitation_secret_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl PersonalDeviceLinkInvitationClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != PERSONAL_DEVICE_LINK_INVITATION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("invitation_id", &self.invitation_id, 32)?;
        validate_lower_hex("link_id", &self.link_id, 64)?;
        validate_lower_hex("host_person_id", &self.host_person_id, 64)?;
        validate_lower_hex(
            "host_identity_public_key",
            &self.host_identity_public_key,
            64,
        )?;
        validate_lower_hex("host_device_id", &self.host_device_id, 32)?;
        validate_lower_hex("host_device_public_key", &self.host_device_public_key, 64)?;
        validate_identifier("host_workspace_id", &self.host_workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_addresses(&self.candidate_addresses)?;
        validate_bounded_base64(
            "tls_certificate_der_base64",
            &self.tls_certificate_der_base64,
            SERVER_LICENSE_MAX_CERTIFICATE_BASE64_BYTES,
        )?;
        validate_lower_hex("tls_certificate_sha256", &self.tls_certificate_sha256, 64)?;
        validate_bounded_base64(
            "host_device_license_base64",
            &self.host_device_license_base64,
            TRUSTED_DEVICE_INVITATION_MAX_DEVICE_LICENSE_BASE64_BYTES,
        )?;
        validate_lower_hex(
            "invitation_secret_sha256",
            &self.invitation_secret_sha256,
            64,
        )?;
        if self.host_identity_public_key == self.host_device_public_key {
            return Err(ContractValidationError::new(
                "host_device_public_key",
                "must be distinct from the identity root key",
            ));
        }
        if self.issued_at_unix_ms == 0 || self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero issue time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkInvitationPublic {
    pub claims: PersonalDeviceLinkInvitationClaims,
    pub host_device_signature: String,
}

impl PersonalDeviceLinkInvitationPublic {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("host_device_signature", &self.host_device_signature, 128)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkInvitation {
    pub public: PersonalDeviceLinkInvitationPublic,
    pub invitation_secret: PersonalDeviceLinkSecret,
}

impl PersonalDeviceLinkInvitation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.public.validate()?;
        validate_lower_hex("invitation_secret", self.invitation_secret.expose(), 64)
    }
}

impl fmt::Debug for PersonalDeviceLinkInvitation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PersonalDeviceLinkInvitation")
            .field("public", &self.public)
            .field("invitation_secret", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TrustedDeviceInvitationClaims {
    pub schema_version: u16,
    pub host_person_id: String,
    pub host_device_id: String,
    pub workspace_id: String,
    pub display_name: String,
    pub candidate_addresses: Vec<String>,
    pub tls_certificate_der_base64: String,
    pub tls_certificate_sha256: String,
    pub host_device_license_base64: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl TrustedDeviceInvitationClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != TRUSTED_DEVICE_INVITATION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("host_person_id", &self.host_person_id, 64)?;
        validate_lower_hex("host_device_id", &self.host_device_id, 32)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_addresses(&self.candidate_addresses)?;
        validate_bounded_base64(
            "tls_certificate_der_base64",
            &self.tls_certificate_der_base64,
            SERVER_LICENSE_MAX_CERTIFICATE_BASE64_BYTES,
        )?;
        validate_lower_hex("tls_certificate_sha256", &self.tls_certificate_sha256, 64)?;
        validate_bounded_base64(
            "host_device_license_base64",
            &self.host_device_license_base64,
            TRUSTED_DEVICE_INVITATION_MAX_DEVICE_LICENSE_BASE64_BYTES,
        )?;
        if self.issued_at_unix_ms == 0 || self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero issue time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TrustedDeviceInvitation {
    pub claims: TrustedDeviceInvitationClaims,
    pub host_device_signature: String,
}

impl TrustedDeviceInvitation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("host_device_signature", &self.host_device_signature, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceInvitation {
    Server {
        server_license: ServerLicense,
    },
    TrustedDevice {
        invitation: TrustedDeviceInvitation,
    },
    PersonalDeviceLink {
        invitation: PersonalDeviceLinkInvitation,
    },
}

impl WorkspaceInvitation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Server { server_license } => server_license.validate(),
            Self::TrustedDevice { invitation } => invitation.validate(),
            Self::PersonalDeviceLink { invitation } => invitation.validate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceInvitationEnvelope {
    pub schema_version: u16,
    pub invitation: WorkspaceInvitation,
}

impl WorkspaceInvitationEnvelope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != WORKSPACE_INVITATION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        self.invitation.validate()
    }
}

fn validate_addresses(addresses: &[String]) -> Result<(), ContractValidationError> {
    if addresses.is_empty() || addresses.len() > TRUSTED_DEVICE_INVITATION_MAX_ADDRESSES {
        return Err(ContractValidationError::new(
            "candidate_addresses",
            "must contain a bounded non-empty address list",
        ));
    }
    let mut previous = None;
    for address in addresses {
        let Some(authority) = address.strip_prefix("https://") else {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must contain HTTPS host and port origins",
            ));
        };
        if authority.is_empty()
            || authority.len() > 512
            || !authority.is_ascii()
            || authority.contains(['/', '?', '#', '@'])
            || authority.bytes().any(|byte| byte.is_ascii_whitespace())
            || !has_explicit_port(authority)
        {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must contain safe HTTPS host and explicit port origins",
            ));
        }
        if previous.is_some_and(|value: &String| value >= address) {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must be sorted and unique",
            ));
        }
        previous = Some(address);
    }
    Ok(())
}

fn has_explicit_port(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest
            .split_once("]:")
            .is_some_and(|(host, port)| !host.is_empty() && valid_port(port));
    }
    authority
        .rsplit_once(':')
        .is_some_and(|(host, port)| !host.is_empty() && !host.contains(':') && valid_port(port))
}

fn valid_port(value: &str) -> bool {
    value
        .parse::<u16>()
        .is_ok_and(|port| port != 0 && value.bytes().all(|byte| byte.is_ascii_digit()))
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_bounded_base64(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max_bytes
        || !value.is_ascii()
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded unpadded base64url data",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain non-zero lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_device_address_requires_https_and_an_explicit_port() {
        for invalid in [
            "http://127.0.0.1:28451",
            "https://127.0.0.1",
            "https://host:0",
            "https://host:28451/path",
        ] {
            assert!(validate_addresses(&[invalid.into()]).is_err());
        }
        validate_addresses(&[
            "https://127.0.0.1:28451".into(),
            "https://[::1]:28451".into(),
        ])
        .expect("valid origins");
    }
}
