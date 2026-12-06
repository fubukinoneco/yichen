from __future__ import annotations

import ast
import json
import re
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def test_rust_workspace_contains_only_current_stage_crates() -> None:
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))

    assert workspace["workspace"]["members"] == [
        "crates/yichen-beichen-sidecar",
        "crates/yichen-component-realm",
        "crates/yichen-components",
        "crates/yichen-contracts",
        "crates/yichen-data-chart-renderer",
        "crates/yichen-file-native",
        "crates/yichen-file-worker",
        "crates/yichen-files",
        "crates/yichen-identity",
        "crates/yichen-instance-runtime",
        "crates/yichen-interconnect",
        "crates/yichen-journal",
        "crates/yichen-jobs",
        "crates/yichen-llm-toolbox",
        "crates/yichen-local-files",
        "crates/yichen-managed-sidecar",
        "crates/yichen-kernel",
        "crates/yichen-mod-store",
        "crates/yichen-notebook",
        "crates/yichen-platform-windows",
        "crates/yichen-platform-credentials",
        "crates/yichen-planning",
        "crates/yichen-postgres-runtime",
        "crates/yichen-postgres-win-spawn",
        "crates/yichen-process-native",
        "crates/yichen-runtime",
        "crates/yichen-resource",
        "crates/yichen-server",
        "crates/yichen-sqlite-native",
        "crates/yichen-standard-tools",
        "crates/yichen-tool-executor",
        "crates/yichen-tool-gateway",
        "crates/yichen-tool-registry",
        "crates/yichen-transfer",
        "crates/yichen-webview-native",
        "crates/yichen-xingshi-bridge",
        "crates/yichen-xingshi-runtime",
        "tools/ai-avatar-renderer-probe",
        "apps/yichen-desktop/src-tauri",
        "apps/yichen-maintenance",
        "apps/yichen-remote-client/src-tauri",
    ]


def test_only_audited_unsafe_workspace_boundaries_are_explicit() -> None:
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    assert workspace["workspace"]["lints"]["rust"]["unsafe_code"] == "forbid"

    unsafe_boundaries = {"yichen-webview-native", "yichen-postgres-win-spawn", "yichen-file-native",
                         "yichen-process-native", "yichen-sqlite-native"}
    for path in (ROOT / "crates").glob("*/Cargo.toml"):
        manifest = tomllib.loads(path.read_text(encoding="utf-8"))
        if manifest["package"]["name"] in unsafe_boundaries:
            assert manifest["lints"]["rust"]["unsafe_code"] == "allow"
        else:
            assert manifest["lints"]["workspace"] is True, path


def test_b142_dependency_policy_and_standard_tool_ownership_remain_explicit() -> None:
    policy = json.loads(
        (ROOT / "architecture/rust_dependency_policy.json").read_text(encoding="utf-8")
    )
    desktop_manifest = tomllib.loads(
        (ROOT / "apps/yichen-desktop/src-tauri/Cargo.toml").read_text(encoding="utf-8")
    )
    component_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/component_host.rs"
    ).read_text(encoding="utf-8")
    standard_tools = (ROOT / "crates/yichen-standard-tools/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert policy["composition_packages"] == [
        "yichen-desktop", "yichen-remote-client", "yichen-data-chart-renderer",
    ]
    assert policy["internal_dependencies"]["yichen-desktop"].count(
        "yichen-standard-tools"
    ) == 1
    assert "yichen-standard-tools" in desktop_manifest["dependencies"]
    assert "standard_component_dependencies" in component_host
    for package_id in (
        "yichen.collection",
        "yichen.operation_feedback",
        "yichen.system_file_picker",
        "yichen.text_editor",
    ):
        assert package_id not in component_host
    assert "pub fn standard_tool_packages" in standard_tools
    assert "pub fn standard_component_dependencies" in standard_tools

    source_root = ROOT / "apps/yichen-desktop-ui/src"
    assert (source_root / "app/activity-context.ts").is_file()
    assert (source_root / "app/activity-projection.ts").is_file()
    assert (
        source_root / "components/resources/resource-activity-selection.ts"
    ).is_file()
    for retired_path in (
        source_root / "core/activity-context.ts",
        source_root / "core/activity-projection.ts",
        source_root / "core/activity-selection.ts",
    ):
        assert not retired_path.exists()


def test_kernel_inherits_workspace_build_and_lint_policy() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-kernel/Cargo.toml").read_text(encoding="utf-8")
    )

    package = manifest["package"]
    assert package["name"] == "yichen-kernel"
    assert package["version"]["workspace"] is True
    assert package["edition"]["workspace"] is True
    assert manifest["lints"]["workspace"] is True


def test_contract_crate_has_no_platform_or_business_dependencies() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-contracts/Cargo.toml").read_text(encoding="utf-8")
    )

    assert manifest["package"]["name"] == "yichen-contracts"
    assert set(manifest["dependencies"]) == {
        "serde",
        "serde_json",
        "sha2",
        "ts-rs",
        "url",
    }
    assert manifest["dependencies"]["serde_json"] == "1"
    assert manifest["dependencies"]["ts-rs"] == {
        "version": "=11.1.0",
        "optional": True,
    }
    assert manifest["features"] == {"typescript": ["dep:ts-rs"]}
    assert "dev-dependencies" not in manifest
    assert manifest["lints"]["workspace"] is True


def test_component_manifest_is_path_free_and_semver_checked_outside_contracts() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-components/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (ROOT / "crates/yichen-contracts/src/component.rs").read_text(
        encoding="utf-8"
    )
    validator = (ROOT / "crates/yichen-components/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {
        "semver",
        "serde",
        "serde_json",
        "sha2",
        "uuid",
        "yichen-contracts",
    }
    assert manifest["dependencies"]["semver"] == "=1.0.28"
    assert "ComponentRenderTarget" in contract
    assert "HostBuiltin" in contract
    assert "TrustedLocalBundle" in contract
    assert "Declarative" in contract
    assert "deny_unknown_fields" in contract
    assert "script_path" not in contract
    assert "entrypoint" not in contract
    assert "source_url" not in contract
    assert "VersionReq::parse" in validator
    assert "std::fs" not in validator
    assert "tauri" not in validator.lower()


def test_component_registry_derives_trust_from_local_source_and_blocks_remote_code() -> None:
    source = (ROOT / "crates/yichen-components/src/registry.rs").read_text(
        encoding="utf-8"
    )

    assert "SystemRelease" in source
    assert "TrustedLocal" in source
    assert "DeclarativeLocal" in source
    assert "RemoteSourceRejected" in source
    assert 'component_id.starts_with("yichen.")' in source
    assert "OwnershipChanged" in source
    assert "SystemComponentRemoval" in source
    assert "source_hash == self.source_hash" in source
    assert "checked_add(1)" in source
    assert "std::fs" not in source
    assert "std::process" not in source


def test_component_instances_are_backend_owned_and_dependency_gated() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/component.rs").read_text(
        encoding="utf-8"
    )
    source = (ROOT / "crates/yichen-components/src/instance.rs").read_text(
        encoding="utf-8"
    )

    assert "pub struct ComponentInstanceCreateRequest" in contract
    request_shape = contract.split("pub struct ComponentInstanceCreateRequest", 1)[1].split(
        "}", 1
    )[0]
    assert "instance_id" not in request_shape
    assert "person_id" not in request_shape
    assert "workspace_id" not in request_shape
    assert "Uuid::new_v4()" in source
    assert "ComponentInstancePolicy::Singleton" in source
    assert "ComponentInstancePolicy::Multi" in source
    assert "ComponentInstancePolicy::Limited" in source
    assert "ComponentInstanceState::BlockedDependency" in source
    assert "Mutex<InstanceStore>" in source
    assert "std::fs" not in source
    assert "std::process" not in source


def test_component_view_binding_has_one_backend_active_view_per_desktop() -> None:
    source = (ROOT / "crates/yichen-components/src/view_binding.rs").read_text(
        encoding="utf-8"
    )
    frontend = (
        ROOT / "apps/yichen-desktop-ui/src/windows/window-state.ts"
    ).read_text(encoding="utf-8")

    assert "struct ActiveViewKey" in source
    assert "instance_id: String" in source
    assert "desktop_session_id: String" in source
    assert "active: Mutex<BTreeMap<ActiveViewKey, ComponentViewBinding>>" in source
    assert "resolve_active_view" in source
    assert "reconcile_instances" in source
    assert "componentWindowFromBinding" in frontend
    assert 'kind: "component_view"' in frontend
    assert "std::fs" not in source
    assert "std::process" not in source


def test_standard_text_editor_uses_one_registered_package_with_narrow_plain_entry() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-standard-tools/Cargo.toml").read_text(encoding="utf-8")
    )
    provider = (ROOT / "crates/yichen-standard-tools/src/lib.rs").read_text(
        encoding="utf-8"
    )
    contract = (ROOT / "crates/yichen-contracts/src/standard_text.rs").read_text(
        encoding="utf-8"
    )
    frontend_registry = (
        ROOT / "apps/yichen-desktop-ui/src/tools/standard-tool-registry.ts"
    ).read_text(encoding="utf-8")
    frontend_text_editor = (
        ROOT / "apps/yichen-desktop-ui/src/tools/standard-tools/text-editor.ts"
    ).read_text(encoding="utf-8")
    frontend_plain_text_editor = (
        ROOT / "apps/yichen-desktop-ui/src/tools/standard-tools/text-editor-plain.ts"
    ).read_text(encoding="utf-8")
    frontend_text_metadata = (
        ROOT / "apps/yichen-desktop-ui/src/tools/standard-tools/text-editor-metadata.ts"
    ).read_text(encoding="utf-8")
    frontend_package = json.loads(
        (ROOT / "apps/yichen-desktop-ui/package.json").read_text(encoding="utf-8")
    )

    assert set(manifest["dependencies"]) == {"serde_json", "yichen-contracts"}
    assert 'TEXT_EDITOR_PACKAGE_ID: &str = "yichen.text_editor"' in provider
    assert "YichenToolExecutionMode::FrontendOnly" in provider
    assert "TextEditorSubmission" in contract
    assert "RevisionedWritePrecondition" in contract
    assert frontend_registry.count('from "./standard-tools/text-editor.js"') == 1
    assert "standardTextEditorTool" in frontend_registry
    assert "requireStandardTextEditorTool" in frontend_registry
    assert (
        'TEXT_EDITOR_FRONTEND_PACKAGE_ID = "yichen.text_editor"'
        in frontend_text_metadata
    )
    assert "renderer: TextEditorTool" in frontend_text_editor
    assert "createBuffer: createPlainTextEditorBuffer" in frontend_text_editor
    assert "createBuffer: createPlainTextEditorBuffer" in frontend_plain_text_editor
    assert 'from "../text-editor/text-editor.js"' not in frontend_plain_text_editor
    assert "renderer:" not in frontend_plain_text_editor
    assert (
        'featureSlices: Object.freeze(["text.plain"])'
        in frontend_plain_text_editor
    )
    assert "DocumentImport" not in contract
    assert "DocumentExport" not in contract
    assert "Object.freeze" in frontend_text_editor
    assert frontend_package["dependencies"]["lexical"] == "0.46.0"
    assert frontend_package["dependencies"]["@lexical/react"] == "0.46.0"


def test_system_file_picker_uses_native_dialog_and_returns_only_opaque_references() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/system_file_picker.rs"
    ).read_text(encoding="utf-8")
    adapter = (
        ROOT / "apps/yichen-desktop-ui/src/tools/system-file-picker.ts"
    ).read_text(encoding="utf-8")
    platform_adapter = (
        ROOT
        / "apps/yichen-desktop-ui/src/platform/system-file-picker-runtime.ts"
    ).read_text(encoding="utf-8")
    host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/file_picker.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    public_selection = contract.split("pub struct SystemFilePickerSelection", 1)[1].split(
        "}", 1
    )[0]
    public_item = contract.split("pub struct SystemFilePickerItem", 1)[1].split("}", 1)[0]
    assert "path" not in public_selection
    assert "path" not in public_item
    assert '@tauri-apps/plugin-dialog' not in adapter
    assert '@tauri-apps/plugin-dialog' in platform_adapter
    assert "openSystemDialog" in adapter
    assert "selected_paths" in adapter
    assert "canonicalize()" in host
    assert "SELECTION_TTL_MS" in host
    assert "person_id" in host
    assert "system_file_picker_register" in main
    assert "file_picker.clear()" in main


def test_controlled_file_references_hide_paths_and_recheck_allowed_roots() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-files/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (ROOT / "crates/yichen-contracts/src/file_reference.rs").read_text(
        encoding="utf-8"
    )
    files = (ROOT / "crates/yichen-files/src/lib.rs").read_text(encoding="utf-8")
    picker = (ROOT / "apps/yichen-desktop/src-tauri/src/file_picker.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {"getrandom", "yichen-contracts"}
    public_shape = contract.split("pub struct FileReference", 1)[1].split("}", 1)[0]
    assert "path" not in public_shape
    assert "person_id" not in public_shape
    assert "workspace_id" not in public_shape
    assert "pub struct ControlledFileRegistry" in files
    assert ".canonicalize()" in files
    assert "starts_with(&root.path)" in files
    assert "Component::ParentDir" in files
    assert "ReservedWindowsName" in files
    assert "std::env::current_dir" not in files
    picker_record = picker.split("struct SelectedPathRecord", 1)[1].split("}", 1)[0]
    assert "PathBuf" not in picker_record
    assert "register_user_selections" in picker
    assert "FileReferenceCapability::Read" in picker


def test_file_service_is_reference_only_bounded_and_atomically_committed() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/file_service.rs").read_text(
        encoding="utf-8"
    )
    service = (ROOT / "crates/yichen-files/src/service.rs").read_text(
        encoding="utf-8"
    )

    for request_name in (
        "FileReadRequest",
        "FileWriteRequest",
        "FileCopyRequest",
        "FileMoveRequest",
        "FilePreviewRequest",
    ):
        shape = contract.split(f"pub struct {request_name}", 1)[1].split("}", 1)[0]
        assert "path" not in shape
    assert "FILE_READ_MAX_BYTES: u32 = 1_048_576" in contract
    assert "FILE_DIRECT_MAX_BYTES: u64 = 67_108_864" in contract
    assert service.count("self.registry.resolve(") >= 6
    assert "create_new(true)" in service
    assert "file.sync_all()" in service
    assert "fs::rename(&temporary, target)" in service
    move_body = service.split("pub fn move_entry", 1)[1].split(
        "fn committed_result", 1
    )[0]
    assert "fs::rename" in move_body
    assert "fs::copy" not in move_body
    assert "remove_file(source" not in move_body
    assert "MAX_DIRECT_ENTRIES" in service
    assert "MAX_DIRECT_DEPTH" in service


def test_job_recovery_model_never_replays_unknown_side_effects() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-jobs/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (ROOT / "crates/yichen-contracts/src/job.rs").read_text(
        encoding="utf-8"
    )
    jobs = (ROOT / "crates/yichen-jobs/src/lib.rs").read_text(encoding="utf-8")

    assert set(manifest["dependencies"]) == {
        "postgres",
        "serde_json",
        "yichen-contracts",
        "yichen-postgres-runtime",
    }
    for state in (
        "PauseRequested",
        "CancelRequested",
        "Cancelled",
        "Interrupted",
    ):
        assert state in contract
    for policy in ("Idempotent", "Checkpointed", "NonReplayable"):
        assert policy in contract
    assert "current_step_id" in contract
    assert "checkpoint_ref" in contract
    job_record_shape = contract.split("pub struct JobRecord", 1)[1].split("}", 1)[0]
    assert "expected_revision" not in job_record_shape
    assert "ResumeIdempotentStep" in jobs
    assert "ResumeFromCheckpoint" in jobs
    assert "FailAndRequireNewRequest" in jobs
    non_replayable_branch = jobs.split("JobStepReplayPolicy::NonReplayable", 1)[1]
    assert "FailAndRequireNewRequest" in non_replayable_branch


def test_persistent_job_queue_serializes_claims_and_recovers_after_login() -> None:
    queue = (ROOT / "crates/yichen-jobs/src/queue.rs").read_text(encoding="utf-8")
    desktop_postgres = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    runtime_sources = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-postgres-runtime/src").glob("*.rs")
    )

    assert "CREATE TABLE IF NOT EXISTS yichen_jobs.queue" in queue
    assert "FOR UPDATE SKIP LOCKED" in queue
    assert "pg_advisory_xact_lock" in queue
    assert "lease_expires_at_unix_ms" in queue
    assert "recover_startup" in desktop_postgres
    assert "activate_workspace" in desktop_postgres
    assert "yichen_jobs.queue" not in runtime_sources


def test_job_executor_is_bounded_cooperative_and_handler_isolated() -> None:
    executor = (ROOT / "crates/yichen-jobs/src/executor.rs").read_text(
        encoding="utf-8"
    )
    queue = (ROOT / "crates/yichen-jobs/src/queue.rs").read_text(encoding="utf-8")

    assert "trait JobStepHandler: Send + Sync" in executor
    assert "JobHandlerRegistry" in executor
    assert "catch_unwind" in executor
    assert "JobWorkerPool" in executor
    assert "worker_count > executor.limits.max_concurrent" in executor
    assert "Condvar" in executor
    assert "safe_point" in executor
    assert "JobCleanupReason" in executor
    assert "request_pause" in queue
    assert "request_cancel" in queue
    assert "LeaseUpdate::Clear" in queue
    assert "thread::spawn" not in queue


def test_local_transfer_is_chunked_atomic_and_activated_only_after_login() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-transfer/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (ROOT / "crates/yichen-contracts/src/transfer.rs").read_text(
        encoding="utf-8"
    )
    transfer = (ROOT / "crates/yichen-transfer/src/lib.rs").read_text(
        encoding="utf-8"
    )
    storage = (ROOT / "crates/yichen-transfer/src/storage.rs").read_text(
        encoding="utf-8"
    )
    desktop_postgres = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "postgres",
        "serde",
        "serde_json",
        "yichen-contracts",
        "yichen-files",
        "yichen-jobs",
        "yichen-postgres-runtime",
    }
    assert "TRANSFER_CHUNK_BYTES: u32 = 1_048_576" in contract
    request_shape = contract.split("pub struct LocalTransferRequest", 1)[1].split(
        "}", 1
    )[0]
    assert "path" not in request_shape
    assert 'LOCAL_TRANSFER_STEP_OPERATION: &str = "transfer.local_copy"' in transfer
    assert ".yichen-transfer-" in transfer
    assert ".partial" in transfer
    assert "output.sync_all()" in transfer
    assert transfer.count("safe_point(") >= 3
    assert "source_fingerprint(source.as_path())? != initial" in transfer
    assert "fs::rename(&self.path, target)" in transfer
    assert transfer.index("temporary.commit(target.as_path())") < transfer.index(
        ".commit_created(&request.target_reference_id"
    )
    assert "CREATE TABLE IF NOT EXISTS yichen_transfer.local_requests" in storage
    assert "transfer_migration_set" in desktop_postgres
    assert desktop_postgres.index("job_migration_set()") < desktop_postgres.index(
        "transfer_migration_set()"
    )
    assert "thread::spawn" not in transfer.split("#[cfg(test)]", 1)[0]


def test_remote_transfer_resumes_from_durable_chunks_with_two_way_bounded_ui() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/transfer.rs").read_text(
        encoding="utf-8"
    )
    remote = (ROOT / "crates/yichen-transfer/src/remote.rs").read_text(
        encoding="utf-8"
    )
    transfer = (ROOT / "crates/yichen-transfer/src/lib.rs").read_text(
        encoding="utf-8"
    )
    storage = (ROOT / "crates/yichen-transfer/src/storage.rs").read_text(
        encoding="utf-8"
    )
    frontend = (
        ROOT / "apps/yichen-desktop-ui/src/components/jobs/job-center-view.tsx"
    ).read_text(encoding="utf-8")
    shell = (ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx").read_text(
        encoding="utf-8"
    )

    assert "TRANSFER_DEFAULT_CONCURRENCY: u32 = 2" in contract
    assert "trait RemoteChunkSource: Send + Sync" in remote
    assert "version_id" in remote
    assert "output.sync_data()" in remote
    assert "RemoteDownloadOutcome::Interrupted" in remote
    assert "checkpoint.fingerprint != fingerprint" in remote
    assert "remove_checkpoint_file" in remote
    assert "TransferConcurrencyGate" in transfer
    assert "while *active >= self.limit" in transfer
    assert "REMOTE_DOWNLOAD_STEP_OPERATION" in transfer
    assert "context.safe_point" in transfer
    assert "CREATE TABLE IF NOT EXISTS yichen_transfer.remote_checkpoints" in storage
    assert "expected_revision" in storage
    assert 'job.job_type.startsWith("transfer.")' in frontend
    assert "jobRuntime.control" in frontend
    assert "<JobCenterView transfersOnly />" in shell
    assert "reqwest" not in remote
    assert "hyper" not in remote


def test_resource_credential_schema_is_reference_only_and_extension_bounded() -> None:
    source = (ROOT / "crates/yichen-contracts/src/resource_credential.rs").read_text(
        encoding="utf-8"
    )
    contract = source.split("#[cfg(test)]", 1)[0]
    credential_shape = contract.split("pub struct ResourceCredential", 1)[1].split(
        "}", 1
    )[0]
    manifest_shape = contract.split("pub struct ResourceBoundaryManifest", 1)[
        1
    ].split("}", 1)[0]

    assert 'RESOURCE_CREDENTIAL_SCHEMA_ID: &str = "yichen.resource_credential"' in source
    assert 'RESOURCE_CREDENTIAL_FILE: &str = "credential.json"' in source
    assert 'RESOURCE_MANIFEST_FILE: &str = "manifest.json"' in source
    assert 'RESOURCE_CHECKSUMS_FILE: &str = "checksums.json"' in source
    assert "pub resource_id: u64" in credential_shape
    assert "pub credential_revision: u64" in credential_shape
    assert "pub primary_entry: String" in credential_shape
    assert "pub entries: Vec<ResourceBoundaryEntry>" in manifest_shape
    for forbidden in ("content", "body", "payload", "absolute_path"):
        assert forbidden not in credential_shape
        assert forbidden not in manifest_shape
    assert "serde_json::Value" not in contract
    assert "metadata_ref" in contract
    assert 'value.starts_with("extensions/")' in contract
    assert "RESOURCE_CREDENTIAL_MAX_TOTAL_EXTENSION_BYTES" in contract
    assert "validate_relative_ref" in contract
    assert "part == \"..\"" in contract
    assert "credential.extensions.get(namespace)" in contract
    assert "must cover only credential metadata files" in contract


def test_resource_credential_zip_is_bounded_revisioned_and_crash_recoverable() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-resource/Cargo.toml").read_text(encoding="utf-8")
    )
    resource = (ROOT / "crates/yichen-resource/src/lib.rs").read_text(
        encoding="utf-8"
    )
    files = (ROOT / "crates/yichen-files/src/lib.rs").read_text(encoding="utf-8")

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "postgres",
        "serde",
        "serde_json",
        "sha2",
        "zip",
        "yichen-contracts",
        "yichen-files",
        "yichen-llm-toolbox",
        "yichen-postgres-runtime",
    }
    assert manifest["dependencies"]["zip"]["default-features"] is False
    assert "CompressionMethod::Stored" in resource
    assert "MAX_PACKAGE_BYTES" in resource
    assert ".enclosed_name()" in resource
    assert "entry.compression() != CompressionMethod::Stored" in resource
    assert "read_package(path).map(|_| ())" in resource
    assert resource.index("write_and_verify(&temporary, package)") < resource.index(
        "fs::rename(target, &backup)"
    )
    assert "credential_revision != expected_revision.saturating_add(1)" in resource
    assert ".create_new(true)" in resource
    assert "STALE_LOCK_AGE" in resource
    assert "recover_backup" in resource
    assert "resolve_recovery_file" in files
    assert "FileReferenceCapability::Write" in files


def test_resource_boundary_preview_uses_selected_references_and_one_time_confirmation() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/resource_boundary.rs").read_text(
        encoding="utf-8"
    )
    planner = (ROOT / "crates/yichen-resource/src/planner.rs").read_text(
        encoding="utf-8"
    )
    desktop = (ROOT / "apps/yichen-desktop/src-tauri/src/resource.rs").read_text(
        encoding="utf-8"
    )
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    runtime = planner.split("#[cfg(test)]", 1)[0]
    request_shape = contract.split("pub struct ResourceBoundaryPreviewRequest", 1)[
        1
    ].split("}", 1)[0]

    assert "pub source_reference_ids: Vec<String>" in request_shape
    assert "path" not in request_shape
    assert "FileReferenceCapability::Read" in runtime
    assert "ResourceBoundaryKind::MultipleEntries" in runtime
    assert "ConfirmationRisk::Consequential" in runtime
    assert "requires_containerization" in runtime
    assert runtime.index(".remove(&request.binding.plan_id)") < runtime.index(
        "preview.binding != request.binding"
    )
    assert "read_dir" not in runtime
    assert "walkdir" not in runtime
    assert "fs::rename" not in runtime
    assert "fs::copy" not in runtime
    assert "identity.authentication_required" in desktop
    assert "FileAccessScope::new(person_id.to_owned(), None)" in desktop
    assert "resource_boundary_preview" in main
    assert "resource_boundary_confirm" in main
    logout = main.split("fn identity_logout", 1)[1].split("#[tauri::command]", 1)[0]
    cleanup = main.split("fn clear_identity_scoped_runtime_state", 1)[1].split(
        "fn main", 1
    )[0]
    assert logout.index("let previous_person") < logout.index("state.handle_logout")
    assert (
        "clear_identity_scoped_runtime_state(&app, previous_person.as_deref())"
        in logout
    )
    assert logout.index("advance_generation") < logout.index(
        "clear_identity_scoped_runtime_state"
    )
    assert logout.index("clear_identity_scoped_runtime_state") < logout.index(
        "schedule_authenticated_runtime_shutdown"
    )
    assert 'return Err("component.identity_cleanup_failed")' in logout
    for identity_scoped_clear in (
        "conversation_attachments.clear()",
        "file_picker.clear()",
        "resource.clear()",
        "resource_manager.clear()",
        "knowledge_review.clear()",
        "browser.release_all_surfaces(app)",
        "browser.clear()",
        "workspaces.clear()",
        "resource_use.clear_person_and_components(app, person_id)",
    ):
        assert identity_scoped_clear in cleanup


def test_resource_identity_is_local_monotonic_and_never_reused() -> None:
    storage = (ROOT / "crates/yichen-resource/src/storage.rs").read_text(
        encoding="utf-8"
    )
    resource = (ROOT / "crates/yichen-resource/src/lib.rs").read_text(
        encoding="utf-8"
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/resource_credential.rs"
    ).read_text(encoding="utf-8")
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    runtime = (
        ROOT / "crates/yichen-postgres-runtime/src/lib.rs"
    ).read_text(encoding="utf-8")

    assert "GENERATED ALWAYS AS IDENTITY PRIMARY KEY" in storage
    assert "state IN ('reserved', 'active', 'deleted', 'abandoned')" in storage
    assert "WHERE resource_id = $1 AND revision = $2 AND state = $5" in storage
    assert "MAX(resource_id)" not in storage
    adoption = storage.split("pub fn ensure_active_identity", 1)[1].split(
        "pub fn activate", 1
    )[0]
    assert "OVERRIDING SYSTEM VALUE" in adoption
    assert adoption.count("setval(") == 1
    assert "GREATEST(" in adoption
    assert "TRUNCATE" not in storage
    assert "reassign_imported_package" in resource
    assert "credential.resource_id = new_resource_id" in resource
    assert "credential.credential_revision = 1" in resource
    for forbidden in (
        "source_resource_id",
        "source_device_id",
        "source_workspace_id",
    ):
        assert forbidden not in contract
    activation = desktop.split("pub fn activate_workspace", 1)[1].split(
        "pub fn journal", 1
    )[0]
    migration_sets = desktop.split("fn workspace_migration_sets", 1)[1].split(
        "fn credential_from_secret", 1
    )[0]
    assert activation.index("ensure_workspace_database") < activation.index(
        "workspace_migration_sets"
    )
    assert migration_sets.index("resource_migration_set") < migration_sets.index(
        "xingshi_resource_migration_set"
    )
    assert activation.index("for migration in &migrations") < activation.index(
        "PostgresResourceIdentityStore::new"
    )
    assert "yichen_resource.identities" not in runtime


def test_external_collection_migration_stays_independent_and_is_activated() -> None:
    external_collection = (
        ROOT / "crates/yichen-resource/src/external_collection/postgres_store.rs"
    ).read_text(encoding="utf-8")
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    migration_sets = desktop.split("fn workspace_migration_sets", 1)[1].split(
        "fn credential_from_secret", 1
    )[0]
    external_migration = external_collection.split("#[cfg(test)]", 1)[0]

    assert migration_sets.index("resource_migration_set") < migration_sets.index(
        "external_collection_migration_set"
    )
    assert migration_sets.index("external_collection_migration_set") < migration_sets.index(
        "xingshi_resource_migration_set"
    )
    assert (
        'MigrationModuleId::new("yichen.resource.externalcollection")'
        in external_migration
    )
    assert (
        "CREATE TABLE IF NOT EXISTS yichen_resource.external_index_entries"
        in external_migration
    )
    assert "REFERENCES yichen_resource.identities" not in external_migration
    assert "REFERENCES yichen_resource.catalogs" not in external_migration


def test_resource_manager_discovers_suffix_credentials_and_refreshes_known_locations() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/resource_manager.rs").read_text(
        encoding="utf-8"
    )
    manager = (ROOT / "crates/yichen-resource/src/manager.rs").read_text(
        encoding="utf-8"
    )
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_manager.rs"
    ).read_text(encoding="utf-8")
    discovery = manager.split("fn discover", 1)[1].split(
        "fn read_discovered_resource", 1
    )[0]
    known_refresh = manager.split("fn refresh_known_resources_with_reader", 1)[
        1
    ].split("fn read_refreshed_resource", 1)[0]

    assert "pub absolute_path" not in contract
    assert "ResourceManagerIndexStatus" in contract
    assert "serializer.serialize_u8" in contract
    assert "RESOURCE_CREDENTIAL_ARCHIVE_FILE" in manager
    assert "is_credential_candidate" in discovery
    assert "fs::read_dir" in discovery
    assert "file_type.is_symlink()" in discovery
    assert "read_package(credential_path)" in manager
    assert "fs::read_dir" not in known_refresh
    assert 'Path::new(&known.credential_absolute_path)' in known_refresh
    assert "credential_stamp(credential_path)" in known_refresh
    assert 'Path::new(&known.absolute_folder_path)' in known_refresh
    assert "index_status_is_active(known.status)" in known_refresh
    assert "read_resource(known, credential_path" in known_refresh
    assert "retain_with_source_issue(" in known_refresh
    assert "ResourceManagerIndexStatus::Unavailable" in manager
    assert "refresh_known_catalog(" in desktop
    assert "ResourceManagerSnapshotKind::KnownCredentialRefresh" in desktop
    assert not (ROOT / "crates/yichen-resource/src/scanner.rs").exists()
    assert not (ROOT / "crates/yichen-contracts/src/resource_scan.rs").exists()


def test_resource_manager_catalog_persists_and_force_batches_advance_atomically() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/resource_manager.rs").read_text(
        encoding="utf-8"
    )
    storage = (ROOT / "crates/yichen-resource/src/storage.rs").read_text(
        encoding="utf-8"
    )
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_manager.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    staging = storage.split("pub fn stage_index_batch", 1)[1].split(
        "pub fn create_index_batch", 1
    )[0]

    for contract_name in (
        "ResourceManagerCatalogLoadResult",
        "ResourceManagerForceUpdateRequest",
        "ResourceManagerIndexBatch",
        "ResourceManagerIndexRun",
        "ResourceIndexDocument",
    ):
        assert contract_name in contract
    assert "CREATE TABLE IF NOT EXISTS yichen_resource.catalogs" in storage
    assert "CREATE TABLE IF NOT EXISTS yichen_resource.index_batches" in storage
    assert "FOR UPDATE" in staging
    assert "write_catalog_in_transaction" in staging
    assert "insert_index_batch_in_transaction" in staging
    assert staging.index("write_catalog_in_transaction") < staging.index(
        "insert_index_batch_in_transaction"
    ) < staging.index(".commit()")
    for command in (
        "resource_manager_catalog_load",
        "resource_manager_force_update",
        "resource_manager_pipeline_catalog",
    ):
        assert command in desktop
        assert f"resource_manager::{command}" in main
    assert "ResourceManagerIndexStatus::WaitingForChannel" in desktop
    assert "stage_index_batch(" in desktop


def test_resource_local_facts_use_only_bounded_file_metadata() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/resource_facts.rs").read_text(
        encoding="utf-8"
    )
    facts = (ROOT / "crates/yichen-resource/src/facts.rs").read_text(
        encoding="utf-8"
    )
    manager = (ROOT / "crates/yichen-resource/src/manager.rs").read_text(
        encoding="utf-8"
    )
    runtime = facts.split("#[cfg(test)]", 1)[0]
    shape = contract.split("pub struct ResourceLocalFacts", 1)[1].split("}", 1)[0]

    for forbidden in ("content", "body", "hash", "absolute_path", "path:"):
        assert forbidden not in shape
    assert "pub file_count: u64" in shape
    assert "pub directory_count: u64" in shape
    assert "pub total_size_bytes: u64" in shape
    assert "pub effective_modified_at_unix_ms: Option<u64>" in shape
    assert "MAX_FACT_ENTRIES" in runtime
    assert "MAX_FACT_DEPTH" in runtime
    assert "file_type.is_symlink()" in runtime
    assert "fs::metadata" in runtime
    assert ".created()" in runtime
    assert ".modified()" in runtime
    for forbidden in (
        "File::open",
        "fs::read(",
        "read_to_end",
        "read_to_string",
        "Sha256",
        "blake3",
    ):
        assert forbidden not in runtime
    assert "extract_local_facts" not in manager


def test_xingshi_resource_bridge_owns_index_and_single_primary_folder_tables() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-xingshi-bridge/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    bridge = (ROOT / "crates/yichen-xingshi-bridge/src/lib.rs").read_text(
        encoding="utf-8"
    )
    resource_manifest = tomllib.loads(
        (ROOT / "crates/yichen-resource/Cargo.toml").read_text(encoding="utf-8")
    )
    resource_source = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-resource/src").glob("*.rs")
    )
    postgres_runtime = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-postgres-runtime/src").glob("*.rs")
    )

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "postgres",
        "serde",
        "serde_json",
        "sha2",
        "yichen-contracts",
        "yichen-postgres-runtime",
    }
    assert "yichen-xingshi-bridge" not in resource_manifest["dependencies"]
    assert "resource_index_entries" not in resource_source
    assert "resource_virtual_folders" not in resource_source
    assert "resource_index_entries" not in postgres_runtime
    assert "CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_index_entries" in bridge
    assert "CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_virtual_folders" in bridge
    assert "CREATE TABLE IF NOT EXISTS yichen_xingshi.resource_virtual_memberships" in bridge
    assert "PRIMARY KEY (workspace_id, resource_id)" in bridge
    assert "XingshiResourceFactPort" in bridge
    assert "WHERE EXCLUDED.credential_revision >" in bridge
    assert "WITH RECURSIVE descendants" in bridge
    assert "FolderCycle" in bridge


def test_resource_explorer_reuses_standard_bounded_collection_queries() -> None:
    explorer = (
        ROOT / "crates/yichen-xingshi-bridge/src/explorer.rs"
    ).read_text(encoding="utf-8")
    contract = (
        ROOT / "crates/yichen-contracts/src/resource_explorer.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    assert "CollectionQueryRequest" in explorer
    assert "CollectionQueryResult" in explorer
    assert "CollectionViewKind::Tree" in explorer
    assert "CollectionViewKind::Table" in explorer
    assert "MAX_QUERY_CANDIDATES" in explorer
    assert "CANDIDATE_LIMIT" in explorer
    assert ".validate_with(&definition)" in explorer
    assert "resource_virtual_memberships" in explorer
    assert "fs::" not in explorer
    assert "path" not in contract.lower()
    assert "self.folder_id.is_some() && self.include_all_folders" in contract
    assert not (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_explorer.rs"
    ).exists()
    assert "resource_explorer_folders" not in main
    assert "resource_explorer_resources" not in main


def test_component_catalog_contains_only_the_planned_author_packages() -> None:
    package_root = ROOT / "components/system"
    assert sorted(path.name for path in package_root.iterdir() if path.is_dir()) == [
        "yichen.entry_wordbook",
        "yichen.inspiration_generator",
        "yichen.journal",
        "yichen.music_player",
        "yichen.reader",
        "yichen.video_player",
    ]

    components = (ROOT / "crates/yichen-components/src/lib.rs").read_text(
        encoding="utf-8"
    )
    host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/component_host.rs"
    ).read_text(encoding="utf-8")
    renderers = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/component-renderer-registry.tsx"
    ).read_text(encoding="utf-8")
    assert "legacy_manifests" not in host
    for retired in (
        "yichen.tasks",
        "yichen.resources",
        'component_id: "yichen.music"',
        "renderer.task_board",
        "renderer.resource_browser",
        "renderer.music_resource_view",
    ):
        assert retired not in components
        assert retired not in host
        assert retired not in renderers


def test_llm_job_status_is_a_default_system_surface_without_a_component_window() -> None:
    components = (ROOT / "crates/yichen-components/src/lib.rs").read_text(
        encoding="utf-8"
    )
    component_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/component_host.rs"
    ).read_text(encoding="utf-8")
    workspace_page = (
        ROOT / "apps/yichen-desktop/src-tauri/src/workspace_page.rs"
    ).read_text(encoding="utf-8")
    controller = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")
    desktop_shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    window_layer = (
        ROOT / "apps/yichen-desktop-ui/src/ui/window-layer.tsx"
    ).read_text(encoding="utf-8")
    status_view = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/jobs/llm-job-status-view.tsx"
    ).read_text(encoding="utf-8")
    job_runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/job-runtime.ts"
    ).read_text(encoding="utf-8")
    beichen_runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/beichen-runtime.ts"
    ).read_text(encoding="utf-8")
    desktop_main = (
        ROOT / "apps/yichen-desktop/src-tauri/src/main.rs"
    ).read_text(encoding="utf-8")
    doc = (ROOT / "00_project_guidance/modules/yichen_llm_toolbox.md").read_text(
        encoding="utf-8"
    )

    assert 'component_id: "yichen.llm_jobs".to_owned()' not in components
    assert "system_llm_job_status_manifest" not in components
    assert "system_candidate(system_llm_job_status_manifest())" not in component_host
    assert '("yichen.llm_jobs", "0.1.0")' not in workspace_page
    assert '"system.job_center"' in workspace_page
    assert '"system.llm_job_status"' not in workspace_page
    assert 'openComponent("yichen.llm_jobs", "yichen.llm_jobs.view.status")' not in controller
    assert "onOpenLlmJobStatus" not in desktop_shell
    assert 'target: "jobs"' in desktop_shell
    assert 'return "system.job_center"' in desktop_shell
    assert 'presentation="sidebar"' in desktop_shell
    assert 'presentation="full"' in desktop_shell
    assert 'renderer_id === "renderer.llm_job_status"' not in window_layer
    assert "runtime.list({ limit: 200 })" in status_view
    assert "runtime.workbenchDefaultRoute()" in status_view
    assert "runtime.systemResources()" in status_view
    assert "beichen.llmRoleStatus()" in status_view
    assert "自动刷新" in status_view
    assert "const [autoRefresh, setAutoRefresh] = useState(false)" in status_view
    assert "invokeDesktopCommand" not in status_view
    assert '"job_list"' in job_runtime
    assert '"llm_channel_list"' not in job_runtime
    assert '"system_resource_snapshot"' in job_runtime
    assert '"beichen_llm_role_status"' in beichen_runtime
    assert "system_resource_snapshot" in desktop_main
    assert "不为状态 UI 建立持续模型探测" in doc


def test_settings_integrates_personal_beichen_server_and_mod_surfaces_once() -> None:
    state = (ROOT / "apps/yichen-desktop-ui/src/app/app-state.ts").read_text(
        encoding="utf-8"
    )
    shell = (ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx").read_text(
        encoding="utf-8"
    )
    app = (ROOT / "apps/yichen-desktop-ui/src/App.tsx").read_text(encoding="utf-8")
    authenticated_desktop = (
        ROOT / "apps/yichen-desktop-ui/src/ui/authenticated-desktop.tsx"
    ).read_text(encoding="utf-8")
    embedding_doc = (
        ROOT / "00_project_guidance/modules/yichen_beichen_frontend_embedding.md"
    ).read_text(encoding="utf-8")
    shell_doc = (
        ROOT / "00_project_guidance/modules/yichen_desktop_system_shell.md"
    ).read_text(encoding="utf-8")

    assert "export type FullPageTarget =" in state
    for target in (
        "profile",
        "workspaces",
        "components",
        "resource_manager",
        "jobs",
        "downloads",
        "mods",
        "settings",
    ):
        assert f'| "{target}"' in state
    assert 'target === "settings"' in state
    assert 'activeSubpage === "settings"' in shell
    assert '<FullPageLayer title="易辰设置"' in shell
    for section in (
        "general",
        "appearance",
        "registry",
        "live2d",
        "pixel_room",
        "llm",
        "beichen",
    ):
        assert f'| "{section}"' in state
    settings_sections = state.split("export type SettingsSection =", 1)[1].split(
        ";", 1
    )[0]
    assert '| "network"' not in settings_sections
    assert '| "server"' not in settings_sections
    assert "易辰框架" in shell
    assert "服务器控制" in shell
    assert "北辰中枢" in shell
    assert "<ServerSettingsPanel" not in shell
    assert "ServerControlView" in shell
    assert '| "server_control"' in state
    assert "isLegacyServerSettingsSection" not in state
    assert "isLegacyServerSettingsSection" not in shell
    assert 'if (section === "network" || section === "server") return "yichen";' not in state
    assert "<BeichenSettingsPanel" in shell
    assert "<ModStorePanel" in shell
    assert "resolveSettingsSection" in shell
    assert "serverSettingsAvailable" not in shell
    assert 'import("./ui/authenticated-desktop.js")' in app
    assert "<DesktopShell" in authenticated_desktop
    assert "回环端口启动管理 HTTP 服务" in embedding_doc
    assert "设置子页面顶层只包含" in shell_doc
    assert "统一进入“服务器控制”" in shell_doc
    assert "模组商店是当前工作区页面" in shell_doc


def test_resource_preview_and_windows_location_open_stay_local_and_reference_bound() -> None:
    file_contract = (
        ROOT / "crates/yichen-contracts/src/file_service.rs"
    ).read_text(encoding="utf-8")
    file_registry = (ROOT / "crates/yichen-files/src/lib.rs").read_text(
        encoding="utf-8"
    )
    file_service = (ROOT / "crates/yichen-files/src/service.rs").read_text(
        encoding="utf-8"
    )
    location = (ROOT / "crates/yichen-resource/src/location.rs").read_text(
        encoding="utf-8"
    )
    windows = (
        ROOT / "crates/yichen-platform-windows/src/resource_location.rs"
    ).read_text(encoding="utf-8")
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource.rs"
    ).read_text(encoding="utf-8")

    assert "pub bytes: Vec<u8>" in file_contract
    assert "FILE_READ_MAX_BYTES" in file_contract
    assert "FilePreviewKind::Image" in file_service
    assert "FilePreviewKind::MediaMetadata" in file_service
    assert "issue_readonly_descendant" in file_registry
    descendant = file_registry.split("pub fn issue_readonly_descendant", 1)[1].split(
        "pub fn issue_confirmed_write_descendant", 1
    )[0]
    assert "FileReferenceCapability::Read" in descendant
    assert "FileReferenceCapability::Write" not in descendant
    assert "primary_relative_path: PathBuf" in location
    assert "absolute_path" not in location
    assert 'Command::new(executable)' in windows
    assert 'env::var_os("SystemRoot")' in windows
    assert "has_expected_explorer_parent" in windows
    assert 'OsStr::new("explorer.exe")' in windows
    assert ".spawn()" in windows
    assert "cmd.exe" not in windows
    assert "powershell" not in windows.lower()
    assert "identity.authentication_required" in desktop
    assert "ResourceAccessService" in desktop
    assert "WindowsResourceLocationOpener" in desktop


def test_resource_manager_refresh_is_explicit_and_direct_location_only() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/resource_manager.rs").read_text(
        encoding="utf-8"
    )
    manager = (ROOT / "crates/yichen-resource/src/manager.rs").read_text(
        encoding="utf-8"
    )
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_manager.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    ui = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx"
    ).read_text(encoding="utf-8")
    known_refresh = manager.split("fn refresh_known_resources_with_reader", 1)[
        1
    ].split("fn read_refreshed_resource", 1)[0]
    desktop_refresh = desktop.split("fn refresh_catalog", 1)[1].split(
        "pub fn clear", 1
    )[0]

    assert "ResourceManagerRefreshRequest" in contract
    assert "scan_scope_id" in contract
    assert "expected_generation" in contract
    assert "KnownCredentialRefresh" in contract
    assert "fs::read_dir" not in known_refresh
    assert "credential_stamp(credential_path)" in known_refresh
    assert "directory_modified_time" in known_refresh
    assert "index_status_is_active(known.status)" in known_refresh
    assert "read_resource(known, credential_path" in known_refresh
    assert "retain_with_source_issue(" in known_refresh
    assert "ResourceManagerIndexStatus::Unavailable" in manager
    assert 'RESOURCE_MANAGER_REFRESH_COMMAND: &str = "resource.manager_refresh"' in desktop
    assert "retain_readonly_directory_reference" not in desktop_refresh
    assert "refresh_known_catalog(" in desktop_refresh
    assert "resource_manager_refresh" in main
    assert "setAutoRefresh" in ui
    assert "refreshIntervalSeconds" in ui
    assert 'runtime.refresh({' in ui
    assert not (ROOT / "crates/yichen-contracts/src/resource_refresh.rs").exists()


def test_resource_index_authorization_is_query_scoped_confirmed_and_temporary() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/resource_index_authorization.rs"
    ).read_text(encoding="utf-8")
    planner = (
        ROOT / "crates/yichen-xingshi-bridge/src/authorization.rs"
    ).read_text(encoding="utf-8")
    explorer = (
        ROOT / "crates/yichen-xingshi-bridge/src/explorer.rs"
    ).read_text(encoding="utf-8")
    bridge = (ROOT / "crates/yichen-xingshi-bridge/src/lib.rs").read_text(
        encoding="utf-8"
    )
    desktop = (ROOT / "apps/yichen-desktop/src-tauri/src/resource.rs").read_text(
        encoding="utf-8"
    )
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    collection = (
        ROOT
        / "apps/yichen-desktop-ui/src/tools/collection/collection-view.tsx"
    ).read_text(encoding="utf-8")

    assert "RESOURCE_INDEX_AUTHORIZATION_MAX_ITEMS: usize = 10_000" in contract
    assert "UserConfirmedBatch" in contract
    assert "LlmDelegatedBatch" in contract
    assert "pub select_all_query: Option<ResourceExplorerListRequest>" in contract
    assert "ConfirmationRisk::Consequential" in contract
    assert "PLAN_LIFETIME_MS" in planner
    assert "BATCH_LIFETIME_MS" in planner
    assert ".remove(&request.binding.plan_id)" in planner
    assert "resolve_resource_selection" in planner
    assert "page: { ...query.page, cursor: null }" in collection
    assert "onSelectAllQuery" in collection
    assert "expected_revision" in explorer
    assert "page.revision" in explorer
    assert "resource_index_authorization_batches" in bridge
    assert "resource_index_authorization_items" in bridge
    create_batch = bridge.split("pub fn create_authorization_batch", 1)[1].split(
        "pub fn authorization_batch", 1
    )[0]
    assert ".transaction()" in create_batch
    assert ".commit()" in create_batch
    assert "expires_at_unix_ms" in create_batch
    assert "resource.index_authorization_plan" in desktop
    assert "resource.index_authorization_confirm" in desktop
    assert "resource_index_authorization_plan" in main
    assert "resource_index_authorization_confirm" in main
    for forbidden in ("permanent_approval", "approve_forever", "global_auto_approve"):
        assert forbidden not in contract.lower()
        assert forbidden not in planner.lower()


def test_resource_tools_are_local_read_only_and_progressively_disclosed() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-resource/Cargo.toml").read_text(encoding="utf-8")
    )
    tools = (ROOT / "crates/yichen-resource/src/tools.rs").read_text(
        encoding="utf-8"
    )
    locations = (ROOT / "crates/yichen-resource/src/location.rs").read_text(
        encoding="utf-8"
    )
    handlers = (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_tools.rs"
    ).read_text(encoding="utf-8")
    beichen = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(
        encoding="utf-8"
    )
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    assert "yichen-xingshi-bridge" not in manifest["dependencies"]
    for tool_id in (
        "yichen.resource.associated_preview",
        "yichen.resource.credential_read",
        "yichen.resource.facts_read",
        "yichen.resource.primary_preview",
    ):
        assert tool_id in tools
    assert "YichenToolSideEffect::Read" in tools
    assert "YichenToolWorkspaceScope::Personal" in tools
    assert "YichenToolIdentityKind::FormalDevice" in tools
    assert "TOOL_PREVIEW_MAX_BYTES" in tools
    assert "location_by_resource_id" in locations
    assert "issue_readonly_descendant" in tools
    assert "ResourceCredentialService::new" in tools
    assert ".inspect(" in tools
    assert "ResourceToolHandler" in handlers
    assert "FileAccessScope::new(context.actor_id.clone(), None)" in handlers
    assert "absolute_path" not in handlers
    assert "path:" not in handlers
    assert "struct BoundedToolAudit" in beichen
    assert "impl YichenToolAuditPort for BoundedToolAudit" in beichen
    assert "record.validate().is_err()" in beichen
    assert "self.records.len() == MAX_TOOL_AUDIT_RECORDS" in beichen
    assert "self.records.pop_front()" in beichen
    assert "self.records.push_back(record)" in beichen
    assert "install_desktop_tools" in beichen
    assert "resource_tool_package()" in beichen
    assert "component_tool_packages()" in beichen
    assert "desktop_base_tool_packages()" in beichen
    assert "let mut packages = vec![yichen_resource::resource_tool_package()]" in beichen
    assert "yichen_components::component_tool_packages()" in beichen
    assert "resource_tool_handlers(resource_service)" in beichen
    assert "component_tool_handlers(" in beichen
    assert main.index("DesktopIdentityState::new") < main.index(
        "install_desktop_tools"
    )
    for forbidden in (
        "yichen.resource.index",
        "yichen.resource.knowledge",
        "network_search",
    ):
        assert forbidden not in tools


def test_xingshi_pending_and_formal_knowledge_have_real_postgres_ownership() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/xingshi_knowledge.rs"
    ).read_text(encoding="utf-8")
    knowledge = (
        ROOT / "crates/yichen-xingshi-bridge/src/knowledge.rs"
    ).read_text(encoding="utf-8")
    postgres = (ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs").read_text(
        encoding="utf-8"
    )
    assert "XingshiKnowledgeSourceKind" in contract
    for source in ("Memory", "Resource", "User", "Network"):
        assert source in contract
    assert "pub resource_id: Option<u64>" in contract
    assert "pub credential_revision: Option<u64>" in contract
    assert "pub content_anchor: Option<String>" in contract
    assert "pub material_refs: Vec<String>" in contract
    assert "pub extensions: Value" in contract
    assert "CREATE TABLE IF NOT EXISTS yichen_xingshi.pending_knowledge" in knowledge
    assert "CREATE TABLE IF NOT EXISTS yichen_xingshi.knowledge_base" in knowledge
    assert 'MigrationModuleId::new("yichen.xingshi.knowledge")' in knowledge
    assert "REFERENCES yichen_xingshi.resource_index_entries" in knowledge
    assert "ON CONFLICT (workspace_id, candidate_key) DO NOTHING" in knowledge
    assert "pending_matches(&existing, submission)" in knowledge
    approve = knowledge.split("pub fn approve_pending", 1)[1].split(
        "pub fn reject_pending", 1
    )[0]
    assert ".transaction()" in approve
    assert "FOR UPDATE" in approve
    assert "insert_knowledge(&mut transaction" in approve
    assert "review_status='approved'" in approve
    assert ".commit()" in approve
    assert "sqlite" not in knowledge.lower()
    assert "xingshi_knowledge_migration_set" in postgres
    assert "PostgresXingshiKnowledgeStore" in postgres
    activation = postgres.split("pub fn activate_workspace", 1)[1].split(
        "pub fn journal", 1
    )[0]
    migration_sets = postgres.split("fn workspace_migration_sets", 1)[1].split(
        "fn credential_from_secret", 1
    )[0]
    assert migration_sets.index("xingshi_resource_migration_set") < migration_sets.index(
        "xingshi_knowledge_migration_set"
    )
    assert activation.index("for migration in &migrations") < activation.index(
        "PostgresXingshiKnowledgeStore::new"
    )


def test_xingshi_table_queries_reuse_the_standard_collection_end_to_end() -> None:
    query = (
        ROOT / "crates/yichen-xingshi-bridge/src/knowledge_query.rs"
    ).read_text(encoding="utf-8")
    explorer = (
        ROOT / "crates/yichen-xingshi-bridge/src/explorer.rs"
    ).read_text(encoding="utf-8")
    desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/xingshi_tables.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    frontend = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/xingshi/xingshi-tables-view.tsx"
    ).read_text(encoding="utf-8")
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/xingshi-table-runtime.ts"
    ).read_text(encoding="utf-8")
    collection = (
        ROOT / "apps/yichen-desktop-ui/src/tools/collection/collection-view.tsx"
    ).read_text(encoding="utf-8")

    assert "MAX_QUERY_CANDIDATES: i64 = 10_001" in query
    assert "finish_query" in query
    assert ".validate_with" in query
    assert "collection-query-{}-{revision}" in explorer
    assert "sqlite" not in query.lower()
    for command in (
        "xingshi.pending_knowledge_query",
        "xingshi.knowledge_base_query",
    ):
        assert command in desktop
        assert command in runtime
    handler = main.split("fn xingshi_pending_knowledge_query", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert handler.index("authenticated_workspace_id()") < handler.index(
        "xingshi_knowledge()"
    )
    assert "CollectionViewTool" in frontend
    for label in ("待审核知识", "正式知识"):
        assert label in frontend
    assert "资源索引" not in frontend
    assert "capabilities.filter" in collection
    assert "capabilities.sort" in collection


def test_xingshi_node_execution_is_published_bound_and_capability_gated() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/xingshi_execution.rs"
    ).read_text(encoding="utf-8")
    execution = (
        ROOT / "core/beichen_hub/xingshi_graph/execution.py"
    ).read_text(encoding="utf-8")
    beichen_sidecar = (ROOT / "core/beichen_hub/sidecar_application.py").read_text(
        encoding="utf-8"
    )
    beichen_desktop = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(
        encoding="utf-8"
    )
    workbench_sidecar = (
        ROOT / "core/yichen_llm_workbench/v2/sidecar_runtime.py"
    ).read_text(encoding="utf-8")
    workbench_desktop = (
        ROOT / "apps/yichen-desktop/src-tauri/src/llm_workbench.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    assert 'XINGSHI_NODE_EXECUTION_OPERATION: &str = "xingshi.node.execute"' in contract
    assert "XINGSHI_NODE_ARGUMENTS_MAX_BYTES: usize = 262_144" in contract
    assert "XingshiNodeExecutionStatus" in contract
    assert "get_published_graph(request.graph_id)" in execution
    assert "if not graph.enabled" in execution
    assert "if not node.callable_tools" in execution
    assert "request.capability_id not in node.callable_tools" in execution
    assert "self._registry.snapshot(work_mode, ControlMode.PROJECT)" in execution
    assert "self._executor.execute_ordered" in execution
    for forbidden in ("eval(", "exec(", "subprocess", "node.code_text"):
        assert forbidden not in execution
    assert (
        'XINGSHI_NODE_EXECUTION_OPERATION = "xingshi.node.execute"'
        in beichen_sidecar
    )
    assert "XingshiNodeExecutionService" in beichen_sidecar
    assert "execute_request_with_host_gateway" in beichen_desktop
    assert "impl XingshiNodeRuntimePort for DesktopBeichenState" in beichen_desktop
    assert "XINGSHI_NODE_EXECUTION_OPERATION" not in workbench_sidecar
    assert "XingshiNodeExecutionService" not in workbench_sidecar
    assert "XINGSHI_NODE_EXECUTION_OPERATION" not in workbench_desktop
    handler = main.split("fn xingshi_node_execute", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert handler.index("authenticated_person_id()") < handler.index(
        "xingshi_tables::execute_node"
    )
    assert handler.index("authenticated_workspace_id()") < handler.index(
        "xingshi_tables::execute_node"
    )


def test_automatic_resource_index_runner_is_retired_but_explicit_core_primitives_remain() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/xingshi_resource.rs"
    ).read_text(encoding="utf-8")
    bridge = (ROOT / "crates/yichen-xingshi-bridge/src/lib.rs").read_text(
        encoding="utf-8"
    )
    output = (ROOT / "crates/yichen-resource/src/index_output.rs").read_text(
        encoding="utf-8"
    )
    associated_output = (
        ROOT / "crates/yichen-resource/src/associated_output.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    manager = (ROOT / "crates/yichen-resource/src/manager.rs").read_text(
        encoding="utf-8"
    )

    assert "XingshiResourceIndexClaimRequest" in contract
    assert "XingshiResourceIndexCompletion" in contract
    assert "ResourceIndexOutputWriteRequest" in contract
    claim = bridge.split("pub fn claim_authorized_index_resource", 1)[1].split(
        "pub fn complete_index", 1
    )[0]
    assert ".transaction()" in claim
    assert "FOR UPDATE" in claim
    assert "item.consumed=false" in claim
    assert "SET consumed=true" in claim
    complete = bridge.split("pub fn complete_index", 1)[1].split(
        "pub fn fail_index", 1
    )[0]
    assert "index_status='indexed'" in complete
    assert "indexed_at_unix_ms" in complete
    assert "index_output_refs" in complete
    assert "last_index_run_id=$4" in complete
    assert "issue_confirmed_write_descendant" in associated_output
    assert "issue_confirmed_new_file_descendant" in associated_output
    assert 'relation_type: "xingshi.index_output"' in output
    assert "ResourceLocalFactExtractor" in associated_output
    assert not (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_indexing.rs"
    ).exists()
    assert "resource_index_run_next" not in main
    assert "XingshiResourceIndexRunRequest" not in contract
    assert "network.search" not in manager
    assert "ResourceManagerPackageLlmSemantics" in manager
    assert "LLMCoreGateway" not in manager


def test_incremental_resource_index_state_remains_available_without_an_automatic_runner() -> None:
    bridge = (ROOT / "crates/yichen-xingshi-bridge/src/lib.rs").read_text(
        encoding="utf-8"
    )
    facts = (ROOT / "crates/yichen-resource/src/facts.rs").read_text(
        encoding="utf-8"
    )

    submission = bridge.split("fn submit_one", 1)[1].split(
        "fn resource_select", 1
    )[0]
    assert "EXCLUDED.effective_modified_at_unix_ms >" in submission
    assert "EXCLUDED.credential_revision > yichen_xingshi.resource_index_entries.indexed_revision" not in submission
    claim = bridge.split("pub fn claim_authorized_index_resource", 1)[1].split(
        "pub fn complete_index", 1
    )[0]
    assert "'pending_index','update_required','failed'" in claim
    assert "THEN 'updating' ELSE 'indexing'" in claim
    assert 'item.relation_type == "xingshi.index_output"' in facts
    assert "excluded_index_outputs.contains(path)" in facts
    assert not (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_indexing.rs"
    ).exists()


def test_resource_parsing_contract_denies_unbounded_or_direct_binary_llm_reads() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/resource_parsing.rs"
    ).read_text(encoding="utf-8")
    planner = (ROOT / "crates/yichen-resource/src/parsing.rs").read_text(
        encoding="utf-8"
    )

    assert "RESOURCE_PARSE_MAX_SINGLE_FILE_BYTES" in contract
    assert "RESOURCE_PARSE_MAX_TOTAL_READ_BYTES" in contract
    assert "RESOURCE_PARSE_MAX_CHUNK_BYTES" in contract
    assert "ResourceParseContentMode::Utf8Text" in contract
    assert "!is_direct_text_media(value)" in contract
    assert "ResourceParseContentMode::ExternalExtractor" in contract
    assert 'self.relation_type.starts_with("xingshi.parse.")' in contract
    assert "std::str::from_utf8(&self.bytes)" in contract
    assert "ResourceParseBudgetLedger" in planner
    assert "max_single_file_bytes" in planner
    assert "max_total_read_bytes" in planner
    assert '"resource.parse.unsupported_metadata_only"' in planner
    for forbidden in ("content_hash", "sha256", "read_to_end"):
        assert forbidden not in planner


def test_generic_text_parse_uses_real_node_and_container_artifact_services() -> None:
    runner = (
        ROOT / "apps/yichen-desktop/src-tauri/src/resource_parsing.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    source = (ROOT / "crates/yichen-resource/src/parsing.rs").read_text(
        encoding="utf-8"
    )
    output = (ROOT / "crates/yichen-resource/src/parse_output.rs").read_text(
        encoding="utf-8"
    )
    shared_output = (
        ROOT / "crates/yichen-resource/src/associated_output.rs"
    ).read_text(encoding="utf-8")
    capabilities = (
        ROOT / "core/beichen_hub/xingshi_graph/capabilities.py"
    ).read_text(encoding="utf-8")
    designs = (
        ROOT / "core/beichen_hub/xingshi_graph/design_store.py"
    ).read_text(encoding="utf-8")

    assert 'capability_id: "xsy.text.segment"' in runner
    assert "segment_matches_source" in runner
    assert "ResourceTextSourceService" in runner
    assert "ResourceParseArtifactService" in runner
    assert 'relation_type: "xingshi.parse.text_segments"' in runner
    assert "FileService::new" in source
    assert "ResourceParseBudgetLedger" in source
    assert "String::from_utf8" in source
    assert "write_associated_output" in output
    assert "issue_confirmed_new_file_descendant" in shared_output
    assert "xsy.text.segment" in capabilities
    assert "DEFAULT_RESOURCE_TEXT_PARSE_DESIGN_ID" not in designs
    assert "default_resource_text_parse_design" not in designs
    handler = main.split("fn resource_text_parse_run", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert handler.index("authenticated_person_id()") < handler.index(
        "resource_parsing::run"
    )
    assert handler.index("authenticated_workspace_id()") < handler.index(
        "resource_parsing::run"
    )
    for forbidden in ("read_to_end", "content_hash", "application/octet-stream"):
        assert forbidden not in runner


def test_retired_resource_strategy_graphs_are_absent_from_xingshi() -> None:
    designs = (
        ROOT / "core/beichen_hub/xingshi_graph/design_store.py"
    ).read_text(encoding="utf-8")
    for retired in (
        "default_resource_index_design",
        "default_resource_text_parse_design",
        "default_novel_parse_design",
        "default_paper_parse_design",
        "novel_sequential_segments",
        "paper_text_segments",
    ):
        assert retired not in designs


def test_knowledge_review_is_a_confirmed_atomic_batch_separate_from_index_authority() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/xingshi_knowledge.rs"
    ).read_text(encoding="utf-8")
    store = (
        ROOT / "crates/yichen-xingshi-bridge/src/knowledge.rs"
    ).read_text(encoding="utf-8")
    review = (
        ROOT / "apps/yichen-desktop/src-tauri/src/xingshi_review.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    frontend = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/xingshi/xingshi-tables-view.tsx"
    ).read_text(encoding="utf-8")

    assert "XINGSHI_KNOWLEDGE_REVIEW_MAX_ITEMS: usize = 100" in contract
    assert "XingshiKnowledgeReviewPlan" in contract
    assert 'target_type != "xingshi.knowledge_review"' in contract
    assert "ResourceIndex" in contract
    assert "ResourceParse" in contract
    batch = store.split("pub fn review_batch", 1)[1].split(
        "pub(crate) fn client", 1
    )[0]
    assert ".transaction()" in batch
    assert "FOR UPDATE" in batch
    assert "insert_knowledge" in batch
    assert batch.rfind(".commit()") > batch.rfind("for item in &request.items")
    assert "resource_index_authorization" not in batch
    assert 'KNOWLEDGE_REVIEW_PLAN_COMMAND' in review
    assert "ConfirmationBinding" in review
    assert ".take()" in review
    assert "active.workspace_id != workspace_id" in review
    plan_handler = main.split("fn xingshi_knowledge_review_plan", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert plan_handler.index("authenticated_workspace_id()") < plan_handler.index(
        "review.plan"
    )
    assert "ConfirmationLayer" in frontend
    assert 'risk: "consequential"' in frontend
    assert "pending.revision" in frontend


def test_llm_knowledge_review_grants_are_single_use_or_bound_to_running_schedule_jobs() -> None:
    authorization = (
        ROOT / "crates/yichen-xingshi-bridge/src/knowledge_authorization.rs"
    ).read_text(encoding="utf-8")

    assert 'USER_TARGET_TYPE: &str = "xingshi.knowledge_review_llm"' in authorization
    assert 'SCHEDULED_JOB_TYPE: &str = "xingshi.knowledge_review_schedule"' in authorization
    assert 'SCHEDULED_STEP_OPERATION: &str = "xingshi.knowledge_review"' in authorization
    assert "job.state == JobState::Running" in authorization
    assert "job.current_step_id" in authorization
    assert ".remove(authorization_id)" in authorization
    assert "request_candidates != grant.candidates" in authorization
    assert "now_unix_ms > grant.summary.expires_at_unix_ms" in authorization
    assert "USER_GRANT_MAX_LIFETIME_MS" in authorization
    assert "SCHEDULED_GRANT_MAX_LIFETIME_MS" in authorization
    assert "review_authorized" in authorization
    assert authorization.index("gate.consume") < authorization.index("self.review_batch(request)")
    for forbidden in ("permanent", "always_allow", "background_poll"):
        assert forbidden not in authorization


def test_llm_channel_projection_contains_no_persona_prompt_or_credentials() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-llm-toolbox/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (ROOT / "crates/yichen-contracts/src/llm_channel.rs").read_text(
        encoding="utf-8"
    )
    registry = (ROOT / "crates/yichen-llm-toolbox/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {
        "jsonschema",
        "serde",
        "serde_json",
        "sha2",
        "yichen-contracts",
        "yichen-jobs",
    }
    assert "VecDeque<WaitingJob>" in registry
    assert "max_concurrent" in registry
    assert "ChannelAvailability::Cooldown" in registry
    assert "LlmChannelReservation" in registry
    forbidden = ("api_key", "prompt", "persona", "memory", "conversation")
    public_shapes = contract.lower()
    assert all(field not in public_shapes for field in forbidden)


def test_llm_workbench_publishes_the_v2_standard_task_port() -> None:
    standard_port = (
        ROOT / "core/yichen_llm_workbench/v2/standard_port_contracts.py"
    ).read_text(encoding="utf-8")
    runtime = (ROOT / "crates/yichen-llm-toolbox/src/runtime.rs").read_text(
        encoding="utf-8"
    )
    sidecar = (ROOT / "core/yichen_llm_workbench/v2/sidecar_runtime.py").read_text(
        encoding="utf-8"
    )
    desktop = (ROOT / "apps/yichen-desktop/src-tauri/src/llm_workbench.rs").read_text(
        encoding="utf-8"
    )
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    for operation in ("llm.task.submit", "llm.task.get", "llm.task.list"):
        assert operation in standard_port
    assert "trait LlmPrivateRequestStore" in runtime
    assert "context.safe_point" in runtime
    assert "WorkbenchV2TaskPort" in sidecar
    assert "StandardTaskCallerGrant" in sidecar
    assert "request.operation.startswith(\"llm.task.\")" in sidecar
    assert "caller_grant" not in sidecar.split("def handle(", 1)[1]
    assert "core.beichen_hub" not in sidecar
    assert "core.llm_core" not in sidecar
    assert '"llm.task.list"' in desktop
    assert '"llm.task.get"' in desktop
    assert "llm_workbench_task_list" in main
    assert "llm_workbench_task_get" in main


def test_job_center_controls_are_revision_bound_and_workbench_route_is_v2_backed() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/job.rs").read_text(
        encoding="utf-8"
    )
    queue = (ROOT / "crates/yichen-jobs/src/queue.rs").read_text(encoding="utf-8")
    desktop_jobs = (
        ROOT / "apps/yichen-desktop/src-tauri/src/jobs.rs"
    ).read_text(encoding="utf-8")
    frontend = (
        ROOT / "apps/yichen-desktop-ui/src/components/jobs/job-center-view.tsx"
    ).read_text(encoding="utf-8")

    assert "pub expected_revision: u64" in contract
    assert "ORDER BY updated_at_unix_ms DESC" in queue
    assert "request_pause" in desktop_jobs
    assert "request_cancel" in desktop_jobs
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    assert "system_job_status_workbench_channels" not in main
    assert "system_job_status_workbench_default_route" in main
    assert "llm_channel_list" not in main
    assert "jobRuntime.workbenchDefaultRoute" in frontend
    assert "jobRuntime.control" in frontend


def test_yichen_tool_contracts_are_prompt_independent_and_fail_closed() -> None:
    source = (ROOT / "crates/yichen-contracts/src/yichen_tool.rs").read_text(
        encoding="utf-8"
    )
    contract_source = source.split("#[cfg(test)]", 1)[0]

    for shape in (
        "YichenToolPackage",
        "YichenToolDefinition",
        "YichenToolDisclosureBinding",
        "YichenToolCallRequest",
        "YichenToolConfirmationRequest",
        "YichenToolCallResult",
        "YichenToolAuditRecord",
    ):
        assert f"struct {shape}" in contract_source
    assert "llm_name" not in contract_source
    assert "prompt_template" not in contract_source
    assert "BeichenGateway" in source
    assert '"is required for Beichen gateway calls"' in source
    assert '"destructive tools require confirmation"' in source
    assert '"routine tools cannot require confirmation"' in source
    assert '"must equal the serialized output size"' in source


def test_tool_registry_is_isolated_deterministic_and_rechecks_visibility() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-tool-registry/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = (ROOT / "crates/yichen-tool-registry/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "jsonschema",
        "serde",
        "serde_json",
        "sha2",
        "yichen-contracts",
    }
    assert manifest["dependencies"]["yichen-contracts"] == {
        "path": "../yichen-contracts"
    }
    assert "checked_add(1)" in source
    assert "source_hash == self.source_hash" in source
    assert "current.catalog != request.catalog" in source
    assert "visible_provider_modules" in source
    assert "required_permissions" in source
    assert "DisclosureExpired" in source
    assert "self.disclosures.clear()" in source
    assert "std::fs" not in source
    assert "tauri" not in source.lower()
    assert "postgres" not in source.lower()


def test_tool_executor_rechecks_authorization_confirmation_schema_and_audit() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-tool-executor/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = (ROOT / "crates/yichen-tool-executor/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "jsonschema",
        "serde_json",
        "sha2",
        "yichen-contracts",
        "yichen-tool-registry",
    }
    assert manifest["dependencies"]["jsonschema"] == {
        "version": "=0.46.6",
        "default-features": False,
    }
    assert "registry.resolve_call(authorization, request, now)" in source
    assert "authorized_again(&definition, authorization)" in source
    assert "schema_accepts(&definition.input_schema" in source
    assert "schema_accepts(&definition.output_schema" in source
    assert "pending_confirmations" in source
    assert 'target_type: "yichen.tool_call"' in source
    assert "YichenToolAuditOutcome::ExecutionStarted" in source
    assert '"tool.audit_completion_unavailable"' in source
    assert "std::fs" not in source
    assert "tauri" not in source.lower()
    assert "postgres" not in source.lower()


def test_tool_gateway_keeps_catalog_execution_and_host_scope_in_rust() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-tool-gateway/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = (ROOT / "crates/yichen-tool-gateway/src/lib.rs").read_text(
        encoding="utf-8"
    )
    sidecar = (ROOT / "core/beichen_hub/capabilities/yichen_gateway.py").read_text(
        encoding="utf-8"
    )
    desktop_host = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "jsonschema",
        "serde_json",
        "yichen-contracts",
        "yichen-tool-executor",
        "yichen-tool-registry",
    }
    assert "YichenToolCallOrigin::BeichenGateway" in source
    assert "actor_id: context.actor_id.clone()" in source
    assert "workspace_id: context.workspace_id.clone()" in source
    assert "approved_confirmation" in source
    assert "std::fs" not in source
    assert "postgres" not in source.lower()
    yichen_llm_names = {
        line.split('llm_name="', 1)[1].split('"', 1)[0]
        for line in sidecar.splitlines()
        if 'llm_name="yichen_' in line
    }
    assert yichen_llm_names == {
        "yichen_describe_tool",
        "yichen_get_task",
        "yichen_invoke_tool",
        "yichen_search_tools",
    }
    handler_calls = [
        node for node in ast.walk(ast.parse(sidecar))
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
    ]
    gateway_operations = {
        node.args[1].id for node in handler_calls
        if node.func.id == "_GatewayHandler" and len(node.args) >= 2
        and isinstance(node.args[1], ast.Name)
    }
    assert {"SEARCH_OPERATION", "TASK_OPERATION"} <= gateway_operations
    assert any(node.func.id == "_CurrentToolDescribeHandler" for node in handler_calls)
    describe_handler = sidecar.split("class _CurrentToolDescribeHandler", 1)[1].split(
        "\nclass ", 1
    )[0]
    assert "_resolve_current_tool_arguments(" in describe_handler
    describe_resolution = sidecar.split("def _resolve_current_tool_arguments(", 1)[1].split(
        "\ndef ", 1
    )[0]
    assert "_request_host_gateway(" in describe_resolution
    assert "DESCRIBE_OPERATION" in describe_resolution
    assert "_validate_tool_describe_host_response(" in describe_resolution
    assert "handler=invoke" in sidecar
    assert "guard=invoke" in sidecar
    for operation in ("SEARCH", "DESCRIBE", "PREPARE", "INVOKE", "TASK"):
        assert f"YICHEN_TOOL_GATEWAY_{operation}_OPERATION =>" in desktop_host
    assert "YichenToolDefinition" not in sidecar


def test_identity_crypto_is_isolated_behind_one_adapter_crate() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-identity/Cargo.toml").read_text(encoding="utf-8")
    )
    source = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-identity/src").glob("*.rs")
    )

    assert set(manifest["dependencies"]) == {
        "argon2",
        "base64ct",
        "chacha20poly1305",
        "ed25519-dalek",
        "getrandom",
        "serde",
        "serde_json",
        "sha2",
        "zeroize",
    }
    assert manifest["dependencies"]["argon2"]["version"] == "=0.5.3"
    assert manifest["dependencies"]["ed25519-dalek"]["version"] == "=2.2.0"
    assert manifest["dependencies"]["chacha20poly1305"]["version"] == "=0.10.1"
    assert manifest["dependencies"]["getrandom"] == "=0.3.4"
    assert manifest["dependencies"]["serde_json"] == "=1.0.149"
    assert manifest["dependencies"]["sha2"] == "=0.10.9"
    assert manifest["dependencies"]["zeroize"] == "=1.9.0"
    assert "argon2id-v19" in source
    assert "xchacha20-poly1305" in source
    assert "yichen.signature.v1" in source
    assert "println!(" not in source
    assert "tracing::" not in source
    assert "log::" not in source
    secret_source = (ROOT / "crates/yichen-identity/src/secret.rs").read_text(
        encoding="utf-8"
    )
    assert "#[derive" not in secret_source

    forbidden = {"argon2", "chacha20poly1305", "ed25519-dalek", "zeroize"}
    for path in (ROOT / "crates").glob("*/Cargo.toml"):
        if path.parent.name == "yichen-identity":
            continue
        crate_manifest = tomllib.loads(path.read_text(encoding="utf-8"))
        assert forbidden.isdisjoint(crate_manifest.get("dependencies", {})), path


def test_local_identity_profile_uses_person_scoped_portable_references() -> None:
    source = (ROOT / "crates/yichen-identity/src/profile.rs").read_text(
        encoding="utf-8"
    )

    assert 'const PROFILE_FILE_NAME: &str = "profile.json"' in source
    assert 'ensure_descendant_owned(\n                &identity_directory,\n                "browser-profile"' in source
    assert 'ensure_descendant_owned(&identity_directory, "layouts"' in source
    assert "personal_workspace_id" in source
    assert "workspace_database_key" in source
    assert "std::env::current_dir" not in source
    assert "cookie" not in source.lower()


def test_server_runtime_credential_is_workspace_bound_and_not_a_person_identity() -> None:
    source = (ROOT / "crates/yichen-identity/src/server_runtime.rs").read_text(
        encoding="utf-8"
    )

    assert 'format!("serverruntime.{credential_id}")' in source
    assert "ServerWorkspaceId" in source
    assert "ServerWorkspaceDatabaseKey" in source
    assert "RUNTIME_AAD_PREFIX" in source
    assert "validate_revocation_marker" in source
    assert "MaterialAuthenticationFailed" in source
    assert "PersonId" not in source
    assert "DeviceId" not in source
    assert "Member" not in source
    assert "sign_device" not in source
    assert "sign_root" not in source


def test_windows_platform_implements_identity_port_without_owning_domain() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-platform-windows/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-platform-windows/src").glob("*.rs")
    )

    assert set(manifest["dependencies"]) == {
        "yichen-platform-credentials",
        "sha2",
        "sysinfo",
        "yichen-contracts",
        "yichen-identity",
        "yichen-resource",
    }
    assert manifest["dependencies"]["yichen-platform-credentials"] == {
        "path": "../yichen-platform-credentials",
    }
    assert manifest["dependencies"]["yichen-identity"] == {
        "path": "../yichen-identity"
    }
    assert manifest["dependencies"]["sysinfo"] == {
        "version": "=0.36.1",
        "default-features": False,
        "features": ["system", "network"],
    }
    assert "pub use yichen_platform_credentials::WindowsProtectedSecretStore" in source
    assert "Motherboard::new()" in source
    neutral = (ROOT / "crates/yichen-platform-credentials/src/protected_secret_store.rs").read_text(encoding="utf-8")
    assert "impl ProtectedSecretStore for SystemProtectedSecretStore" in neutral
    assert 'SERVICE_NAME: &str = "yichen.protected.secret.v1"' in neutral
    assert "unsafe" not in source


def test_runtime_crate_exposes_ports_without_platform_dependencies() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-runtime/Cargo.toml").read_text(encoding="utf-8")
    )

    assert manifest["package"]["name"] == "yichen-runtime"
    assert set(manifest["dependencies"]) == {
        "semver",
        "serde",
        "serde_json",
        "sha2",
    }
    assert manifest["lints"]["workspace"] is True

    source = (ROOT / "crates/yichen-runtime/src/supervisor.rs").read_text(
        encoding="utf-8"
    )
    assert "std::process" not in source
    assert "tokio::process" not in source

    mode_source = (ROOT / "crates/yichen-runtime/src/mode.rs").read_text(
        encoding="utf-8"
    )
    assert "RuntimeMode::Personal" in mode_source
    assert "RuntimeMode::Server" in mode_source
    assert "RuntimeMode::Hybrid" in mode_source
    assert "runtime-mode.a.json" in mode_source
    assert "runtime-mode.b.json" in mode_source
    assert "tauri" not in mode_source.lower()


def test_managed_sidecar_owns_process_details_without_tauri_or_database_access() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-managed-sidecar/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-managed-sidecar/src").glob("*.rs")
    )

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "serde_json",
        "yichen-contracts",
        "yichen-runtime",
        "yichen-webview-native",
    }
    assert "std::process" in source
    assert "SidecarInboundFrame" in source
    assert "RestartBudget" in source
    assert "tauri" not in source.lower()
    assert "postgres" not in source.lower()
    assert "psycopg" not in source.lower()


def test_beichen_sidecar_is_only_a_profile_compatibility_wrapper() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-beichen-sidecar/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-beichen-sidecar/src").glob("*.rs")
    )

    assert set(manifest["dependencies"]) == {
        "serde_json",
        "yichen-managed-sidecar",
        "yichen-runtime",
    }
    assert "ManagedSidecarProfile::new" in source
    assert '"beichen.sidecar"' in source
    assert '"beichen-sidecar-bootstrap.v2"' in source
    assert "Command::new" not in source


def test_desktop_activates_beichen_only_after_authentication_and_stops_on_logout() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    adapter = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(
        encoding="utf-8"
    )

    assert "IdentityAuthPhase::Authenticated" in main
    assert "mode.personal_beichen_available()" in main
    assert "tauri::async_runtime::spawn_blocking" in main
    assert "authenticated_runtime_generation_is_current" in main
    assert "DesktopAuthenticatedRuntimeWarmupState" in main
    assert 'Err("beichen.personal_mode_required")' in main
    assert "beichen.deactivate_until(yichen_runtime::StopReason::UserRequest" in main
    assert "beichen.deactivate(yichen_runtime::StopReason::ModeChange)" in main
    exit_command = main.split("fn desktop_exit_confirm(", 1)[1].split(
        "struct DesktopAuthenticatedRuntimeWarmupState", 1
    )[0]
    postgres_shutdown = main.split("fn shutdown_authenticated_postgres", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert "app.state::<DesktopBeichenState>().shutdown();" in exit_command
    assert "shutdown_authenticated_postgres(&app);" in exit_command
    assert "postgres.shutdown();" in postgres_shutdown
    assert exit_command.index("DesktopBeichenState>().shutdown()") < exit_command.index(
        "shutdown_authenticated_postgres(&app)"
    ) < exit_command.index("app.exit(0)")
    assert "YICHEN_BEICHEN_RUNTIME_ROOT" in adapter
    assert "DataDirectory::BeichenSidecar" in adapter
    assert "person_id" in adapter
    main_entry = main.split("fn main()", 1)[1]
    assert ".activate_person(" not in main_entry
    login_command = main.split("fn identity_login(", 1)[1].split("#[tauri::command]", 1)[0]
    confirm_command = main.split("fn identity_confirm_backup(", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    for operation in ("create", "import", "login"):
        command = main.split(f"fn identity_{operation}(", 1)[1].split("#[tauri::command]", 1)[0]
        assert f"spawn_blocking(move || identity_{operation}_blocking(" in command
        assert command.index(f"state.prepare_{operation}(request)") < command.index(
            "complete_identity_auth_preparation"
        )
    publication = main.split("fn complete_identity_auth_preparation(", 1)[1].split(
        "fn finish_failed_identity_transition(", 1
    )[0]
    assert publication.index("publication.finish(") < publication.index("schedule_authenticated_runtime_warmup(")
    assert confirm_command.index(
        "state.handle_confirm_backup(request)?"
    ) < confirm_command.index("schedule_authenticated_runtime_warmup")
    assert "async fn identity_login(" in main
    assert "identity.authentication_worker_unavailable" in login_command
    assert "activate_person" not in login_command
    assert "activate_workspace" not in login_command
    warmup = main.split("fn schedule_authenticated_runtime_warmup(", 1)[1].split(
        "fn warm_authenticated_beichen", 1
    )[0]
    assert "warm_authenticated_interconnect" in warmup
    assert "warm_authenticated_llm_workbench" in warmup
    coordinator = warmup.split("fn schedule_authenticated_runtime_warmup_for_person(", 1)[1].split(
        "fn workbench_startup_scope_is_current", 1
    )[0]
    assert coordinator.index("warm_authenticated_postgres(") < coordinator.index("warm_authenticated_beichen(")
    assert "&mut |worker_generation|" in coordinator
    assert "schedule_workbench_from_shared_owner(" in coordinator
    assert "warm_authenticated_llm_workbench(" not in coordinator
    scope = warmup.split("fn workbench_startup_scope_is_current(", 1)[1].split(
        "fn schedule_workbench_from_shared_owner(", 1
    )[0]
    assert "StartupStage::Postgres] == StartupStatus::Ready" in scope
    assert "scope.profile.workspace_database_key()" in scope
    assert "check_interconnect_scope(scope)" in scope
    assert "personal_beichen_available() == Ok(true)" in scope
    schedule, worker = warmup.split("fn schedule_workbench_from_shared_owner(", 1)[1].split(
        "fn warm_authenticated_llm_workbench(", 1
    )
    assert "owner.worker_generation == worker_generation" in schedule
    assert "&scope.epoch" in schedule
    assert schedule.index("StartupStatus::Loading") < schedule.index("tauri::async_runtime::spawn_blocking")
    assert "YICHEN-LLM-WORKBENCH-WARMUP-FAILED" in schedule
    assert "current.is_same_worker(&furnace)" in worker
    assert worker.index("if !shared_worker_is_current()") < worker.index("workbench.activate_person(person_id)")
    barrier = adapter.split("fn publish_shared_services_before_cognition(", 1)[1].split(
        "fn publish_shared_services(", 1
    )[0]
    assert barrier.index("self.publish_shared_services(") < barrier.index("notify(worker_generation)")
    assert "async fn beichen_conversation_history_list(" in main
    assert "async fn beichen_conversation_history_messages(" in main
    assert main.count("beichen.conversation_history_worker_unavailable") == 2
    logout_command = main.split("fn identity_logout(", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert logout_command.index("state.revoke_for_logout(request)") < logout_command.index(
        "advance_generation"
    ) < logout_command.index("clear_identity_scoped_runtime_state(")
    mode_change = main.split("fn runtime_mode_change(", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert "reconcile_beichen_for_runtime_mode" in mode_change


def test_capability_registry_projection_is_identity_bound_and_uses_real_gateway_contracts() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    registry = (
        ROOT / "apps/yichen-desktop/src-tauri/src/capability_registry.rs"
    ).read_text(encoding="utf-8")

    warmup = main.split("fn warm_authenticated_beichen(", 1)[1].split(
        "fn authenticated_runtime_generation_is_current", 1
    )[0]
    cleanup = main.split("fn clear_identity_scoped_runtime_state(", 1)[1].split(
        "fn record_identity_cleanup_failure", 1
    )[0]
    assert "apply_person_snapshot(&registry, &beichen, &person_id)" in warmup
    assert "clear_person_projection(&beichen)" in cleanup
    assert "snapshot.refreshed_at_unix_ms.is_none()" in registry
    assert "clear_capability_registry_prompt" in registry
    assert (
        registry.count("apply_if_current(registry, beichen, &person_id, &snapshot)")
        == 3
    )
    assert "yichen.workbench.task_submit" in registry
    assert "yichen.workbench.task_cancel" in registry
    assert "yichen_describe_tool" in registry
    assert "yichen_invoke_tool" in registry
    assert "父对话无需轮询等待" in registry
    assert "{{yichen.dynamic.ai_avatar.current_model_control}}" in registry
    assert "module_commands(module_id) 查询" not in registry
    refresh = registry.split("\npub fn refresh(", 1)[1].split(
        "pub fn update_exposure", 1
    )[0]
    assert ".activate_person(" not in refresh
    assert "workbench.control_snapshot" in "".join(refresh.split())
    assert "workbench.llm_channels" not in refresh
    auto_refresh = main.split("fn auto_refresh_authenticated_capability_registry(", 1)[1].split(
        "\nfn ", 1
    )[0]
    assert "workbench.readiness(person_id)" in auto_refresh
    assert "readiness.person_id != person_id" in auto_refresh
    assert "let workbench_available = readiness.available" in auto_refresh
    assert "authenticated_runtime_generation_is_current" in auto_refresh
    assert "workbench.llm_channels" not in auto_refresh
    registry_provider = registry.split('module_id: "system.capability_registry"', 1)[1].split(
        "},", 1
    )[0]
    assert "CAPABILITY_REGISTRY_PROVIDER_MODULE" in registry_provider
    assert "YichenCapabilityAvailability::Available" in registry_provider
    assert 'module_id: "system.page_insight"' not in registry
    assert 'provider_modules: &["module.page_insight"]' not in registry
    assert '"system.page_insight" => &[' not in registry
    assert "page_screenshot：获取当前活跃页面截图引用" not in registry
    workbench_tools = (ROOT / "apps/yichen-desktop/src-tauri/src/workbench_tools.rs").read_text(
        encoding="utf-8"
    )
    beichen = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(
        encoding="utf-8"
    )
    for source in (workbench_tools, beichen, main):
        assert "page_insight_tool_package" not in source
        assert "PageInsightContext" not in source
        assert "last_page_context" not in source
    assert "yichen.agent_control.page_capture" in registry


def test_page_insight_cached_module_is_retired_during_registry_load() -> None:
    registry = (ROOT / "apps/yichen-desktop/src-tauri/src/capability_registry.rs").read_text(
        encoding="utf-8"
    )
    migration = registry.split("fn migrate_legacy_module_entries(", 1)[1].split(
        "fn is_passive_room_module", 1
    )[0]
    compact = "".join(migration.split())
    assert 'capability_entry_id(YichenCapabilityKind::Module,"system.page_insight")' in compact
    assert 'entry.kind!=YichenCapabilityKind::Module' in compact
    assert 'entry.source_id!="system.page_insight"' in compact
    assert "entry_id!=&retired_page_insight_entry_id" in compact
    assert "CAPABILITY_ONLY_MODULE_CATALOG" not in migration
    load = registry.split("fn load_store(", 1)[1].split("fn remove_retired_channel_cache", 1)[0]
    assert load.index("migrate_legacy_module_entries(&mut store)?") < load.index(
        "person.snapshot.validate().is_err()"
    )
    unit_test = registry.split(
        "fn page_insight_registry_migration_is_precise_in_memory_and_idempotent()", 1
    )[1].split("#[test]", 1)[0]
    assert "migrate_legacy_module_entries(&mut store)" in unit_test
    assert '"module.system_vision_control"' in unit_test
    assert '"module.custom_unknown"' in unit_test
    assert '"component.system_page_insight"' in unit_test
    assert "fs::" not in unit_test
    assert "persist_store" not in unit_test


def test_desktop_binds_conversation_identity_and_projects_sidecar_events() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    identity = (ROOT / "apps/yichen-desktop/src-tauri/src/auth.rs").read_text(
        encoding="utf-8"
    )

    assert "fn authenticated_person_id(" in identity
    assert '"actor_id": person_id' in main
    assert '"conversation.send"' not in main.split("serde_json::json!", 1)[1].split(
        "});", 1
    )[0]
    assert '.get("text")' in main
    assert '.get("status")' in main
    assert "event.payload.clone()" not in main
    assert "beichen_conversation_send" in main
    assert "beichen_conversation_cancel" in main
    conversation_send = main.split("fn beichen_conversation_send(", 1)[1].split(
        "fn beichen_conversation_cancel(", 1
    )[0]
    assert 'payload["context_text"] = serde_json::json!(conversation.context_text)' in conversation_send
    assert (
        'payload["context_attachments"] = serde_json::json!(sidecar_context_attachments)'
        in conversation_send
    )
    assert 'if !repair_mode {' in conversation_send
    assert ".chain(&conversation.context_attachments)" in conversation_send
    assert ".split_off(visible_attachment_count)" in conversation_send
    assert (
        "!sidecar_attachments.is_empty() || !sidecar_context_attachments.is_empty()"
        in conversation_send
    )
    assert "user_attachments: conversation.attachments" in conversation_send


def test_beichen_frontend_url_is_authenticated_and_bound_to_the_active_process() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/beichen_frontend.rs").read_text(
        encoding="utf-8"
    )
    native_frontend = (ROOT / "core/beichen_hub/native_frontend.py").read_text(
        encoding="utf-8"
    )
    adapter = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(
        encoding="utf-8"
    )
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    assert 'strip_prefix("http://127.0.0.1:")' in contract
    assert 'BEICHEN_FRONTEND_EMBED_PATH: &str = "/settings#access_token="' in contract
    assert "split_once(BEICHEN_FRONTEND_EMBED_PATH)" in contract
    assert 'f"{self.url}/settings#access_token={self.access_token}"' in native_frontend
    assert "token.len() == 64" in contract
    assert 'field("url", &"[REDACTED]")' in contract
    assert "operating_system_pid" in adapter
    assert "frontend_embed_info" in adapter
    embed_command = main.split("fn beichen_frontend_embed_info(", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert ".authenticated_person_id()?" in embed_command
    assert '.ok_or("identity.authentication_required")?' in embed_command
    assert "beichen_frontend_embed_info" in main


def test_data_root_resolution_never_uses_current_working_directory() -> None:
    source = (ROOT / "crates/yichen-runtime/src/data_root.rs").read_text(
        encoding="utf-8"
    )

    assert "std::env::current_dir" not in source
    assert 'program_root.join("data")' in source
    assert "may_replace_during_program_update" in source
    assert "CopyVerifyThenSwitch" in source


def test_postgres_runtime_owns_infrastructure_without_business_tables() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-postgres-runtime/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    source = "\n".join(
        path.read_text(encoding="utf-8")
        for path in (ROOT / "crates/yichen-postgres-runtime/src").glob("*.rs")
    )

    assert set(manifest["dependencies"]) == {
        "getrandom",
        "postgres",
        "sha2",
        "serde",
        "serde_json",
        "sysinfo",
        "yichen-contracts",
        "yichen-postgres-win-spawn",
        "yichen-runtime",
    }
    assert "resource_index_entries" not in source
    assert "pending_knowledge" not in source
    assert "schema_migrations" in source
    assert "listen_addresses = '127.0.0.1'" in source
    assert "scram-sha-256" in source
    assert "--pwfile=" in source

    cluster_source = (
        ROOT / "crates/yichen-postgres-runtime/src/cluster.rs"
    ).read_text(encoding="utf-8")
    assert "spawn_with_output" not in cluster_source
    assert "prepare_cluster_directory" in cluster_source
    assert "prepare_password_file" in cluster_source
    assert '.env_remove("PG_RESTRICT_EXEC")' in cluster_source

    process_source = (ROOT / "crates/yichen-postgres-runtime/src/process.rs").read_text(
        encoding="utf-8"
    )
    assert "yichen_postgres_win_spawn::spawn(&mut command)" in process_source
    restricted_spawn = (
        ROOT / "crates/yichen-postgres-win-spawn/src/restricted.rs"
    ).read_text(encoding="utf-8")
    restricted_spawn_api = (
        ROOT / "crates/yichen-postgres-win-spawn/src/lib.rs"
    ).read_text(encoding="utf-8")
    assert "spawn_with_output" not in restricted_spawn_api
    assert "spawn_with_restricted_token_and_output" not in restricted_spawn
    assert "DOMAIN_ALIAS_RID_POWER_USERS" in restricted_spawn
    assert "TokenDefaultDacl" in restricted_spawn
    assert "SE_LOCK_MEMORY_NAME" in restricted_spawn
    assert "SE_CHANGE_NOTIFY_NAME" in restricted_spawn
    assert "CREATE_SUSPENDED" in restricted_spawn
    assert "ResumeThread" in restricted_spawn
    assert "STARTUPINFOEXW" in restricted_spawn
    assert "PROC_THREAD_ATTRIBUTE_HANDLE_LIST" in restricted_spawn
    assert "EXTENDED_STARTUPINFO_PRESENT" in restricted_spawn
    assert "DISABLE_MAX_PRIVILEGE" not in restricted_spawn
    assert process_source.count(".kill(") == 1
    assert "fn terminate_and_reap(child: &mut Child)" in process_source
    assert "child.try_wait().ok().flatten().is_none()" in process_source
    assert "let _ = child.wait();" in process_source
    assert 'arg("fast")' in process_source
    assert 'arg("127.0.0.1")' in process_source
    assert 'env("PGPASSWORD"' in process_source
    assert "taskkill" not in process_source.lower()
    assert "max_attempts: 3" in process_source
    assert "window_ms: 60_000" in process_source
    assert "PostgresRuntimeStatusSummary" in process_source


def test_production_authors_exclude_retired_entries_and_keep_current_renderers() -> None:
    author_root = ROOT / "components/system"
    author_ids = {
        json.loads(path.read_text(encoding="utf-8"))["component_id"]
        for path in author_root.glob("*/component.json")
    }
    generated_renderers = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/generated-author-renderers.ts"
    ).read_text(encoding="utf-8")

    for component_id in (
        "yichen.journal",
        "yichen.entry_wordbook",
        "yichen.music_player",
        "yichen.video_player",
    ):
        assert component_id not in author_ids
        assert not (author_root / component_id).exists()
        assert f'componentId: "{component_id}"' not in generated_renderers
    for component_id in (
        "yichen.inspiration_generator",
        "yichen.reader",
        "yichen.research_reader",
    ):
        assert component_id in author_ids
        assert f'componentId: "{component_id}"' in generated_renderers


def test_component_instances_open_through_backend_and_postgres_starts_after_login() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    controller = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")
    component_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/component_host.rs"
    ).read_text(encoding="utf-8")
    layout_contract = (
        ROOT / "crates/yichen-contracts/src/desktop_layout.rs"
    ).read_text(encoding="utf-8")

    for operation in ("create", "login"):
        command = main.split(f"async fn identity_{operation}(", 1)[1].split(
            f"fn identity_{operation}_blocking(", 1
        )[0]
        worker = main.split(f"fn identity_{operation}_blocking(", 1)[1].split(
            "\n}\n", 1
        )[0]
        assert f"spawn_blocking(move || identity_{operation}_blocking(&app, request))" in command
        assert worker.index(f"state.prepare_{operation}(request)") < worker.index(
            "complete_identity_auth_preparation(app, preparation, transition, &trace_id)"
        )
        assert "schedule_authenticated_runtime_warmup" not in command
        assert "schedule_authenticated_runtime_warmup" not in worker
    publish = main.split("fn complete_identity_auth_preparation(", 1)[1].split(
        "\n}\n", 1
    )[0]
    assert publish.index("publication.finish(") < publish.index(
        "schedule_authenticated_runtime_warmup(app, &response)"
    )
    warmup = main.split("fn schedule_authenticated_runtime_warmup(", 1)[1].split(
        "\n}\n", 1
    )[0]
    assert "CommandOutcome::Succeeded" in warmup
    assert "authenticated_runtime_warmup_person_id(data)" in warmup
    warmup_identity = main.split("fn authenticated_runtime_warmup_person_id(", 1)[1].split(
        "\n}\n", 1
    )[0]
    assert "IdentityAuthPhase::Authenticated" in warmup_identity
    assert main.count("postgres.activate_workspace(") == 1

    catalog_open = controller.split("async function openCatalogComponent", 1)[1].split(
        "async function compensateUnmaterializedBinding", 1
    )[0]
    assert catalog_open.index("componentRuntime.catalog()") < catalog_open.index(
        "componentRuntime.list()"
    )
    assert catalog_open.index("componentRuntime.list()") < catalog_open.index(
        "componentRuntime.create("
    )
    assert catalog_open.index("componentRuntime.create(") < catalog_open.index(
        "componentRuntime.activate("
    )
    assert "registration.default_view_id || declared.default_view_id" in catalog_open
    assert '"yichen.journal"' not in catalog_open
    assert "embedded_author_manifests()" in component_host
    assert ".map(compile_author_manifest)" in component_host
    layout_window = layout_contract.split("pub struct DesktopLayoutWindow", 1)[1].split(
        "}", 1
    )[0]
    assert "business_object" not in layout_window
    assert "entry_id" not in layout_window


def test_journal_author_renderer_has_no_legacy_host_navigation_branch() -> None:
    components = (ROOT / "crates/yichen-components/src/lib.rs").read_text(
        encoding="utf-8"
    )
    app = (ROOT / "apps/yichen-desktop-ui/src/App.tsx").read_text(encoding="utf-8")
    shell = (ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx").read_text(
        encoding="utf-8"
    )
    window_layer = (
        ROOT / "apps/yichen-desktop-ui/src/ui/window-layer.tsx"
    ).read_text(encoding="utf-8")
    renderer_registry = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/component-renderer-registry.tsx"
    ).read_text(encoding="utf-8")
    controller = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")
    window_state = (
        ROOT / "apps/yichen-desktop-ui/src/windows/window-state.ts"
    ).read_text(encoding="utf-8")

    legacy_markers = [
        "legacy_system_journal_manifest",
        "renderer.journal_editor",
        "renderer.journal_reader",
        "renderer.journal_list",
        "yichen.journal.view.editor",
        "yichen.journal.view.reader",
        "yichen.journal.view.list",
        "onOpenJournalEntry",
        "onReadJournalEntry",
        "onCreateJournalEntry",
    ]
    for marker in legacy_markers:
        assert marker not in components
        assert marker not in app
        assert marker not in shell
        assert marker not in window_layer
        assert marker not in renderer_registry
        assert marker not in controller
    assert "generatedAuthorRendererDescriptors.map(defineAuthorRenderer)" in renderer_registry
    assert "renderer.yichen_journal_document" not in renderer_registry
    assert "resolveComponentRenderer" in window_layer
    assert 'type: "window.component_projection_materialized"' in controller
    assert "componentWindowFromBinding(binding)" not in controller
    materialization = window_state.split(
        'case "window.component_projection_materialized"', 1
    )[1].split('case "window.open"', 1)[0]
    assert "componentWindowFromBinding(action.binding)" in materialization
    assert 'action.binding.state !== "active"' in materialization
    assert 'action.binding.view_kind !== "window"' in materialization
    assert "action.binding.logical_desktop_id !== action.desktopId" in materialization
    assert "component-launchers" in shell
    assert "ModStorePanel" not in app


def test_notebook_native_storage_replaces_retired_journal_entrypoints() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/notebook.rs").read_text(
        encoding="utf-8"
    )
    adapter = (
        ROOT / "apps/yichen-desktop/src-tauri/src/notebook.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    assert not (ROOT / "apps/yichen-desktop/src-tauri/src/journal.rs").exists()
    assert "mod journal;" not in main
    for command in ("journal_create", "journal_get", "journal_save", "journal_delete"):
        assert f"fn {command}(" not in main
    assert "mod notebook;" in main
    assert "notebook::native_command(app, request).await" in main
    assert "notebook_native_command," in main
    assert ".manage(notebook_state)" in main
    assert "NotebookCommitRequest" in contract
    assert "NotebookCheckpointPutRequest" in contract
    assert "use yichen_notebook::{NotebookError, NotebookScope, NotebookStore, STORE_VERSION}" in adapter
    for command in (
        "notebook.inspect",
        "notebook.list",
        "notebook.get",
        "notebook.commit",
        "notebook.operation_get",
        "notebook.checkpoint_get",
        "notebook.checkpoint_put",
        "notebook.checkpoint_clear",
    ):
        assert f'"{command}"' in adapter


def test_standard_collection_is_bounded_paged_and_lazy_for_trees() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/collection.rs").read_text(
        encoding="utf-8"
    )
    state = (
        ROOT
        / "apps/yichen-desktop-ui/src/tools/collection/collection-state.ts"
    ).read_text(encoding="utf-8")
    view = (
        ROOT
        / "apps/yichen-desktop-ui/src/tools/collection/collection-view.tsx"
    ).read_text(encoding="utf-8")

    assert "pub page: PageRequest" in contract
    assert "pub page: PageEnvelope<CollectionRow>" in contract
    assert "COLLECTION_QUERY_MAX_PAGE_SIZE: u32 = 200" in contract
    assert "pub parent_id: Option<String>" in contract
    assert "page: { ...query.page, cursor: null }" in state
    assert "queryTreeChildren" in state
    assert "treePages[row.item_id] === undefined" in view
    assert "loadAll" not in state
    assert "loadAll" not in view


def test_operation_feedback_reuses_stable_error_confirmation_and_task_contracts() -> None:
    tools = (ROOT / "crates/yichen-standard-tools/src/lib.rs").read_text(
        encoding="utf-8"
    )
    feedback = (
        ROOT / "apps/yichen-desktop-ui/src/tools/operation-feedback.tsx"
    ).read_text(encoding="utf-8")

    assert "yichen.operation_feedback.confirmation" in tools
    assert "yichen.operation_feedback.form_validation" in tools
    assert "yichen.operation_feedback.task_progress" in tools
    assert "ErrorEnvelope" in feedback
    assert "FieldError" in feedback
    assert "TaskEnvelope<unknown>" in feedback
    assert "YichenToolConfirmationRequest" in feedback
    assert "request.binding" in feedback
    assert "setInterval" not in feedback
    assert "setTimeout" not in feedback


def test_layout_is_identity_bound_manual_and_cannot_restore_render_code() -> None:
    contract = (ROOT / "crates/yichen-contracts/src/desktop_layout.rs").read_text(
        encoding="utf-8"
    )
    host = (ROOT / "apps/yichen-desktop/src-tauri/src/layout.rs").read_text(
        encoding="utf-8"
    )
    auth = (ROOT / "apps/yichen-desktop/src-tauri/src/auth.rs").read_text(
        encoding="utf-8"
    )
    windows = (
        ROOT / "apps/yichen-desktop-ui/src/windows/window-state.ts"
    ).read_text(encoding="utf-8")
    controller = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")

    layout_window = contract.split("pub struct DesktopLayoutWindow", 1)[1].split(
        "}", 1
    )[0]
    assert "title" not in layout_window
    assert "render_target" not in layout_window
    assert "body" not in layout_window
    assert "authenticated_layout_directory" in auth
    assert "expected_revision" in host
    assert "layoutMode !== \"editing\"" in windows
    assert "layout.edit_cancelled" in windows
    assert "layout.save_succeeded" in windows
    assert "pendingLayoutWindows" in windows
    assert controller.count("desktopLayout.save(") == 1
    assert 'type: "layout.save_succeeded"' in controller
    assert "setInterval" not in controller
    layout_save = controller.split("async function saveLayout(", 1)[1].split(
        "function openCatalogComponent(", 1
    )[0]
    assert "setTimeout" not in layout_save


def test_remote_workspace_protocol_is_distinct_from_local_ipc() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/workspace_interconnect.rs"
    ).read_text(encoding="utf-8")
    local_command = (ROOT / "crates/yichen-contracts/src/command.rs").read_text(
        encoding="utf-8"
    )

    assert "pub struct RemoteRequestEnvelope" in contract
    assert "pub struct RemoteResponseEnvelope" in contract
    assert "pub struct RemoteHandshakeHello" in contract
    assert "pub struct RemoteHandshakeChallenge" in contract
    assert "RemoteRequestEffect::Mutation && self.idempotency.is_none()" in contract
    assert "CommandEnvelope" not in contract
    assert "RemoteRequestEnvelope" not in local_command


def test_interconnect_owns_pinned_tls13_and_one_shot_challenges() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-interconnect/Cargo.toml").read_text(encoding="utf-8")
    )
    tls = (ROOT / "crates/yichen-interconnect/src/tls.rs").read_text(
        encoding="utf-8"
    )
    challenge = (ROOT / "crates/yichen-interconnect/src/challenge.rs").read_text(
        encoding="utf-8"
    )

    assert set(manifest["dependencies"]) == {
        "rcgen",
        "rustls",
        "serde",
        "serde_json",
        "sha2",
        "yichen-contracts",
        "yichen-identity",
    }
    assert manifest["dependencies"]["rustls"]["version"] == "=0.23.41"
    assert manifest["dependencies"]["rcgen"]["version"] == "=0.13.2"
    assert 'with_protocol_versions(&[&rustls::version::TLS13])' in tls
    assert "FingerprintMismatch" in tls
    assert "with_custom_certificate_verifier" not in tls
    assert "TLS12" not in tls
    assert '.remove(&hello.handshake_id)' in challenge
    assert 'const SIGNATURE_DOMAIN: &str = "workspace.challenge"' in challenge
    assert "device.sign_device" in challenge
    assert "ed25519_dalek" not in challenge


def test_trusted_personal_devices_use_signed_bounded_trust_bundles() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/trusted_device.rs"
    ).read_text(encoding="utf-8")
    trusted = (
        ROOT / "crates/yichen-interconnect/src/trusted_device.rs"
    ).read_text(encoding="utf-8")

    public_contract = "\n".join(
        line
        for line in contract.split("#[cfg(test)]", 1)[0].lower().splitlines()
        if not line.strip().startswith("#[")
    )
    assert "private" not in public_contract
    assert "personaltrustbundle" in public_contract
    assert "trust_root_device_id" in public_contract
    assert "personaldevicerevocation" in public_contract
    assert "personalworkspacedescriptor" in public_contract
    assert "TrustedDeviceCapability::CreateExplicitTransferTask" in trusted
    assert "create_trusted_device_grant" in trusted
    assert "verify_trusted_device_grant" in trusted
    assert 'const TRUSTED_DEVICE_SIGNATURE_DOMAIN: &str = "workspace.devicetrust"' in trusted
    assert "issuer.sign_device" in trusted
    assert "issuer.device_public_key()" in trusted
    assert "issuer.person_id() != target.person_id()" in trusted
    assert "merge_personal_trust_bundles" in trusted
    assert "verify_personal_trust_bundle_with_local_rejections" in trusted
    assert "std::fs" not in trusted.split("#[cfg(test)]", 1)[0]
    assert "std::process" not in trusted.split("#[cfg(test)]", 1)[0]


def test_server_initialization_keeps_runtime_material_and_workspace_database_separate() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-server/Cargo.toml").read_text(encoding="utf-8")
    )
    initialization = (
        ROOT / "crates/yichen-server/src/initialization.rs"
    ).read_text(encoding="utf-8")
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/server_license.rs"
    ).read_text(encoding="utf-8")
    public_contract = "\n".join(
        line
        for line in contract.split("#[cfg(test)]", 1)[0].lower().splitlines()
        if not line.strip().startswith("#[")
    )

    assert set(manifest["dependencies"]) == {
        "base64ct",
        "postgres",
        "serde",
        "serde_json",
        "sha2",
        "subtle",
        "yichen-contracts",
        "yichen-identity",
        "yichen-interconnect",
        "yichen-postgres-runtime",
    }
    assert "ServerRuntimeCredentialService" in initialization
    assert "ServerRuntimeMaterialKind::ServerSigningKey" in initialization
    assert "ServerRuntimeMaterialKind::TlsPrivateKey" in initialization
    assert "SERVER_LICENSE_FILE" in initialization
    assert "commit_stage_and_activate" in initialization
    assert "fs::rename(stage_root, final_root)" in initialization
    assert "store.activate" in initialization
    assert "sign_root" not in initialization
    assert "root_signing" not in initialization
    assert "CREATE SCHEMA IF NOT EXISTS yichen_server" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.workspaces" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.owners" in store
    assert "person_id character(64) NOT NULL" in store
    assert "REFERENCES yichen_server.workspaces" in store
    assert "'provisioning', 'active'" in store
    assert "SELECT count(*) FROM yichen_server.workspaces" in store
    assert "password" not in public_contract
    assert "private" not in public_contract
    assert "database" not in public_contract


def test_registration_entry_is_isolated_limited_and_pending_only() -> None:
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-server/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/server_registration.rs"
    ).read_text(encoding="utf-8")
    registration = (
        ROOT / "crates/yichen-server/src/registration.rs"
    ).read_text(encoding="utf-8")
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )

    assert "sha2" in manifest["dependencies"]
    assert "pub struct ServerRegistrationApplicationClaims" in contract
    public_contract = contract.split("#[cfg(test)]", 1)[0].lower()
    public_claims = (
        public_contract.split(
            "pub struct serverregistrationapplicationclaims", 1
        )[1]
        .split("impl serverregistrationapplicationclaims", 1)[0]
    )
    assert "entry_secret" not in public_claims
    assert "password" not in public_claims
    assert "pub password_required: bool" in public_contract
    assert "private" not in public_contract
    assert "database" not in public_contract
    assert "person_id\", &self.person_id, 64" in contract
    assert "registration_entry_secrets" in store
    assert "registration_applications" in store
    assert "registration_security_events" in store
    assert "registration_open_device_unique" in store
    assert "status IN ('submitted', 'pending_review')" in store
    assert "RegistrationRateLimiter" in registration
    assert "hash_entry_secret" in registration
    assert "SecretBytes" in registration
    assert "verify_public(&person_id, &identity_public_key)" in registration
    assert "SignatureDomain::new(REGISTRATION_SIGNATURE_DOMAIN)" in registration
    assert "DeviceLicense::from_bytes" in registration
    forbidden_domains = [
        "yichen_resource",
        "yichen_llm",
        "yichen_components",
        "yichen_forum",
        "std::fs",
        "std::process",
    ]
    for forbidden in forbidden_domains:
        assert forbidden not in registration


def test_membership_review_issues_server_signed_cards_without_root_identity() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/server_membership.rs"
    ).read_text(encoding="utf-8")
    membership = (
        ROOT / "crates/yichen-server/src/membership.rs"
    ).read_text(encoding="utf-8")
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )

    assert "pub struct ServerMemberCardClaims" in contract
    assert "pub struct ServerMemberReviewRequest" in contract
    public_contract = contract.split("#[cfg(test)]", 1)[0].lower()
    assert "root" not in public_contract
    assert "private" not in public_contract
    assert "password" not in public_contract
    assert "database" not in public_contract
    assert "members_active_person_unique" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.members" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.member_devices" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.member_cards" in store
    assert "registration_applications" in membership
    assert "status = 'approved'" in membership
    assert "status = 'rejected'" in membership
    assert "ensure_owner_can_review" in membership
    assert 'const MEMBER_CARD_SIGNATURE_DOMAIN: &str = "server.membercard"' in membership
    assert "server_signing_key.sign" in membership
    assert "verify_member_card" in membership
    assert "sign_root" not in membership
    assert "root_identity" not in membership
    assert "DeviceLicense::from_bytes" not in membership


def test_short_sessions_require_member_card_device_challenge_and_expire() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/server_session.rs"
    ).read_text(encoding="utf-8")
    session = (ROOT / "crates/yichen-server/src/session.rs").read_text(
        encoding="utf-8"
    )
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )

    assert "pub struct ServerSessionCreateRequest" in contract
    public_contract = contract.split("#[cfg(test)]", 1)[0].lower()
    assert "password" not in public_contract
    assert "entry_secret" not in public_contract
    assert "private" not in public_contract
    assert "database" not in public_contract
    assert "CREATE TABLE IF NOT EXISTS yichen_server.short_sessions" in store
    assert "short_sessions_member_active_idx" in store
    assert "RemoteChallengeService" in session
    assert "verify_and_consume" in session
    assert "RemoteHandshakeIntent::MemberAuthentication" in session
    assert "verify_member_card" in session
    assert "verify_member_device_policy" in session
    assert "SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS" in session
    assert "state = 'expired'" in session
    assert "state = 'revoked'" in session
    assert "setInterval" not in session
    assert "std::thread" not in session


def test_workspace_catalog_unifies_local_device_and_server_entries_without_loading_private_data_early() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/workspace_catalog.rs"
    ).read_text(encoding="utf-8")
    host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/workspace_catalog.rs"
    ).read_text(encoding="utf-8")
    directory = (
        ROOT / "apps/yichen-desktop/src-tauri/src/workspace_directory.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    controller = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/workspace-runtime.ts"
    ).read_text(encoding="utf-8")

    assert "WorkspaceEntryKind" in contract
    assert "LocalPersonal" in contract
    assert "TrustedDevice" in contract
    assert "Server" in contract
    assert "WorkspaceConnectionState" in contract
    assert "SessionExpired" in contract
    assert "FingerprintChanged" in contract
    assert "MembershipRequired" in contract
    assert "identity.authentication_required" in host
    assert "authenticated_workspace_id" in host
    assert "WorkspaceEntryKind::LocalPersonal" in directory
    assert "WorkspaceConnectionState::Local" in directory
    assert "workspace_list" in main
    assert "workspace_switch" in main
    assert "workspaceRuntime.list()" in controller
    assert "private.ready" in controller and "workspaces" in controller
    assert "workspaces.entries.map" in shell
    assert "workspace-switcher-list" in shell
    assert "workspaceToolAvailable" in shell
    assert "workspaceConnectionLabel" in shell
    assert "invokeCommand = invokeDesktopCommand" in runtime
    assert "invokeCommand<WorkspaceListRequest, WorkspaceListResult>" in runtime
    assert "setInterval" not in runtime


def test_workspace_page_declaration_resolves_local_components_without_remote_code() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/workspace_page.rs"
    ).read_text(encoding="utf-8")
    host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/workspace_page.rs"
    ).read_text(encoding="utf-8")
    component_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/component_host.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    controller = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")
    workspace_view = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/workspaces/workspace-management-view.tsx"
    ).read_text(encoding="utf-8")
    component_catalog_model = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/component-catalog-model.ts"
    ).read_text(encoding="utf-8")
    server_control = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/server/server-control-view.tsx"
    ).read_text(encoding="utf-8")
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/workspace-page-runtime.ts"
    ).read_text(encoding="utf-8")

    public_contract = "\n".join(
        line
        for line in contract.split("#[cfg(test)]", 1)[0].lower().splitlines()
        if not line.strip().startswith("#[")
    )
    for forbidden in ("script", "source_url", "entrypoint", "code", "render_target"):
        assert re.search(rf"\b{re.escape(forbidden)}\b", public_contract) is None
    assert "WorkspaceFixedModuleKind" in contract
    assert "WorkspaceComponentSlot" in contract
    assert "WorkspaceMissingComponent" in contract
    assert "WorkspacePageAvailability" in contract
    assert "WorkspaceEntryKind" in contract
    assert "identity.authentication_required" in host
    assert "WorkspacePageResolution::Remote" in host
    assert "resolve_page" in host
    assert "ComponentWorkspaceApplicability::PersonalOnly" in host
    assert "ComponentWorkspaceApplicability::Universal" in host
    assert "expected_personal_components" in host
    assert "catalog_snapshot" in component_host
    assert "workspace_page" in main
    assert "workspacePageRuntime.get" in controller
    assert "workspacePage.fixed_modules.map" not in workspace_view
    assert "workspacePage.components.map" not in workspace_view
    assert "workspacePage.missing_components.map" not in workspace_view
    assert "workspacePage.components.map" in component_catalog_model
    assert "workspacePage.missing_components" in component_catalog_model
    server_content = server_control.split("function ServerContent(", 1)[1].split(
        "function ServerControlStatus", 1
    )[0]
    assert "<ServerContent" in server_control
    assert "snapshot.content.map((content)" in server_content
    assert "snapshot.roles.map((role)" in server_content
    assert "content.allowed_role_ids" in server_content
    assert "setContentAvailability" in server_control
    assert "invokeDesktopCommand<WorkspacePageRequest, WorkspacePageDeclaration>" in runtime
    assert "setInterval" not in runtime


def test_server_visibility_policy_uses_roles_targets_and_generation_not_file_acls() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/server_policy.rs"
    ).read_text(encoding="utf-8")
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )
    membership = (
        ROOT / "crates/yichen-server/src/membership.rs"
    ).read_text(encoding="utf-8")
    policy = (ROOT / "crates/yichen-server/src/policy.rs").read_text(
        encoding="utf-8"
    )
    access_policy = (ROOT / "crates/yichen-server/src/access_policy.rs").read_text(
        encoding="utf-8"
    )
    lib = (ROOT / "crates/yichen-server/src/lib.rs").read_text(encoding="utf-8")

    public_contract = "\n".join(
        line
        for line in contract.split("#[cfg(test)]", 1)[0].lower().splitlines()
        if not line.strip().startswith("#[")
    )
    for target_kind in (
        "FixedModule",
        "Component",
        "ResourceFolder",
        "ForumBoard",
        "Repository",
        "ServiceShortcut",
    ):
        assert target_kind in contract
    for forbidden in ("windows_acl", "chmod", "absolute_path", "file_permission"):
        assert forbidden not in public_contract
    assert "ServerRoleDefinition" in contract
    assert "ServerRoleKind" in contract
    assert "allowed_role_ids" in contract
    assert "ServerPolicyUpdateRequest" in contract
    assert "ServerVisibilityDecisionRequest" in contract
    assert "StaleSessionPolicy" in contract
    assert "CREATE TABLE IF NOT EXISTS yichen_server.policy_state" in store
    assert "CREATE TABLE yichen_server.server_roles" in store
    assert "ADD COLUMN primary_role_id" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.visibility_rules" in store
    assert "RENAME COLUMN allowed_group_ids_json TO allowed_role_ids_json" in store
    assert "primary_role_id" in membership
    assert "role_kind(" in membership
    assert "configure(" in policy
    assert "ensure_owner_can_configure" in policy
    assert "expected_policy_generation" in policy
    assert "advance_policy_generation(" in policy
    assert "SET policy_generation = policy_generation + 1" in access_policy
    assert "AND policy_generation = $2" in access_policy
    assert "UPDATE yichen_server.members" in access_policy
    assert "UPDATE yichen_server.short_sessions SET state = 'revoked'" in access_policy
    assert "decide(" in policy
    assert "StaleSessionPolicy" in policy
    assert "visibility_rules" in policy
    assert "role_is_allowed(&primary_role_id, &allowed_role_ids)" in policy
    assert "allowed_role_ids_json" in policy
    assert "allowed_group_ids_json" not in policy
    assert "pub(crate) fn role_is_allowed" in access_policy
    assert "PostgresPolicyStore" in lib
    for forbidden in ("std::fs", "std::process", "Command::new"):
        assert forbidden not in policy


def test_server_forum_is_internal_default_module_with_nested_replies_and_resource_quotes() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/server_forum.rs"
    ).read_text(encoding="utf-8")
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )
    forum = (ROOT / "crates/yichen-server/src/forum.rs").read_text(
        encoding="utf-8"
    )
    lib = (ROOT / "crates/yichen-server/src/lib.rs").read_text(encoding="utf-8")

    public_contract = "\n".join(
        line
        for line in contract.split("#[cfg(test)]", 1)[0].lower().splitlines()
        if not line.strip().startswith("#[")
    )
    assert "ServerForumBoard" in contract
    assert "ServerForumTag" in contract
    assert "ServerForumThreadSummary" in contract
    assert "ServerForumPost" in contract
    assert "parent_post_id" in contract
    assert "quote_post_id" in contract
    assert "ServerForumResourceQuote" in contract
    assert "DeletedPendingReview" in contract
    for forbidden in ("upload", "download", "absolute_path", "file_bytes", "attachment"):
        assert forbidden not in public_contract
    assert "CREATE TABLE IF NOT EXISTS yichen_server.forum_settings" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.forum_boards" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.forum_tags" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.forum_threads" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.forum_posts" in store
    assert "CREATE TABLE IF NOT EXISTS yichen_server.forum_trash" in store
    assert "short_sessions" in forum
    assert "policy_state" in forum
    assert "visibility_rules" in forum
    assert "target_kind = 'forum_board'" in forum
    assert "list_boards" in forum
    assert "create_thread" in forum
    assert "reply(" in forum
    assert "PostgresForumStore" in lib
    for forbidden in ("std::fs", "std::process", "Command::new"):
        assert forbidden not in forum


def test_server_forum_admin_ops_are_owner_only_and_keep_boards_tags_review_simple() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/server_forum.rs"
    ).read_text(encoding="utf-8")
    forum = (ROOT / "crates/yichen-server/src/forum.rs").read_text(
        encoding="utf-8"
    )
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )

    assert "ServerForumSettingsChangeRequest" in contract
    assert "ServerForumBoardCreateRequest" in contract
    assert "ServerForumBoardMergeRequest" in contract
    assert "ServerForumTagCreateRequest" in contract
    assert "ServerForumTrashReviewRequest" in contract
    assert "set_enabled_and_content_access" in forum
    assert "create_board" in forum
    assert "merge_board" in forum
    assert "create_tag" in forum
    assert "review_trash" in forum
    assert "ensure_owner_can_manage" in forum
    assert "forum_settings" in forum
    assert "merged_into_board_id" in store
    assert "review_state IN ('pending', 'confirmed', 'restored')" in store
    assert "server_roles" in forum
    assert "role_is_allowed" in forum
    assert "target_kind, target_id, allowed_role_ids_json" in forum
    assert "allowed_group_ids_json" not in forum
    for forbidden in ("std::fs", "std::process", "windows_acl", "attachment"):
        assert forbidden not in forum


def test_server_workspace_page_exposes_forum_and_settings_as_declarative_modules_only() -> None:
    page = (ROOT / "crates/yichen-server/src/workspace_page.rs").read_text(
        encoding="utf-8"
    )
    lib = (ROOT / "crates/yichen-server/src/lib.rs").read_text(encoding="utf-8")

    assert "PostgresServerWorkspacePageStore" in page
    assert "WorkspacePageDeclaration" in page
    assert "WorkspaceEntryKind::Server" in page
    assert "WorkspaceFixedModuleKind::Forum" in page
    assert "forum_settings" in page
    assert "short_sessions" in page
    assert "policy_state" in page
    assert "StalePolicy" in page
    assert "server.forum" in page
    assert "server.settings" not in page
    assert "WorkspaceModuleServiceMode::WorkspaceService" in page
    assert "WorkspaceComponentSlot" in page
    assert "ServerWorkspaceContentCatalog" in page
    assert "catalog_snapshot" in page
    assert "for component in &catalog.components" in page
    assert "content_visible_to_role(" in page
    assert "ComponentServiceMode::WorkspaceService" in page
    assert "export_enabled" in page
    assert "PostgresServerWorkspacePageStore" in lib
    public_source = page.split("#[cfg(test)]", 1)[0]
    for forbidden in ("render_target", "script", "source_url", "entrypoint", "std::fs"):
        assert re.search(rf"\b{re.escape(forbidden)}\b", public_source) is None


def test_desktop_postgres_prepares_server_schema_without_starting_public_access() -> None:
    manifest = tomllib.loads(
        (ROOT / "apps/yichen-desktop/src-tauri/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    postgres = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    mode = (ROOT / "apps/yichen-desktop/src-tauri/src/mode.rs").read_text(
        encoding="utf-8"
    )

    assert "yichen-server" in manifest["dependencies"]
    assert "server_migration_set" in postgres
    assert "server.migration_failed" in postgres
    migration_matrix = postgres.split("fn workspace_migration_sets", 1)[1].split(
        "#[cfg(test)]", 1
    )[0]
    assert migration_matrix.index("mod_store_migration_set()") < migration_matrix.index(
        "server_migration_set()"
    )
    assert "circle_service" in mode
    assert "member_registration" in mode
    assert "server_forum" in mode
    assert "service_gateway" in mode
    assert "start_public_listener" not in postgres
    assert "0.0.0.0" not in postgres


def test_desktop_server_initialization_entry_is_authenticated_and_explicit() -> None:
    contracts = (ROOT / "crates/yichen-contracts/src/lib.rs").read_text(
        encoding="utf-8"
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/server_initialization.rs"
    ).read_text(encoding="utf-8")
    adapter = (
        ROOT / "apps/yichen-desktop/src-tauri/src/server_init.rs"
    ).read_text(encoding="utf-8")
    runtime_material = (
        ROOT / "apps/yichen-desktop/src-tauri/src/server_runtime_material.rs"
    ).read_text(encoding="utf-8")
    postgres = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    mode = (ROOT / "apps/yichen-desktop/src-tauri/src/mode.rs").read_text(
        encoding="utf-8"
    )

    assert "mod server_initialization;" in contracts
    assert "ServerInitializationReadiness" in contracts
    assert "ServerInitializationStartRequest" in contracts
    assert "ServerInitializationReadinessRequest" in contract
    assert "ServerInitializationReadinessReason" in contract
    assert "AuthenticationRequired" in contract
    assert "CircleServiceUnavailable" in contract
    assert "AlreadyInitialized" in contract
    assert "server.initialization_readiness" in adapter
    assert "identity.is_authenticated()?" in adapter
    assert "mode.circle_service_available()?" in adapter
    assert "SERVER_RUNTIME_DESCRIPTOR_FILE" in runtime_material
    assert "DesktopServerRuntimeMaterial::inspect_root_read_only" in adapter
    assert "DesktopServerRootCondition::Ready" in adapter
    assert "postgres.initialize_primary_server" in adapter
    assert "ServerInitializationService::new" in postgres
    assert ".initialize(&root, &catalog" in postgres
    assert "std::thread::spawn" not in adapter
    assert "start_public_listener" not in adapter
    assert "server_initialization_readiness" in main
    assert "mod server_init;" in main
    assert "circle_service_available" in mode


def test_server_initialization_is_centralized_in_server_control_only() -> None:
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/server-init-runtime.ts"
    ).read_text(encoding="utf-8")
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    server_control = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/server/server-control-view.tsx"
    ).read_text(encoding="utf-8")
    styles = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/server/server-control-view.css"
    ).read_text(encoding="utf-8")

    assert "serverInitializationRuntime" in runtime
    assert "server_initialization_readiness" in runtime
    assert "server.initialization_readiness" in runtime
    assert "serverInitializationRuntime" not in shell
    assert "initializationRuntime.start" in server_control
    assert "ServerCreationReadiness" in server_control
    assert "ServerCreationForm" in server_control
    assert "server-creation-form" in server_control
    primary_tools = shell.split("const primaryTools", 1)[1].split(
        "const systemTools", 1
    )[0]
    assert "server_initialization" not in primary_tools
    assert "serverInitializationRuntime" not in primary_tools
    assert "server-creation-form" in styles


def test_server_initialization_start_is_guarded_and_executes_core_service() -> None:
    adapter = (
        ROOT / "apps/yichen-desktop/src-tauri/src/server_init.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    postgres = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/server-init-runtime.ts"
    ).read_text(encoding="utf-8")

    assert "SERVER_INITIALIZATION_START_COMMAND" in adapter
    assert "server.initialization_start" in adapter
    assert "ServerInitializationStartRequest" in adapter
    assert ".payload" in adapter
    assert ".validate()" in adapter
    assert "readiness_data(identity, mode, server)" in adapter
    assert "with_authenticated_owner_initialization_material" in adapter
    assert "postgres.initialize_primary_server" in adapter
    assert "ServerInitializationStartStatus::Initialized" in adapter
    assert "ServerInitializationService::new" in postgres
    assert ".initialize(&root, &catalog" in postgres
    assert "std::thread::spawn" not in adapter
    assert "start_public_listener" not in adapter
    assert "server_initialization_start" in main
    assert "server_init::start" in main
    assert "ServerInitializationStartRequest" in main
    assert "server_initialization_start" in runtime
    assert "server.initialization_start" in runtime
    assert "start(" in runtime


def test_desktop_identity_exposes_owner_initialization_material_only_after_auth() -> None:
    auth = (ROOT / "apps/yichen-desktop/src-tauri/src/auth.rs").read_text(
        encoding="utf-8"
    )

    assert "with_authenticated_owner_initialization_material" in auth
    owner_method = auth.split(
        "pub fn with_authenticated_owner_initialization_material", 1
    )[1].split("pub fn handle_status", 1)[0]
    assert "PersonIdentity" in owner_method
    assert "RegisteredDevice" in owner_method
    assert ".session()?" in owner_method
    assert "FnOnce(&PersonIdentity, &RegisteredDevice)" in owner_method
    assert "action(&session.identity, &session.device)" in owner_method
    assert ".clone()" not in owner_method
    assert "ServerInitializationService" not in auth
    status_method = auth.split("fn session_status", 1)[1].split(
        "fn validate_request", 1
    )[0]
    assert "identity_public_key" not in status_method
    assert "device_public_key" not in status_method


def test_data_root_has_separate_server_runtime_material_directory() -> None:
    data_root = (ROOT / "crates/yichen-runtime/src/data_root.rs").read_text(
        encoding="utf-8"
    )

    assert "Servers" in data_root
    assert 'Self::Servers => "servers"' in data_root
    assert "DataDirectory::Servers" in data_root
    assert data_root.index("DataDirectory::Workspaces") < data_root.index(
        "DataDirectory::Servers"
    )
    assert data_root.index("DataDirectory::Postgres") < data_root.index(
        "DataDirectory::Servers"
    )


def test_server_initialization_readiness_checks_separate_server_root() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/server_initialization.rs"
    ).read_text(encoding="utf-8")
    adapter = (
        ROOT / "apps/yichen-desktop/src-tauri/src/server_init.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    server_control = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/server/server-control-view.tsx"
    ).read_text(encoding="utf-8")

    assert "ServerRootUnavailable" in contract
    assert "server_root_available" in contract
    assert "DesktopServerInitializationState" in adapter
    assert "DataDirectory::Servers" in adapter
    assert "server_root_available" in adapter
    assert "server.root_unavailable" in adapter
    assert "DesktopServerInitializationState::new(data_root.clone())" in main
    assert ".manage(server_initialization_state)" in main
    assert "ServerCreationReadiness" in server_control
    assert "ServerCreationForm" in server_control
    assert "initializationRuntime.start" in server_control


def test_server_initialization_start_result_is_public_and_minimal() -> None:
    contracts = (ROOT / "crates/yichen-contracts/src/lib.rs").read_text(
        encoding="utf-8"
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/server_initialization.rs"
    ).read_text(encoding="utf-8")
    adapter = (
        ROOT / "apps/yichen-desktop/src-tauri/src/server_init.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/server-init-runtime.ts"
    ).read_text(encoding="utf-8")

    assert "ServerInitializationStartResult" in contracts
    assert "ServerInitializationStartStatus" in contracts
    assert "ServerInitializationStartResult" in contract
    assert "license_file_name" in contract
    public_contract = contract.split("#[cfg(test)]", 1)[0]
    for forbidden in ("database_key", "private_key", "absolute_path", "secret"):
        assert forbidden not in public_contract
    assert "CommandResponseEnvelope<ServerInitializationStartResult>" in adapter
    assert "CommandResponseEnvelope<ServerInitializationStartResult>" in main
    assert "ServerInitializationStartResult" in runtime


def test_server_initialization_has_no_automatic_start_or_desktop_button() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    server_control = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/server/server-control-view.tsx"
    ).read_text(encoding="utf-8")
    adapter = (
        ROOT / "apps/yichen-desktop/src-tauri/src/server_init.rs"
    ).read_text(encoding="utf-8")

    setup_block = main.split(".setup(move |app|", 1)[1].split(".on_window_event", 1)[0]
    assert "server_initialization_start" not in setup_block
    assert "server_init::start" not in setup_block
    assert "ServerInitializationService::initialize" not in adapter
    assert "start_public_listener" not in adapter
    primary_tools = shell.split("const primaryTools", 1)[1].split(
        "const systemTools", 1
    )[0]
    assert "server_initialization" not in primary_tools
    assert "serverInitializationRuntime.start" not in shell
    initialization_handler = server_control.split(
        "async function createServer", 1
    )[1].split(
        "async function submitJoinPassword", 1
    )[0]
    assert "initializationRuntime.start" in initialization_handler
    assert "event.preventDefault()" in initialization_handler
    assert "ServerCreationForm" in server_control


def test_mod_store_downloads_zip_to_pending_install_and_requires_llm_handbooks() -> None:
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    manifest = tomllib.loads(
        (ROOT / "crates/yichen-mod-store/Cargo.toml").read_text(encoding="utf-8")
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")
    mod_store = (ROOT / "crates/yichen-mod-store/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert "crates/yichen-mod-store" in workspace["workspace"]["members"]
    assert set(manifest["dependencies"]) == {
        "postgres",
        "serde_json",
        "sha2",
        "yichen-contracts",
        "yichen-postgres-runtime",
    }
    assert "ModRepositoryKind" in contract
    assert "Official" in contract
    assert "JoinedServer" in contract
    assert "ModPackageKind" in contract
    for kind in (
        "Component",
        "ComponentViewStyle",
        "BeichenCapabilityProtocol",
        "XingshiGraphDesign",
        "SequencerProtocol",
        "ResourceIndexData",
        "ResourceAssociatedInfo",
    ):
        assert kind in contract
    assert "ModPendingInstallRecord" in contract
    assert "ModRepositoryPackageListRequest" in contract
    assert "ModRepositoryDownloadRequest" in contract
    assert "ModRepositoryDownloadResult" in contract
    assert "ModRepositoryDeleteRequest" in contract
    assert "ModOfficialRepositoryHealthRequest" in contract
    assert "MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL" in contract
    assert "ModRepositoryBackupManifest" in contract
    assert "ModRepositoryDiagnostics" in contract
    assert "ModRepositoryRestoreDrillResult" in contract
    assert "MOD_REPOSITORY_DEFAULT_QUOTA_BYTES" in contract
    assert "NeedsLlmReview" in contract
    assert "AwaitingUserConfirmation" in contract
    assert "requires_llm_review" in contract
    assert "requires_user_confirmation" in contract
    public_contract = contract.split("#[cfg(test)]", 1)[0]
    for forbidden in ("source_workspace_id", "auto_update", "installed_from", "personal_data"):
        assert forbidden not in public_contract
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.repositories" in mod_store
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.pending_installs" in mod_store
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.install_handbooks" in mod_store
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.repository_packages" in mod_store
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.repository_package_blobs" in mod_store
    assert "default_repositories" in mod_store
    assert "official.default" in mod_store
    assert "default_handbooks" in mod_store
    assert "add_pending_install" in mod_store
    assert "upsert_repository_package" in mod_store
    assert "list_repository_packages" in mod_store
    assert "download_repository_package" in mod_store
    assert "delete_repository_package" in mod_store
    assert "repository_backup_manifest" in mod_store
    assert "repository_diagnostics" in mod_store
    assert "repository_restore_drill" in mod_store
    assert "sha256_hex" in mod_store
    assert "IntegrityMismatch" in mod_store
    assert "mark_after_user_decision" in mod_store
    assert "awaiting_user_confirmation" in mod_store
    for forbidden in ("std::process", "Command::new", "auto_update"):
        assert forbidden not in mod_store


def test_mod_store_frontend_lives_in_its_sidebar_system_surface() -> None:
    desktop_cargo = tomllib.loads(
        (ROOT / "apps/yichen-desktop/src-tauri/Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    postgres = (
        ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs"
    ).read_text(encoding="utf-8")
    host = (ROOT / "apps/yichen-desktop/src-tauri/src/mod_store.rs").read_text(
        encoding="utf-8"
    )
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    state = (
        ROOT / "apps/yichen-desktop-ui/src/app/app-state.ts"
    ).read_text(encoding="utf-8")
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    panel = (
        ROOT / "apps/yichen-desktop-ui/src/components/mod-store/mod-store-panel.tsx"
    ).read_text(encoding="utf-8")
    runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/mod-store-runtime.ts"
    ).read_text(encoding="utf-8")

    assert "yichen-mod-store" in desktop_cargo["dependencies"]
    assert "mod_store_migration_set" in postgres
    assert "ensure_default_handbooks" in postgres
    assert "replace_repositories(&default_repositories())" in postgres
    assert "mod_store_pending_list" in main
    assert "mod_store_handbook_list" in main
    assert "mod_store_install_plan_draft" in main
    assert "mod_store_repository_package_list" in main
    assert "mod_store_repository_package_download" in main
    assert "mod_store_official_repository_health" in main
    assert "mod_store_repository_package_delete" not in main
    assert "identity.authentication_required" in host
    assert "ModPendingListRequest" in host
    assert "ModInstallPlanDraftRequest" in host
    assert "ModRepositoryPackageListRequest" in host
    assert "ModRepositoryDownloadRequest" in host
    assert "MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL" in host
    assert '"mod_store"' in state
    primary_tools = shell.split("const primaryTools", 1)[1].split(
        "const systemTools", 1
    )[0]
    assert 'target: "mod_store"' in primary_tools
    assert "ModStorePanel" in shell
    assert 'target: "mods"' in primary_tools
    assert 'activeTool === "mods"' in shell
    assert 'activeTool === "mod_store"' in shell
    assert "mod-store-ingest" in panel
    assert "导入 ZIP" in panel
    assert "上传到仓库" in panel
    assert "modStoreRuntime.pendingList()" in panel
    assert "modStoreRuntime.handbookList()" in panel
    assert "modStoreRuntime.installPlanDraft" in panel
    assert "modStoreRuntime.officialRepositoryHealth()" in panel
    assert "modStoreRuntime.repositoryPackageList" in panel
    assert "modStoreRuntime.repositoryPackageDownload" in panel
    assert "官方仓库" in panel
    assert "搜索官方仓库" in panel
    assert "当前仓库暂无可下载模组" in panel
    assert "下载" in panel
    assert "官方仓库不可达" in panel
    assert "invokeDesktopCommand<ModPendingListRequest, ModPendingListResult>" in runtime
    assert "mod_store_repository_package_list" in runtime
    assert "mod_store_repository_package_download" in runtime
    assert "mod_store_official_repository_health" in runtime
    assert "repositoryPackageDownload" in runtime
    assert "setInterval" not in runtime


def test_mod_repository_package_storage_keeps_downloads_bounded_and_reviewed() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")
    mod_store = (ROOT / "crates/yichen-mod-store/src/lib.rs").read_text(
        encoding="utf-8"
    )
    host = (ROOT / "apps/yichen-desktop/src-tauri/src/mod_store.rs").read_text(
        encoding="utf-8"
    )
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")

    assert "MOD_REPOSITORY_PACKAGE_MAX_RESULTS" in contract
    assert "expected_zip_sha256" in contract
    assert "integrity_verified" in contract
    assert "must be true before entering pending install" in contract
    assert "repository_packages_visible_idx" in mod_store
    assert "repository_package_blobs" in mod_store
    assert "sha2::{Digest, Sha256}" in mod_store
    assert "package.zip_sha256 != request.expected_zip_sha256" in mod_store
    assert "ModPendingInstallStatus::NeedsLlmReview" in mod_store
    assert "requires LLM" not in mod_store
    assert "owner_can_delete" in mod_store
    assert "ModStoreErrorKind::Unauthorized" in mod_store
    assert "source_workspace_id" not in contract.split("#[cfg(test)]", 1)[0]
    assert "auto_update" not in contract.split("#[cfg(test)]", 1)[0]
    assert "MOD_STORE_REPOSITORY_PACKAGE_LIST_COMMAND" in host
    assert "MOD_STORE_REPOSITORY_PACKAGE_DOWNLOAD_COMMAND" in host
    assert "delete_repository_package(" not in host
    primary_tools = shell.split("const primaryTools", 1)[1].split(
        "const systemTools", 1
    )[0]
    assert "repository_package" not in primary_tools


def test_official_mod_repository_health_is_remote_and_degrades_explicitly() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")
    host = (ROOT / "apps/yichen-desktop/src-tauri/src/mod_store.rs").read_text(
        encoding="utf-8"
    )
    panel = (
        ROOT / "apps/yichen-desktop-ui/src/components/mod-store/mod-store-panel.tsx"
    ).read_text(encoding="utf-8")

    assert 'MOD_OFFICIAL_REPOSITORY_ID: &str = "official.default"' in contract
    assert "https://mods.yichen.app/v0.1" in contract
    assert "ModOfficialRepositoryHealthState" in contract
    assert "Reachable" in contract
    assert "Unreachable" in contract
    assert "Misconfigured" in contract
    assert "must not point to a local placeholder" in contract
    assert "127.0.0.1" in contract
    assert ".local" in contract
    assert "TcpStream::connect_timeout" in host
    assert "OFFICIAL_HEALTH_TIMEOUT" in host
    assert "mod_store.official_unreachable" in host
    assert "mod_store.official_misconfigured" in host
    assert "localhost" not in host
    assert "官方仓库不可达" in panel


def test_mod_repository_maintenance_has_backup_diagnostics_and_quota() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")
    mod_store = (ROOT / "crates/yichen-mod-store/src/lib.rs").read_text(
        encoding="utf-8"
    )

    assert "MOD_REPOSITORY_BACKUP_MAX_PACKAGES" in contract
    assert "ModRepositoryBackupPackage" in contract
    assert "total_zip_size_bytes" in contract
    assert "quota_limit_bytes" in contract
    assert "missing_blob_count" in contract
    assert "quota_exceeded" in contract
    assert "matched" in contract
    assert "zip_bytes" not in contract.split("struct ModRepositoryBackupManifest", 1)[1].split(
        "struct ModRepositoryDiagnostics", 1
    )[0]
    assert "repository_backup_manifest" in mod_store
    assert "repository_diagnostics" in mod_store
    assert "repository_restore_drill" in mod_store
    assert "MOD_REPOSITORY_DEFAULT_QUOTA_BYTES" in mod_store
    assert "LEFT JOIN yichen_mod_store.repository_package_blobs" in mod_store
    assert "missing_blob_count" in mod_store


def test_server_member_repository_is_workspace_scoped_and_owner_deleted() -> None:
    server_lib = (ROOT / "crates/yichen-server/src/lib.rs").read_text(
        encoding="utf-8"
    )
    repository = (ROOT / "crates/yichen-server/src/repository.rs").read_text(
        encoding="utf-8"
    )
    mod_store = (ROOT / "crates/yichen-mod-store/src/lib.rs").read_text(
        encoding="utf-8"
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")

    assert "mod repository;" in server_lib
    assert "PostgresServerRepositoryStore" in server_lib
    assert "joined_server_repository_id" in server_lib
    assert "ModRepositoryKind::JoinedServer" in repository
    assert 'format!("server.{workspace_id}")' in repository
    assert "require_owner_can_delete" in repository
    assert "FROM yichen_server.owners" in repository
    assert "actor_person_id" in repository
    assert "actor_device_id" in repository
    assert "ServerRepositoryErrorKind::Unauthorized" in repository
    assert "workspace_id: Some(workspace_id.to_owned())" in repository
    assert "delete_repository_package" in mod_store
    assert "owner_can_delete" in mod_store
    assert "source_workspace_id" not in contract.split("#[cfg(test)]", 1)[0]
    assert "installed_from" not in contract.split("#[cfg(test)]", 1)[0]


def test_sequence_protocol_zip_packaging_keeps_complete_materials_and_renames() -> None:
    package = (
        ROOT / "core/beichen_hub/sequence_protocol/package.py"
    ).read_text(encoding="utf-8")
    tests = (ROOT / "tests/beichen_hub/test_sequence_protocol.py").read_text(
        encoding="utf-8"
    )

    assert "def export_zip" in package
    assert "zipfile.ZipFile" in package
    assert "ZIP_DEFLATED" in package
    assert "_next_available_path" in package
    assert "protocol.json" in package
    assert "package.json" in package
    assert "PROTOCOL.md" in package
    assert "REPAIR.md" in package
    assert "bindings.yaml" in package
    assert "nodes.yaml" in package
    assert "A unique protocol package path could not be selected." in package
    assert "example__upload_protocol(1).zip" in tests
    assert "example__same_name(1)" in tests


def test_xingshi_design_zip_packaging_excludes_personal_data() -> None:
    design_store = (
        ROOT / "core/beichen_hub/xingshi_graph/design_store.py"
    ).read_text(encoding="utf-8")
    tests = (ROOT / "tests/beichen_hub/test_xingshi_design_workspace.py").read_text(
        encoding="utf-8"
    )

    assert "def export_design_zip" in design_store
    assert "zipfile.ZipFile" in design_store
    assert "xingshi_graph_design" in design_store
    assert "contains_personal_data" in design_store
    assert "data_policy" in design_store
    assert "no_records_or_memory_exported" in design_store
    assert "declarations_not_included_create_locally" in design_store
    assert "_next_available_path" in design_store
    assert "A unique Xingshi design package path could not be selected." in design_store
    assert 'archive.write(path, path.relative_to(material_root).as_posix())' in design_store
    assert "export_design_zip" in tests
    assert '"records" not in design' in tests
    assert '"tables" not in design' in tests


def test_component_package_export_targets_views_without_permission_expansion() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/component.rs"
    ).read_text(encoding="utf-8")
    components_lib = (ROOT / "crates/yichen-components/src/lib.rs").read_text(
        encoding="utf-8"
    )
    package_builder = (
        ROOT / "crates/yichen-components/src/package.rs"
    ).read_text(encoding="utf-8")
    component_doc = (
        ROOT / "00_project_guidance/modules/yichen_component_system.md"
    ).read_text(encoding="utf-8")
    store_doc = (
        ROOT / "00_project_guidance/modules/yichen_module_store.md"
    ).read_text(encoding="utf-8")

    assert "COMPONENT_PACKAGE_CONTRACT_VERSION" in contract
    assert "ComponentPackageDraft" in contract
    assert "ComponentPackageFile" in contract
    assert "ComponentPackageTarget" in contract
    assert "ComponentViewStylePackage" in contract
    assert "ComponentPackageUploadDraft" in contract
    assert "ComponentPackageBuilder" in components_lib
    assert "pub fn component_package" in package_builder
    assert "pub fn view_style_package" in package_builder
    assert "pub fn upload_draft" in package_builder
    assert "validate_against_component" in package_builder
    assert "target.view_id" in contract
    assert "is required for view style packages" in contract
    assert "must reference an existing component view" in contract
    assert "requires_llm_review: true" in package_builder
    assert "requires_user_confirmation: true" in package_builder
    assert "requires_llm_review" in contract
    assert "requires_user_confirmation" in contract

    view_style_struct = contract.split("pub struct ComponentViewStylePackage", 1)[
        1
    ].split("pub struct ComponentPackageUploadDraft", 1)[0]
    builder_public = package_builder.split("#[cfg(test)]", 1)[0]
    for forbidden in ("tool_feature_slices", "submit_commands", "render_target"):
        assert forbidden not in view_style_struct
        assert forbidden not in builder_public

    assert "视图包不能扩大组件权限" in component_doc
    assert "必须声明目标组件和兼容版本" in store_doc
    assert "模组文件子页面" in store_doc


def test_resource_information_packages_share_metadata_not_original_resources() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/resource_information_package.rs"
    ).read_text(encoding="utf-8")
    contracts_lib = (ROOT / "crates/yichen-contracts/src/lib.rs").read_text(
        encoding="utf-8"
    )
    resource_lib = (ROOT / "crates/yichen-resource/src/lib.rs").read_text(
        encoding="utf-8"
    )
    builder = (
        ROOT / "crates/yichen-resource/src/information_package.rs"
    ).read_text(encoding="utf-8")
    mod_contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")
    resource_doc = (
        ROOT / "00_project_guidance/modules/yichen_resource_construction.md"
    ).read_text(encoding="utf-8")
    store_doc = (
        ROOT / "00_project_guidance/modules/yichen_module_store.md"
    ).read_text(encoding="utf-8")

    assert "ResourceInformationPackageDraft" in contract
    assert "ResourceInformationTargetHint" in contract
    assert "ResourceInformationTargetMatch" in contract
    assert "ResourceInformationPackageUploadDraft" in contract
    assert "contains_original_resource" in contract
    assert "contains_executable_code" in contract
    assert "must exclude original resources and executable code" in contract
    assert "NoLocalTarget" in contract
    assert "retained_without_target" in contract
    assert "application/json" in contract
    assert "text/markdown" in contract
    assert "executable_extension" in contract
    assert "ResourceInformationPackageDraft" in contracts_lib
    assert "ResourceInformationPackageBuilder" in resource_lib
    assert "associated_info_package" in builder
    assert "index_data_package" in builder
    assert "retain_without_target" in builder
    assert "upload_draft" in builder
    assert "requires_llm_review: true" in builder
    assert "requires_user_confirmation: true" in builder
    assert "ResourceIndexData" in mod_contract
    assert "ResourceAssociatedInfo" in mod_contract
    assert "不包含原始资源本体" in resource_doc
    assert "无目标保留" in resource_doc
    assert "contains_original_resource = false" in store_doc
    assert "目标资源匹配" in store_doc
    for forbidden in ("std::process", "Command::new", "application/octet-stream"):
        assert forbidden not in builder


def test_mod_install_lifecycle_has_conflict_cleanup_rollback_and_uninstall_ledger() -> None:
    contract = (
        ROOT / "crates/yichen-contracts/src/mod_repository.rs"
    ).read_text(encoding="utf-8")
    mod_store = (ROOT / "crates/yichen-mod-store/src/lib.rs").read_text(
        encoding="utf-8"
    )
    store_doc = (
        ROOT / "00_project_guidance/modules/yichen_module_store.md"
    ).read_text(encoding="utf-8")

    assert "ModInstallCompleteRequest" in contract
    assert "ModInstallCompleteResult" in contract
    assert "ModInstalledPackageRecord" in contract
    assert "ModInstallFailureRollbackReport" in contract
    assert "ModInstallRollbackAction" in contract
    assert "ModUninstallRequest" in contract
    assert "ModUninstallResult" in contract
    assert "pending_zip_cleaned" in contract
    assert "original_zip_required" in contract
    assert "must not require the original ZIP" in contract
    assert "must be true after successful install" in contract
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.installed_packages" in mod_store
    assert "CREATE TABLE IF NOT EXISTS yichen_mod_store.install_transactions" in mod_store
    assert "MigrationDefinition::new(3, INSTALL_MIGRATION_SQL)" in mod_store
    assert "complete_install" in mod_store
    assert "fail_install_and_rollback" in mod_store
    assert "uninstall_package" in mod_store
    assert "allocate_unique_display_name" in mod_store
    assert "display_name_was_renamed" in mod_store
    assert "DELETE FROM yichen_mod_store.pending_installs" in mod_store
    assert "failed_rolled_back" in mod_store
    assert "status = 'installing'" in mod_store
    assert "原 ZIP" in store_doc
    assert "失败撤回" in store_doc
    assert "同名" in store_doc
    for forbidden in ("std::process", "Command::new", "shell"):
        assert forbidden not in mod_store


def test_workspace_service_shortcuts_are_owner_published_and_member_filtered() -> None:
    contracts = (ROOT / "crates/yichen-contracts/src/lib.rs").read_text(
        encoding="utf-8"
    )
    contract = (
        ROOT / "crates/yichen-contracts/src/workspace_service.rs"
    ).read_text(encoding="utf-8")
    store = (ROOT / "crates/yichen-server/src/store.rs").read_text(
        encoding="utf-8"
    )
    service = (
        ROOT / "crates/yichen-server/src/service_gateway.rs"
    ).read_text(encoding="utf-8")
    lib = (ROOT / "crates/yichen-server/src/lib.rs").read_text(encoding="utf-8")
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    server_control = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/server/server-control-view.tsx"
    ).read_text(encoding="utf-8")

    assert "mod workspace_service;" in contracts
    assert "WorkspacePublishedService" in contract
    assert "WorkspaceServiceDirectoryEntry" in contract
    assert "directory_entry" in contract
    assert "WorkspaceServicePublishRequest" in contract
    assert "WorkspaceServiceDirectoryRequest" in contract
    assert "WorkspaceServiceLaunchRequest" in contract
    assert "WorkspaceServiceLaunchTicket" in contract
    assert "WORKSPACE_SERVICE_LAUNCH_TICKET_TTL_MS" in contract
    assert "local_entry_path" in contract
    assert "WorkspaceServiceScheme" in contract
    assert "WorkspaceServiceHealthState" in contract
    assert "validate_upstream_host" in contract
    assert "169.254.169.254" in contract
    assert "0.0.0.0" in contract
    public_contract = contract.split("#[cfg(test)]", 1)[0].lower()
    for forbidden in ("cookie", "authorization", "file_path", "download", "upload", "tcp", "udp"):
        assert forbidden not in public_contract
    assert "CREATE TABLE IF NOT EXISTS yichen_server.published_services" in store
    assert "short_code_normalized" in store
    assert "UNIQUE (workspace_id, short_code_normalized)" in store
    assert "published_services_workspace_idx" in store
    assert "PostgresWorkspaceServiceStore" in lib
    assert "ensure_owner_can_manage_in_transaction" in service
    assert "expected_policy_generation" in service
    assert "target_kind = 'service_shortcut'" in service
    assert "visibility_rules" in service
    assert "short_sessions" in service
    assert "policy_state" in service
    assert "verify_roles_in_transaction" in service
    assert "allowed_role_ids_json" in service
    assert "primary_role_id" in service
    assert "role_is_allowed" in service
    assert "groups_intersect" not in service
    assert "WorkspaceServiceDirectory" in service
    assert "launch_ticket" in service
    assert "WorkspaceServiceLaunchTicket" in service
    assert "WORKSPACE_SERVICE_LAUNCH_TICKET_TTL_MS" in service
    directory_select = service.split("SELECT ps.service_id", 1)[1].split(
        "FROM yichen_server.published_services", 1
    )[0]
    assert "upstream_host" not in directory_select
    assert "upstream_base_path" not in directory_select
    launch_body = service.split("pub fn launch_ticket", 1)[1].split(
        "fn lock_client", 1
    )[0]
    directory_body = service.split("pub fn directory", 1)[1].split(
        "pub fn launch_ticket", 1
    )[0]
    assert "role_is_allowed(&context.primary_role_id, &allowed_role_ids)" in directory_body
    assert "role_is_allowed(&context.primary_role_id, &allowed_role_ids)" in launch_body
    assert "local_entry_path" in launch_body
    assert "upstream_host" not in launch_body
    assert "upstream_base_path" not in launch_body
    primary_tools = shell.split("const primaryTools", 1)[1].split(
        "const systemTools", 1
    )[0]
    assert "service_gateway" not in primary_tools
    assert "ServerSettingsPanel" not in shell
    assert "ServerControlView" in shell
    assert '"content"' in server_control
    server_tabs = server_control.split("type ServerControlTab =", 1)[1].split(";", 1)[0]
    assert '"network"' not in server_tabs
    assert '<ServerNetworkView' in server_control
    assert 'serviceScope="server"' in server_control
    for forbidden in ("std::fs", "std::process", "Command::new", "windows_acl"):
        assert forbidden not in service


def test_personal_browser_is_system_module_not_component_or_remote_page() -> None:
    contracts = (ROOT / "crates/yichen-contracts/src/lib.rs").read_text(
        encoding="utf-8"
    )
    browser_contract = (
        ROOT / "crates/yichen-contracts/src/browser.rs"
    ).read_text(encoding="utf-8")
    desktop_layout = (
        ROOT / "crates/yichen-contracts/src/desktop_layout.rs"
    ).read_text(encoding="utf-8")
    desktop_layout_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/layout.rs"
    ).read_text(encoding="utf-8")
    desktop_layout_runtime = (
        ROOT / "apps/yichen-desktop-ui/src/platform/desktop-layout.ts"
    ).read_text(encoding="utf-8")
    browser_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/browser.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    local_page = (
        ROOT / "apps/yichen-desktop/src-tauri/src/workspace_page.rs"
    ).read_text(encoding="utf-8")
    server_page = (
        ROOT / "crates/yichen-server/src/workspace_page.rs"
    ).read_text(encoding="utf-8")
    module_menu = (
        ROOT / "apps/yichen-desktop-ui/src/components/browser/browser-module-menu.tsx"
    ).read_text(encoding="utf-8")
    instance_deletion = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/browser/browser-instance-deletion.ts"
    ).read_text(encoding="utf-8")
    window_view = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/browser/browser-window-view.tsx"
    ).read_text(encoding="utf-8")
    shell = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    window_layer = (
        ROOT / "apps/yichen-desktop-ui/src/ui/window-layer.tsx"
    ).read_text(encoding="utf-8")
    authenticated_desktop = (
        ROOT / "apps/yichen-desktop-ui/src/ui/authenticated-desktop.tsx"
    ).read_text(encoding="utf-8")

    assert "mod browser;" in contracts
    assert "BrowserRuntimeScope::LocalPersonal" in browser_contract
    assert "validate_browser_url" in browser_contract
    assert 'starts_with("http://") || lower.starts_with("https://")' in browser_contract
    for forbidden in ("file://", "javascript:", "data:", "tauri://", "asset:"):
        assert forbidden in browser_contract
    assert "BROWSER_POPUP_BLOCKED_MESSAGE" in browser_contract
    assert "BrowserSurfaceUnloadRequest" in browser_contract
    assert "Browser" in desktop_layout
    assert "browser_url" in desktop_layout
    assert "validate_optional_browser_url" in desktop_layout
    assert "DesktopLayoutInstanceProjectionRemoveRequest" in desktop_layout
    assert "DesktopLayoutInstanceKind" in desktop_layout
    assert "handle_remove_instance_projection" in desktop_layout_host
    assert "removeInstanceProjection" in desktop_layout_runtime
    assert "DesktopBrowserState" in browser_host
    assert "browser.personal_mode_required" in browser_host
    assert "identity.authentication_required" in browser_host
    assert "std::process" not in browser_host
    assert "postgres" not in browser_host.lower()
    assert "browser_snapshot" in main
    assert "browser_create" in main
    assert "browser_navigate" in main
    assert "browser_close" in main
    assert "desktop_layout_remove_instance_projection" in main
    assert "browser_popup_blocked" in main
    assert "browser_surface_sync" in main
    assert "browser_surface_release" in main
    assert "browser_surface_unload" in main
    assert "browser.clear()" in main
    assert '"system.browser"' in local_page
    assert "WorkspacePageAvailability::Available" in local_page
    assert "WorkspaceFixedModuleKind::Browser" not in server_page
    assert "BrowserModuleMenu" in shell
    assert "BrowserWindowView" in window_layer
    assert "browserRuntime.unloadSurface" in shell
    assert "browserRuntime.unloadSurface" not in window_layer
    assert 'module.availability !== "available"' in shell
    assert "<iframe" not in window_view
    assert "browserRuntime.create" in module_menu
    assert "browserRuntime.close" not in module_menu
    assert instance_deletion.index("persistProjectionRemoval(") < instance_deletion.index(
        "runtime.close("
    )
    assert "WebviewBuilder::new" in browser_host
    assert ".disable_drag_drop_handler()" in browser_host
    assert "NewWindowResponse::Deny" in browser_host
    assert ".on_download(" in browser_host
    release_handler = browser_host.split("pub fn handle_surface_release", 1)[1].split(
        "pub fn handle_surface_unload", 1
    )[0]
    unload_handler = browser_host.split("pub fn handle_surface_unload", 1)[1].split(
        "pub fn navigate_surface", 1
    )[0]
    assert "self.hide_surface(" in release_handler
    assert "self.release_surface(" not in release_handler
    assert "self.release_surface(" in unload_handler
    assert '"data-native-surface-blocked"' in window_view
    assert "desktop?.dataset.nativeSurfaceBlocked" in window_view
    for blocker in (
        "externalBlockingLayerOpen",
        "layoutBusy",
        "contextMenu !== null",
        "browserMenu !== null",
        "componentMenu !== null",
        "desktopPrompt !== null",
        "componentInstancePrompt !== null",
        "componentDestroyConfirmation !== null",
    ):
        assert blocker in shell
    assert (
        "state.exitPlan !== null || controller.closePromptOpen"
        in authenticated_desktop
    )


def test_browser_surface_creation_is_async_and_single_writer() -> None:
    browser_host = (
        ROOT / "apps/yichen-desktop/src-tauri/src/browser.rs"
    ).read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )

    assert "async fn browser_execution_reconcile(" in main
    assert browser_host.count("self.sync_surface(") == 1
    sync_surface = browser_host.split("    fn sync_surface(", 1)[1].split(
        "    fn record_navigation_started", 1
    )[0]
    assert "surface_creation_gate(browser_instance_id)" in sync_surface
    assert sync_surface.index("surface_creation_gate(browser_instance_id)") < sync_surface.index(
        ".add_child("
    )
    assert sync_surface.count("self.sync_attached_surface(") >= 2
    assert "should_restore_unloaded_surface" not in browser_host
    assert "BrowserExecutionState::Unloaded | BrowserExecutionState::SuspendDeferred" not in browser_host


def test_b140_activity_context_projects_safe_surface_module_and_selection_only() -> None:
    state = (ROOT / "apps/yichen-desktop-ui/src/app/app-state.ts").read_text(
        encoding="utf-8"
    )
    resolver = (
        ROOT / "apps/yichen-desktop-ui/src/app/activity-context.ts"
    ).read_text(encoding="utf-8")
    projection = (
        ROOT / "apps/yichen-desktop-ui/src/app/activity-projection.ts"
    ).read_text(encoding="utf-8")
    selection = (
        ROOT
        / "apps/yichen-desktop-ui/src/components/resources/resource-activity-selection.ts"
    ).read_text(encoding="utf-8")
    sidecar = (ROOT / "core/beichen_hub/sidecar_application.py").read_text(
        encoding="utf-8"
    )
    native = (ROOT / "core/beichen_hub/connectors/native.py").read_text(
        encoding="utf-8"
    )

    assert "activeSettingsSection: SettingsSection" in state
    assert "activitySelection: ActivitySelection | null" in state
    assert 'type: "activity.selection_changed"' in state
    assert '"desktop.settings_section_selected"' in state
    assert "activityScopeForModuleId" in resolver
    assert 'moduleId === "server.forum"' in resolver
    assert 'moduleId === "system.mod_store"' in resolver
    assert 'return "resource"' in resolver
    assert 'return "mod_store"' in resolver
    assert 'key: "activity.scope"' in projection
    assert 'key: "activity.module"' in projection
    assert '"resource.read_metadata"' in projection
    assert '"forum.read_summary"' in projection
    assert '"mod_store.read_summary"' in projection
    assert "resource.record" in selection
    assert "resource-[1-9]" in selection

    context_body = sidecar.split("def _page_context", 1)[1].split(
        "def _bounded_context_text", 1
    )[0]
    assert "field_aliases" in context_body
    assert '"activity.scope"' in context_body
    assert '"activity.module"' in context_body
    assert "available_capabilities" in context_body
    assert "authorized_objects" not in context_body
    assert '"body"' not in context_body
    assert "_visible_page_context" in native
    assert '"activity_summary"' in native
    assert '"page_context": visible_context' in native
