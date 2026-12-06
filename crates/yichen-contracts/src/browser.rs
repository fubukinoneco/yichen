use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::validate_identifier;

pub const BROWSER_MODULE_SCHEMA_VERSION: u16 = 2;
pub const BROWSER_MAX_INSTANCES_PER_SNAPSHOT: usize = 131;
pub const BROWSER_MAX_BLOCKED_POPUPS: usize = 16;
pub const BROWSER_MAX_VISIBLE_REGIONS: usize = 256;
pub const BROWSER_MAX_URL_CHARS: usize = 2048;
pub const BROWSER_MAX_SURFACE_EDGE: u32 = 32_768;
pub const BROWSER_POPUP_BLOCKED_MESSAGE: &str = "该网页有弹窗，请用正常浏览器打开";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserRuntimeScope {
    LocalPersonal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserNavigationState {
    Empty,
    Ready,
    Failed,
    PopupBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserExecutionState {
    Unloaded,
    Running,
    SuspendPending,
    Suspended,
    SuspendDeferred,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserInstanceSnapshot {
    pub browser_instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub beichen_controlled: Option<bool>,
    pub title: String,
    pub current_url: Option<String>,
    pub last_successful_url: Option<String>,
    pub navigation_state: BrowserNavigationState,
    pub execution_state: BrowserExecutionState,
    pub created_at_unix_ms: u64,
    pub last_used_at_unix_ms: u64,
}

impl BrowserInstanceSnapshot {
    pub fn is_beichen_controlled(&self) -> bool {
        self.beichen_controlled == Some(true)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        if self.beichen_controlled == Some(false) {
            return Err(ContractValidationError::new(
                "beichen_controlled",
                "must be true when present",
            ));
        }
        validate_visible("title", &self.title, 128)?;
        validate_optional_browser_url("current_url", self.current_url.as_deref())?;
        validate_optional_browser_url("last_successful_url", self.last_successful_url.as_deref())?;
        if self.created_at_unix_ms == 0 || self.last_used_at_unix_ms < self.created_at_unix_ms {
            return Err(ContractValidationError::new(
                "last_used_at_unix_ms",
                "must be after creation",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserBlockedPopupNotice {
    pub browser_instance_id: String,
    pub requested_url: Option<String>,
    pub message: String,
    pub blocked_at_unix_ms: u64,
}

impl BrowserBlockedPopupNotice {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        validate_optional_browser_url("requested_url", self.requested_url.as_deref())?;
        if self.message != BROWSER_POPUP_BLOCKED_MESSAGE {
            return Err(ContractValidationError::new(
                "message",
                "must use the standard popup warning",
            ));
        }
        if self.blocked_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "blocked_at_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserRuntimeSnapshot {
    pub schema_version: u16,
    pub scope: BrowserRuntimeScope,
    pub instances: Vec<BrowserInstanceSnapshot>,
    pub blocked_popups: Vec<BrowserBlockedPopupNotice>,
}

impl BrowserRuntimeSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != BROWSER_MODULE_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        if self.instances.len() > BROWSER_MAX_INSTANCES_PER_SNAPSHOT {
            return Err(ContractValidationError::new(
                "instances",
                "has too many entries",
            ));
        }
        if self.blocked_popups.len() > BROWSER_MAX_BLOCKED_POPUPS {
            return Err(ContractValidationError::new(
                "blocked_popups",
                "has too many entries",
            ));
        }
        for instance in &self.instances {
            instance.validate()?;
        }
        for notice in &self.blocked_popups {
            notice.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSnapshotRequest {}

impl BrowserSnapshotRequest {
    pub const fn validate(&self) -> Result<(), ContractValidationError> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserCreateRequest {
    pub initial_url: Option<String>,
}

impl BrowserCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_browser_url("initial_url", self.initial_url.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserRestoreRequest {
    pub browser_instance_id: String,
    pub initial_url: Option<String>,
}

impl BrowserRestoreRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        validate_optional_browser_url("initial_url", self.initial_url.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserNavigateRequest {
    pub browser_instance_id: String,
    pub url: String,
}

impl BrowserNavigateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        validate_browser_url("url", &self.url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserCloseRequest {
    pub browser_instance_id: String,
}

impl BrowserCloseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserRefreshRequest {
    pub browser_instance_id: String,
}

impl BrowserRefreshRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSurfaceBounds {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl BrowserSurfaceBounds {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.width == 0 || self.height == 0 {
            return Err(ContractValidationError::new(
                "surface_bounds",
                "must have a non-zero size",
            ));
        }
        if self.x > BROWSER_MAX_SURFACE_EDGE
            || self.y > BROWSER_MAX_SURFACE_EDGE
            || self.width > BROWSER_MAX_SURFACE_EDGE
            || self.height > BROWSER_MAX_SURFACE_EDGE
        {
            return Err(ContractValidationError::new(
                "surface_bounds",
                "is outside the supported desktop range",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSurfaceRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl BrowserSurfaceRegion {
    pub fn validate_within(
        &self,
        bounds: &BrowserSurfaceBounds,
    ) -> Result<(), ContractValidationError> {
        if self.width == 0 || self.height == 0 {
            return Err(ContractValidationError::new(
                "visible_regions",
                "must contain only non-zero rectangles",
            ));
        }
        let right = self.x.checked_add(self.width).ok_or_else(|| {
            ContractValidationError::new("visible_regions", "rectangle overflows")
        })?;
        let bottom = self.y.checked_add(self.height).ok_or_else(|| {
            ContractValidationError::new("visible_regions", "rectangle overflows")
        })?;
        if right > bounds.width || bottom > bounds.height {
            return Err(ContractValidationError::new(
                "visible_regions",
                "must be relative to and contained by surface bounds",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSurfaceSyncRequest {
    pub browser_instance_id: String,
    pub surface_session_id: String,
    pub bounds: BrowserSurfaceBounds,
    /// Whole browser-window opacity expressed as an integer percentage.
    ///
    /// The native child webview is not part of the React DOM, so this value is
    /// carried with every presentation update instead of being a CSS-only
    /// preference.
    pub opacity_percent: u8,
    pub visible: bool,
    pub visible_regions: Vec<BrowserSurfaceRegion>,
}

impl BrowserSurfaceSyncRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        validate_identifier("surface_session_id", &self.surface_session_id)?;
        self.bounds.validate()?;
        if !(20..=100).contains(&self.opacity_percent) {
            return Err(ContractValidationError::new(
                "opacity_percent",
                "must be between 20 and 100",
            ));
        }
        if self.visible_regions.len() > BROWSER_MAX_VISIBLE_REGIONS {
            return Err(ContractValidationError::new(
                "visible_regions",
                "has too many rectangles",
            ));
        }
        if !self.visible && !self.visible_regions.is_empty() {
            return Err(ContractValidationError::new(
                "visible_regions",
                "must be empty when the native surface is hidden",
            ));
        }
        for region in &self.visible_regions {
            region.validate_within(&self.bounds)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserExecutionReconcileRequest {
    pub running_browser_instance_ids: Vec<String>,
}

impl BrowserExecutionReconcileRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.running_browser_instance_ids.len() > BROWSER_MAX_INSTANCES_PER_SNAPSHOT {
            return Err(ContractValidationError::new(
                "running_browser_instance_ids",
                "has too many entries",
            ));
        }
        let mut previous = None::<&str>;
        let mut sorted = self
            .running_browser_instance_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        sorted.sort_unstable();
        for browser_instance_id in sorted {
            validate_identifier("browser_instance_id", browser_instance_id)?;
            if previous == Some(browser_instance_id) {
                return Err(ContractValidationError::new(
                    "running_browser_instance_ids",
                    "must not contain duplicates",
                ));
            }
            previous = Some(browser_instance_id);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserExecutionReconcileEntry {
    pub browser_instance_id: String,
    pub execution_state: BrowserExecutionState,
}

impl BrowserExecutionReconcileEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserExecutionReconcileResult {
    pub instances: Vec<BrowserExecutionReconcileEntry>,
}

impl BrowserExecutionReconcileResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.instances.len() > BROWSER_MAX_INSTANCES_PER_SNAPSHOT {
            return Err(ContractValidationError::new(
                "instances",
                "has too many entries",
            ));
        }
        for instance in &self.instances {
            instance.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSurfaceReleaseRequest {
    pub browser_instance_id: String,
    pub surface_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSurfaceUnloadRequest {
    pub browser_instance_id: String,
}

impl BrowserSurfaceUnloadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)
    }
}

impl BrowserSurfaceReleaseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        validate_identifier("surface_session_id", &self.surface_session_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserSurfaceActionResult {
    pub browser_instance_id: String,
    pub attached: bool,
    pub visible: bool,
    pub execution_state: BrowserExecutionState,
}

impl BrowserSurfaceActionResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        if self.visible && !self.attached {
            return Err(ContractValidationError::new(
                "visible",
                "requires an attached surface",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BrowserPopupBlockedRequest {
    pub browser_instance_id: String,
    pub requested_url: Option<String>,
}

impl BrowserPopupBlockedRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("browser_instance_id", &self.browser_instance_id)?;
        validate_optional_browser_url("requested_url", self.requested_url.as_deref())
    }
}

pub fn validate_optional_browser_url(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    match value {
        Some(value) => validate_browser_url(field, value),
        None => Ok(()),
    }
}

pub fn validate_browser_url(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty() {
        return Err(ContractValidationError::new(field, "must not be empty"));
    }
    if value.len() > BROWSER_MAX_URL_CHARS {
        return Err(ContractValidationError::new(field, "is too long"));
    }
    if !value.is_ascii() || value.chars().any(char::is_whitespace) {
        return Err(ContractValidationError::new(
            field,
            "must be ASCII without whitespace",
        ));
    }
    let lower = value.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(ContractValidationError::new(
            field,
            "must use http or https",
        ));
    }
    if lower.starts_with("file://")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("tauri://")
        || lower.starts_with("asset:")
    {
        return Err(ContractValidationError::new(
            field,
            "uses a forbidden scheme",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty() {
        return Err(ContractValidationError::new(field, "must not be empty"));
    }
    if value.chars().count() > max_chars {
        return Err(ContractValidationError::new(field, "is too long"));
    }
    if value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must not contain control characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_urls_accept_only_http_and_https() {
        assert!(validate_browser_url("url", "https://example.com").is_ok());
        assert!(validate_browser_url("url", "http://127.0.0.1:7860").is_ok());
        for invalid in [
            "file:///C:/secret.txt",
            "javascript:alert(1)",
            "data:text/html,hello",
            "tauri://localhost",
            "https://example.com/a b",
        ] {
            assert!(validate_browser_url("url", invalid).is_err());
        }
    }

    #[test]
    fn browser_snapshot_is_local_personal_and_carries_no_download_channel() {
        let snapshot = BrowserRuntimeSnapshot {
            schema_version: BROWSER_MODULE_SCHEMA_VERSION,
            scope: BrowserRuntimeScope::LocalPersonal,
            instances: vec![BrowserInstanceSnapshot {
                beichen_controlled: None,
                browser_instance_id: "browser-01".to_owned(),
                title: "Example".to_owned(),
                current_url: Some("https://example.com".to_owned()),
                last_successful_url: Some("https://example.com".to_owned()),
                navigation_state: BrowserNavigationState::Ready,
                execution_state: BrowserExecutionState::Running,
                created_at_unix_ms: 1,
                last_used_at_unix_ms: 2,
            }],
            blocked_popups: vec![BrowserBlockedPopupNotice {
                browser_instance_id: "browser-01".to_owned(),
                requested_url: Some("https://example.com/popup".to_owned()),
                message: BROWSER_POPUP_BLOCKED_MESSAGE.to_owned(),
                blocked_at_unix_ms: 3,
            }],
        };
        snapshot.validate().expect("valid snapshot");
        let encoded = serde_json::to_string(&snapshot).expect("json");
        assert!(!encoded.contains("beichen_controlled"));
        let mut controlled = snapshot.instances[0].clone();
        controlled.beichen_controlled = Some(true);
        assert!(controlled.validate().is_ok());
        assert!(serde_json::to_string(&controlled).unwrap().contains("\"beichen_controlled\":true"));
        controlled.beichen_controlled = Some(false);
        assert!(controlled.validate().is_err());
        for forbidden in ["download", "upload", "workspace_id", "file_path", "ipc"] {
            assert!(!encoded.contains(forbidden));
        }
    }

    #[test]
    fn browser_surface_bounds_are_finite_desktop_coordinates() {
        BrowserSurfaceBounds {
            x: 120,
            y: 80,
            width: 760,
            height: 420,
        }
        .validate()
        .expect("normal browser surface bounds");
        assert!(
            BrowserSurfaceBounds {
                x: 0,
                y: 0,
                width: 0,
                height: 420,
            }
            .validate()
            .is_err()
        );
        assert!(
            BrowserSurfaceBounds {
                x: BROWSER_MAX_SURFACE_EDGE + 1,
                y: 0,
                width: 1,
                height: 1,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn visible_browser_surface_requires_an_attached_webview() {
        assert!(
            BrowserSurfaceActionResult {
                browser_instance_id: "browser-01".to_owned(),
                attached: false,
                visible: true,
                execution_state: BrowserExecutionState::Running,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn browser_surface_unload_targets_one_valid_instance() {
        BrowserSurfaceUnloadRequest {
            browser_instance_id: "browser-01".to_owned(),
        }
        .validate()
        .expect("valid browser surface unload request");
        assert!(
            BrowserSurfaceUnloadRequest {
                browser_instance_id: "browser instance".to_owned(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn visible_regions_are_relative_to_the_full_surface() {
        let bounds = BrowserSurfaceBounds {
            x: 100,
            y: 50,
            width: 800,
            height: 600,
        };
        BrowserSurfaceSyncRequest {
            browser_instance_id: "browser-01".to_owned(),
            surface_session_id: "surface-01".to_owned(),
            bounds,
            opacity_percent: 100,
            visible: true,
            visible_regions: vec![BrowserSurfaceRegion {
                x: 0,
                y: 0,
                width: 400,
                height: 600,
            }],
        }
        .validate()
        .expect("contained region");

        BrowserSurfaceSyncRequest {
            browser_instance_id: "browser-01".to_owned(),
            surface_session_id: "surface-01".to_owned(),
            bounds,
            opacity_percent: 55,
            visible: true,
            visible_regions: Vec::new(),
        }
        .validate()
        .expect("an empty visible region keeps execution alive while fully clipped");

        assert!(
            BrowserSurfaceSyncRequest {
                browser_instance_id: "browser-01".to_owned(),
                surface_session_id: "surface-01".to_owned(),
                bounds,
                opacity_percent: 100,
                visible: true,
                visible_regions: vec![BrowserSurfaceRegion {
                    x: 700,
                    y: 0,
                    width: 200,
                    height: 100,
                }],
            }
            .validate()
            .is_err()
        );

        assert!(
            BrowserSurfaceSyncRequest {
                browser_instance_id: "browser-01".to_owned(),
                surface_session_id: "surface-01".to_owned(),
                bounds,
                opacity_percent: 19,
                visible: true,
                visible_regions: Vec::new(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn execution_reconcile_rejects_duplicate_instance_ids() {
        BrowserExecutionReconcileRequest {
            running_browser_instance_ids: vec!["browser-01".to_owned(), "browser-02".to_owned()],
        }
        .validate()
        .expect("unique instance ids");
        assert!(
            BrowserExecutionReconcileRequest {
                running_browser_instance_ids: vec![
                    "browser-01".to_owned(),
                    "browser-01".to_owned(),
                ],
            }
            .validate()
            .is_err()
        );
    }
}
