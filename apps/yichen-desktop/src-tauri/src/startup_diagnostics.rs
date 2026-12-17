use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

const STARTUP_DIAGNOSTICS_ENV: &str = "YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS";
const LOCAL_TEST_MARKER: &str = "LOCAL-TEST.txt";
const CANDIDATE_MANIFEST: &str = "yichen-release-manifest.json";
pub(crate) const FAILURE_RECEIPT_NAME: &str = "startup-failure-v1.json";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_CAUSE_CODE_BYTES: usize = 128;
static RECEIPT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupFailureCode {
    Webview2Unavailable,
    ExecutableUnavailable,
    InstallationInstanceUnavailable,
    DataRootResolveUnavailable,
    DataRootWriterLeaseUnavailable,
    DataRootMaterializationUnavailable,
    ModeConfigurationUnavailable,
    #[cfg_attr(
        all(not(test), not(feature = "temporary-auth-bypass")),
        expect(
            dead_code,
            reason = "This failure is constructed only by the temporary-auth-bypass startup path."
        )
    )]
    TemporaryAuthBypassFailed,
    DevAutoLoginFailed,
    ExternalPlatformUnavailable,
    InterconnectNetworkSettingsUnavailable,
    ComponentRegistryUnavailable,
    ComponentUserDataUnavailable,
    LifecycleConfigurationUnavailable,
    WorkbenchAssetStoreUnavailable,
    AnnotationStoreUnavailable,
    NotebookStoreUnavailable,
    AnnotationCleanupRecoveryUnavailable,
    VisualAssetStorageUnavailable,
    ResourceUseCoordinatorUnavailable,
    ConversationAttachmentsUnavailable,
    PageCaptureUnavailable,
    CapabilityRegistryUnavailable,
    XingshiRecoveryUnavailable,
    XingshiRecoveryFenceUnavailable,
    XingshiFormalRuntimeUnavailable,
    WorkbenchToolsUnavailable,
    DesktopOutboundUnavailable,
    DesktopToolsUnavailable,
    WindowsFirewallStateUnavailable,
    LocalTestInstanceIdentifierInvalid,
}

impl StartupFailureCode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Webview2Unavailable => "desktop.startup.webview2_unavailable",
            Self::ExecutableUnavailable => "desktop.startup.executable_unavailable",
            Self::InstallationInstanceUnavailable => {
                "desktop.startup.installation_instance_unavailable"
            }
            Self::DataRootResolveUnavailable => "desktop.startup.data_root_resolve_unavailable",
            Self::DataRootWriterLeaseUnavailable => {
                "desktop.startup.data_root_writer_lease_unavailable"
            }
            Self::DataRootMaterializationUnavailable => {
                "desktop.startup.data_root_materialization_unavailable"
            }
            Self::ModeConfigurationUnavailable => "desktop.startup.mode_configuration_unavailable",
            Self::TemporaryAuthBypassFailed => "desktop.startup.temporary_auth_bypass_failed",
            Self::DevAutoLoginFailed => "desktop.startup.dev_auto_login_failed",
            Self::ExternalPlatformUnavailable => "desktop.startup.external_platform_unavailable",
            Self::InterconnectNetworkSettingsUnavailable => {
                "desktop.startup.interconnect_network_settings_unavailable"
            }
            Self::ComponentRegistryUnavailable => "desktop.startup.component_registry_unavailable",
            Self::ComponentUserDataUnavailable => "desktop.startup.component_user_data_unavailable",
            Self::LifecycleConfigurationUnavailable => {
                "desktop.startup.lifecycle_configuration_unavailable"
            }
            Self::WorkbenchAssetStoreUnavailable => {
                "desktop.startup.workbench_asset_store_unavailable"
            }
            Self::AnnotationStoreUnavailable => "desktop.startup.annotation_store_unavailable",
            Self::NotebookStoreUnavailable => "desktop.startup.notebook_store_unavailable",
            Self::AnnotationCleanupRecoveryUnavailable => {
                "desktop.startup.annotation_cleanup_recovery_unavailable"
            }
            Self::VisualAssetStorageUnavailable => {
                "desktop.startup.visual_asset_storage_unavailable"
            }
            Self::ResourceUseCoordinatorUnavailable => {
                "desktop.startup.resource_use_coordinator_unavailable"
            }
            Self::ConversationAttachmentsUnavailable => {
                "desktop.startup.conversation_attachments_unavailable"
            }
            Self::PageCaptureUnavailable => "desktop.startup.page_capture_unavailable",
            Self::CapabilityRegistryUnavailable => {
                "desktop.startup.capability_registry_unavailable"
            }
            Self::XingshiRecoveryUnavailable => "desktop.startup.xingshi_recovery_unavailable",
            Self::XingshiRecoveryFenceUnavailable => {
                "desktop.startup.xingshi_recovery_fence_unavailable"
            }
            Self::XingshiFormalRuntimeUnavailable => {
                "desktop.startup.xingshi_formal_runtime_unavailable"
            }
            Self::WorkbenchToolsUnavailable => "desktop.startup.workbench_tools_unavailable",
            Self::DesktopOutboundUnavailable => "desktop.startup.desktop_outbound_unavailable",
            Self::DesktopToolsUnavailable => "desktop.startup.desktop_tools_unavailable",
            Self::WindowsFirewallStateUnavailable => {
                "desktop.startup.windows_firewall_state_unavailable"
            }
            Self::LocalTestInstanceIdentifierInvalid => {
                "desktop.startup.local_test_instance_identifier_invalid"
            }
        }
    }
}

#[derive(Serialize)]
struct StartupFailureReceipt<'a> {
    schema_version: u32,
    process_id: u32,
    exit_code: i32,
    failure_code: &'a str,
    cause_code: Option<&'a str>,
}

#[derive(serde::Deserialize)]
struct CandidateManifest {
    distribution: String,
    temporary_auth_bypass_capable: bool,
}

pub(crate) fn record_failure(failure: StartupFailureCode, cause_code: Option<&str>) {
    if let Some(log) = crate::diagnostics::support_log::process_log() {
        log.record_lifecycle(
            crate::diagnostics::support_log::LifecycleOperation::StartupFailed,
            None,
            None,
            Some(failure.as_str()),
        );
    }
    let requested = std::env::var(STARTUP_DIAGNOSTICS_ENV).ok();
    if !receipt_enabled(
        cfg!(feature = "temporary-auth-bypass"),
        requested.as_deref(),
    ) {
        return;
    }
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    if !safe_existing_ancestors(&executable) {
        return;
    }
    let Ok(executable) = executable.canonicalize() else {
        return;
    };
    let Some(program_root) = executable.parent() else {
        return;
    };
    let _ = write_failure_receipt(
        program_root,
        std::process::id(),
        failure,
        cause_code.filter(|code| valid_cause_code(code)),
    );
}

fn receipt_enabled(feature_enabled: bool, requested: Option<&str>) -> bool {
    feature_enabled && requested == Some("1")
}

fn write_failure_receipt(
    program_root: &Path,
    process_id: u32,
    failure: StartupFailureCode,
    cause_code: Option<&str>,
) -> Result<(), ()> {
    let sequence = RECEIPT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    write_failure_receipt_with_sequence(program_root, process_id, failure, cause_code, sequence)
}

fn write_failure_receipt_with_sequence(
    program_root: &Path,
    process_id: u32,
    failure: StartupFailureCode,
    cause_code: Option<&str>,
    sequence: u64,
) -> Result<(), ()> {
    if !safe_existing_ancestors(program_root)
        || !safe_directory(program_root)
        || !safe_regular_file(&program_root.join(LOCAL_TEST_MARKER))
        || !local_test_manifest_is_capable(program_root)
    {
        return Err(());
    }
    let receipt_path = program_root.join(FAILURE_RECEIPT_NAME);
    if fs::symlink_metadata(&receipt_path).is_ok() {
        return Err(());
    }
    let temporary_path =
        program_root.join(format!(".startup-failure-v1-{process_id}-{sequence}.tmp"));
    let receipt = StartupFailureReceipt {
        schema_version: 1,
        process_id,
        exit_code: 78,
        failure_code: failure.as_str(),
        cause_code,
    };
    let bytes = serde_json::to_vec(&receipt).map_err(|_| ())?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
        .map_err(|_| ())?;
    let result = (|| {
        file.write_all(&bytes).map_err(|_| ())?;
        file.sync_all().map_err(|_| ())?;
        drop(file);
        fs::rename(&temporary_path, &receipt_path).map_err(|_| ())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

fn local_test_manifest_is_capable(program_root: &Path) -> bool {
    let path = program_root.join(CANDIDATE_MANIFEST);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    if !safe_file_metadata(&metadata) || metadata.len() > MAX_MANIFEST_BYTES {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice::<CandidateManifest>(bytes).is_ok_and(|manifest| {
        manifest.distribution == "portable-test-candidate" && manifest.temporary_auth_bypass_capable
    })
}

fn valid_cause_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_CAUSE_CODE_BYTES
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn safe_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && safe_file_metadata(&metadata))
}

pub(crate) fn safe_existing_ancestors(path: &Path) -> bool {
    path.is_absolute()
        && path.ancestors().all(|ancestor| {
            fs::symlink_metadata(ancestor).is_ok_and(|metadata| safe_file_metadata(&metadata))
        })
}

fn safe_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && safe_file_metadata(&metadata))
}

fn safe_file_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestRoot(std::path::PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-startup-diagnostic-{}-{}",
                std::process::id(),
                RECEIPT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).expect("create test root");
            fs::write(root.join(LOCAL_TEST_MARKER), b"local test").expect("write marker");
            fs::write(
                root.join(CANDIDATE_MANIFEST),
                br#"{"distribution":"portable-test-candidate","temporary_auth_bypass_capable":true}"#,
            )
            .expect("write manifest");
            Self(root)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writes_only_bounded_structured_failure_fields() {
        let root = TestRoot::new();
        write_failure_receipt(
            &root.0,
            4242,
            StartupFailureCode::TemporaryAuthBypassFailed,
            Some("identity.temporary_auth_secret_unavailable"),
        )
        .expect("write receipt");

        let value: serde_json::Value = serde_json::from_slice(
            &fs::read(root.0.join(FAILURE_RECEIPT_NAME)).expect("read receipt"),
        )
        .expect("parse receipt");
        assert_eq!(
            value,
            serde_json::json!({
                "schema_version": 1,
                "process_id": 4242,
                "exit_code": 78,
                "failure_code": "desktop.startup.temporary_auth_bypass_failed",
                "cause_code": "identity.temporary_auth_secret_unavailable"
            })
        );
    }

    #[test]
    fn cause_codes_are_closed_to_safe_identifier_material() {
        assert!(valid_cause_code(
            "desktop.data_root_writer_lease_unavailable"
        ));
        assert!(!valid_cause_code("private path C:\\Users\\name"));
        assert!(!valid_cause_code(""));
        assert!(!valid_cause_code(&"x".repeat(MAX_CAUSE_CODE_BYTES + 1)));
    }

    #[test]
    fn receipt_is_disabled_without_both_feature_and_exact_opt_in() {
        assert!(!receipt_enabled(false, Some("1")));
        assert!(!receipt_enabled(true, None));
        assert!(!receipt_enabled(true, Some("0")));
        assert!(receipt_enabled(true, Some("1")));
    }

    #[test]
    fn refuses_non_capable_and_stale_receipt_roots() {
        let root = TestRoot::new();
        fs::write(
            root.0.join(CANDIDATE_MANIFEST),
            br#"{"distribution":"portable-test-candidate","temporary_auth_bypass_capable":false}"#,
        )
        .expect("replace manifest");
        assert!(
            write_failure_receipt(&root.0, 7, StartupFailureCode::Webview2Unavailable, None)
                .is_err()
        );

        fs::write(
            root.0.join(CANDIDATE_MANIFEST),
            br#"{"distribution":"portable-test-candidate","temporary_auth_bypass_capable":true}"#,
        )
        .expect("replace manifest");
        fs::write(root.0.join(FAILURE_RECEIPT_NAME), b"stale").expect("write stale receipt");
        assert!(
            write_failure_receipt(&root.0, 8, StartupFailureCode::Webview2Unavailable, None)
                .is_err()
        );
        assert_eq!(
            fs::read(root.0.join(FAILURE_RECEIPT_NAME)).expect("read stale receipt"),
            b"stale"
        );
    }

    #[test]
    fn startup_failure_codes_are_unique_and_bounded() {
        let codes = [
            StartupFailureCode::Webview2Unavailable,
            StartupFailureCode::ExecutableUnavailable,
            StartupFailureCode::InstallationInstanceUnavailable,
            StartupFailureCode::DataRootResolveUnavailable,
            StartupFailureCode::DataRootWriterLeaseUnavailable,
            StartupFailureCode::DataRootMaterializationUnavailable,
            StartupFailureCode::ModeConfigurationUnavailable,
            StartupFailureCode::TemporaryAuthBypassFailed,
            StartupFailureCode::DevAutoLoginFailed,
            StartupFailureCode::ExternalPlatformUnavailable,
            StartupFailureCode::InterconnectNetworkSettingsUnavailable,
            StartupFailureCode::ComponentRegistryUnavailable,
            StartupFailureCode::ComponentUserDataUnavailable,
            StartupFailureCode::LifecycleConfigurationUnavailable,
            StartupFailureCode::WorkbenchAssetStoreUnavailable,
            StartupFailureCode::AnnotationStoreUnavailable,
            StartupFailureCode::AnnotationCleanupRecoveryUnavailable,
            StartupFailureCode::VisualAssetStorageUnavailable,
            StartupFailureCode::ResourceUseCoordinatorUnavailable,
            StartupFailureCode::ConversationAttachmentsUnavailable,
            StartupFailureCode::PageCaptureUnavailable,
            StartupFailureCode::CapabilityRegistryUnavailable,
            StartupFailureCode::XingshiRecoveryUnavailable,
            StartupFailureCode::XingshiRecoveryFenceUnavailable,
            StartupFailureCode::XingshiFormalRuntimeUnavailable,
            StartupFailureCode::WorkbenchToolsUnavailable,
            StartupFailureCode::DesktopOutboundUnavailable,
            StartupFailureCode::DesktopToolsUnavailable,
            StartupFailureCode::WindowsFirewallStateUnavailable,
            StartupFailureCode::LocalTestInstanceIdentifierInvalid,
        ];
        let unique = codes
            .iter()
            .map(|code| code.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(unique.len(), codes.len());
        assert!(unique.iter().all(|code| valid_cause_code(code)));
    }

    #[test]
    fn temp_name_collision_is_not_removed_or_overwritten() {
        let root = TestRoot::new();
        let process_id = 8123;
        let sequence = 9917;
        let temporary_path = root
            .0
            .join(format!(".startup-failure-v1-{process_id}-{sequence}.tmp"));
        fs::write(&temporary_path, b"preexisting").expect("write collision");

        assert!(
            write_failure_receipt_with_sequence(
                &root.0,
                process_id,
                StartupFailureCode::Webview2Unavailable,
                None,
                sequence,
            )
            .is_err()
        );
        assert_eq!(
            fs::read(&temporary_path).expect("read collision"),
            b"preexisting"
        );
        assert!(!root.0.join(FAILURE_RECEIPT_NAME).exists());
    }

    #[test]
    fn linked_program_root_is_rejected() {
        let root = TestRoot::new();
        let nested = root.0.join("candidate");
        fs::create_dir(&nested).expect("create nested candidate");
        fs::write(nested.join(LOCAL_TEST_MARKER), b"local test").expect("write nested marker");
        fs::write(
            nested.join(CANDIDATE_MANIFEST),
            br#"{"distribution":"portable-test-candidate","temporary_auth_bypass_capable":true}"#,
        )
        .expect("write nested manifest");
        let link = root.0.with_extension("linked-root");
        assert!(create_directory_link(&root.0, &link));
        assert!(
            write_failure_receipt(
                &link.join("candidate"),
                9,
                StartupFailureCode::Webview2Unavailable,
                None,
            )
            .is_err()
        );
        assert!(!nested.join(FAILURE_RECEIPT_NAME).exists());
        remove_directory_link(&link);
    }

    #[cfg(unix)]
    fn create_directory_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn create_directory_link(target: &Path, link: &Path) -> bool {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(not(any(unix, windows)))]
    fn create_directory_link(_target: &Path, _link: &Path) -> bool {
        false
    }

    #[cfg(unix)]
    fn remove_directory_link(link: &Path) {
        let _ = fs::remove_file(link);
    }

    #[cfg(windows)]
    fn remove_directory_link(link: &Path) {
        let _ = fs::remove_dir(link);
    }

    #[cfg(not(any(unix, windows)))]
    fn remove_directory_link(_link: &Path) {}
}
