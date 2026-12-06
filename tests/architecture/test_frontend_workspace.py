from __future__ import annotations

import json
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def _read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def test_frontend_workspace_contains_current_desktop_projects() -> None:
    package = _read_json(ROOT / "package.json")

    assert package["workspaces"] == [
        "apps/yichen-desktop-ui",
        "apps/yichen-desktop",
        "apps/yichen-remote-client",
    ]
    assert package["private"] is True


def test_frontend_workspace_has_one_package_manager_lock_file() -> None:
    lock_names = {
        "bun.lock",
        "bun.lockb",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
    }
    workspace_roots = [
        ROOT / "apps/yichen-desktop-ui",
        ROOT / "apps/yichen-desktop",
        ROOT / "apps/yichen-remote-client",
    ]
    lock_files = [
        (workspace / name).relative_to(ROOT).as_posix()
        for workspace in [ROOT, *workspace_roots]
        for name in lock_names
        if (workspace / name).is_file()
    ]
    assert lock_files == ["package-lock.json"]


def test_tauri_api_imports_are_confined_to_frontend_platform_adapters() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    importers = []
    for path in [*source_root.rglob("*.ts"), *source_root.rglob("*.tsx")]:
        if "@tauri-apps/" in path.read_text(encoding="utf-8"):
            importers.append(path.relative_to(source_root).as_posix())

    assert importers
    assert all(path.startswith("platform/") for path in importers)


def test_frontend_commands_generate_contracts_before_compilation() -> None:
    package = _read_json(ROOT / "package.json")
    scripts = package["scripts"]

    assert scripts["contracts:generate"] == "node tools/contracts/generate.mjs"
    assert scripts["contracts:check"] == "node tools/contracts/check.mjs"
    assert scripts["frontend:typecheck"].startswith("npm run contracts:check && ")
    assert scripts["frontend:build"].startswith("npm run contracts:generate && ")
    assert scripts["frontend:dev"].startswith("npm run contracts:generate && ")


def test_authentication_gate_precedes_private_desktop_loading() -> None:
    app_source = (ROOT / "apps/yichen-desktop-ui/src/App.tsx").read_text(
        encoding="utf-8"
    )

    assert 'data-private-systems-loaded="false"' in app_source
    assert "mayLoadPrivateSystems(authStatus)" in app_source
    assert "<IdentityGate" in app_source
    assert "workspace" not in "".join(
        line
        for line in app_source.splitlines()
        if line.lstrip().startswith("import ")
    ).lower()


def test_frontend_system_state_and_tauri_events_have_single_boundaries() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    app_source = (source_root / "App.tsx").read_text(encoding="utf-8")
    main_source = (source_root / "main.tsx").read_text(encoding="utf-8")
    index_source = (
        ROOT / "apps/yichen-desktop-ui/index.html"
    ).read_text(encoding="utf-8")
    controller_source = (source_root / "app/use-app-controller.ts").read_text(
        encoding="utf-8"
    )

    assert "useAppController" in app_source
    assert "SystemLoadingPage" in app_source
    assert "SystemErrorPage" in app_source
    assert "useEffect" not in app_source
    assert "<title>易辰启动中</title>" in index_source
    assert 'document.title = "易辰"' in main_source
    assert 'dataset.yichenFrontend = "ready"' in main_source
    assert "<FrontendReadyBoundary />" in main_source
    assert "useReducer(appReducer, initialAppState)" in controller_source

    raw_event_listeners = []
    for path in [*source_root.rglob("*.ts"), *source_root.rglob("*.tsx")]:
        if "listen<" in path.read_text(encoding="utf-8"):
            raw_event_listeners.append(path.relative_to(source_root).as_posix())
    assert raw_event_listeners == [
        "platform/browser-runtime.ts",
        "platform/component-runtime.ts",
        "platform/desktop-pet-surface-runtime.ts",
        "platform/live2d-runtime.ts",
        "platform/resource-manager-runtime.ts",
        "platform/runtime-events.ts",
        "platform/server-control-runtime.ts",
    ]

    runtime_events = (source_root / "platform/runtime-events.ts").read_text(
        encoding="utf-8"
    )
    beichen = (source_root / "platform/beichen-runtime.ts").read_text(
        encoding="utf-8"
    )
    assert 'BEICHEN_CONVERSATION_CHANNEL = "beichen:conversation-update"' in runtime_events
    assert "listen" not in beichen


def test_desktop_has_a_minimum_supported_window_size() -> None:
    tauri = _read_json(ROOT / "apps/yichen-desktop/src-tauri/tauri.conf.json")

    assert tauri["app"]["windows"][0]["minWidth"] == 960
    assert tauri["app"]["windows"][0]["minHeight"] == 640


def test_authenticated_desktop_uses_fixed_system_toolbar_not_components() -> None:
    app_source = (ROOT / "apps/yichen-desktop-ui/src/App.tsx").read_text(
        encoding="utf-8"
    )
    authenticated_desktop_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/authenticated-desktop.tsx"
    ).read_text(encoding="utf-8")
    shell_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    window_layer_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/window-layer.tsx"
    ).read_text(encoding="utf-8")
    package = _read_json(ROOT / "apps/yichen-desktop-ui/package.json")

    assert 'import("./ui/authenticated-desktop.js")' in app_source
    assert "<AuthenticatedDesktop" in app_source
    assert "<DesktopShell" in authenticated_desktop_source
    assert 'className="system-toolbar"' in shell_source
    assert 'className="identity-workspace-rail"' in shell_source
    assert 'className="workspace-switcher"' in shell_source
    assert 'target: "mods"' in shell_source
    assert 'target: "components"' in shell_source
    system_tools = shell_source.split("const systemTools", 1)[1].split(
        "const localPixelRoomModule", 1
    )[0]
    assert 'target: "settings"' in system_tools
    assert "onSelect={onSelectTool}" in shell_source
    primary_tools = shell_source.split("const primaryTools", 1)[1].split(
        "const systemTools", 1
    )[0]
    assert primary_tools.index('target: "mods"') < primary_tools.index(
        'target: "components"'
    )
    assert "component_id" not in primary_tools
    assert 'target: "desktop"' not in primary_tools
    assert 'moduleId === "system.browser"' in shell_source
    assert 'moduleId === "system.ai_floating"' in shell_source
    assert 'className="system-sidebar"' in shell_source
    assert 'className="desktop-canvas"' in shell_source
    assert "showToolContextMenu" in shell_source
    assert "ContextMenuLayer" in shell_source
    assert 'manager.layoutMode !== "editing"' in window_layer_source
    assert "stylesForWindow(window)" in window_layer_source
    assert "changeComponentStyle(window, style)" in window_layer_source
    assert "style.viewportStyleId" in window_layer_source
    assert "runComponentProjectionTransition" in window_layer_source
    assert "component.view_style.select" not in shell_source
    assert package["dependencies"]["lucide-react"] == "1.22.0"


def test_ordinary_windows_use_one_reducer_and_pointer_interaction_layer() -> None:
    state_source = (
        ROOT / "apps/yichen-desktop-ui/src/windows/window-state.ts"
    ).read_text(encoding="utf-8")
    layer_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/window-layer.tsx"
    ).read_text(encoding="utf-8")
    app_state = (
        ROOT / "apps/yichen-desktop-ui/src/app/app-state.ts"
    ).read_text(encoding="utf-8")

    for action in (
        "window.open",
        "window.focus",
        "window.browser_updated",
        "window.move",
        "window.resize",
        "window.snap_commit",
        "window.close",
        "window.viewport_changed",
        "layout.edit_started",
        "layout.strategy_changed",
        "layout.edit_cancelled",
        "layout.save_succeeded",
        "layout.projection_save_succeeded",
    ):
        assert action in state_source
    assert "ResizeObserver" in layer_source
    assert "setPointerCapture" in layer_source
    assert "resizeDirections" in layer_source
    assert "windowReducer(state.windowManager" in app_state
    assert "initialWindowManagerState" in app_state


def test_component_projection_autosave_preserves_layout_revision_and_edit_drafts() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    controller = (source_root / "app/use-app-controller.ts").read_text(
        encoding="utf-8"
    )
    state = (source_root / "windows/window-state.ts").read_text(encoding="utf-8")
    open_catalog = controller.split("async function openCatalogComponent", 1)[1].split(
        "async function compensateUnmaterializedBinding", 1
    )[0]

    assert 'managerWithProjection.layoutMode !== "editing"' in open_catalog
    assert 'type: "layout.projection_save_succeeded"' in open_catalog
    assert 'type: "layout.save_succeeded"' not in open_catalog
    projection_result = state.split('case "layout.projection_save_succeeded"', 1)[1]
    projection_result = projection_result.split('case "layout.host_restore_completed"', 1)[0]
    assert 'state.layoutMode === "editing"' in projection_result
    assert "layoutRevision: action.revision" in projection_result


def test_opening_a_window_never_persists_or_validates_the_layout() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    shell = (source_root / "ui/desktop-shell.tsx").read_text(encoding="utf-8")
    controller = (source_root / "app/use-app-controller.ts").read_text(
        encoding="utf-8"
    )
    request_open = shell.split("function requestWindowOpen", 1)[1].split(
        "function openPersonalWorkspace", 1
    )[0]
    save_layout = controller.split("async function saveLayout", 1)[1].split(
        "function openCatalogComponent", 1
    )[0]

    assert "dispatchWindow(action)" in request_open
    assert "persistLifecycleProjection" not in request_open
    assert "commitProjectionSaveRevision" not in request_open
    assert "managerOverride === undefined" in save_layout


def test_instance_edits_are_layout_drafts_and_resize_hit_zones_do_not_overlap() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    shell = (source_root / "ui/desktop-shell.tsx").read_text(encoding="utf-8")
    instance_menu = (source_root / "ui/instance-management-menu.tsx").read_text(
        encoding="utf-8"
    )
    component_menu = (
        source_root / "components/component-instance-menu.tsx"
    ).read_text(encoding="utf-8")
    browser_menu = (
        source_root / "components/browser/browser-module-menu.tsx"
    ).read_text(encoding="utf-8")
    layer = (source_root / "ui/window-layer.tsx").read_text(encoding="utf-8")
    styles = (source_root / "styles.css").read_text(encoding="utf-8")
    edit_submit = shell.split("async function submitComponentInstancePrompt", 1)[1]
    edit_submit = edit_submit.split("function notifyInstanceEditUnavailable", 1)[0]

    assert 'layoutMode !== "editing"' in instance_menu
    assert "requestInstanceEdit" in component_menu
    assert "requestInstanceEdit" in browser_menu
    assert "INSTANCE_EDIT_REQUIRES_LAYOUT_MESSAGE" in shell
    assert "onSaveLayout(manager)" not in edit_submit
    assert 'type: "layout.save_succeeded"' not in edit_submit
    assert "interaction.current !== null" in layer
    assert "event.stopPropagation()" in layer
    assert "inset: calc(var(--window-title-height) + 15px) 15px 15px" in styles


def test_shared_media_blob_transport_remains_allowed() -> None:
    tauri = _read_json(ROOT / "apps/yichen-desktop/src-tauri/tauri.conf.json")
    csp = tauri["app"]["security"]["csp"]

    assert "media-src 'self' blob:" in csp
    assert "yichen-media:" in csp


def test_retired_authors_are_replaced_by_fixed_notebook_and_multimedia_modules() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    window_layer = (source_root / "ui/window-layer.tsx").read_text(encoding="utf-8")
    resource_use = (
        source_root / "components/resources/resource-use-coordinator.ts"
    ).read_text(encoding="utf-8")

    for retired in ("journal", "entry_wordbook", "music_player", "video_player", "reader"):
        assert not (ROOT / f"components/system/yichen.{retired}").exists()
    for module in ("notebook", "multimedia"):
        manifest = _read_json(source_root / f"modules/{module}/module.lifecycle.json")
        assert manifest["module_id"] == f"system.{module}"
        assert manifest["lifecycle"]["execution_owner"] == "module"
        assert manifest["lifecycle"]["minimized_behavior"] == "continue"
        assert manifest["fixed_window"]["renderer_id"] == module
        assert manifest["fixed_window"]["instance_projection"]["full_page"] is True
        assert f'definition?.rendererId === "{module}"' in window_layer
        assert f'module.module_id === "system.{module}"' in window_layer
    assert "<NotebookWindowSurface" in window_layer
    assert "<MultimediaWindowSurface" in window_layer
    assert 'ticket.module_id === "system.multimedia"' in resource_use
    assert 'ticket.module_id !== "system.notebook"' in resource_use
    assert "openMultimediaResourceTicket(ticket, target, acceptance)" in resource_use
    assert "openNotebookSource({" in resource_use


def test_notebook_does_not_keep_retired_author_navigation() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    notebook_root = source_root / "modules/notebook"
    runtime = (source_root / "components/component-author-runtime.ts").read_text(
        encoding="utf-8"
    )
    authoring_api = (
        source_root / "components/component-authoring-api.ts"
    ).read_text(encoding="utf-8")
    repository = (notebook_root / "repository.ts").read_text(encoding="utf-8")

    for retired in (
        "migration.ts", "migration-contracts.ts", "retirement.ts", "retirement-navigation.ts"
    ):
        assert not (notebook_root / retired).exists()
    assert not (source_root / "components/component-original-resource-navigation.ts").exists()
    assert "originalResourceNavigation" not in runtime
    assert "originalResourceNavigation" not in authoring_api
    assert "ComponentOriginalResourceNavigationPort" not in authoring_api
    assert "export class NotebookRepository" in repository
    assert "function legacyDocument(" in repository
    assert "export { clone }" in repository
    assert "LabRepository" not in repository


def test_full_page_layer_blurs_and_blocks_the_complete_desktop_underlay() -> None:
    shell_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    layer_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/full-page-layer.tsx"
    ).read_text(encoding="utf-8")
    styles = (ROOT / "apps/yichen-desktop-ui/src/styles.css").read_text(
        encoding="utf-8"
    )

    assert 'className="desktop-underlay"' in shell_source
    assert "inert={blockingLayerOpen || layoutBusy}" in shell_source
    assert "aria-hidden={blockingLayerOpen}" in shell_source
    assert '<FullPageLayer title="易辰设置"' in shell_source
    assert 'role="dialog"' in layer_source
    assert 'aria-modal="true"' in layer_source
    assert 'event.key === "Escape"' in layer_source
    assert "onClick={onClose}" in layer_source
    assert "full-page-backdrop" in styles
    tokens = (
        ROOT / "apps/yichen-desktop-ui/src/design/tokens.css"
    ).read_text(encoding="utf-8")
    assert (
        "padding: var(--full-page-inset-block) var(--full-page-inset-inline)"
        in styles
    )
    assert "--full-page-inset-block: clamp(16px, 2.5vh, 28px)" in tokens
    assert "--full-page-inset-inline: clamp(20px, 2.5vw, 48px)" in tokens
    assert "filter: blur(3px)" in styles
    assert "pointer-events: none" in styles


def test_confirmation_layer_uses_one_versioned_target_binding() -> None:
    contract_source = (
        ROOT / "crates/yichen-contracts/src/confirmation.rs"
    ).read_text(encoding="utf-8")
    lifecycle_source = (
        ROOT / "apps/yichen-desktop/src-tauri/src/lifecycle.rs"
    ).read_text(encoding="utf-8")
    layer_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/confirmation-layer.tsx"
    ).read_text(encoding="utf-8")
    app_source = (ROOT / "apps/yichen-desktop-ui/src/App.tsx").read_text(
        encoding="utf-8"
    )

    for field in (
        "plan_id",
        "plan_version",
        "target_type",
        "target_id",
        "expected_revision",
    ):
        assert field in contract_source
        assert field in layer_source
    assert "plan.confirmation != request.payload.confirmation" in lifecycle_source
    assert "showModal()" in layer_source
    assert "<dialog" in layer_source
    assert "ConfirmationLayer" in app_source


def test_ai_float_is_independent_and_above_full_page_layers() -> None:
    shell_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")
    state_source = (
        ROOT / "apps/yichen-desktop-ui/src/ai/ai-floating-state.ts"
    ).read_text(encoding="utf-8")
    layer_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/conversation-floating-layer.tsx"
    ).read_text(encoding="utf-8")
    styles = (ROOT / "apps/yichen-desktop-ui/src/styles.css").read_text(
        encoding="utf-8"
    )

    assert shell_source.rindex("<FullPageLayer") < shell_source.index(
        "<ConversationFloatingLayer"
    )
    assert "aiFloatingReducer" in state_source
    assert 'type: "ai.move"' in state_source
    assert 'type: "ai.resize"' in state_source
    assert "ResizeObserver" in layer_source
    assert "setPointerCapture" in layer_source
    assert "resizeDirections.map" in layer_source
    assert ".conversation-floating-layer" in styles
    assert "z-index: 200" in styles


def test_ai_float_uses_the_authenticated_beichen_command_path() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    controller = (source_root / "app/use-app-controller.ts").read_text(
        encoding="utf-8"
    )
    adapter = (source_root / "platform/beichen-runtime.ts").read_text(
        encoding="utf-8"
    )
    layer = (source_root / "ui/ai-floating-layer.tsx").read_text(
        encoding="utf-8"
    )

    assert '"beichen_conversation_send"' in adapter
    assert '"beichen_conversation_cancel"' in adapter
    send_adapter = adapter.split("  send(", 1)[1].split("  async stageVoice", 1)[0]
    assert "channel_id" not in send_adapter
    assert "model_id" not in send_adapter
    assert "beichenRuntime.send(" in controller
    assert "beichenRuntime.cancel(" in controller
    assert "<textarea" in layer
    assert "richMediaEnabled ? state.pendingAttachments : []" in layer
    assert "activityContext" in layer
    assert "activeRequestId" in layer


def test_settings_embed_beichen_without_creating_another_chat_surface() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    shell = (source_root / "ui/desktop-shell.tsx").read_text(encoding="utf-8")
    adapter = (source_root / "platform/beichen-runtime.ts").read_text(
        encoding="utf-8"
    )
    tauri = _read_json(ROOT / "apps/yichen-desktop/src-tauri/tauri.conf.json")

    assert "易辰框架" in shell
    assert "北辰中枢" in shell
    assert "BeichenSettingsPanel" in shell
    assert "beichen_frontend_embed_info" not in shell
    assert '<iframe' not in shell
    assert shell.count("<ConversationFloatingLayer") == 1
    assert '"beichen_frontend_embed_info"' in adapter
    csp = tauri["app"]["security"]["csp"]
    assert "frame-src http://127.0.0.1:*" in csp
    assert "http://*" not in csp


def test_activity_context_resolves_only_the_work_surface_below_ai() -> None:
    resolver_source = (
        ROOT / "apps/yichen-desktop-ui/src/app/activity-context.ts"
    ).read_text(encoding="utf-8")
    shell_source = (
        ROOT / "apps/yichen-desktop-ui/src/ui/desktop-shell.tsx"
    ).read_text(encoding="utf-8")

    assert "activeSubpage" in resolver_source
    assert "candidate.zIndex > top.zIndex" in resolver_source
    assert "activeSystemTool" in resolver_source
    assert "AiFloatingState" not in resolver_source
    assert "aiFloating" not in resolver_source
    assert "resolveActivityContext" in shell_source
    assert "buildActivityContextEnvelope" in shell_source
    assert "activityContext={contextualAiActivityContext}" in shell_source


def test_activity_projection_separates_safe_fields_from_authorized_reads() -> None:
    contract_source = (
        ROOT / "crates/yichen-contracts/src/activity_context.rs"
    ).read_text(encoding="utf-8")
    projection_source = (
        ROOT / "apps/yichen-desktop-ui/src/app/activity-projection.ts"
    ).read_text(encoding="utf-8")
    state_source = (
        ROOT / "apps/yichen-desktop-ui/src/app/app-state.ts"
    ).read_text(encoding="utf-8")

    assert "ActivityContextProjection" in contract_source
    assert "ActivityAuthorizedObject" in contract_source
    assert "allowed_fields" in contract_source
    assert "expires_at_unix_ms" in contract_source
    assert '"body" | "content" | "draft" | "raw" | "text"' in contract_source
    authorized_section = contract_source.split("pub struct ActivityAuthorizedObject", 1)[1]
    authorized_section = authorized_section.split("}", 1)[0]
    assert "content:" not in authorized_section
    assert "authorizedObjects: ReadonlyArray<ActivityAuthorizedObject> = []" in projection_source
    assert 'key: "runtime.mode"' in projection_source
    assert "body" not in projection_source
    assert "draft" not in projection_source
    assert "ActivityContextEnvelope" not in state_source


def test_page_and_ai_writes_share_one_revisioned_use_case_boundary() -> None:
    contract_source = (
        ROOT / "crates/yichen-contracts/src/revisioned_write.rs"
    ).read_text(encoding="utf-8")
    coordinator_source = (
        ROOT / "apps/yichen-desktop-ui/src/core/revisioned-write.ts"
    ).read_text(encoding="utf-8")
    controller_source = (
        ROOT / "apps/yichen-desktop-ui/src/app/use-app-controller.ts"
    ).read_text(encoding="utf-8")

    assert "RevisionedWritePrecondition" in contract_source
    assert "expected_revision" in contract_source
    assert "UnsavedChanges" in contract_source
    for resolution in ("Save", "Discard", "Refresh", "Cancel"):
        assert resolution in contract_source
    assert 'origin === "ai"' in coordinator_source
    assert "activeEdit?.hasUnsavedChanges" in coordinator_source
    assert "await execute(decision.precondition)" in coordinator_source
    assert "executeRevisionedWrite" in controller_source
    assert "runtimeMode.change(mode, precondition.expected_revision)" in controller_source
    assert "aiRuntime" not in controller_source


def test_visual_tokens_effects_and_motion_preference_have_single_definitions() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    styles = (source_root / "styles.css").read_text(encoding="utf-8")
    tokens = (source_root / "design/tokens.css").read_text(encoding="utf-8")
    effects = (source_root / "design/effects.ts").read_text(encoding="utf-8")
    app_source = (source_root / "App.tsx").read_text(encoding="utf-8")
    application_style = (source_root / "design/application-style.ts").read_text(
        encoding="utf-8"
    )
    authenticated_desktop_source = (
        source_root / "ui/authenticated-desktop.tsx"
    ).read_text(encoding="utf-8")
    storage = (
        source_root / "platform/visual-preferences-storage.ts"
    ).read_text(encoding="utf-8")

    assert 'import designTokensCss from "./tokens.css?inline"' in application_style
    assert 'import applicationCss from "../styles.css?inline"' in application_style
    assert "`${designTokensCss}\\n${applicationCss}`" in application_style
    assert re.search(r"#[0-9a-fA-F]{3,8}|rgb\(", styles) is None
    for token in (
        "--color-shell-base",
        "--color-text-primary",
        "--color-border-default",
        "--color-accent-fill",
        "--color-danger-fill",
        "--full-page-inset-block",
        "--full-page-inset-inline",
        "--motion-fast",
    ):
        assert token in tokens
    for effect in ("none", "fade_in", "corner_pop", "press_feedback"):
        assert effect in effects
    assert "Object.freeze" in effects
    assert 'data-reduced-motion={visualPreferences.reduceMotion}' in authenticated_desktop_source
    assert '"yichen.visual-preferences.v1."' in storage
    assert "storageKey(personId)" in storage
    assert "样例/tools/design-tokens" not in app_source

def test_stage_e_keyboard_and_visual_verification_assets_are_repeatable() -> None:
    source_root = ROOT / "apps/yichen-desktop-ui/src"
    styles = (source_root / "styles.css").read_text(encoding="utf-8")
    full_page = (source_root / "ui/full-page-layer.tsx").read_text(
        encoding="utf-8"
    )
    confirmation = (source_root / "ui/confirmation-layer.tsx").read_text(
        encoding="utf-8"
    )
    visual_entry = (
        ROOT / "tools/verify/b042-visual-entry.tsx"
    ).read_text(encoding="utf-8")
    screenshot_check = (
        ROOT / "tools/verify/check-b042-screenshots.ps1"
    ).read_text(encoding="utf-8")
    screenshot_capture = (
        ROOT / "tools/verify/capture-b042-screenshots.ps1"
    ).read_text(encoding="utf-8")

    assert "button:focus-visible" in styles
    assert "input:focus-visible" in styles
    assert "outline: 2px solid var(--color-accent-focus)" in styles
    assert "closeButton.current?.focus()" in full_page
    assert 'event.key === "Escape"' in full_page
    assert "cancelButton.current?.focus()" in confirmation
    assert "showModal()" in confirmation
    assert 'scene === "settings"' in visual_entry
    assert 'scene === "windows"' in visual_entry
    assert 'scene === "confirmation"' in visual_entry
    for required_prop in (
        "workspaces={workspaces}",
        "workspacePage={workspacePage}",
        "layoutBusy={false}",
        "onSaveLayout={async () => null}",
        'activeSettingsSection={settingsOpen ? "appearance" : "general"}',
        "onSelectSettingsSection={() => {}}",
        "onActivitySelectionChange={() => {}}",
    ):
        assert required_prop in visual_entry
    for dimensions in ("960, 640", "1366, 768", "1920, 1080"):
        assert dimensions in screenshot_check
    for edge_size in ("960,640", "1366,768", "1920,1080"):
        assert edge_size in screenshot_capture
