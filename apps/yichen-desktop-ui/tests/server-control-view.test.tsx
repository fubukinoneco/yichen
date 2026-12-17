import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";
import type { ServerInitializationReadiness } from "../../../.tmp/yichen-contracts/index.js";
import {
  type InterconnectReadState,
  InterconnectStatusSummary,
  markInterconnectReadFailed,
} from "../src/components/server/interconnect-status-sidebar.js";
import {
  mergeServerListenerCapacity,
  reconcileServerInitializationNetwork,
  ServerControlView,
  type ServerInitializationNetworkState,
  serverInitializationAddressMatchesPort,
  serverInitializationErrorMessage,
  ServerPdiExposureControl,
  WorkspaceProfileForm,
} from "../src/components/server/server-control-view.js";
import { ServerMemberProfileEditor } from "../src/components/server/server-member-profile-editor.js";
import type { InterconnectNetworkSettingsSnapshot } from "../src/platform/interconnect-network-runtime.js";
import type { PersonalDeviceControlSnapshot } from "../src/platform/personal-device-control-runtime.js";
import type { ServerControlSnapshot } from "../src/platform/server-control-runtime.js";

const personalHostingSnapshot: PersonalDeviceControlSnapshot = {
  schema_version: 1,
  workspaces: {
    schema_version: 1,
    active_workspace_id: "local-workspace",
    entries: [],
  },
  personal_hosting: {
    beichen_enabled: false,
    supported: true,
    enabled: true,
    join_password_configured: true,
    listener_state: "listening",
    invitation_code: "yichen-invite-v1.personal",
    listen_addresses: ["https://127.0.0.1:28450"],
    tls_fingerprint: "sha256:personal",
    error_code: null,
  },
  hosting_mode: "both",
};

test("workspace profile controls expose only personal name or server public description", () => {
  const personal = renderToStaticMarkup(
    <WorkspaceProfileForm
      displayName="Personal desk"
      personal
      running={false}
      busy={false}
      onSave={() => undefined}
    />,
  );
  assert.match(personal, /个人工作区名称/);
  assert.match(personal, /value="Personal desk"/);
  assert.doesNotMatch(personal, /公开简介|password|现有连接/);
  const server = renderToStaticMarkup(
    <WorkspaceProfileForm
      displayName="Research circle"
      description="Public research"
      personal={false}
      running
      busy={false}
      onSave={() => undefined}
    />,
  );
  assert.match(server, /服务器名称/);
  assert.match(server, /公开简介/);
  assert.match(server, /Public research/);
  assert.match(server, /短暂中断现有连接/);
  assert.doesNotMatch(server, /admin_note|password/);
});

const readyToCreateServer: ServerInitializationReadiness = {
  schema_version: 1,
  authenticated: true,
  circle_service_available: true,
  server_root_available: true,
  server_workspace_initialized: false,
  can_initialize: true,
  reason: null,
};

test("server creation errors keep their actionable runtime category", () => {
  assert.equal(
    serverInitializationErrorMessage({
      code: "interconnect.network.server_candidate_port_mismatch",
    }),
    "监听地址端口与服务器端口不一致，请检查网络设置",
  );
  assert.equal(
    serverInitializationErrorMessage({ code: "server.initialization_failed" }),
    "本机服务器数据初始化失败，请刷新状态后重试",
  );
  assert.equal(
    serverInitializationErrorMessage({
      code: "server.initialization_root_incomplete",
    }),
    "服务器目录中存在未完成的初始化材料，系统不会自动覆盖或删除，请先执行显式修复",
  );
  assert.equal(
    serverInitializationErrorMessage({
      code: "server.initialization_database_failed",
    }),
    "服务器数据库创建或结构初始化失败，现有服务器目录不会被覆盖",
  );
});

test("member editor supports owners and current registration fields without exposing a public note", () => {
  const html = renderToStaticMarkup(
    <ServerMemberProfileEditor
      member={{
        member_id: "owner",
        display_name: "Owner",
        admin_note: "Confidential note",
        profile_answers: [{ field_id: "department", value: "Operations" }],
        role: "owner",
        primary_role_id: "owner",
        status: "active",
        devices: [],
        last_interaction_at_unix_ms: null,
      }}
      fields={[
        {
          field_id: "user_nickname",
          title: "申请昵称",
          description: "",
          required: true,
          input_kind: "short_text",
          sort_order: 1,
        },
        {
          field_id: "department",
          title: "部门",
          description: "",
          required: true,
          input_kind: "short_text",
          sort_order: 2,
        },
      ]}
      busy={false}
      onSave={async () => true}
      onClose={() => undefined}
    />,
  );
  assert.match(html, /管理备注（仅管理端可见）/);
  assert.match(html, /Confidential note/);
  assert.match(html, /部门/);
  assert.match(html, /value="Operations"/);
  assert.doesNotMatch(html, /申请昵称/);
});

const initializedSnapshot: ServerControlSnapshot = {
  schema_version: 1,
  initialized: true,
  server_id: "server-01",
  workspace_id: "workspace-01",
  display_name: "研发服务器",
  invitation_code: "yichen-invite-v1.server",
  join_password_configured: true,
  registration_policy: {
    schema_version: 1,
    workspace_id: "workspace-01",
    revision: 3,
    password_required: true,
    fields: [
      {
        field_id: "user_nickname",
        title: "用户昵称：",
        description: "用于服务器内显示的名称",
        required: true,
        input_kind: "short_text",
        sort_order: 10,
      },
      {
        field_id: "application_reason",
        title: "申请原因：",
        description: "说明申请加入此服务器的原因",
        required: true,
        input_kind: "long_text",
        sort_order: 20,
      },
    ],
  },
  policy_generation: 7,
  roles: [
    {
      role_id: "administrator",
      display_name: "管理员",
      kind: "administrator",
      rank: 200,
      system_role: true,
    },
    {
      role_id: "core_administrator",
      display_name: "核心管理员",
      kind: "core_administrator",
      rank: 300,
      system_role: true,
    },
    {
      role_id: "member",
      display_name: "普通用户",
      kind: "member",
      rank: 100,
      system_role: true,
    },
  ],
  server_supported: true,
  listener: {
    connection_capacity: 32,
    active_connections: 0,
    rejected_connections: 0,
    worker_spawn_failures: 0,
    desired_enabled: true,
    enabled: true,
    state: "listening",
    recovery_state: "succeeded",
    listen_addresses: ["https://127.0.0.1:28451"],
  },
  pending_applications: [
    {
      application_id: "application-01",
      display_name: "林一",
      device_name: "工作笔记本",
      answers: [
        {
          field_id: "user_nickname",
          title: "用户昵称：",
          value: "林一",
        },
        {
          field_id: "application_reason",
          title: "申请原因：",
          value: "加入研发协作",
        },
      ],
      status: "pending_review",
      submitted_at_unix_ms: 1_700_000_000_000,
      expires_at_unix_ms: 1_700_086_400_000,
    },
  ],
  members: [
    {
      member_id: "member-01",
      display_name: "管理员",
      admin_note: "管理端备注",
      profile_answers: [{ field_id: "application_reason", value: "原始资料" }],
      role: "owner",
      primary_role_id: "owner",
      status: "active",
      last_interaction_at_unix_ms: 1_700_000_100_000,
      devices: [
        {
          device_id: "device-01",
          device_name: "主机",
          status: "allowed",
          last_interaction_at_unix_ms: 1_700_000_100_000,
        },
      ],
    },
  ],
  content: [
    {
      content_id: "server.forum",
      display_name: "论坛",
      kind: "module",
      module_kind: "forum",
      source_availability: "available",
      enabled: true,
      allowed_role_ids: ["administrator", "core_administrator", "member"],
    },
  ],
  health: {
    schema_version: 1,
    state: "healthy",
    database_state: "healthy",
    listener_state: "healthy",
    warning_counts: {
      pending_applications: 0,
      members: 0,
      member_devices: 0,
      orphan_member_devices: 0,
    },
    migration_current_version: 9,
    migration_target_version: 9,
    policy_generation: 8,
    recovery_attempts: 0,
    checked_at_unix_ms: 1_700_000_200_000,
    last_healthy_at_unix_ms: 1_700_000_200_000,
  },
  stale: false,
  refreshed_at_unix_ms: 1_700_000_200_000,
};

test("full control exposes personal connection and server management as first-level pages", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /互联服务管理/);
  assert.match(html, /待审批 1/);
  assert.match(html, /成员 1/);
  assert.match(html, /内容 1/);
  assert.match(html, /服务器端口/);
  assert.doesNotMatch(html, />网络<\/button>/);
  assert.doesNotMatch(html, />论坛<\/button>/);
  assert.match(html, /服务器对外服务/);
  assert.match(html, /本地论坛、工作区与数据保留/);
  assert.match(html, /运行健康/);
  assert.match(html, /只读自检/);
  assert.match(html, /显式修复/);
  assert.match(html, /数据库/);
  assert.match(html, /隔离记录/);
  assert.match(html, /127.0.0.1:28451/);
  assert.match(html, /yichen-invite-v1.server/);
  assert.match(html, /aria-label="复制服务器邀请代码"/);
  assert.match(html, /个人设备连接/);
  assert.match(html, /服务器管理/);
  assert.match(html, /aria-current="page"/);
  assert.match(html, /认证与申请表/);
  assert.match(html, /分组与权限/);
  assert.doesNotMatch(html, /当前开放：个人设备与服务器/);
  assert.doesNotMatch(html, /个人设备加入密码/);
});

test("server overview keeps the last successful snapshot visible when refresh is stale", () => {
  const health = initializedSnapshot.health;
  assert.ok(health);
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        stale: true,
        stale_reason_code: "server.health_check_in_progress",
        health: {
          ...health,
          state: "degraded",
          database_state: "unavailable",
          diagnostic_code: "server.database_unavailable",
        },
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /正在显示上次成功读取的服务器数据/);
  assert.match(html, /另一项自检仍在进行/);
  assert.match(html, /降级运行/);
  assert.match(html, /数据库连接暂不可用/);
});

test("server PDI exposure distinguishes unavailable, explicit off, on and busy states", () => {
  const render = (exposed: boolean | null, busy = false, serverSupported = true) =>
    renderToStaticMarkup(
      <ServerPdiExposureControl
        exposed={exposed}
        busy={busy}
        serverSupported={serverSupported}
        onSetExposure={() => undefined}
      />,
    );
  const unavailable = render(null);
  assert.match(unavailable, /暴露个人设备互联中的所有北辰中枢/);
  assert.match(unavailable, /当前状态不可用/);
  assert.doesNotMatch(unavailable, /已关闭|type="checkbox"/);
  const off = render(false);
  assert.match(off, /已关闭/);
  assert.match(off, /type="checkbox"/);
  assert.doesNotMatch(off, /checked=""|disabled=""/);
  assert.match(render(true), /checked=""/);
  assert.match(render(true, true), /disabled=""/);
  assert.match(render(false, false, false), /disabled=""/);
  assert.doesNotMatch(render(true, false, false), /disabled=""/);
});

test("a stale server projection cannot show cached PDI exposure as current or writable", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        pdi_server_exposed: true,
        stale: true,
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );
  assert.match(html, /暴露个人设备互联中的所有北辰中枢/);
  assert.match(html, /当前状态不可用/);
  assert.doesNotMatch(html, /visually-hidden">暴露个人设备互联中的所有北辰中枢/);
});

test("server sidebar prioritizes local listeners and actionable summaries, not arbitrary member names", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="sidebar"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
      onOpenFullPage={() => {}}
    />,
  );

  assert.doesNotMatch(html, /管理员/);
  assert.match(html, /互联状态/);
  assert.match(html, /本机工作区/);
  assert.match(html, /本机监听状态/);
  assert.match(html, /个人设备/);
  assert.match(html, /正在监听/);
  assert.match(html, /待审批申请/);
  assert.match(html, /成员账号/);
  assert.match(html, /处理中连接/);
  assert.match(html, /外部可达性未检测/);
  assert.match(html, /管理本机互联/);
  assert.doesNotMatch(html, /在线人数|CPU|内存/);
  assert.doesNotMatch(html, /个人设备加入密码|服务器端口|保存角色/);
});

test("sidebar unknown or failed reads never masquerade as closed listeners", () => {
  const html = renderToStaticMarkup(
    <InterconnectStatusSummary
      server={{ phase: "failed" }}
      personal={{ phase: "loading" }}
      refreshing={false}
      onRefresh={() => undefined}
    />,
  );
  assert.match(html, /状态未知/);
  assert.match(html, /尚未确认监听状态/);
  assert.match(html, /读取失败，请刷新/);
  assert.doesNotMatch(html, /未开放|均未开放|尚未创建/);
});

test("sidebar keeps last successful values but explicitly marks stale and refresh failure", () => {
  const personal: InterconnectReadState<PersonalDeviceControlSnapshot> = {
    phase: "ready",
    value: personalHostingSnapshot,
    readAtUnixMs: 1_700_000_200_000,
    refreshFailed: false,
  };
  const failedPersonal = markInterconnectReadFailed(personal);
  assert.equal(failedPersonal.phase, "ready");
  if (failedPersonal.phase === "ready")
    assert.strictEqual(failedPersonal.value, personalHostingSnapshot);
  const html = renderToStaticMarkup(
    <InterconnectStatusSummary
      server={{
        phase: "ready",
        value: { ...initializedSnapshot, stale: true },
        readAtUnixMs: 1_700_000_200_000,
        refreshFailed: false,
      }}
      personal={failedPersonal}
      refreshing={false}
      onRefresh={() => undefined}
    />,
  );
  assert.match(html, /上次：正在监听/);
  assert.match(html, /数据待更新/);
  assert.match(html, /上次待审批/);
  assert.doesNotMatch(html, /data-status="open"/);
});

test("sidebar and full approval labels express the pending query bound honestly", () => {
  const application = initializedSnapshot.pending_applications[0];
  assert.ok(application);
  const bounded = {
    ...initializedSnapshot,
    pending_applications: Array.from({ length: 100 }, (_, index) => ({
      ...application,
      application_id: `application-${index}`,
    })),
  };
  const sidebar = renderToStaticMarkup(
    <ServerControlView
      presentation="sidebar"
      initialSnapshot={bounded}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );
  const full = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={bounded}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );
  assert.match(sidebar, /至少 100 项/);
  assert.match(full, /待审批 至少 100/);
});

test("sidebar reflects actual listening state rather than enabled preference", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="sidebar"
      initialSnapshot={{
        ...initializedSnapshot,
        listener: {
          ...initializedSnapshot.listener,
          enabled: true,
          state: "failed",
          recovery_state: "failed",
        },
      }}
      initialWorkspaceSnapshot={{
        ...personalHostingSnapshot,
        personal_hosting: {
          ...personalHostingSnapshot.personal_hosting,
          enabled: true,
          listener_state: "stopped",
        },
      }}
    />,
  );
  assert.match(html, /监听失败/);
  assert.match(html, /未开放/);
  assert.doesNotMatch(html, /正在监听|data-status="open"/);
});

test("server overview includes networking without a separate network tab", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="overview"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );
  assert.match(html, /服务器端口/);
  assert.match(html, /公开简介/);
  assert.doesNotMatch(html, />网络<\/button>/);
});

test("server page presents a bounded creation state instead of an initialization tab", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialReadiness={readyToCreateServer}
      initialSnapshot={{
        ...initializedSnapshot,
        initialized: false,
        server_id: null,
        workspace_id: null,
        display_name: null,
        invitation_code: null,
        join_password_configured: false,
        pending_applications: [],
        members: [],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /服务器创建条件已就绪/);
  assert.match(html, /创建本机服务器/);
  assert.match(html, /我的易辰服务器/);
  assert.match(html, /https:\/\/127\.0\.0\.1:28451/);
  assert.match(html, /持续有效/);
  assert.doesNotMatch(html, /一年/);
  assert.doesNotMatch(html, /初始化本机服务器|正在初始化/);
  assert.match(html, /正在读取服务器控制中的监听端口/);
  assert.doesNotMatch(html, /设置中的端口|设置中的服务器端口/);
  assert.match(html, /type="url"[^>]*disabled/);
  assert.match(html, /type="submit"[^>]*disabled/);
});

test("server initialization address follows the configured server port", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialReadiness={readyToCreateServer}
      initialServerPort={31_451}
      initialSnapshot={{
        ...initializedSnapshot,
        initialized: false,
        server_id: null,
        workspace_id: null,
        display_name: null,
        invitation_code: null,
        join_password_configured: false,
        pending_applications: [],
        members: [],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /https:\/\/127\.0\.0\.1:31451/);
  assert.doesNotMatch(html, /https:\/\/127\.0\.0\.1:28451/);
  assert.doesNotMatch(html, /正在读取服务器控制中的监听端口/);
  assert.doesNotMatch(html, /设置中的端口|设置中的服务器端口/);
  assert.doesNotMatch(html, /type="submit"[^>]*disabled/);
});

test("server creation reports the exact blocked runtime condition", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialServerPort={28_451}
      initialReadiness={{
        ...readyToCreateServer,
        circle_service_available: false,
        can_initialize: false,
        reason: "circle_service_unavailable",
      }}
      initialSnapshot={{
        ...initializedSnapshot,
        initialized: false,
        server_id: null,
        workspace_id: null,
        display_name: null,
        invitation_code: null,
        join_password_configured: false,
        pending_applications: [],
        members: [],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
      onEnableServerMode={async () => true}
    />,
  );

  assert.match(html, /当前无法创建服务器/);
  assert.match(html, /切换到服务器或混合模式/);
  assert.match(html, /服务器模式<\/dt><dd>未启用/);
  assert.match(html, /启用混合模式/);
  assert.match(html, /type="submit"[^>]*disabled/);
  assert.doesNotMatch(html, /服务器初始化失败/);
});

test("network tab callback immediately updates initialization port validation", () => {
  let initializationNetwork: ServerInitializationNetworkState = {
    serverAddress: "https://127.0.0.1:28451",
    serverPortState: { phase: "ready", value: 28_451 },
  };
  const onNetworkSettingsChange = (
    settings: InterconnectNetworkSettingsSnapshot,
  ) => {
    initializationNetwork = reconcileServerInitializationNetwork(
      initializationNetwork,
      settings,
    );
  };

  onNetworkSettingsChange({
    schema_version: 1,
    revision: 8,
    personal_device_port: 31_450,
    circle_server_port: 31_451,
    listen_scope: "all_interfaces",
    personal_device_port_locked: false,
    circle_server_port_locked: false,
  });

  assert.deepEqual(initializationNetwork.serverPortState, {
    phase: "ready",
    value: 31_451,
  });
  assert.equal(initializationNetwork.serverAddress, "https://127.0.0.1:31451");
  assert.equal(
    serverInitializationAddressMatchesPort(
      initializationNetwork.serverAddress,
      initializationNetwork.serverPortState,
    ),
    true,
  );
});

test("network callback preserves a manually entered initialization address", () => {
  const initializationNetwork = reconcileServerInitializationNetwork(
    {
      serverAddress: "https://server.example.test:28451",
      serverPortState: { phase: "ready", value: 28_451 },
    },
    {
      schema_version: 1,
      revision: 9,
      personal_device_port: 31_450,
      circle_server_port: 31_451,
      listen_scope: "all_interfaces",
      personal_device_port_locked: false,
      circle_server_port_locked: false,
    },
  );

  assert.equal(
    initializationNetwork.serverAddress,
    "https://server.example.test:28451",
  );
  assert.equal(
    serverInitializationAddressMatchesPort(
      initializationNetwork.serverAddress,
      initializationNetwork.serverPortState,
    ),
    false,
  );
});

test("personal hosting remains fully manageable before server initialization", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialSnapshot={{
        ...initializedSnapshot,
        initialized: false,
        server_id: null,
        workspace_id: null,
        display_name: null,
        invitation_code: null,
        join_password_configured: false,
        pending_applications: [],
        members: [],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /个人设备服务/);
  assert.match(html, /个人设备对外服务/);
  assert.match(html, /本机工作区与数据保留/);
  assert.doesNotMatch(html, /个人设备加入密码/);
  assert.match(html, /仅同一身份设备可申请/);
  assert.match(html, /yichen-invite-v1.personal/);
  assert.doesNotMatch(html, /服务器尚未初始化|服务器尚未创建/);
  assert.doesNotMatch(html, /新成员加入密码（可选）/);
});

test("server content tab distinguishes modules components and source availability", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="content"
      initialSnapshot={{
        ...initializedSnapshot,
        content: [
          ...initializedSnapshot.content,
          {
            content_id: "yichen.journal",
            display_name: "日志",
            kind: "component",
            source_availability: "incompatible",
            enabled: false,
            allowed_role_ids: ["member"],
          },
        ],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /服务器内容权限/);
  assert.match(html, /模块 · server\.forum · 可用/);
  assert.match(html, /开放论坛/);
  assert.doesNotMatch(html, /可见角色/);
  assert.match(html, /组件 · yichen\.journal · 不兼容/);
  assert.match(html, /未声明为工作区服务，或尚未提供远程执行适配器/);
  assert.match(html, /data-configurable="false"/);
  assert.doesNotMatch(html, /总开关由论坛页控制/);
  const incompatibleStart = html.indexOf('data-configurable="false"');
  const incompatibleEnd = html.indexOf("</article>", incompatibleStart);
  const incompatibleCard = html.slice(incompatibleStart, incompatibleEnd);
  assert.equal(
    (incompatibleCard.match(/<input[^>]*disabled/g) ?? []).length,
    1,
  );
});

test("server authentication page owns password mode and dynamic registration fields", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="authentication"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /认证模式与注册申请表/);
  assert.match(html, /注册时必须提供服务器密码/);
  assert.match(html, /服务器密码/);
  assert.match(html, /用户昵称：/);
  assert.match(html, /申请原因：/);
  assert.match(html, /添加信息条目/);
  assert.match(html, /请勿使用银行卡密码/);
});

test("application review shows answers and role without credential internals", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="applications"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /林一/);
  assert.match(html, /加入研发协作/);
  assert.match(html, /批准后角色/);
  assert.match(html, /普通用户/);
  assert.doesNotMatch(html, /person-02|device-02|password|credential/i);
});

test("member profiles keep local editing while legacy role controls are retired", () => {
  const administrator = initializedSnapshot.members[0];
  assert.ok(administrator);
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="members"
      initialSnapshot={{
        ...initializedSnapshot,
        members: [
          {
            ...administrator,
            role: "member",
            primary_role_id: "member",
          },
        ],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /共享用户与权限/);
  assert.doesNotMatch(html, /管理员的角色/);
  assert.match(html, /主机/);
  assert.doesNotMatch(html, /person-01|device-01/);
});

test("role management is replaced by the real independent authorization panel", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="roles"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /共享用户与权限/);
  assert.doesNotMatch(html, /服务器角色|添加自定义角色|保存角色/);
});

test("retained legacy role records do not resurrect the retired role editor", () => {
  const roleId = "forum_reader";
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="roles"
      initialSnapshot={{
        ...initializedSnapshot,
        roles: [
          ...initializedSnapshot.roles,
          {
            role_id: roleId,
            display_name: "论坛读者",
            kind: "custom",
            rank: 110,
            system_role: false,
          },
        ],
        content: initializedSnapshot.content.map((content) => ({
          ...content,
          allowed_role_ids: [...content.allowed_role_ids, roleId].sort(),
        })),
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /共享用户与权限/);
  assert.doesNotMatch(html, /删除角色论坛读者|保存角色/);
});

test("personal overview owns local hosting controls and keeps network work in a separate tab", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="personal_device"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /个人设备连接/);
  assert.doesNotMatch(html, /个人设备加入密码/);
  assert.match(html, /由源设备确认准入/);
  assert.doesNotMatch(
    html,
    /id="interconnect-port-settings-title-personal_device"/,
  );
  assert.match(html, /设备与申请/);
  assert.match(html, />网络<\/button>/);
  assert.doesNotMatch(html, /个人设备内容|yichen\.journal/);
  assert.doesNotMatch(html, /可见角色|服务器邀请代码/);
});

test("server overview owns the single network and firewall surface", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="overview"
      initialSnapshot={initializedSnapshot}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /服务器端口/);
  assert.match(html, /和个人设备端口相互独立/);
  assert.match(html, /Windows 防火墙/);
  assert.equal(
    (html.match(/id="interconnect-port-settings-title-server"/g) ?? []).length,
    1,
  );
});

test("capacity-only responses cannot overwrite concurrent listener lifecycle or business snapshots", () => {
  const next = mergeServerListenerCapacity(initializedSnapshot, {
    ...initializedSnapshot.listener,
    enabled: false,
    desired_enabled: false,
    state: "failed",
    recovery_state: "failed",
    connection_capacity: 2,
    active_connections: 6,
    rejected_connections: 3,
    worker_spawn_failures: 1,
  });
  assert.notStrictEqual(next, initializedSnapshot);
  assert.strictEqual(next.health, initializedSnapshot.health);
  assert.strictEqual(next.members, initializedSnapshot.members);
  assert.strictEqual(next.content, initializedSnapshot.content);
  assert.equal(next.listener.enabled, initializedSnapshot.listener.enabled);
  assert.equal(
    next.listener.desired_enabled,
    initializedSnapshot.listener.desired_enabled,
  );
  assert.equal(next.listener.state, initializedSnapshot.listener.state);
  assert.equal(
    next.listener.recovery_state,
    initializedSnapshot.listener.recovery_state,
  );
  assert.equal(next.listener.connection_capacity, 2);
  assert.equal(next.listener.active_connections, 6);
  assert.equal(next.listener.rejected_connections, 3);
  assert.equal(next.listener.worker_spawn_failures, 1);
});

test("personal services remain available when a persisted server is disabled by mode", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialSnapshot={{
        ...initializedSnapshot,
        invitation_code: null,
        server_supported: false,
        listener: {
          ...initializedSnapshot.listener,
          desired_enabled: false,
          enabled: false,
          state: "stopped",
          recovery_state: "not_requested",
          listen_addresses: [],
        },
        pending_applications: [],
        members: [],
        content: [],
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /个人设备服务/);
  assert.match(html, /yichen-invite-v1.personal/);
  assert.match(html, /服务器管理/);
  assert.doesNotMatch(html, /服务器对外服务/);
});

test("server page explains when the current runtime mode cannot host a server", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        invitation_code: null,
        server_supported: false,
        listener: {
          ...initializedSnapshot.listener,
          desired_enabled: false,
          enabled: false,
          state: "stopped",
          recovery_state: "not_requested",
          listen_addresses: [],
        },
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /当前模式未启用/);
  assert.match(html, /切换到服务器或混合模式/);
  assert.match(html, /服务器对外服务/);
  assert.match(html, /type="checkbox"[^>]*disabled/);
  assert.doesNotMatch(html, /个人设备加入密码/);
});

test("stopping external service remains visibly in progress", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        listener: {
          ...initializedSnapshot.listener,
          desired_enabled: false,
          enabled: true,
          state: "stopping",
          recovery_state: "pending",
        },
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );
  assert.match(html, /正在关闭对外服务并等待已受理任务收尾/);
  assert.match(html, /type="checkbox"[^>]*disabled/);
  assert.doesNotMatch(html, /自动开放已取消，但实际监听尚未停止/);
});

test("listener recovery keeps desired intent checked when the actual handle failed", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        listener: {
          ...initializedSnapshot.listener,
          desired_enabled: true,
          enabled: true,
          state: "failed",
          recovery_state: "failed",
          error_code: "server.listener_bind_failed",
        },
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /type="checkbox" checked=""/);
  assert.match(html, /role="alert"/);
  assert.match(html, /重试开放连接/);
  assert.match(html, /取消自动恢复/);
  assert.match(html, /server\.listener_bind_failed/);
  assert.match(html, /自动恢复失败/);
});

test("pending listener recovery without an error code does not invent a failure", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        listener: {
          ...initializedSnapshot.listener,
          desired_enabled: true,
          enabled: false,
          state: "stopped",
          recovery_state: "pending",
        },
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  assert.match(html, /自动开放设置已保存，正在等待监听启动/);
  assert.match(html, /重试开放连接/);
  assert.match(html, /正在恢复监听/);
  assert.doesNotMatch(html, /服务器监听未能启动/);
});

test("unsupported server mode still exposes cancellation for saved listener intent", () => {
  const html = renderToStaticMarkup(
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialSnapshot={{
        ...initializedSnapshot,
        server_supported: false,
        listener: {
          ...initializedSnapshot.listener,
          desired_enabled: true,
          enabled: false,
          state: "stopped",
          recovery_state: "pending",
        },
      }}
      initialWorkspaceSnapshot={personalHostingSnapshot}
    />,
  );

  const desiredSwitch = html.match(
    /<input type="checkbox" checked=""[^>]*>/,
  )?.[0];
  assert.ok(desiredSwitch);
  assert.doesNotMatch(desiredSwitch, /disabled/);
  assert.match(html, /取消自动恢复/);
});
