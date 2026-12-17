import assert from "node:assert/strict";
import test from "node:test";
import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import type {
  WorkspaceEntry,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  selectedWorkspaceEntry,
  WorkspaceDirectoryDetail,
  WorkspaceDirectoryList,
} from "../src/components/workspaces/workspace-directory.js";
import {
  joinErrorMessage,
  joinPasswordForRequest,
  ServerRegistrationForm,
  targetLocatorInput,
  WorkspaceManagementView,
  WorkspaceTargetLocatorEditor,
} from "../src/components/workspaces/workspace-management-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import type { WorkspaceInterconnectSnapshot } from "../src/platform/workspace-interconnect-runtime.js";

test("registration labels distinguish required and optional fields for both input kinds", () => {
  const fields = [
    {
      field_id: "name",
      title: "昵称",
      description: "",
      input_kind: "short_text" as const,
      required: true,
    },
    {
      field_id: "contact",
      title: "联系",
      description: "",
      input_kind: "short_text" as const,
      required: false,
    },
    {
      field_id: "reason",
      title: "理由",
      description: "",
      input_kind: "long_text" as const,
      required: true,
    },
    {
      field_id: "notes",
      title: "备注",
      description: "",
      input_kind: "long_text" as const,
      required: false,
    },
  ].map((field, sort_order) => ({ ...field, sort_order }));
  const html = renderToStaticMarkup(
    <ServerRegistrationForm
      fields={fields}
      answers={{}}
      disabled={false}
      onAnswerChange={() => {}}
    />,
  );
  assert.match(html, /昵称（必填）/);
  assert.match(html, /联系（选填）/);
  assert.match(html, /理由（必填）/);
  assert.match(html, /备注（选填）/);
  assert.equal((html.match(/aria-required="true"/g) ?? []).length, 2);
  assert.equal((html.match(/aria-required="false"/g) ?? []).length, 2);
});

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
      cached_role_at_unix_ms: 1,
    },
    {
      workspace_id: "trusted-device-workspace",
      display_name: "书房电脑",
      kind: "trusted_device",
      connection_state: "disconnected",
      is_current: false,
      server_id: null,
      device_id: "device-02",
      local_alias: "书房",
      cached_role: "core_administrator",
      cached_role_at_unix_ms: 1,
      last_diagnostic: {
        kind: "port_closed",
        code: "remote.port_closed_or_unreachable",
        retryable: true,
        occurred_at_unix_ms: 1,
      },
    },
    {
      workspace_id: "server-workspace",
      display_name: "协作服务器",
      kind: "server",
      connection_state: "connected",
      is_current: false,
      server_id: "server-01",
      device_id: null,
      cached_role: "member",
      cached_role_at_unix_ms: 1,
    },
  ],
};

const snapshot: WorkspaceInterconnectSnapshot = {
  schema_version: 1,
  workspaces,
  personal_hosting: {
    beichen_enabled: false,
    supported: true,
    enabled: true,
    join_password_configured: false,
    listener_state: "listening",
    invitation_code: "yichen-invite-v1.personal",
    listen_addresses: ["https://192.168.1.20:28450"],
    tls_fingerprint: "sha256:personal",
    error_code: null,
  },
  hosting_mode: "personal_device",
};

const serverWorkspace = workspaces.entries.find(
  (entry) => entry.kind === "server",
);
assert.ok(serverWorkspace);

const workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "local-workspace",
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [
    {
      module_id: "system.resources",
      display_name: "资源管理器",
      kind: "resource_manager",
      availability: "available",
    },
  ],
  components: [],
  missing_components: [],
};

test("workspace management focuses joining switching exiting aliases roles and diagnostics", () => {
  const html = renderToStaticMarkup(
    <WorkspaceManagementView
      workspaces={workspaces}
      workspacePage={workspacePage}
      workspaceClientAvailable
      personalHostingAvailable
      initialSnapshot={snapshot}
      onDirectoryChanged={() => {}}
      onSelectWorkspace={async () => {}}
    />,
  );

  assert.match(html, /已知工作区/);
  assert.doesNotMatch(html, /当前工作区页面/);
  assert.match(html, /本机个人工作区/);
  assert.match(html, /书房/);
  assert.match(html, /协作服务器/);
  assert.match(html, /aria-label="连接书房电脑"/);
  assert.match(html, /aria-label="进入协作服务器"/);
  assert.match(html, /aria-label="查看协作服务器的信息"/);
  assert.match(html, /加入工作区/);
  assert.match(
    html,
    /aria-expanded="false" aria-controls="workspace-join-section"/,
  );
  assert.match(html, /aria-pressed="true"/);
  assert.doesNotMatch(html, /在服务器中的昵称/);
  assert.doesNotMatch(html, /type="password"/);
  assert.match(html, /最近连接：目标端口未开放/);
  assert.match(html, /核心管理员/);
  assert.match(html, /普通用户/);
  assert.doesNotMatch(html, /本机开放/);
  assert.doesNotMatch(html, /yichen-invite-v1.personal/);
  assert.doesNotMatch(html, /当前开放/);
});

test("workspace management can return from a server to the local workspace", () => {
  const switchedWorkspaces: WorkspaceListResult = {
    ...workspaces,
    active_workspace_id: "server-workspace",
    entries: workspaces.entries.map((entry) => ({
      ...entry,
      is_current: entry.workspace_id === "server-workspace",
    })),
  };
  const html = renderToStaticMarkup(
    <WorkspaceManagementView
      workspaces={switchedWorkspaces}
      workspacePage={workspacePage}
      workspaceClientAvailable
      personalHostingAvailable
      initialSnapshot={{ ...snapshot, workspaces: switchedWorkspaces }}
      onDirectoryChanged={() => {}}
      onSelectWorkspace={async () => {}}
    />,
  );

  assert.match(html, /aria-label="进入本机个人工作区"/);
});

test("server owners cannot discard the only ownership relationship locally", () => {
  const html = renderToStaticMarkup(
    directoryDetail({
      ...serverWorkspace,
      cached_role: "owner",
    }),
  );

  assert.match(html, /aria-label="协作服务器的服务器所有者不可退出"/);
  assert.match(html, /title="服务器所有者不可退出" disabled=""/);
  assert.doesNotMatch(html, /aria-label="退出协作服务器"/);
  assert.doesNotMatch(html, /管理协作服务器的服务器账号/);
});

test("directory selection only selects details; entering is a separate command", () => {
  const selected: string[] = [];
  const entered: string[] = [];
  const reconnected: string[] = [];
  const tree = WorkspaceDirectoryList({
    directory: workspaces,
    selectedId: "local-workspace",
    workspaceClientAvailable: true,
    operation: null,
    onSelect: (id) => selected.push(id),
    onEnter: (id) => entered.push(id),
    onReconnect: (id) => reconnected.push(id),
  });
  const buttons = elements(tree).filter((node) => node.type === "button");
  const select = buttons.find(
    (button) => button.props["aria-label"] === "查看协作服务器的信息",
  );
  assert.ok(select);
  (select.props.onClick as () => void)();
  assert.deepEqual(selected, ["server-workspace"]);
  assert.deepEqual(entered, []);
  assert.deepEqual(reconnected, []);
  const enter = buttons.find(
    (button) => button.props["aria-label"] === "进入协作服务器",
  );
  assert.ok(enter);
  (enter.props.onClick as () => void)();
  assert.deepEqual(entered, ["server-workspace"]);
});

test("directory details use local cached facts without replacing remote permissions", () => {
  const html = renderToStaticMarkup(
    directoryDetail({
      ...serverWorkspace,
      public_description: "协作与讨论",
      local_alias: "研究工作区",
      cached_role_id: "researcher",
      cached_role_display_name: "研究员",
    }),
  );
  assert.match(html, /研究工作区/);
  assert.match(html, /工作区名称.*协作服务器/);
  assert.match(html, /上次同步角色.*研究员/);
  assert.match(html, /角色同步时间/);
  assert.match(html, /协作与讨论/);
  assert.match(html, /researcher/);
  assert.match(html, /server-01/);
  assert.match(html, /aria-label="退出协作服务器"/);
  assert.match(html, /aria-label="管理协作服务器的服务器账号"/);
  assert.doesNotMatch(html, /在线成员|CPU|吞吐|可用模块|权限列表/);
});

test("selection falls back after removal without switching the active workspace", () => {
  assert.equal(
    selectedWorkspaceEntry(workspaces, "server-workspace")?.workspace_id,
    "server-workspace",
  );
  assert.equal(workspaces.active_workspace_id, "local-workspace");
  const removed = {
    ...workspaces,
    entries: workspaces.entries.filter((entry) => entry.kind !== "server"),
  };
  assert.equal(
    selectedWorkspaceEntry(removed, "server-workspace")?.workspace_id,
    "local-workspace",
  );
  assert.equal(
    selectedWorkspaceEntry({ ...workspaces, entries: [] }, null),
    null,
  );
});

test("current workspaces and non-retryable connections retain their action restrictions", () => {
  const html = renderToStaticMarkup(
    directoryDetail({
      ...serverWorkspace,
      is_current: true,
    }),
  );
  assert.match(html, /当前工作区/);
  assert.doesNotMatch(html, /aria-label="退出协作服务器"/);
  const list = renderToStaticMarkup(
    <WorkspaceDirectoryList
      directory={{
        ...workspaces,
        entries: workspaces.entries.map((entry) =>
          entry.kind === "server"
            ? { ...entry, connection_state: "fingerprint_changed" }
            : entry,
        ),
      }}
      selectedId="server-workspace"
      workspaceClientAvailable
      operation={null}
      onSelect={() => {}}
      onEnter={() => {}}
      onReconnect={() => {}}
    />,
  );
  assert.match(
    list,
    /aria-label="连接协作服务器" title="重新连接" disabled=""/,
  );
  assert.doesNotMatch(list, /aria-label="进入协作服务器"/);
});

test("removal confirmation distinguishes local record removal from account logout", () => {
  const html = renderToStaticMarkup(
    directoryDetail(
      {
        ...serverWorkspace,
        cached_role: null,
        connection_state: "membership_required",
      },
      true,
    ),
  );
  assert.match(html, /服务器端的待审批申请不会自动撤回/);
  assert.match(html, /确认移除本机申请记录协作服务器/);
  const server = renderToStaticMarkup(directoryDetail(serverWorkspace, true));
  assert.match(server, /其他设备不受影响/);
  assert.match(server, /确认退出协作服务器/);
});

function directoryDetail(workspace: WorkspaceEntry, forgetPending = false) {
  return (
    <WorkspaceDirectoryDetail
      workspace={workspace}
      busy={false}
      forgetPending={forgetPending}
      aliasEditing={false}
      aliasDraft=""
      onRequestForget={() => {}}
      onCancelForget={() => {}}
      onConfirmForget={() => {}}
      onStartAlias={() => {}}
      onAliasDraftChange={() => {}}
      onCancelAlias={() => {}}
      onSaveAlias={() => {}}
      onAccount={() => {}}
    />
  );
}

function elements(
  node: ReactNode,
): Array<ReactElement<Record<string, unknown>>> {
  if (Array.isArray(node)) return node.flatMap(elements);
  if (!isValidElement<Record<string, unknown>>(node)) return [];
  return [node, ...elements(node.props.children as ReactNode)];
}

test("server-only mode does not expose workspace join controls", () => {
  const html = renderToStaticMarkup(
    <WorkspaceManagementView
      workspaces={workspaces}
      workspacePage={workspacePage}
      workspaceClientAvailable={false}
      personalHostingAvailable={false}
      initialSnapshot={snapshot}
      onDirectoryChanged={() => {}}
      onSelectWorkspace={async () => {}}
    />,
  );

  assert.doesNotMatch(html, /加入工作区/);
  assert.doesNotMatch(html, /在服务器中的昵称/);
});

test("workspace join failures distinguish credential time from network failures", () => {
  for (const [code, expected] of [
    ["personal.link_host_credential_not_yet_valid", /凭证尚未生效.*系统时间/],
    ["personal.link_host_credential_expired", /凭证已过期/],
    ["personal.link_host_credential_rejected", /已连接到对方.*凭证校验失败/],
    ["personal.link_clock_skew_exceeded", /系统时间偏差超过连接允许范围/],
    ["personal.link_invitation_expired", /个人设备邀请已过期/],
  ] as const) {
    const message = joinErrorMessage(
      new DesktopRuntimeError(code, "trace-credential"),
    );
    assert.match(message, expected);
    assert.doesNotMatch(message, /网络连接|防火墙|端口/);
    assert.equal(joinErrorMessage(code), message);
  }
});

test("workspace join failures distinguish network, port and password causes", () => {
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError(
        "remote.name_resolution_failed",
        "trace-resolution",
      ),
    ),
    "无法解析设备或服务器地址，请检查当前联网状态和地址",
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError(
        "remote.port_closed_or_unreachable",
        "trace-port",
      ),
    ),
    "已找到地址，但目标端口未开放或被防火墙阻止",
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError(
        "server.join_password_rejected",
        "trace-password",
      ),
    ),
    "加入密码不正确，请核对后重试",
  );
});

test("TLS join diagnostics name the failed stage without inventing a fingerprint mismatch", () => {
  for (const code of ["remote.tls_rejected", "remote.tls_handshake_failed"]) {
    const message = joinErrorMessage(
      new DesktopRuntimeError(code, "trace-tls"),
    );
    assert.match(message, /握手失败/);
    assert.match(message, /不足以确认/);
    assert.doesNotMatch(message, /指纹与邀请不一致/);
  }
  assert.match(joinErrorMessage("remote.tls_handshake_timed_out"), /握手超时/);
  assert.match(
    joinErrorMessage("remote.tls_configuration_failed"),
    /本机.*配置/,
  );
  assert.match(joinErrorMessage("remote.protocol_mismatch"), /协议.*不匹配/);
  assert.match(
    joinErrorMessage("remote.fingerprint_mismatch"),
    /指纹与邀请不一致/,
  );
});

test("join passwords are disclosed only to the selected password-protected target", () => {
  assert.equal(
    joinPasswordForRequest("personal_device", false, " personal-secret "),
    null,
  );
  assert.equal(joinPasswordForRequest("server", false, "stale-secret"), null);
  assert.equal(
    joinPasswordForRequest("server", true, " server-secret "),
    " server-secret ",
  );
});

test("personal joins distinguish same-root policy from server account authentication", () => {
  assert.match(
    joinErrorMessage("personal.identity_mismatch"),
    /同一个 \.yid.*服务器账号登录不受此限制/,
  );
  assert.match(
    joinErrorMessage("personal.independent_root_link_retired"),
    /跨身份个人配对已停用/,
  );
  assert.match(
    joinErrorMessage("server.join_password_rejected"),
    /加入密码不正确/,
  );
});

test("locator input is optional and the editor separates saving from restoring signed addresses", () => {
  assert.deepEqual(targetLocatorInput("   "), {});
  assert.deepEqual(targetLocatorInput(" https://ddns.example:443 "), {
    target_locator: "https://ddns.example:443",
  });
  let prevented = false;
  let saved = 0;
  let cleared = 0;
  const edits: string[] = [];
  const tree = WorkspaceTargetLocatorEditor({
    value: "https://ddns.example:443",
    disabled: false,
    onChange: (value) => edits.push(value),
    onSave: () => {
      saved += 1;
    },
    onClear: () => {
      cleared += 1;
    },
  });
  const nodes = elements(tree);
  const input = nodes.find((node) => node.type === "input");
  assert.ok(input);
  assert.equal(input.props.type, "url");
  assert.equal(input.props.maxLength, 512);
  (input.props.onChange as (event: unknown) => void)({
    currentTarget: { value: "https://other.example:443" },
  });
  assert.deepEqual(edits, ["https://other.example:443"]);
  const form = nodes.find((node) => node.type === "form");
  assert.ok(form);
  (form.props.onSubmit as (event: unknown) => void)({
    preventDefault: () => {
      prevented = true;
    },
  });
  assert.equal(prevented, true);
  assert.equal(saved, 1);
  assert.equal(cleared, 0);
  const clear = nodes.find(
    (node) => node.type === "button" && node.props.type === "button",
  );
  assert.ok(clear);
  (clear.props.onClick as () => void)();
  assert.equal(cleared, 1);
  const busy = renderToStaticMarkup(
    <WorkspaceTargetLocatorEditor
      value=""
      disabled
      onChange={() => {}}
      onSave={() => {}}
      onClear={() => {}}
    />,
  );
  assert.equal((busy.match(/disabled=""/g) ?? []).length, 3);
  assert.match(
    joinErrorMessage("workspace.target_locator_invalid"),
    /同机测试.*清空.*邀请.*https:\/\/.*端口/,
  );
  assert.match(
    joinErrorMessage("workspace.connection_store_version_unsupported"),
    /更新版本.*停止连接/,
  );
});
