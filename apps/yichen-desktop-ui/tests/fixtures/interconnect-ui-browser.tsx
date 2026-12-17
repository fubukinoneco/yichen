import { createRoot } from "react-dom/client";
import type {
  InterconnectNetworkSettings,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import serverCss from "../../src/components/server/server-control-view.css?inline";
import { ServerControlView } from "../../src/components/server/server-control-view.js";
import firewallCss from "../../src/components/server/server-network-firewall-view.css?inline";
import networkCss from "../../src/components/server/server-network-view.css?inline";
import workspaceCss from "../../src/components/workspaces/workspace-management-view.css?inline";
import { WorkspaceManagementView } from "../../src/components/workspaces/workspace-management-view.js";
import tokensCss from "../../src/design/tokens.css?inline";
import { createInterconnectNetworkRuntime } from "../../src/platform/interconnect-network-runtime.js";
import { createPersonalDeviceControlRuntime } from "../../src/platform/personal-device-control-runtime.js";
import {
  createServerControlRuntime,
  type ServerControlSnapshot,
} from "../../src/platform/server-control-runtime.js";
import { createServerInitializationRuntime } from "../../src/platform/server-init-runtime.js";
import {
  createWorkspaceInterconnectRuntime,
  type WorkspaceInterconnectSnapshot,
} from "../../src/platform/workspace-interconnect-runtime.js";
import baseCss from "../../src/styles.css?inline";

const now = Date.UTC(2026, 9, 1, 8);
const workspaces: WorkspaceListResult = {
  schema_version: 1,
  active_workspace_id: "local-workspace",
  entries: [
    {
      workspace_id: "local-workspace",
      display_name: "本机个人工作区",
      kind: "local_personal",
      connection_state: "local",
      is_current: true,
      server_id: null,
      device_id: null,
      cached_role: "core_administrator",
      cached_role_at_unix_ms: now,
    },
    {
      workspace_id: "study",
      display_name: "书房电脑",
      local_alias: "书房",
      kind: "trusted_device",
      connection_state: "disconnected",
      is_current: false,
      server_id: null,
      device_id: "device-02",
      cached_role: "core_administrator",
      cached_role_at_unix_ms: now,
      last_diagnostic: {
        kind: "port_closed",
        code: "remote.port_closed_or_unreachable",
        retryable: true,
        occurred_at_unix_ms: now,
      },
    },
    {
      workspace_id: "circle",
      display_name: "一个名称比较长的研究与协作服务器工作区",
      public_description: "共同整理研究记录与协作资料。",
      kind: "server",
      connection_state: "connected",
      is_current: false,
      server_id: "server-01",
      device_id: null,
      cached_role: "member",
      cached_role_at_unix_ms: now,
    },
  ],
};
let workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "local-workspace",
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};
let snapshot: WorkspaceInterconnectSnapshot = {
  schema_version: 1,
  workspaces,
  hosting_mode: "both",
  personal_hosting: {
    supported: true,
    enabled: true,
    beichen_enabled: true,
    join_password_configured: true,
    listener_state: "listening",
    invitation_code: "yichen-invite-v1.personal",
    listen_addresses: ["https://127.0.0.1:28450"],
    tls_fingerprint: "sha256:fixture",
    error_code: null,
  },
};
let serverSnapshot: ServerControlSnapshot = {
  schema_version: 1,
  server_supported: true,
  initialized: true,
  server_id: "server-01",
  workspace_id: "circle",
  display_name: "研发协作服务器",
  public_description: "本机开放的协作空间",
  invitation_code: "yichen-invite-v1.server",
  join_password_configured: true,
  registration_policy: {
    schema_version: 1,
    workspace_id: "circle",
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
    ],
  },
  policy_generation: 1,
  roles: [
    {
      role_id: "member",
      display_name: "普通用户",
      kind: "member",
      rank: 100,
      system_role: true,
    },
  ],
  listener: {
    desired_enabled: true,
    enabled: true,
    state: "listening",
    recovery_state: "succeeded",
    connection_capacity: 32,
    active_connections: 2,
    rejected_connections: 0,
    worker_spawn_failures: 0,
    listen_addresses: ["https://127.0.0.1:28451"],
  },
  pending_applications: [],
  members: [
    {
      member_id: "fixture-member",
      display_name: "测试成员",
      admin_note: "",
      profile_answers: [],
      role: "member",
      primary_role_id: "member",
      status: "active",
      devices: [],
      last_interaction_at_unix_ms: now,
    },
  ],
  content: [],
  health: null,
  stale: false,
  stale_reason_code: null,
  refreshed_at_unix_ms: now,
};
const counts: Record<string, number> = {};
const selected: string[] = [];
const slowWorkspaceRead = new URLSearchParams(location.search).has("slow-read");
let releaseWorkspaceRead: (() => void) | undefined;
const releaseScopedRequests: Array<() => void> = [];
async function invokeFixture<TRequest, TResponse>(
  _tauri: string,
  command: string,
  payload: TRequest,
): Promise<TResponse> {
  counts[command] = (counts[command] ?? 0) + 1;
  const request = payload as Record<string, unknown>;
  let result: unknown;
  if (
    command === "workspace.interconnect.snapshot" &&
    slowWorkspaceRead &&
    releaseWorkspaceRead === undefined
  ) {
    const oldSnapshot = snapshot;
    return await new Promise<TResponse>((resolve) => {
      releaseWorkspaceRead = () => resolve(oldSnapshot as TResponse);
    });
  }
  if (command === "workspace.interconnect.join") {
    snapshot = {
      ...snapshot,
      workspaces: {
        ...snapshot.workspaces,
        entries: [
          ...snapshot.workspaces.entries,
          {
            workspace_id: "joined-device",
            display_name: "刚加入的个人设备",
            kind: "trusted_device",
            connection_state: "connected",
            is_current: false,
            server_id: null,
            device_id: "new-device",
          },
        ],
      },
    };
  }
  if (command === "server.control.listener_enabled_set") {
    const enabled = request.enabled === true;
    serverSnapshot = {
      ...serverSnapshot,
      listener: {
        ...serverSnapshot.listener,
        desired_enabled: enabled,
        enabled,
        state: enabled ? "listening" : "stopped",
      },
    };
  }
  if (command === "workspace.interconnect.personal_hosting_set") {
    const enabled = request.enabled === true;
    snapshot = {
      ...snapshot,
      personal_hosting: {
        ...snapshot.personal_hosting,
        enabled,
        listener_state: enabled ? "listening" : "stopped",
      },
    };
  }
  if (command === "workspace.interconnect.local_alias_set") {
    snapshot = {
      ...snapshot,
      workspaces: {
        ...snapshot.workspaces,
        entries: snapshot.workspaces.entries.map((entry) =>
          entry.workspace_id === request.workspace_id
            ? { ...entry, local_alias: request.local_alias as string | null }
            : entry,
        ),
      },
    };
  }
  if (command === "workspace.interconnect.server_join_prepare") {
    result = {
      server_id: "server-01",
      workspace_id: "circle",
      display_name: counts[command] === 1 ? "研发协作服务器" : "新作用域服务器",
      registration_policy: serverSnapshot.registration_policy,
    };
  } else if (command === "workspace.server_account.login") {
    result = { workspace_id: "circle", snapshot };
  } else if (command.startsWith("server.control.")) {
    result = serverSnapshot;
  } else if (command === "personal.device_trust.snapshot") {
    result = {
      schema_version: 1,
      generation: 1,
      applications: [],
      trusted_devices: [],
    };
  } else if (command === "interconnect.network_settings.status") {
    result = {
      schema_version: 1,
      revision: 1,
      personal_device_port: 28450,
      circle_server_port: 28451,
      listen_scope: "all_interfaces",
      personal_device_port_locked: true,
      circle_server_port_locked: true,
    } satisfies InterconnectNetworkSettings;
  } else if (command === "server.initialization_readiness") {
    result = {
      schema_version: 1,
      authenticated: true,
      circle_service_available: true,
      server_root_available: true,
      server_workspace_initialized: true,
      can_initialize: false,
      reason: null,
    };
  } else {
    result = snapshot;
  }
  const delayedCommand = new URLSearchParams(location.search).get(
    "slow-command",
  );
  if (command === delayedCommand) {
    return await new Promise<TResponse>((resolve) => {
      releaseScopedRequests.push(() => resolve(result as TResponse));
    });
  }
  return result as TResponse;
}
const serverRuntime = createServerControlRuntime(
  invokeFixture,
  async () => () => undefined,
);
const personalRuntime = createPersonalDeviceControlRuntime(invokeFixture);
const networkRuntime = createInterconnectNetworkRuntime(invokeFixture);
const initializationRuntime = createServerInitializationRuntime(invokeFixture);
const runtime = createWorkspaceInterconnectRuntime(invokeFixture);
const host = document.getElementById("root");
if (host === null) throw new Error("fixture.root_missing");
const root = createRoot(host);
const style = document.createElement("style");
style.textContent = [
  tokensCss,
  baseCss,
  serverCss,
  networkCss,
  firewallCss,
  workspaceCss,
  "html,body{margin:0;min-width:0;background:#f4f7f8;font-size:14px;color:#23343b}*{box-sizing:border-box}button,input,textarea,select{font:inherit}button{cursor:pointer}button:disabled{cursor:default}#root{padding:20px;min-width:0}.fixture-sidebar{width:280px;max-width:100%}.fixture-full{max-width:1100px;margin:auto}",
].join("\n");
document.head.append(style);
let surface =
  new URLSearchParams(location.search).get("surface") ?? "workspace";
function render() {
  root.render(
    surface === "workspace" ? (
      <div
        className="fixture-full"
        data-page-scope={workspacePage.display_name}
      >
        <WorkspaceManagementView
          workspaces={snapshot.workspaces}
          workspacePage={workspacePage}
          workspaceClientAvailable
          personalHostingAvailable
          initialSnapshot={slowWorkspaceRead ? null : snapshot}
          runtime={runtime}
          onDirectoryChanged={(directory) => {
            snapshot = { ...snapshot, workspaces: directory };
            render();
          }}
          onSelectWorkspace={async (workspaceId) => {
            selected.push(workspaceId);
          }}
        />
      </div>
    ) : (
      <div
        className={surface === "sidebar" ? "fixture-sidebar" : "fixture-full"}
      >
        <ServerControlView
          presentation={surface === "sidebar" ? "sidebar" : "full"}
          initialPage="server"
          initialSnapshot={serverSnapshot}
          initialWorkspaceSnapshot={snapshot}
          serverRuntime={serverRuntime}
          personalRuntime={personalRuntime}
          networkRuntime={networkRuntime}
          initializationRuntime={initializationRuntime}
          onOpenFullPage={() => {
            surface = "server";
            render();
          }}
        />
      </div>
    ),
  );
}
declare global {
  interface Window {
    interconnectTest: {
      counts: Record<string, number>;
      selected: string[];
      stopPersonal(): Promise<void>;
      staleServer(): Promise<void>;
      releaseWorkspaceRead(): void;
      releaseScopedRequest(index?: number): void;
      switchActiveWorkspace(): void;
      reloadSameWorkspace(): void;
    };
  }
}
window.interconnectTest = {
  counts,
  selected,
  releaseWorkspaceRead() {
    releaseWorkspaceRead?.();
  },
  releaseScopedRequest(index = 0) {
    releaseScopedRequests[index]?.();
  },
  reloadSameWorkspace() {
    workspacePage = {
      ...workspacePage,
      display_name: "same-workspace-reloaded",
    };
    render();
  },
  switchActiveWorkspace() {
    snapshot = {
      ...snapshot,
      workspaces: {
        ...snapshot.workspaces,
        active_workspace_id: "circle",
        entries: snapshot.workspaces.entries.map((entry) => ({
          ...entry,
          is_current: entry.workspace_id === "circle",
          display_name:
            entry.workspace_id === "circle"
              ? "已切换的新工作区"
              : entry.display_name,
        })),
      },
    };
    render();
  },
  async stopPersonal() {
    await personalRuntime.setHosting(false);
  },
  async staleServer() {
    serverSnapshot = {
      ...serverSnapshot,
      stale: true,
      stale_reason_code: "server.control.busy",
      refreshed_at_unix_ms: now - 120_000,
    };
    await serverRuntime.snapshot();
  },
};
render();
