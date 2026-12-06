use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const BEICHEN_FRONTEND_EMBED_OPERATION: &str = "frontend.embed_info";
pub const BEICHEN_FRONTEND_EMBED_PATH: &str = "/settings#access_token=";
pub const BEICHEN_LLM_ROLE_STATUS_OPERATION: &str = "llm.role_status";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenFrontendEmbedInfoRequest {
    /// When true, bypasses the cached frontend/embed payload and re-reads the
    /// Beichen sidecar so manual refreshes observe appearance changes.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenRestartMode {
    #[default]
    Normal,
    Repair,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenRestartRequest {
    #[serde(default)]
    pub mode: BeichenRestartMode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenLlmRoleStatusRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenLlmRuntimeStatus {
    pub status: String,
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenLlmActivityStatus {
    pub state: String,
    pub role: Option<String>,
    pub operation: Option<String>,
    pub channel_id: Option<String>,
    pub model_id: Option<String>,
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenModelRoleStatus {
    pub enabled: bool,
    pub channel_id: Option<String>,
    pub model_id: Option<String>,
    pub availability: String,
    pub loaded: Option<bool>,
    pub last_invoked_at: Option<String>,
    pub last_succeeded_at: Option<String>,
    pub last_failed_at: Option<String>,
    pub last_error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenModelRoleStatuses {
    pub primary_chat: BeichenModelRoleStatus,
    pub vision: BeichenModelRoleStatus,
    pub tts: BeichenModelRoleStatus,
    pub stt: BeichenModelRoleStatus,
    pub embedding: BeichenModelRoleStatus,
    pub rerank: BeichenModelRoleStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenLlmRoleStatus {
    pub schema_version: String,
    pub captured_at: String,
    pub runtime: BeichenLlmRuntimeStatus,
    pub activity: BeichenLlmActivityStatus,
    pub roles: BeichenModelRoleStatuses,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenRestartResult {
    pub operating_system_pid: u32,
}

impl BeichenRestartResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.operating_system_pid == 0 {
            return Err(ContractValidationError::new(
                "operating_system_pid",
                "must identify the restarted sidecar process",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod restart_tests {
    use super::{BeichenRestartMode, BeichenRestartRequest};

    #[test]
    fn restart_mode_defaults_to_normal_and_accepts_explicit_repair() {
        let legacy: BeichenRestartRequest = serde_json::from_str("{}").expect("legacy request");
        assert_eq!(legacy.mode, BeichenRestartMode::Normal);
        let repair: BeichenRestartRequest =
            serde_json::from_str(r#"{"mode":"repair"}"#).expect("repair request");
        assert_eq!(repair.mode, BeichenRestartMode::Repair);
        assert!(serde_json::from_str::<BeichenRestartRequest>(r#"{"mode":"unsafe"}"#).is_err());
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenFrontendEmbedInfo {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_avatar: Option<String>,
}

impl fmt::Debug for BeichenFrontendEmbedInfo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BeichenFrontendEmbedInfo")
            .field("url", &"[REDACTED]")
            .finish()
    }
}

impl BeichenFrontendEmbedInfo {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let Some(remainder) = self.url.strip_prefix("http://127.0.0.1:") else {
            return Err(ContractValidationError::new(
                "url",
                "must use the IPv4 loopback origin",
            ));
        };
        let Some((port, token)) = remainder.split_once(BEICHEN_FRONTEND_EMBED_PATH) else {
            return Err(ContractValidationError::new(
                "url",
                "must contain an embed token fragment",
            ));
        };
        let valid_port = port
            .parse::<u16>()
            .is_ok_and(|value| value > 0 && !port.starts_with('0'));
        let valid_token = token.len() == 64
            && token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
        if !valid_port || !valid_token {
            return Err(ContractValidationError::new(
                "url",
                "contains an invalid port or token",
            ));
        }
        if let Some(name) = &self.assistant_name {
            if name.trim().is_empty() || name.chars().count() > 64 {
                return Err(ContractValidationError::new(
                    "assistant_name",
                    "must be a non-empty name of at most 64 characters",
                ));
            }
        }
        if let Some(avatar) = &self.assistant_avatar {
            if avatar.len() > 2_000_000 || !avatar.starts_with("data:image/") {
                return Err(ContractValidationError::new(
                    "assistant_avatar",
                    "must be an image data URL of at most 2MB",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role_status_json() -> serde_json::Value {
        serde_json::json!({
            "enabled": true,
            "channel_id": "channel",
            "model_id": "model",
            "availability": "ready",
            "loaded": true,
            "last_invoked_at": null,
            "last_succeeded_at": null,
            "last_failed_at": null,
            "last_error_code": null
        })
    }

    fn python_role_status_payload() -> serde_json::Value {
        serde_json::json!({
            "schema_version": "1.0",
            "captured_at": "2026-08-25T00:00:00+00:00",
            "runtime": {"status": "ready", "generation": 1},
            "activity": {
                "state": "idle",
                "role": null,
                "operation": null,
                "channel_id": null,
                "model_id": null,
                "started_at": null
            },
            "roles": {
                "primary_chat": role_status_json(),
                "vision": role_status_json(),
                "tts": role_status_json(),
                "stt": role_status_json(),
                "embedding": role_status_json(),
                "rerank": role_status_json()
            }
        })
    }

    #[test]
    fn role_status_matches_python_roles_and_keeps_specialist_bindings() {
        let status: BeichenLlmRoleStatus =
            serde_json::from_value(python_role_status_payload()).expect("python role status");

        assert_eq!(status.roles.primary_chat.model_id.as_deref(), Some("model"));
        assert_eq!(status.roles.vision.model_id.as_deref(), Some("model"));
        assert_eq!(status.roles.tts.model_id.as_deref(), Some("model"));
        assert_eq!(status.roles.stt.model_id.as_deref(), Some("model"));
        assert_eq!(status.roles.embedding.model_id.as_deref(), Some("model"));
        assert_eq!(status.roles.rerank.model_id.as_deref(), Some("model"));
    }

    #[test]
    fn legacy_fallback_chat_is_read_only_compatibility_and_not_serialized() {
        let mut legacy = python_role_status_payload();
        legacy["roles"]["fallback_chat"] = role_status_json();

        let status: BeichenLlmRoleStatus =
            serde_json::from_value(legacy).expect("legacy role status");
        let serialized = serde_json::to_value(status).expect("serialize role status");

        assert!(serialized["roles"].get("fallback_chat").is_none());
        assert!(serialized["roles"].get("primary_chat").is_some());
        assert_eq!(serialized["roles"].as_object().expect("roles").len(), 6);
    }

    #[test]
    fn embed_info_accepts_only_tokenized_ipv4_loopback_urls() {
        let valid = BeichenFrontendEmbedInfo {
            url: format!(
                "http://127.0.0.1:8765/settings#access_token={}",
                "a".repeat(64)
            ),
            ..Default::default()
        };
        assert!(valid.validate().is_ok());
        assert!(!format!("{valid:?}").contains(&"a".repeat(64)));

        for url in [
            format!(
                "http://localhost:8765/settings#access_token={}",
                "a".repeat(64)
            ),
            format!("http://127.0.0.1:8765/#access_token={}", "a".repeat(64)),
            "http://127.0.0.1:8765/".to_owned(),
            format!(
                "https://127.0.0.1:8765/settings#access_token={}",
                "a".repeat(64)
            ),
        ] {
            assert!(
                BeichenFrontendEmbedInfo {
                    url,
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
        }
    }
}
