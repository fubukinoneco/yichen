use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const SERVER_LICENSE_SCHEMA_VERSION: u16 = 2;
pub const SERVER_LICENSE_LEGACY_SCHEMA_VERSION: u16 = 1;
pub const SERVER_LICENSE_MAX_ADDRESSES: usize = 8;
pub const SERVER_LICENSE_MAX_CERTIFICATE_BASE64_BYTES: usize = 96 * 1024;
pub const SERVER_REGISTRATION_PATH: &str = "/v1/registration";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerLicenseClaims {
    pub schema_version: u16,
    pub server_id: String,
    pub workspace_id: String,
    pub display_name: String,
    pub server_public_key: String,
    pub tls_server_name: String,
    pub tls_certificate_der_base64: String,
    pub tls_certificate_sha256: String,
    pub candidate_addresses: Vec<String>,
    pub registration_path: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    /// Version 2 licenses are valid until explicitly reissued or revoked when
    /// this value is absent. Version 1 always carried a finite expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
}

impl ServerLicenseClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !matches!(
            self.schema_version,
            SERVER_LICENSE_LEGACY_SCHEMA_VERSION | SERVER_LICENSE_SCHEMA_VERSION
        ) {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("server_id", &self.server_id, 32)?;
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_display_name(&self.display_name)?;
        validate_lower_hex("server_public_key", &self.server_public_key, 64)?;
        if self.tls_server_name != format!("{}.yichen.local", self.server_id) {
            return Err(ContractValidationError::new(
                "tls_server_name",
                "must be derived from server_id",
            ));
        }
        if self.tls_certificate_der_base64.is_empty()
            || self.tls_certificate_der_base64.len() > SERVER_LICENSE_MAX_CERTIFICATE_BASE64_BYTES
            || !self.tls_certificate_der_base64.is_ascii()
            || self
                .tls_certificate_der_base64
                .bytes()
                .any(|byte| byte.is_ascii_whitespace())
        {
            return Err(ContractValidationError::new(
                "tls_certificate_der_base64",
                "must contain a bounded unpadded base64url certificate",
            ));
        }
        validate_lower_hex("tls_certificate_sha256", &self.tls_certificate_sha256, 64)?;
        validate_addresses(&self.candidate_addresses)?;
        if self.registration_path != SERVER_REGISTRATION_PATH {
            return Err(ContractValidationError::new(
                "registration_path",
                "must use the fixed registration endpoint",
            ));
        }
        let expiry_is_valid = match (self.schema_version, self.expires_at_unix_ms) {
            (SERVER_LICENSE_LEGACY_SCHEMA_VERSION, Some(expires_at)) => {
                expires_at > self.created_at_unix_ms
            }
            (SERVER_LICENSE_SCHEMA_VERSION, None) => true,
            (SERVER_LICENSE_SCHEMA_VERSION, Some(expires_at)) => {
                expires_at > self.created_at_unix_ms
            }
            _ => false,
        };
        if self.created_at_unix_ms == 0 || !expiry_is_valid {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero creation time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerLicense {
    pub claims: ServerLicenseClaims,
    pub signature: String,
}

impl ServerLicense {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("signature", &self.signature, 128)
    }
}

fn validate_addresses(addresses: &[String]) -> Result<(), ContractValidationError> {
    if addresses.is_empty() || addresses.len() > SERVER_LICENSE_MAX_ADDRESSES {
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
                "must contain safe HTTPS host and explicit port origins",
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

fn validate_display_name(value: &str) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if !(1..=128).contains(&chars) || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            "display_name",
            "must contain 1 to 128 visible characters",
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

    fn claims() -> ServerLicenseClaims {
        ServerLicenseClaims {
            schema_version: SERVER_LICENSE_SCHEMA_VERSION,
            server_id: "0123456789abcdef0123456789abcdef".into(),
            workspace_id: "fedcba9876543210fedcba9876543210".into(),
            display_name: "Family workspace".into(),
            server_public_key: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .into(),
            tls_server_name: "0123456789abcdef0123456789abcdef.yichen.local".into(),
            tls_certificate_der_base64: "YWJj".into(),
            tls_certificate_sha256:
                "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".into(),
            candidate_addresses: vec!["https://127.0.0.1:28451".into()],
            registration_path: SERVER_REGISTRATION_PATH.into(),
            created_at_unix_ms: 1_000,
            expires_at_unix_ms: None,
        }
    }

    #[test]
    fn public_license_has_only_pinned_public_connection_material() {
        let license = ServerLicense {
            claims: claims(),
            signature: "0123456789abcdef".repeat(8),
        };
        license.validate().expect("valid license");
        let json = serde_json::to_string(&license).expect("license JSON");
        assert!(!json.contains("private"));
        assert!(!json.contains("database_key"));
        assert!(!json.contains("password"));
    }

    #[test]
    fn insecure_or_ambiguous_addresses_are_rejected() {
        let mut value = claims();
        value.candidate_addresses = vec!["http://127.0.0.1:28451".into()];
        assert!(value.validate().is_err());
        value.candidate_addresses = vec![
            "https://127.0.0.1:28451".into(),
            "https://127.0.0.1:28451".into(),
        ];
        assert!(value.validate().is_err());
        for address in [
            "https://127.0.0.1",
            "https://127.0.0.1:0",
            "https://127.0.0.1:28451/path",
        ] {
            value = claims();
            value.candidate_addresses = vec![address.into()];
            assert!(value.validate().is_err());
        }
    }

    #[test]
    fn version_two_can_be_permanent_and_version_one_remains_compatible() {
        let permanent = claims();
        permanent.validate().expect("permanent v2 license");

        let mut legacy = permanent;
        legacy.schema_version = SERVER_LICENSE_LEGACY_SCHEMA_VERSION;
        legacy.expires_at_unix_ms = Some(2_000);
        legacy.validate().expect("legacy finite license");

        legacy.expires_at_unix_ms = None;
        assert!(legacy.validate().is_err());
    }
}
