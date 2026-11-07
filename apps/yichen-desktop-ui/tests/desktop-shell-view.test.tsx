import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ComponentInstanceRecord,
  IdentityAuthStatus,
  InstanceRuntimeEntry,
  RuntimeModeStatus,
  WorkspaceListResult,
  WorkspacePageDeclaration,
} from "../../../.tmp/yichen-contracts/index.js";
import { initialAiFloatingState } from "../src/ai/ai-floating-state.js";
import type {
  FullPageTarget,
  SettingsSection,
  SystemToolTarget,
} from "../src/app/app-state.js";
import type { VisualPreferences } from "../src/design/visual-preferences.js";
import type { YichenDiagnosticInput } from "../src/diagnostics/yichen-diagnostics.js";
import {
  clearNotificationHistory,
  publishNotification,
} from "../src/notifications/notification-center.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import type { BeichenRuntimeStatus } from "../src/platform/beichen-runtime.js";
import {
  BeichenRepairModeControl,
  BeichenRepairStatus,
  compensateAndVerifyComponentRefreeze,
  DesktopShell,
  embeddedFrontendFailureMessage,
  localServerForumOwnerControlsAvailable,
  minimizedWindowContextCommands,
  resolveSettingsSection,
  workspaceCatalogModules,
  workspaceSubtitle,
} from "../src/ui/desktop-shell.js";
import { WindowLayer } from "../src/ui/window-layer.js";
import {
  type DesktopWindowRecord,
  initialWindowManagerState,
  type WindowManagerState,
  windowReducer,
} from "../src/windows/window-state.js";

const auth: IdentityAuthStatus = {
  phase: "authenticated",
  setup_state: "ready",
  identity_count: 1,
  default_identity: null,
  identities: [],
  session_kind: "formal_device",
  person_id: "a".repeat(64),
  display_name: "测试用户",
  device_id: "b".repeat(32),
  personal_workspace_id: "c".repeat(32),
};

const serverRuntimes =
  createAuthenticatedServerRuntimeBundle("desktop-shell-test");

const mode: RuntimeModeStatus = {
  mode: "personal",
  revision: 0,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: false,
    member_registration: false,
    server_forum: false,
    service_gateway: false,
  },
};

const serverMode: RuntimeModeStatus = {
  mode: "server",
  revision: 1,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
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

test("workspace subtitle appends public description after role identity", () => {
  assert.equal(
    workspaceSubtitle({
      workspace_id: "server",
      display_name: "Canonical",
      local_alias: "My alias",
      kind: "server",
      connection_state: "connected",
      is_current: true,
      cached_role_display_name: "研究员",
      public_description: "Public circle description",
    }),
    "已连接 · 研究员 · Public circle description",
  );
});

const workspacePage: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: auth.personal_workspace_id ?? "c".repeat(32),
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: (
    [
      ["system.browser", "browser"],
      ["system.component_catalog", "component_catalog"],
      ["system.resource_manager", "resource_manager"],
      ["system.download_center", "download_center"],
      ["system.mod_store", "repository"],
      ["system.job_center", "job_center"],
      ["system.ai_floating", "ai_floating"],
    ] as const
  ).map(([module_id, kind]) => ({
    module_id,
    display_name: module_id,
    kind: kind as WorkspacePageDeclaration["fixed_modules"][number]["kind"],
    availability: "available" as const,
  })),
  components: [],
  missing_components: [],
};

const aiConversation = {
  state: initialAiFloatingState,
  dispatch: () => {},
  onSend: async () => {},
  onLoadOlderMessages: async () => {},
  onRefreshAppearance: () => {},
  onCancel: async () => {},
  onPickAttachments: async () => {},
  onDropPaths: async () => {},
  onRemoveAttachment: async () => {},
  onSaveAttachment: async () => {},
  onVoiceCaptured: async () => {},
  onRespondInteraction: async () => {},
};

function render(
  activeTool: SystemToolTarget,
  windowManager: WindowManagerState = initialWindowManagerState,
  settingsOpen = false,
  runtimeMode: RuntimeModeStatus = mode,
  selectedWorkspacePage: WorkspacePageDeclaration = workspacePage,
  aiOpen = false,
  externalBlockingLayerOpen = false,
  settingsSection: SettingsSection = "general",
  workspaceList: WorkspaceListResult = workspaces,
  visualPreferences: VisualPreferences = { reduceMotion: false },
  activeSubpage: FullPageTarget | null = settingsOpen ? "settings" : null,
  workspaceBusy = false,
): string {
  return renderToStaticMarkup(
    <DesktopShell
      auth={auth}
      modeStatus={runtimeMode}
      workspaces={workspaceList}
      workspacePage={selectedWorkspacePage}
      serverRuntimes={serverRuntimes}
      autostart={{ enabled: false, launches_in_background: true }}
      closePreference={{ behavior: "ask" }}
      visualPreferences={visualPreferences}
      activeTool={activeTool}
      modeBusy={false}
      workspaceBusy={workspaceBusy}
      autostartBusy={false}
      closePreferenceBusy={false}
      closePreferenceError={null}
      logoutBusy={false}
      layoutBusy={false}
      externalBlockingLayerOpen={externalBlockingLayerOpen}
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
      onLogout={async () => {}}
      onExit={async () => {}}
      onPrepareMaintenanceExit={async () => {}}
      onSaveLayout={async () => null}
      onOpenCatalogComponent={async () => ({ status: "opened" })}
      onControlCatalogComponent={async () => true}
      windowManager={windowManager}
      dispatchWindow={() => {}}
      activeSubpage={activeSubpage}
      activeSettingsSection={settingsSection}
      activitySelection={null}
      aiConversation={{
        ...aiConversation,
        state: { ...initialAiFloatingState, open: aiOpen },
      }}
      onSelectSettingsSection={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenSubpage={() => {}}
      onCloseSubpage={() => {}}
    />,
  );
}

const readerRefreezeTransitions = [
  {
    target: {
      kind: "component",
      definitionId: "yichen.research_reader",
      instanceId: "reader-refreeze",
    },
    previousSourceIds: [],
    nextSourceIds: ["projection:desktop.2:reader-window"],
  },
] as const;

test("both workspace entry surfaces keep offline joined workspaces clickable", () => {
  const directory: WorkspaceListResult = {
    ...workspaces,
    entries: [
      ...workspaces.entries,
      {
        workspace_id: "d".repeat(32),
        display_name: "Offline joined server",
        kind: "server",
        connection_state: "unavailable",
        is_current: false,
        server_id: "e".repeat(32),
        device_id: null,
      },
      {
        workspace_id: "f".repeat(32),
        display_name: "Pending approval server",
        kind: "server",
        connection_state: "membership_required",
        is_current: false,
        server_id: "a".repeat(32),
        device_id: null,
      },
    ],
  };
  const html = render(
    "workspaces",
    initialWindowManagerState,
    false,
    mode,
    workspacePage,
    false,
    false,
    "general",
    directory,
  );
  const buttons = html.match(/<button\b[^>]*>[\s\S]*?<\/button>/g) ?? [];
  const offline = buttons.filter((button) =>
    button.includes("Offline joined server"),
  );
  const pending = buttons.filter((button) =>
    button.includes("Pending approval server"),
  );
  assert.equal(offline.length, 2);
  for (const button of offline) assert.doesNotMatch(button, /disabled=/);
  assert.equal(pending.length, 2);
  for (const button of pending) assert.match(button, /disabled=/);
});

test("both workspace entry surfaces display the pending connection until it settles", () => {
  const pending = render(
    "workspaces",
    initialWindowManagerState,
    false,
    mode,
    workspacePage,
    false,
    false,
    "general",
    workspaces,
    { reduceMotion: false },
    null,
    true,
  );
  assert.equal((pending.match(/正在连接工作区，请稍等/g) ?? []).length, 2);
  assert.equal(
    (pending.match(/role="status" aria-live="polite"/g) ?? []).length,
    2,
  );
  assert.doesNotMatch(render("workspaces"), /正在连接工作区，请稍等/);
});

function readerRefreezeInstance(
  state: ComponentInstanceRecord["state"],
): ComponentInstanceRecord {
  return {
    contract_version: 1,
    instance_id: "reader-refreeze",
    component_id: "yichen.research_reader",
    component_version: "1.0.0",
    person_id: "person-01",
    workspace_id: "workspace-01",
    desktop_session_id: "desktop-personal",
    instance_label: null,
    state,
    revision: 4,
    created_at_unix_ms: 10,
  };
}

function readerRefreezeRuntimeEntry(
  lifecycle: InstanceRuntimeEntry["instance"]["lifecycle"],
): InstanceRuntimeEntry {
  return {
    instance: {
      contract_version: 1,
      owner_kind: "component",
      owner_id: "yichen.research_reader",
      instance_id: "reader-refreeze",
      person_id: "person-01",
      workspace_id: "workspace-01",
      lifecycle,
      revision: 4,
    },
    status: null,
  };
}

test("desktop refreeze compensation reports a runtime left active", async () => {
  const diagnostics: YichenDiagnosticInput[] = [];
  let refreezeCalls = 0;
  const result = await compensateAndVerifyComponentRefreeze(
    readerRefreezeTransitions,
    {
      refreeze: async (transitions) => {
        refreezeCalls += 1;
        assert.equal(transitions, readerRefreezeTransitions);
        throw new Error("refreeze unavailable");
      },
      list: async () => ({
        instances: [readerRefreezeInstance("suspended")],
      }),
      status: async () => readerRefreezeRuntimeEntry("active"),
      recordDiagnostic: async (diagnostic) => {
        diagnostics.push(diagnostic);
      },
    },
  );

  assert.equal(refreezeCalls, 1);
  assert.deepEqual(result, {
    complete: false,
    refreezeFailed: true,
    verificationFailed: false,
    unresolvedInstanceIds: ["reader-refreeze"],
  });
  assert.deepEqual(diagnostics, [
    {
      code: "component.projection_restore_deferred",
      componentId: "yichen.research_reader",
      instanceId: "reader-refreeze",
      causeCode:
        "component.projection_restore.refreeze_compensation_incomplete",
    },
  ]);
});

test("desktop refreeze compensation reports failed runtime verification", async () => {
  const diagnostics: YichenDiagnosticInput[] = [];
  const result = await compensateAndVerifyComponentRefreeze(
    readerRefreezeTransitions,
    {
      refreeze: async () => undefined,
      list: async () => ({
        instances: [readerRefreezeInstance("suspended")],
      }),
      status: async () => {
        throw new Error("runtime status unavailable");
      },
      recordDiagnostic: async (diagnostic) => {
        diagnostics.push(diagnostic);
      },
    },
  );

  assert.deepEqual(result, {
    complete: false,
    refreezeFailed: false,
    verificationFailed: true,
    unresolvedInstanceIds: ["reader-refreeze"],
  });
  assert.deepEqual(diagnostics, [
    {
      code: "component.projection_restore_deferred",
      componentId: "yichen.research_reader",
      instanceId: "reader-refreeze",
      causeCode: "component.projection_restore.refreeze_verification_failed",
    },
  ]);
});

test("desktop refreeze compensation reports failed component verification", async () => {
  const diagnostics: YichenDiagnosticInput[] = [];
  let statusCalls = 0;
  const result = await compensateAndVerifyComponentRefreeze(
    readerRefreezeTransitions,
    {
      refreeze: async () => undefined,
      list: async () => {
        throw new Error("instance list unavailable");
      },
      status: async () => {
        statusCalls += 1;
        return readerRefreezeRuntimeEntry("suspended");
      },
      recordDiagnostic: async (diagnostic) => {
        diagnostics.push(diagnostic);
      },
    },
  );

  assert.deepEqual(result, {
    complete: false,
    refreezeFailed: false,
    verificationFailed: true,
    unresolvedInstanceIds: ["reader-refreeze"],
  });
  assert.deepEqual(diagnostics, [
    {
      code: "component.projection_restore_deferred",
      componentId: "yichen.research_reader",
      instanceId: "reader-refreeze",
      causeCode: "component.projection_restore.refreeze_verification_failed",
    },
  ]);
  assert.equal(statusCalls, 0);
});

test("external modal layers block every native browser surface", () => {
  const html = render(
    "profile",
    initialWindowManagerState,
    false,
    mode,
    workspacePage,
    false,
    true,
  );
  assert.match(html, /data-native-surface-blocked="true"/);
});

test("Windows system toolbar omits a desktop route and keeps one desktop canvas", () => {
  const html = render("profile");
  for (const label of [
    "计划",
    "模组",
    "组件",
    "论坛",
    "资源管理器",
    "上传与下载",
    "系统工作状态",
    "仓库",
    "服务器控制",
    "设置",
  ]) {
    assert.match(html, new RegExp(`aria-label="${label}"`));
  }
  for (const omitted of ["对话", "像素房间", "LLM 作业状态", "通知"]) {
    assert.doesNotMatch(html, new RegExp(`aria-label="${omitted}"`));
  }
  const plannerIndex = html.indexOf('aria-label="计划"');
  const modulesIndex = html.indexOf('aria-label="模组"');
  const componentsIndex = html.indexOf('aria-label="组件"');
  const serverControlIndex = html.indexOf('aria-label="服务器控制"');
  const jobsIndex = html.indexOf('aria-label="系统工作状态"');
  const settingsIndex = html.indexOf('aria-label="设置"');
  assert.ok(plannerIndex < modulesIndex && modulesIndex < componentsIndex);
  assert.ok(
    serverControlIndex < jobsIndex && jobsIndex < settingsIndex,
    "系统工作状态与设置必须固定在工具栏底部",
  );
  assert.doesNotMatch(
    html,
    /class="system-tool-button"[^>]*aria-label="浏览器"/,
  );
  assert.doesNotMatch(
    html,
    /class="system-tool-button"[^>]*aria-label="Live2D"/,
  );
  assert.match(
    html,
    /class="identity-workspace-rail" aria-label="身份与工作区"/,
  );
  assert.match(html, /class="workspace-switcher" aria-label="工作区列表"/);
  assert.match(html, /class="system-tool-button"[^>]*aria-label="设置"/);
  assert.match(html, /aria-label="退出易辰"/);
  assert.doesNotMatch(html, /data-tooltip="(?:个人信息|工作区)"/);
  assert.doesNotMatch(html, /data-tooltip="桌面"/);
  assert.match(html, /class="system-sidebar"/);
  assert.match(html, /class="desktop-canvas"/);
  assert.ok(
    html.indexOf('aria-label="模组"') < html.indexOf('aria-label="组件"'),
    "模组必须位于组件之前",
  );
});

test("local personal workspace keeps the forum entry and shows its connection requirement", () => {
  const html = render("forum");

  assert.match(html, /class="system-tool-button"[^>]*aria-label="论坛"/);
  assert.match(html, /开放服务器或加入服务器后可用/);
  assert.doesNotMatch(html, /aria-label="论坛主题列表"/);
  assert.doesNotMatch(html, /打开论坛完整页面/);
});

test("remote workspace declarations never fall back to local component controls", () => {
  const remotePage: WorkspacePageDeclaration = {
    ...workspacePage,
    workspace_id: "remote.workspace",
    display_name: "远端工作区",
    kind: "server",
    fixed_modules: workspacePage.fixed_modules.filter(
      (module) => module.module_id === "system.component_catalog",
    ),
  };
  const html = render(
    "components",
    initialWindowManagerState,
    false,
    mode,
    remotePage,
  );
  assert.match(html, /远端工作区/);
  assert.match(html, /不会回退到本地模组、组件或数据/);
  assert.doesNotMatch(html, /日志|音乐播放器/);
  assert.doesNotMatch(html, /aria-label="服务器控制"/);

  const staleServerControl = render(
    "server_control",
    initialWindowManagerState,
    false,
    mode,
    remotePage,
  );
  assert.doesNotMatch(staleServerControl, /aria-label="服务器控制"/);
  assert.doesNotMatch(staleServerControl, /个人设备管理|服务器管理|文件授权/);
  assert.match(staleServerControl, /aria-label="共享用户与权限"/);
  assert.doesNotMatch(staleServerControl, /aria-labelledby="server-control-title"/);

  const unavailableResource = render(
    "resource_manager",
    initialWindowManagerState,
    false,
    mode,
    remotePage,
  );
  assert.match(unavailableResource, /该工作区未开放此能力/);
  assert.match(unavailableResource, /不会回退到本地模组、组件或数据/);
  assert.doesNotMatch(unavailableResource, /aria-label="搜索资源目录"/);
});

test("remote server pixel room is one catalog entry without a local alias duplicate", () => {
  const remotePage: WorkspacePageDeclaration = {
    ...workspacePage,
    workspace_id: "remote.pixel-room",
    kind: "server",
    fixed_modules: [
      {
        module_id: "system.pixel_room",
        display_name: "本地别名",
        kind: "pixel_room",
        availability: "available",
        service_mode: "local_only",
      },
      {
        module_id: "server.pixel_room",
        display_name: "服务器像素房间",
        kind: "pixel_room",
        availability: "available",
        service_mode: "workspace_service",
      },
    ],
  };
  const modules = workspaceCatalogModules(remotePage);
  assert.deepEqual(
    modules
      .filter((module) => module.module_id.endsWith(".pixel_room"))
      .map((module) => module.module_id),
    ["server.pixel_room"],
  );
});

test("personal and workspace surfaces only show authenticated local facts", () => {
  const profile = render("profile");
  assert.match(profile, /测试用户/);
  assert.match(profile, /编辑个人资料/);
  assert.doesNotMatch(profile, /aaaaaaaa…aaaa|bbbbbbbb…bbbb/);

  const workspaces = render("workspaces");
  assert.match(workspaces, /本机个人工作区/);
  assert.match(workspaces, /打开工作区管理/);
  assert.doesNotMatch(workspaces, /远程工作区/);
});

test("profile receives trusted cached workspace role summaries", () => {
  const profile = render(
    "profile",
    initialWindowManagerState,
    false,
    mode,
    workspacePage,
    false,
    false,
    "general",
    {
      ...workspaces,
      entries: [
        ...workspaces.entries,
        {
          workspace_id: "s".repeat(32),
          display_name: "协作服务器",
          kind: "server",
          connection_state: "connected",
          is_current: false,
          server_id: "v".repeat(32),
          device_id: null,
          cached_role: "member",
          cached_role_id: "content_editor",
          cached_role_display_name: "内容编辑",
          cached_role_at_unix_ms: 1,
        },
      ],
    },
  );

  assert.match(profile, /协作服务器/);
  assert.match(profile, /内容编辑/);
});

test("conversation and pixel room stay in modules instead of the toolbar", () => {
  const modules = render("mods");
  assert.match(modules, /class="sidebar-list module-sidebar-list"/);
  assert.match(modules, />浏览器</);
  assert.match(modules, />对话</);
  assert.match(modules, />像素房间</);
  assert.doesNotMatch(
    modules,
    /class="system-tool-button"[^>]*aria-label="对话"/,
  );
  assert.doesNotMatch(
    modules,
    /class="system-tool-button"[^>]*aria-label="像素房间"/,
  );
  assert.doesNotMatch(render("browser"), /正在读取本机浏览器实例/);
});

test("planning keeps the dedicated sidebar entry without a duplicate module entry", () => {
  const page: WorkspacePageDeclaration = {
    ...workspacePage,
    fixed_modules: [...workspacePage.fixed_modules, {
      module_id: "system.planning", display_name: "计划重复入口", kind: "planning", availability: "available",
    }],
  };
  const markup = render("mods", initialWindowManagerState, false, mode, page);
  assert.doesNotMatch(markup, /计划重复入口/);
  assert.match(markup, /aria-label="计划"/);
  assert.ok(workspaceCatalogModules(page).some((entry) => entry.module_id === "system.planning"));
});

test("workspace channels follow the selected server page and role projection", () => {
  const allowedPage: WorkspacePageDeclaration = {
    ...workspacePage,
    workspace_id: "server.workspace.allowed",
    display_name: "获准工作区",
    kind: "server",
    fixed_modules: [],
    channels: [
      {
        channel_id: "local_speech",
        display_name: "本地语音渠道",
        availability: "available",
        service_mode: "workspace_service",
      },
    ],
  };
  const allowed = render(
    "mods",
    initialWindowManagerState,
    false,
    mode,
    allowedPage,
  );
  assert.match(allowed, /当前工作区提供的模组与直接渠道/);
  assert.match(allowed, /本地语音渠道/);

  const deniedPage: WorkspacePageDeclaration = {
    ...allowedPage,
    workspace_id: "server.workspace.denied",
    display_name: "受限工作区",
    channels: [],
  };
  const denied = render(
    "mods",
    initialWindowManagerState,
    false,
    mode,
    deniedPage,
  );
  assert.doesNotMatch(denied, /本地语音渠道/);
});

test("fixed workspace tools report their current system surface", () => {
  const components = render("components");
  assert.match(components, /正在读取组件注册表/);
  assert.doesNotMatch(components, /日志列表|新建日志|音乐播放器/);
  assert.match(render("llm_jobs"), /系统作业状态/);
  assert.match(render("llm_jobs"), /持续作业/);
  assert.doesNotMatch(render("llm_jobs"), /LLM 作业状态/);
  assert.match(render("downloads"), /上传与下载/);
  assert.match(render("downloads"), /打开完整页面/);
});

test("system work status restores the compact resource and model summary", () => {
  const html = render("jobs");

  assert.match(html, /系统工作状态/u);
  assert.match(html, /CPU/u);
  assert.match(html, /内存/u);
  assert.match(html, /显存/u);
  assert.match(html, /LLM 工作台/u);
  assert.match(html, /北辰中枢/u);
  assert.match(html, /自动刷新/u);
  assert.match(html, /刷新系统作业状态/u);
  assert.equal((html.match(/aria-label="打开运行终端"/gu) ?? []).length, 1);
  assert.ok(html.indexOf("打开运行终端") > html.indexOf("模块与任务活动"));
  assert.doesNotMatch(html, /data-terminal-source/u);
});

test("full system status and other full pages retain one host terminal launcher", () => {
  for (const target of ["jobs", "downloads", "settings"] as const) {
    const html = render(
      target,
      initialWindowManagerState,
      false,
      mode,
      workspacePage,
      false,
      false,
      "general",
      workspaces,
      { reduceMotion: false },
      target,
    );
    const fullPage = html.slice(
      html.indexOf('<div class="full-page-backdrop">'),
    );
    assert.match(fullPage, /class="full-page-layer"/);
    assert.equal(
      (fullPage.match(/aria-label="打开运行终端"/g) ?? []).length,
      1,
    );
    assert.match(fullPage, /class="full-page-terminal-trigger"/);
    assert.doesNotMatch(
      fullPage,
      /class="system-job-status__terminal-trigger"/,
    );
  }
});

test("notifications are merged into the system job status surface", () => {
  clearNotificationHistory();
  publishNotification({
    source: "北辰中枢",
    message: "请求已中断",
    dismissal: "acknowledge",
  });

  const html = render("notifications");
  assert.match(html, /系统作业状态/);
  assert.match(html, /北辰中枢/);
  assert.match(html, /请求已中断/);
  assert.match(html, /打开完整系统作业状态页面/);

  clearNotificationHistory();
});

test("ordinary workspace window renders stable Windows controls above the surface", () => {
  const windowManager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: `workspace-summary:${"c".repeat(32)}`,
      kind: "workspace_summary",
      contextRef: "c".repeat(32),
      title: "本机个人工作区",
      rect: { x: 72, y: 56, width: 560, height: 340 },
      minWidth: 360,
      minHeight: 240,
    },
  });
  const locked = render("workspaces", windowManager);
  assert.match(locked, /class="window-layer"/);
  assert.match(locked, /class="desktop-window"/);
  assert.match(locked, /aria-label="刷新视窗内容"/);
  assert.match(locked, /aria-label="打开完整页面"/);
  assert.match(locked, /aria-label="编辑桌面布局"/);
  assert.match(locked, /aria-label="最小化窗口"/);
  assert.match(locked, /aria-label="关闭窗口"/);
  assert.match(locked, /aria-label="关闭窗口" title="关闭"/);

  const editing = render(
    "workspaces",
    windowReducer(windowManager, { type: "layout.edit_started" }),
  );
  assert.match(editing, /aria-label="刷新视窗内容"/);
  assert.match(editing, /aria-label="打开完整页面"/);
  assert.match(editing, /aria-label="最小化窗口" title="最小化" disabled=""/);
  assert.match(editing, /aria-label="关闭窗口" title="关闭"/);
  assert.doesNotMatch(
    editing,
    /aria-label="关闭窗口" title="关闭" disabled=""/,
  );
  assert.match(editing, /class="window-content"[^>]*inert=""/);
  assert.match(editing, /class="window-edit-drag-shield"/);
  assert.match(editing, />保存<\/button>/);
  assert.match(editing, />取消<\/button>/);

  const suspended = renderToStaticMarkup(
    <WindowLayer
      manager={windowManager}
      auth={auth}
      modeStatus={mode}
      serverRuntimes={serverRuntimes}
      dispatch={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenFullPage={() => {}}
      onRequestWindowPresentation={() => {}}
      suspendedWindowId={windowManager.windows[0]?.id ?? null}
    />,
  );
  assert.match(suspended, /data-content-suspended="true"/);
  assert.doesNotMatch(suspended, /class="workspace-window-summary"/);
});

test("every registered window kind receives minimize and close controls", () => {
  const frame = (id: string, title: string, zIndex: number) => ({
    id,
    desktopId: initialWindowManagerState.activeDesktopId,
    presentation: "desktop" as const,
    hidden: false,
    zIndex,
    maximized: false,
    restoreRect: null,
    maxWidth: null,
    maxHeight: null,
    resizable: true,
    locked: false,
    title,
    rect: { x: 20 * zIndex, y: 20 * zIndex, width: 480, height: 320 },
    minWidth: 320,
    minHeight: 240,
  });
  const windows: DesktopWindowRecord[] = [
    {
      ...frame("component-window:reader", "阅读", 1),
      kind: "component_view",
      contextRef: "reader-instance",
      bindingId: "reader-binding",
      bindingRevision: 1,
      instanceId: "reader-instance",
      componentId: "yichen.research_reader",
      viewId: "main",
      desktopSessionId: "desktop-session:reader",
      renderTarget: {
        kind: "host_builtin",
        renderer_id: "renderer.not_registered",
      },
      viewportStyleId: "default",
      styleProfileRef: "default",
      businessObjectRef: null,
    },
    {
      ...frame("browser-window:test", "浏览器", 2),
      kind: "browser",
      contextRef: "browser-test",
      browserUrl: "https://example.com/",
    },
    {
      ...frame("ai-window:test", "对话", 3),
      kind: "ai_conversation",
      contextRef: "system.ai-conversation",
    },
    {
      ...frame("forum-window:test", "论坛", 4),
      kind: "server_forum",
      contextRef: "server-workspace-test",
    },
    {
      ...frame("fixed-module:pixel-room", "像素桌面", 5),
      kind: "fixed_module",
      contextRef: "system.pixel_room",
    },
  ];
  const manager: WindowManagerState = {
    ...initialWindowManagerState,
    windows,
    activeWindowId: windows.at(-1)?.id ?? null,
    nextZIndex: windows.length + 1,
  };
  const html = renderToStaticMarkup(
    <WindowLayer
      manager={manager}
      auth={auth}
      modeStatus={mode}
      serverRuntimes={serverRuntimes}
      workspacePage={workspacePage}
      dispatch={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenFullPage={() => {}}
      onRequestWindowPresentation={() => {}}
    />,
  );

  for (const kind of [
    "component_view",
    "browser",
    "ai_conversation",
    "server_forum",
    "fixed_module",
  ]) {
    assert.match(html, new RegExp(`data-window-kind="${kind}"`));
  }
  assert.equal((html.match(/aria-label="最小化窗口"/g) ?? []).length, 5);
  assert.equal((html.match(/aria-label="关闭窗口"/g) ?? []).length, 5);
});

test("minimized windows stay on their desktop and appear in the top hidden area", () => {
  let manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "workspace-summary:main",
      kind: "workspace_summary",
      contextRef: "main",
      title: "主桌面视窗",
      rect: { x: 72, y: 56, width: 560, height: 340 },
      minWidth: 360,
      minHeight: 240,
    },
  });
  manager = windowReducer(manager, {
    type: "window.presentation_changed",
    windowId: "workspace-summary:main",
    presentation: "minimized",
  });
  manager = windowReducer(manager, {
    type: "desktop.created",
    name: "第二桌面",
  });
  const secondDesktopId = manager.activeDesktopId;
  assert.notEqual(secondDesktopId, initialWindowManagerState.activeDesktopId);
  manager = windowReducer(manager, {
    type: "window.open",
    window: {
      id: "workspace-summary:second",
      kind: "workspace_summary",
      contextRef: "second",
      title: "第二桌面视窗",
      rect: { x: 92, y: 66, width: 520, height: 320 },
      minWidth: 360,
      minHeight: 240,
    },
  });
  manager = windowReducer(manager, {
    type: "window.presentation_changed",
    windowId: "workspace-summary:second",
    presentation: "minimized",
  });
  manager = windowReducer(manager, {
    type: "desktop.switched",
    desktopId: initialWindowManagerState.activeDesktopId,
  });

  const html = render("workspaces", manager);
  assert.match(html, /class="desktop-hidden-window-area"/);
  assert.match(html, /aria-label="后台视窗"/);
  assert.match(html, /aria-label="展开后台视窗：主桌面视窗"/);
  assert.doesNotMatch(html, /aria-label="展开后台视窗：第二桌面视窗"/);
  assert.equal(
    (html.match(/class="desktop-hidden-window-button"/g) ?? []).length,
    1,
  );
});

test("a minimized preview reuses the one real window host", () => {
  let manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "workspace-summary:preview",
      kind: "workspace_summary",
      contextRef: "preview",
      title: "预览视窗",
      rect: { x: 72, y: 56, width: 560, height: 340 },
      minWidth: 360,
      minHeight: 240,
    },
  });
  manager = windowReducer(manager, {
    type: "window.presentation_changed",
    windowId: "workspace-summary:preview",
    presentation: "minimized",
  });
  const html = renderToStaticMarkup(
    <WindowLayer
      manager={manager}
      auth={auth}
      modeStatus={mode}
      serverRuntimes={serverRuntimes}
      dispatch={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenFullPage={() => {}}
      onRequestWindowPresentation={() => {}}
      previewWindowId="workspace-summary:preview"
    />,
  );

  assert.match(html, /data-window-presentation="minimized"/);
  assert.match(html, /data-window-preview="true"/);
  assert.match(html, /data-window-host-effects="connected"/);
  assert.equal(
    (html.match(/data-window-id="workspace-summary:preview"/g) ?? []).length,
    1,
  );
  assert.equal(
    (html.match(/class="workspace-window-summary"/g) ?? []).length,
    1,
  );
});

test("the minimized window menu exposes only expand and real close", () => {
  const window = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "workspace-summary:menu",
      kind: "workspace_summary",
      contextRef: "menu",
      title: "菜单视窗",
      rect: { x: 72, y: 56, width: 560, height: 340 },
      minWidth: 360,
      minHeight: 240,
    },
  }).windows[0];
  assert.notEqual(window, undefined);
  const requests: Array<readonly [string, string]> = [];
  const commands = minimizedWindowContextCommands(
    window as NonNullable<typeof window>,
    (windowId, presentation) => requests.push([windowId, presentation]),
  );

  assert.deepEqual(
    commands.map((command) => command.label),
    ["展开", "关闭"],
  );
  commands[0]?.run();
  commands[1]?.run();
  assert.deepEqual(requests, [
    ["workspace-summary:menu", "desktop"],
    ["workspace-summary:menu", "closed"],
  ]);
});

test("desktop AI uses one embedded surface and never leaks the contextual float", () => {
  const manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "system-window:ai-conversation",
      kind: "ai_conversation",
      contextRef: "system.ai-conversation",
      title: "AI conversation",
      rect: { x: 80, y: 60, width: 720, height: 520 },
      minWidth: 420,
      minHeight: 320,
    },
  });
  const html = render("ai", manager, false, mode, workspacePage, true);
  assert.equal((html.match(/ai-conversation-surface-host/g) ?? []).length, 1);
  assert.match(html, /class="window-content"[^>]*data-visual-scope="instance"/);
  assert.doesNotMatch(html, /class="ai-floating-layer"/);
  assert.doesNotMatch(html, /class="conversation-floating-layer"/);

  const suspended = renderToStaticMarkup(
    <WindowLayer
      manager={manager}
      auth={auth}
      modeStatus={mode}
      serverRuntimes={serverRuntimes}
      dispatch={() => {}}
      onActivitySelectionChange={() => {}}
      onOpenFullPage={() => {}}
      onRequestWindowPresentation={() => {}}
      aiConversation={aiConversation}
      aiActivityContext={{
        projection: {
          schema_version: 1,
          surface: {
            kind: "desktop",
            surface_id: "desktop:local",
            title: "YiChen desktop",
          },
          workspace: null,
          component: null,
          selection: null,
          available_capabilities: [],
          fields: [],
        },
        authorized_objects: [],
      }}
      suspendedWindowId="system-window:ai-conversation"
    />,
  );
  assert.doesNotMatch(suspended, /ai-conversation-surface-host/);
});

test("workspace desktop tabs expose creation and edit-only UI scaling", () => {
  let manager = windowReducer(initialWindowManagerState, {
    type: "desktop.created",
  });
  const locked = render("workspaces", manager);
  assert.match(locked, /role="tablist" aria-label="桌面列表"/);
  assert.match(locked, /aria-label="新建桌面"/);

  const editing = render(
    "workspaces",
    windowReducer(manager, { type: "layout.edit_started" }),
  );
  assert.match(editing, /<span>界面比例<\/span>/);
  assert.match(editing, /type="range" min="0.75" max="1.5"/);

  for (let index = manager.desktops.length; index < 5; index += 1) {
    manager = windowReducer(manager, { type: "desktop.created" });
  }
  assert.doesNotMatch(render("workspaces", manager), /aria-label="新建桌面"/);
});

test("browser desktop view uses the standard titlebar plus one address row", () => {
  const manager = windowReducer(initialWindowManagerState, {
    type: "window.open",
    window: {
      id: "browser-window:browser-01",
      kind: "browser",
      contextRef: "browser-01",
      browserUrl: "https://example.com/",
      title: "example.com",
      rect: { x: 40, y: 40, width: 720, height: 480 },
      minWidth: 420,
      minHeight: 260,
    },
  });
  const html = render("browser", manager);
  assert.equal((html.match(/class="browser-window-toolbar"/g) ?? []).length, 1);
  assert.match(html, /class="window-titlebar"/);
  assert.match(html, /aria-label="刷新视窗内容"/);
  assert.match(html, /aria-label="打开完整页面"/);
  assert.match(html, /aria-label="锁定视窗"/);
  assert.match(html, /aria-label="关闭窗口"/);
  assert.doesNotMatch(html, /aria-label="刷新网页"/);
  assert.match(html, /class="window-content"[^>]*data-visual-scope="browser"/);

  const editing = render(
    "mods",
    windowReducer(manager, { type: "layout.edit_started" }),
  );
  assert.doesNotMatch(editing, /data-browser-active/);
  assert.match(editing, /data-layout-mode="editing"/);
  assert.match(editing, /class="window-edit-drag-shield"/);
  assert.match(editing, /class="window-resize-handle resize-nw"/);
});

test("settings use the modal full-page standard and make the desktop inert", () => {
  const html = render(
    "profile",
    initialWindowManagerState,
    true,
    mode,
    workspacePage,
    true,
  );
  assert.match(html, /class="desktop-underlay" inert="" aria-hidden="true"/);
  assert.match(
    html,
    /class="full-page-layer"[^>]*role="dialog" aria-modal="true"/,
  );
  assert.match(html, /aria-label="关闭易辰设置"/);
  assert.match(html, /title="关闭易辰设置"/);
  assert.match(html, /易辰框架设置/);
  assert.match(html, /title="本机能力与使用偏好"/);
  assert.match(html, /title="LLM 工作台：模型、并发与上下文设置"/);
  assert.match(html, /易辰框架/);
  assert.doesNotMatch(html, /服务器管理/);
  assert.doesNotMatch(html, /托管、成员、内容与网络统一管理/);
  assert.match(html, /LLM 工作台/);
  assert.match(html, /北辰中枢/);
  assert.doesNotMatch(html, /设置总览/);
  assert.match(html, /保存设置/);
  assert.doesNotMatch(html, /模组文件/);
  assert.match(html, /class="conversation-floating-layer"/);
  assert.match(html, /aria-label="对话视窗"/);
  assert.match(
    html,
    /<section class="conversation-module personal-conversation" aria-label="个人工作区对话"/,
  );
  assert.match(html, /data-activity-id="subpage:settings:general"/);

  const general = render(
    "profile",
    initialWindowManagerState,
    true,
    mode,
    workspacePage,
    false,
    false,
    "general",
  );
  assert.match(general, /减少动态效果/);
  assert.match(general, /关闭主窗口时/);
  assert.match(general, /每次询问/);
  assert.match(general, /保存设置/);
});

test("framework settings expose the independent conversation sticker manager without a send entry", () => {
  const html = render(
    "profile",
    initialWindowManagerState,
    true,
    {
      ...mode,
      capability_policy: { ...mode.capability_policy, personal_beichen: false },
    },
    workspacePage,
    false,
    false,
    "conversation_stickers",
  );
  assert.match(html, /title="对话用表情库：非北辰中枢用" aria-current="page"/u);
  assert.match(html, /<h2>对话用表情库（非北辰中枢用）<\/h2>/u);
  assert.match(
    html,
    /class="conversation-sticker-picker conversation-sticker-picker--manager"/u,
  );
  assert.match(html, /role="region" aria-label="对话用表情库"/u);
  assert.match(html, /aria-label="导入表情包"/u);
  assert.match(html, /aria-label="搜索含义标签"/u);
  assert.doesNotMatch(
    html,
    /aria-label="(?:发送表情包|管理表情包|关闭表情包)/u,
  );
});

test("version maintenance is a local settings task with explicit cold backup consent", () => {
  const html = render("profile", initialWindowManagerState, true, mode, workspacePage, false, false, "maintenance");
  assert.match(html, /版本维护/);
  assert.match(html, /完整本地更新包/);
  assert.match(html, /冷备份存放目录/);
  assert.match(html, /目录回退不能撤销/);
  assert.match(html, /准备更新并正常退出/);
  assert.doesNotMatch(html, /自动下载更新/);
});

test("appearance settings render both identity-scoped shell themes", () => {
  const html = render(
    "profile",
    initialWindowManagerState,
    true,
    mode,
    workspacePage,
    false,
    false,
    "appearance",
    workspaces,
    { reduceMotion: false, theme: "liuli" },
  );
  assert.match(html, /aria-pressed="false"[^>]*>默认主题/);
  assert.match(html, /aria-pressed="true"[^>]*>琉璃风/);
});

test("settings sections contain no legacy server or network route", () => {
  assert.equal(resolveSettingsSection("beichen", false), "general");
  assert.equal(resolveSettingsSection("beichen", true), "beichen");
  assert.equal(resolveSettingsSection("general", false), "general");
  assert.equal(
    resolveSettingsSection("conversation_stickers", false),
    "conversation_stickers",
  );
});

test("repair-ready view keeps the safe shell on failed normal-data validation", () => {
  const status: BeichenRuntimeStatus = {
    phase: "repair_ready",
    person_id: auth.person_id ?? null,
    identity_epoch: 4,
    worker_generation: 7,
    worker_mode: "repair",
    diagnostic_code: "beichen.conversation_history_corrupt",
    incident: {
      schema_version: 1,
      incident_id: "incident-repair-01",
      person_id: auth.person_id ?? "",
      state: "repair_ready",
      diagnostic_code: "beichen.conversation_history_corrupt",
      component: "conversation_history",
      logical_path: "beichen_hub/conversation_history.sqlite3",
      transaction_id: null,
      occurred_at_unix_ms: 1,
    },
    retryable: true,
  };

  const failed = renderToStaticMarkup(
    <BeichenRepairStatus
      status={status}
      restartState="failed"
      restartErrorCode="beichen.normal_retry_failed"
      onRefresh={() => {}}
      onRestart={() => {}}
    />,
  );

  assert.match(failed, /验证正常数据并退出安全修复/);
  assert.match(failed, /只有正常启动成功后才会清理安全壳/);
  assert.match(failed, /验证未成功，安全修复壳保持不变/);
  assert.match(failed, /beichen\.normal_retry_failed/);

  const completed = renderToStaticMarkup(
    <BeichenRepairStatus
      status={status}
      restartState="completed"
      restartErrorCode={null}
      onRefresh={() => {}}
      onRestart={() => {}}
    />,
  );
  assert.match(completed, /重新启动请求已完成，正在读取最新状态/);
  assert.doesNotMatch(completed, /已完成修复|已清理安全壳/);
});

test("manual recovery control requires a consequence confirmation before dispatch", () => {
  const html = renderToStaticMarkup(
    <BeichenRepairModeControl onCompleted={() => {}} />,
  );

  assert.match(html, />恢复模式</);
  assert.doesNotMatch(html, /明确进入恢复模式/);
  assert.doesNotMatch(html, /重要后果/);
});

test("recovery controls honor the shared operation disabled state", () => {
  const repair = renderToStaticMarkup(
    <BeichenRepairModeControl
      disabled
      onRequestRepair={async () => {}}
      onCompleted={() => {}}
    />,
  );
  assert.match(repair, /disabled=""/);

  const status = renderToStaticMarkup(
    <BeichenRepairStatus
      status={{
        phase: "repair_ready",
        person_id: auth.person_id ?? null,
        identity_epoch: 1,
        worker_generation: 1,
        worker_mode: "repair",
        diagnostic_code: null,
        incident: null,
        retryable: true,
      }}
      restartState="idle"
      restartErrorCode={null}
      disabled
      onRefresh={() => {}}
      onRestart={() => {}}
    />,
  );
  assert.match(status, /验证并重新启动/);
  assert.match(status, /disabled=""/);
});

test("forum governance uses the hosted server authority without a second workspace", () => {
  const hostedWorkspaceId = "d".repeat(32);
  const serverPage: WorkspacePageDeclaration = {
    schema_version: 1,
    workspace_id: hostedWorkspaceId,
    display_name: "本机服务器",
    kind: "server",
    fixed_modules: [
      {
        module_id: "server.forum",
        display_name: "论坛",
        kind: "forum",
        availability: "available",
        service_mode: "workspace_service",
      },
    ],
    components: [],
    missing_components: [],
  };
  const personalPage: WorkspacePageDeclaration = {
    ...serverPage,
    workspace_id: "c".repeat(32),
    display_name: "本机个人工作区",
    kind: "local_personal",
  };

  assert.equal(
    localServerForumOwnerControlsAvailable(personalPage, serverPage),
    true,
  );
  assert.equal(
    localServerForumOwnerControlsAvailable(serverPage, serverPage),
    false,
  );
  assert.equal(
    localServerForumOwnerControlsAvailable(personalPage, null),
    false,
  );
});

test("Beichen embedded surface exposes stable diagnostic codes", () => {
  assert.equal(
    embeddedFrontendFailureMessage(
      "beichen_settings",
      new Error("llm.workbench.embed_url_invalid"),
    ),
    "北辰设置暂时不可用：北辰前端请求失败（错误码：llm.workbench.embed_url_invalid）",
  );
  assert.equal(
    embeddedFrontendFailureMessage(
      "beichen_settings",
      "https://127.0.0.1/settings#access_token=secret",
    ),
    "北辰设置暂时不可用：未收到可诊断错误码",
  );
});

test("server mode preserves the same personal desktop and management shell", () => {
  const surface = render(
    "server_control",
    initialWindowManagerState,
    false,
    serverMode,
  );
  assert.match(surface, /class="desktop-canvas"/);
  for (const visible of [
    "身份与工作区",
    "工作区列表",
    "计划",
    "模组",
    "组件",
    "论坛",
    "资源管理器",
    "系统工作状态",
    "服务器控制",
    "管理工作区",
    "设置",
    "退出易辰",
  ]) {
    assert.match(surface, new RegExp(`aria-label="${visible}"`));
  }
  assert.doesNotMatch(surface, /aria-label="对话"/);
  assert.doesNotMatch(surface, /aria-label="像素房间"/);
  assert.match(surface, /aria-label="编辑桌面布局"/);
  assert.match(surface, /本机个人工作区/);
  assert.match(surface, /id="interconnect-status-title">互联状态/);
  assert.match(surface, /aria-label="本机监听状态"/);
  assert.match(surface, /尚未确认监听状态/);

  const settings = render(
    "workspaces",
    initialWindowManagerState,
    true,
    serverMode,
  );
  assert.doesNotMatch(settings, /服务器管理/);
  assert.doesNotMatch(settings, /托管、成员、内容与网络统一管理/);
  assert.doesNotMatch(settings, /服务端设置/);
  assert.match(settings, /北辰中枢/);
});

test("personal mode exposes workspace management and personal hosting control", () => {
  const surface = render("workspaces");
  assert.match(surface, /aria-label="管理工作区"/);
  assert.match(surface, /aria-label="服务器控制"/);
});
