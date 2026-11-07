import type { CSSProperties } from "react";
import { createRoot } from "react-dom/client";

import type {
  IdentityAuthStatus,
  RuntimeModeStatus,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../.tmp/yichen-contracts/index.js";
import "../../apps/yichen-desktop-ui/src/design/tokens.css";
import "../../apps/yichen-desktop-ui/src/styles.css";
import "../../apps/yichen-desktop-ui/src/components/settings/visual-customization-settings.css";
import "../../apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css";
import { initialAiFloatingState } from "../../apps/yichen-desktop-ui/src/ai/ai-floating-state.js";
import { defaultVisualPreferences } from "../../apps/yichen-desktop-ui/src/design/visual-preferences.js";
import { createAuthenticatedServerRuntimeBundle } from "../../apps/yichen-desktop-ui/src/platform/authenticated-server-runtime-bundle.js";
import type { AiConversationBindings } from "../../apps/yichen-desktop-ui/src/ui/ai-floating-layer.js";
import { ConfirmationLayer } from "../../apps/yichen-desktop-ui/src/ui/confirmation-layer.js";
import { DesktopShell } from "../../apps/yichen-desktop-ui/src/ui/desktop-shell.js";
import {
  initialWindowManagerState,
  windowReducer,
} from "../../apps/yichen-desktop-ui/src/windows/window-state.js";

const auth: IdentityAuthStatus = {
  phase: "authenticated",
  setup_state: "ready",
  identity_count: 1,
  default_identity: null,
  session_kind: "formal_device",
  person_id: "a".repeat(64),
  display_name: "阶段验收用户",
  device_id: "b".repeat(32),
  personal_workspace_id: "c".repeat(32),
};

const mode: RuntimeModeStatus = {
  mode: "hybrid",
  revision: 2,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: true,
    member_registration: true,
    server_forum: true,
    service_gateway: true,
  },
};

const workspaces: WorkspaceListResult = {
  schema_version: 1,
  active_workspace_id: auth.personal_workspace_id ?? "c".repeat(32),
  entries: [
    {
      workspace_id: auth.personal_workspace_id ?? "c".repeat(32),
      display_name: "本机个人工作区",
      kind: "local_personal",
      connection_state: "local",
      is_current: true,
      server_id: null,
      device_id: null,
    },
  ],
};

const workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: auth.personal_workspace_id ?? "c".repeat(32),
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};

const verificationAiConversation = {
  state: { ...initialAiFloatingState, open: true },
  dispatch: () => {},
  onSend: async () => {},
  onVoiceCaptured: async () => {},
  onOpenConversation: async () => {},
  onLoadOlderMessages: async () => {},
  onLoadMoreConversations: async () => {},
  onBackToConversations: () => {},
  onRefreshAppearance: async () => {},
  onCancel: async () => {},
  onPickAttachments: async () => {},
  onDropPaths: async () => {},
  onRemoveAttachment: async () => {},
  onSaveAttachment: async () => {},
} satisfies AiConversationBindings;

const verificationServerRuntimes = createAuthenticatedServerRuntimeBundle(
  "b042-visual",
  async () => {
    throw new Error("visual verification does not invoke server runtimes");
  },
);

function windows() {
  let manager = initialWindowManagerState;
  for (const [id, title, x, y] of [
    ["workspace-one", "本机个人工作区", 80, 70],
    ["workspace-two", "资源整理工作区", 350, 190],
  ] as const) {
    manager = windowReducer(manager, {
      type: "window.open",
      window: {
        id,
        kind: "workspace_summary",
        contextRef: id,
        title,
        rect: { x, y, width: 560, height: 340 },
        minWidth: 360,
        minHeight: 240,
      },
    });
  }
  return manager;
}

function VerificationScene() {
  const parameters = new URLSearchParams(globalThis.location.search);
  const scene = parameters.get("scene");
  const theme = parameters.get("theme") === "liuli" ? "liuli" : "default";
  const reducedMotion = parameters.get("motion") === "reduced";
  const settingsOpen = scene === "settings";
  const confirmationOpen = scene === "confirmation";
  const manager = scene === "windows" ? windows() : initialWindowManagerState;
  const visualStyle =
    scene === "windows"
      ? ({
          "--visual-desktop-color": "#315664",
          "--visual-desktop-image":
            "url('/assets/celestial-shell-background.png')",
          "--visual-desktop-image-opacity": "1",
        } as CSSProperties)
      : undefined;
  return (
    <main
      className="authenticated-shell"
      data-authenticated="true"
      data-reduced-motion={String(reducedMotion)}
      data-theme={theme}
      data-verification-scene={scene ?? "desktop"}
      style={visualStyle}
    >
      <DesktopShell
        auth={auth}
        modeStatus={mode}
        workspaces={workspaces}
        workspacePage={workspacePage}
        serverRuntimes={verificationServerRuntimes}
        autostart={{ enabled: true, launches_in_background: true }}
        closePreference={null}
        visualPreferences={{
          ...defaultVisualPreferences,
          theme,
          reduceMotion: reducedMotion,
        }}
        activeTool={settingsOpen ? "desktop" : "workspaces"}
        modeBusy={false}
        workspaceBusy={false}
        autostartBusy={false}
        closePreferenceBusy={false}
        closePreferenceError={null}
        logoutBusy={false}
        layoutBusy={false}
        externalBlockingLayerOpen={confirmationOpen}
        errors={{}}
        onSelectTool={() => {}}
        onSelectWorkspace={async () => {}}
        onWorkspaceDirectoryChanged={() => {}}
        onRefreshWorkspaceProjection={async () => {}}
        onChangeMode={async () => true}
        onChangeAutostart={async () => true}
        onChangeClosePreference={async () => true}
        onChangeVisualPreferences={() => {}}
        onLoadBeichenFrontend={async () =>
          `http://127.0.0.1:8765/settings#access_token=${"a".repeat(64)}`
        }
        onLoadLlmWorkbenchFrontend={async () =>
          "http://127.0.0.1:8766/settings"
        }
        onLogout={async () => {}}
        onExit={async () => {}}
        onSaveLayout={async () => null}
        onOpenCatalogComponent={async () => {
          throw new Error("visual verification does not open components");
        }}
        onControlCatalogComponent={async () => true}
        windowManager={manager}
        dispatchWindow={() => {}}
        activeSubpage={settingsOpen ? "settings" : null}
        activeSettingsSection={settingsOpen ? "appearance" : "general"}
        activitySelection={null}
        aiConversation={verificationAiConversation}
        onSelectSettingsSection={() => {}}
        onActivitySelectionChange={() => {}}
        onOpenSubpage={() => {}}
        onCloseSubpage={() => {}}
      />
      <output
        id="b042-style-probe"
        hidden
        data-ready="true"
        data-theme={theme}
      />
      {confirmationOpen ? (
        <ConfirmationLayer
          model={{
            title: "确认退出易辰",
            summary: "当前运行状态已汇总，请确认是否继续退出。",
            details: ["数据库将正常停止", "当前没有不可恢复任务"],
            risk: "consequential",
            confirmLabel: "确认退出",
            cancelLabel: "取消",
            binding: {
              plan_id: "plan-verification",
              plan_version: 1,
              target_type: "desktop.application",
              target_id: "yichen-desktop",
              expected_revision: null,
            },
          }}
          busy={false}
          error={null}
          onCancel={() => {}}
          onConfirm={async () => {}}
        />
      ) : null}
    </main>
  );
}

const root = document.querySelector("#root");
if (!(root instanceof HTMLElement))
  throw new Error("verification root missing");
createRoot(root).render(<VerificationScene />);
