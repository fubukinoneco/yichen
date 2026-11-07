import { useState } from "react";
import { createRoot } from "react-dom/client";
import type {
  ServerListenerStatus,
  WorkspaceInterconnectSnapshot,
  WorkspacePageDeclaration,
} from "../../.tmp/yichen-contracts/index.js";
import { ServerListenerCapacityView } from "../../apps/yichen-desktop-ui/src/components/server/server-network-view.js";
import { WorkspaceManagementView } from "../../apps/yichen-desktop-ui/src/components/workspaces/workspace-management-view.js";
import { createWorkspaceInterconnectRuntime } from "../../apps/yichen-desktop-ui/src/platform/workspace-interconnect-runtime.js";
import "../../apps/yichen-desktop-ui/src/design/tokens.css";
import "../../apps/yichen-desktop-ui/src/styles.css";
import "../../apps/yichen-desktop-ui/src/components/workspaces/workspace-management-view.css";
import "../../apps/yichen-desktop-ui/src/components/server/server-network-view.css";

const snapshot: WorkspaceInterconnectSnapshot = {
  schema_version: 1,
  hosting_mode: "none",
  workspaces: {
    schema_version: 1,
    active_workspace_id: "local",
    entries: [
      {
        workspace_id: "local",
        display_name: "本机个人工作区",
        kind: "local_personal",
        connection_state: "local",
        is_current: true,
        server_id: null,
        device_id: null,
      },
      {
        workspace_id: "remote",
        display_name: "联调服务器",
        kind: "server",
        connection_state: "connected",
        is_current: false,
        server_id: "server",
        device_id: null,
        cached_role: "member",
      },
    ],
  },
  personal_hosting: {
    supported: false,
    enabled: false,
    beichen_enabled: false,
    join_password_configured: false,
    listener_state: "stopped",
    invitation_code: null,
    listen_addresses: [],
    tls_fingerprint: null,
    error_code: null,
  },
};
const page: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "local",
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};
const runtime = createWorkspaceInterconnectRuntime(
  async <TRequest, TResponse>(
    _tauri: string,
    command: string,
    _payload: TRequest,
  ): Promise<TResponse> => {
    await new Promise((resolve) => setTimeout(resolve, 200));
    if (command === "workspace.interconnect.server_join_prepare") {
      return {
        server_id: "server",
        workspace_id: "remote",
        display_name: "联调服务器",
        registration_policy: {
          schema_version: 1,
          workspace_id: "remote",
          revision: 1,
          password_required: true,
          fields: [
            {
              field_id: "user_nickname",
              title: "昵称",
              description: "",
              input_kind: "short_text",
              required: true,
              sort_order: 0,
            },
            {
              field_id: "notes",
              title: "申请备注",
              description: "",
              input_kind: "long_text",
              required: false,
              sort_order: 1,
            },
          ],
        },
      } as TResponse;
    }
    if (command === "workspace.server_account.login")
      return {
        workspace_id: "remote",
        snapshot: {
          ...snapshot,
          workspaces: { ...snapshot.workspaces, active_workspace_id: "remote" },
        },
      } as TResponse;
    return snapshot as TResponse;
  },
);

function Scene() {
  const [listener, setListener] = useState<ServerListenerStatus>({
    desired_enabled: true,
    enabled: true,
    state: "listening",
    recovery_state: "not_requested",
    listen_addresses: ["127.0.0.1:443"],
    tls_fingerprint: null,
    error_code: null,
    connection_capacity: 32,
    active_connections: 3,
    rejected_connections: 0,
    worker_spawn_failures: 0,
  });
  return (
    <main style={{ maxWidth: 1080, margin: "0 auto", padding: 20 }}>
      <WorkspaceManagementView
        workspaces={snapshot.workspaces}
        workspacePage={page}
        workspaceClientAvailable
        personalHostingAvailable={false}
        initialSnapshot={snapshot}
        runtime={runtime}
        onDirectoryChanged={() => {}}
        onSelectWorkspace={async (workspaceId, forceReload) => {
          document.body.dataset.accountRefresh = `${workspaceId}:${forceReload}`;
        }}
      />
      <ServerListenerCapacityView
        listener={listener}
        onSave={async (capacity) => {
          const next = { ...listener, connection_capacity: capacity };
          setListener(next);
          return next;
        }}
      />
    </main>
  );
}

const root = document.getElementById("root");
if (root === null) throw new Error("Missing visual verification root");
createRoot(root).render(<Scene />);
