use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    Personal,
    Server,
    Hybrid,
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RuntimeModeStatusRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RuntimeModeChangeRequest {
    pub mode: RuntimeMode,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeModeChangeOutcome {
    Changed,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RuntimeModeCapabilities {
    pub desktop_workspace: bool,
    pub personal_workspace: bool,
    pub workspace_client: bool,
    pub personal_device_service: bool,
    pub personal_browser: bool,
    pub personal_beichen: bool,
    pub circle_service: bool,
    pub member_registration: bool,
    pub server_forum: bool,
    pub service_gateway: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RuntimeModeStatus {
    pub mode: RuntimeMode,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub capability_policy: RuntimeModeCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RuntimeModeChangeResult {
    pub outcome: RuntimeModeChangeOutcome,
    pub status: RuntimeModeStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_modes_use_stable_snake_case_values() {
        assert_eq!(
            serde_json::to_string(&RuntimeMode::Personal).expect("personal mode"),
            "\"personal\""
        );
        assert_eq!(
            serde_json::to_string(&RuntimeMode::Server).expect("server mode"),
            "\"server\""
        );
        assert_eq!(
            serde_json::to_string(&RuntimeMode::Hybrid).expect("hybrid mode"),
            "\"hybrid\""
        );
    }
}
