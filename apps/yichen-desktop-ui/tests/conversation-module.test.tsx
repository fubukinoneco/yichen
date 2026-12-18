import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ActivityContextEnvelope,
  RuntimeModeStatus,
  ServerConversationMember,
  ServerConversationThreadSummary,
  WorkspacePageDeclaration,
} from "../../../.tmp/yichen-contracts/index.js";
import { initialAiFloatingState } from "../src/ai/ai-floating-state.js";
import {
  type CompletionDrivenPollScheduler,
  createCompletionDrivenPoller,
} from "../src/modules/conversation/conversation-surface.js";
import {
  ConversationSurface,
  clampConversationContactsWidth,
  conversationAccessInvalidated,
  conversationComposeRequest,
  conversationContactsWidthBounds,
  conversationContactsWidthForKey,
  conversationDirectoryMembers,
  conversationRefreshErrorMessage,
  filterConversationMembers,
  filterConversationThreadsForMembers,
  reconcileConversationContact,
} from "../src/modules/conversation/index.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { frameworkMessageKey } from "../src/platform/framework-conversation-runtime.js";
import { RemoteBeichenConversation } from "../src/modules/conversation/remote-beichen-conversation.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { AiConversationSurface } from "../src/ui/ai-floating-layer.js";
import {
  ConversationFloatingLayer,
  createConversationCollapseState,
  reconcileConversationCollapseState,
} from "../src/ui/conversation-floating-layer.js";

class VirtualPollScheduler implements CompletionDrivenPollScheduler {
  private now = 0;
  private nextTimerId = 1;
  private readonly timers = new Map<
    number,
    Readonly<{ callback: () => void; dueAt: number }>
  >();

  setTimeout(callback: () => void, delayMs: number): unknown {
    const timerId = this.nextTimerId;
    this.nextTimerId += 1;
    this.timers.set(timerId, {
      callback,
      dueAt: this.now + delayMs,
    });
    return timerId;
  }

  clearTimeout(timerId: unknown): void {
    if (typeof timerId === "number") this.timers.delete(timerId);
  }

  advanceBy(delayMs: number): void {
    this.now += delayMs;
    const due = [...this.timers.entries()]
      .filter(([, timer]) => timer.dueAt <= this.now)
      .sort(
        ([leftId, left], [rightId, right]) =>
          left.dueAt - right.dueAt || leftId - rightId,
      );
    for (const [timerId, timer] of due) {
      if (!this.timers.delete(timerId)) continue;
      timer.callback();
    }
  }

  get pendingTimers(): number {
    return this.timers.size;
  }
}

function deferred(): Readonly<{
  promise: Promise<void>;
  resolve: () => void;
}> {
  let resolve = () => {};
  const promise = new Promise<void>((accept) => {
    resolve = accept;
  });
  return { promise, resolve };
}

const activityContext: ActivityContextEnvelope = {
  projection: {
    schema_version: 1,
    surface: {
      kind: "system_surface",
      surface_id: "system:conversation",
      title: "对话",
    },
    workspace: null,
    component: null,
    selection: null,
    available_capabilities: [],
    fields: [],
  },
  authorized_objects: [],
};

const fullPageActivityContext: ActivityContextEnvelope = {
  ...activityContext,
  projection: {
    ...activityContext.projection,
    surface: {
      kind: "full_page",
      surface_id: "subpage:settings:general",
      title: "易辰设置",
    },
  },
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

const localWorkspace: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "a".repeat(32),
  display_name: "本机个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [],
  missing_components: [],
};

const personalMode: RuntimeModeStatus = {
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

const serverConversationModule = {
  module_id: "server.conversation",
  display_name: "对话",
  kind: "conversation",
  availability: "available",
  service_mode: "workspace_service",
} as const;

const serverBeichenModule = {
  module_id: "server.beichen_chat",
  display_name: "北辰中枢",
  kind: "beichen_chat",
  availability: "available",
  service_mode: "workspace_service",
} as const;

const serverWorkspace: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "b".repeat(32),
  display_name: "协作服务器",
  kind: "server",
  fixed_modules: [serverConversationModule, serverBeichenModule],
  components: [],
  missing_components: [],
};

const trustedDeviceWorkspace: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "c".repeat(32),
  display_name: "书房设备",
  kind: "trusted_device",
  fixed_modules: [],
  components: [],
  missing_components: [],
};

function renderConversation(
  workspacePage: WorkspacePageDeclaration,
  beichenEnabled: boolean,
) {
  return renderToStaticMarkup(
    <ConversationSurface
      active={false}
      beichenConversation={
        <AiConversationSurface
          {...aiConversation}
          active={false}
          activityContext={activityContext}
        />
      }
      beichenEnabled={beichenEnabled}
      assistantName="北辰中枢"
      assistantAvatar={null}
      serverRuntimes={serverRuntimes}
      workspacePage={workspacePage}
    />,
  );
}

const serverRuntimes = createAuthenticatedServerRuntimeBundle(
  "conversation-module-test",
);

test("room contact projection starts with a list and does not register hidden native正文", () => {
  let bodyActive = true;
  const html = renderToStaticMarkup(
    <ConversationSurface
      active
      presentation="contacts"
      beichenConversation={(active) => {
        bodyActive = active;
        return <div>正文</div>;
      }}
      beichenEnabled
      assistantName="北辰中枢"
      assistantAvatar={null}
      serverRuntimes={serverRuntimes}
      workspacePage={localWorkspace}
    />,
  );
  assert.match(html, /data-presentation="contacts"/u);
  assert.match(html, /data-mobile-pane="contacts"/u);
  assert.match(html, /aria-label="个人工作区会话列表"/u);
  assert.match(html, /返回会话列表/u);
  assert.equal(bodyActive, false);
});

test("trusted device contact projection is a host view, never the local native renderer", () => {
  let nativeRendered = false;
  const html = renderToStaticMarkup(
    <ConversationSurface
      active={false}
      presentation="contacts"
      beichenConversation={() => {
        nativeRendered = true;
        return null;
      }}
      beichenEnabled
      assistantName="本机北辰名称"
      assistantAvatar={null}
      serverRuntimes={serverRuntimes}
      workspacePage={trustedDeviceWorkspace}
    />,
  );
  assert.match(html, /书房设备/u);
  assert.match(html, /aria-label="个人工作区会话列表"/u);
  assert.match(html, /返回会话列表/u);
  assert.doesNotMatch(html, /本机北辰名称/u);
  assert.equal(nativeRendered, false);
});

test("completion-driven polling reuses a hung request and resumes after it settles", async () => {
  const scheduler = new VirtualPollScheduler();
  const first = deferred();
  let calls = 0;
  const poller = createCompletionDrivenPoller(
    () => {
      calls += 1;
      return calls === 1 ? first.promise : Promise.resolve();
    },
    8_000,
    scheduler,
  );

  poller.start();
  const manualRefresh = poller.refresh();
  assert.strictEqual(poller.refresh(), manualRefresh);
  await Promise.resolve();
  assert.equal(calls, 1);
  assert.equal(scheduler.pendingTimers, 0);

  scheduler.advanceBy(8_000 * 4);
  await Promise.resolve();
  assert.equal(calls, 1);

  first.resolve();
  await manualRefresh;
  assert.equal(scheduler.pendingTimers, 1);
  scheduler.advanceBy(7_999);
  await Promise.resolve();
  assert.equal(calls, 1);
  scheduler.advanceBy(1);
  await Promise.resolve();
  assert.equal(calls, 2);
  poller.stop();
});

test("completion-driven polling never schedules again after unmount", async () => {
  const scheduler = new VirtualPollScheduler();
  const request = deferred();
  let calls = 0;
  const poller = createCompletionDrivenPoller(
    () => {
      calls += 1;
      return request.promise;
    },
    15_000,
    scheduler,
  );

  poller.start();
  const pending = poller.refresh();
  await Promise.resolve();
  assert.equal(calls, 1);
  poller.stop();
  request.resolve();
  await pending;
  assert.equal(scheduler.pendingTimers, 0);
  scheduler.advanceBy(15_000 * 4);
  await Promise.resolve();
  assert.equal(calls, 1);

  const stoppedBeforeFirstCycle = createCompletionDrivenPoller(
    async () => {
      calls += 1;
    },
    15_000,
    scheduler,
  );
  stoppedBeforeFirstCycle.start(false);
  assert.equal(scheduler.pendingTimers, 1);
  stoppedBeforeFirstCycle.stop();
  scheduler.advanceBy(15_000);
  await Promise.resolve();
  assert.equal(calls, 1);
});

test("conversation refresh surfaces a stable, human-readable failure message", () => {
  assert.equal(
    conversationRefreshErrorMessage(new Error("beichen.frontend_unavailable")),
    "beichen.frontend_unavailable",
  );
  assert.equal(
    conversationRefreshErrorMessage("beichen.not_running"),
    "beichen.not_running",
  );
  assert.equal(
    conversationRefreshErrorMessage(undefined),
    "刷新失败，请稍后重试",
  );
  assert.equal(conversationRefreshErrorMessage(null), "刷新失败，请稍后重试");
});

test("local personal conversation exposes Beichen only while its capability is enabled", () => {
  const enabled = renderConversation(localWorkspace, true);
  assert.match(enabled, /class="conversation-module__contact"/);
  assert.match(enabled, /北辰中枢/);
  assert.match(enabled, /class="ai-conversation-surface-host"/);

  const disabled = renderConversation(localWorkspace, false);
  assert.doesNotMatch(disabled, /class="conversation-module__contact"/);
  assert.doesNotMatch(disabled, /class="ai-conversation-surface-host"/);
  assert.match(disabled, /正在读取工作区/);
  assert.match(disabled, /创建群聊/);
});

test("native composer puts its tools in one row and other composers retain their footer", () => {
  const native = renderToStaticMarkup(
    <AiConversationSurface
      {...aiConversation}
      state={{ ...initialAiFloatingState, draft: "仍可编辑", activeRequestId: "running" }}
      activityContext={activityContext}
    />,
  );
  const personal = renderConversation(trustedDeviceWorkspace, true);
  const server = renderConversation(serverWorkspace, false);
  const remote = renderToStaticMarkup(
    <RemoteBeichenConversation
      runtime={serverRuntimes.remoteCapability}
      workspaceId={trustedDeviceWorkspace.workspace_id}
      active={false}
    />,
  );
  for (const html of [personal, server, remote]) {
    const form = html.match(/<form class="conversation-module__composer\b[\s\S]*?<\/form>/u)?.[0];
    assert.ok(form);
    const toolbar = form.indexOf('class="conversation-module__composer-toolbar"');
    const editor = form.indexOf('class="conversation-module__composer-input"');
    const footer = form.indexOf('class="conversation-module__composer-footer"');
    assert.ok(toolbar >= 0 && editor > toolbar && footer > editor);
    const textarea = form.indexOf("<textarea", editor);
    assert.ok(textarea > editor && textarea < footer);
    assert.match(form.slice(footer), /conversation-module__composer-actions[\s\S]*type="submit"/u);
  }
  const nativeForm = native.match(/<form class="conversation-module__composer\b[\s\S]*?<\/form>/u)?.[0];
  assert.ok(nativeForm);
  assert.match(nativeForm, /<textarea[\s\S]*conversation-module__composer-toolbar[\s\S]*传递当前视图[\s\S]*停止生成[\s\S]*type="submit"/u);
  assert.doesNotMatch(nativeForm, /conversation-module__composer-footer/u);
  const localVoice = native.match(/<button\b[^>]*aria-label="单次语音"[^>]*>/u)?.[0];
  assert.ok(localVoice);
  assert.doesNotMatch(localVoice, /\bdisabled=""/u);
  for (const html of [personal, server, remote]) {
    const voice = html.match(/<button\b[^>]*aria-label="语音输入"[^>]*>/u)?.[0];
    assert.ok(voice);
    assert.match(voice, /\bdisabled=""/u);
  }
  for (const label of ["添加附件", "表情包", "语音输入"]) {
    const button = remote.match(new RegExp(`<button\\b[^>]*aria-label="${label}"[^>]*>`, "u"))?.[0];
    assert.ok(button);
    assert.match(button, /\bdisabled=""/u);
  }
  const css = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css",
    "utf8",
  );
  assert.match(css, /\.conversation-module__composer-input textarea\s*\{[^}]*min-height: 52px;[^}]*max-height: 110px;[^}]*resize: none;/su);
  assert.match(css, /\.conversation-module__composer-button\s*\{[^}]*width: 38px;[^}]*height: 38px;/su);
  assert.doesNotMatch(css, /\.conversation-module__composer-controls\b/u);
  const nativeSource = readFileSync(
    "apps/yichen-desktop-ui/src/ui/ai-floating-layer.tsx",
    "utf8",
  );
  assert.match(nativeSource, /import "\.\.\/modules\/conversation\/conversation-surface\.css";/u);
});

test("contextual conversation float reuses the complete conversation window", () => {
  const html = renderToStaticMarkup(
    <ConversationFloatingLayer
      activityContext={activityContext}
      aiConversation={{
        ...aiConversation,
        state: { ...initialAiFloatingState, open: true },
      }}
      modeStatus={personalMode}
      serverRuntimes={serverRuntimes}
      workspacePage={localWorkspace}
    />,
  );

  assert.match(html, /class="conversation-floating-layer"/);
  assert.match(html, /data-collapsed="false"/);
  assert.match(html, /aria-label="对话视窗"/);
  assert.match(html, /aria-label="放大对话视窗"/);
  assert.match(html, /class="conversation-module personal-conversation"/);
  assert.match(html, /aria-label="个人工作区会话列表"/);
  assert.match(html, /title="北辰中枢 · 本机"/);
  assert.match(html, /其他已有会话/);
  assert.equal(html.match(/class="conversation-module__contacts"/gu)?.length, 1);
  assert.equal(html.match(/class="conversation-module__chat"/gu)?.length, 1);
  assert.doesNotMatch(html, /data-embedded="true"/u);
  assert.doesNotMatch(html, /class="ai-conversation-surface-host"/);
  assert.doesNotMatch(html, /class="ai-floating-layer"/);
});

test("conversation float collapses full pages by default without resetting same-page expansion", () => {
  const fullPageState = createConversationCollapseState(
    fullPageActivityContext.projection.surface,
  );
  assert.equal(fullPageState.collapsed, true);

  const expandedSamePage = { ...fullPageState, collapsed: false };
  assert.equal(
    reconcileConversationCollapseState(
      expandedSamePage,
      fullPageActivityContext.projection.surface,
    ).collapsed,
    false,
  );

  const nextFullPage = {
    ...fullPageActivityContext.projection.surface,
    surface_id: "subpage:settings:llm",
  };
  assert.equal(
    reconcileConversationCollapseState(expandedSamePage, nextFullPage)
      .collapsed,
    true,
  );
  assert.equal(
    reconcileConversationCollapseState(
      createConversationCollapseState(nextFullPage),
      activityContext.projection.surface,
    ).collapsed,
    false,
  );

  const html = renderToStaticMarkup(
    <ConversationFloatingLayer
      activityContext={fullPageActivityContext}
      aiConversation={{
        ...aiConversation,
        state: { ...initialAiFloatingState, open: true },
      }}
      modeStatus={personalMode}
      serverRuntimes={serverRuntimes}
      workspacePage={localWorkspace}
    />,
  );
  assert.match(html, /data-collapsed="true"/);
});

test("a remote device workspace never falls back to local Beichen history", () => {
  const html = renderConversation(trustedDeviceWorkspace, true);

  assert.match(html, /个人工作区对话/);
  assert.match(html, /书房设备/);
  assert.match(html, /其他已有会话/);
  assert.doesNotMatch(html, /ai-conversation-surface-host/);
  assert.doesNotMatch(html, /北辰中枢/);
  assert.doesNotMatch(html, /公共聊天室/);
});

test("remote Beichen keeps one bounded column and errors inside the history row", () => {
  const html = renderToStaticMarkup(
    <RemoteBeichenConversation
      runtime={serverRuntimes.remoteCapability}
      workspaceId={trustedDeviceWorkspace.workspace_id}
      active={false}
    />,
  );
  assert.match(
    html,
    /class="conversation-module conversation-module--remote conversation-module__chat"/,
  );
  assert.match(
    html,
    /<header[^>]*conversation-module__chat-header[\s\S]*<div[^>]*conversation-module__messages[\s\S]*<form[^>]*conversation-module__composer/,
  );
  const source = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/remote-beichen-conversation.tsx",
    "utf8",
  );
  const historyStart = source.indexOf(
    '<div className="conversation-module__messages"',
  );
  const historyEnd = source.indexOf("</div>", historyStart);
  const error = source.indexOf('<p role="alert">');
  assert.ok(historyStart >= 0 && error > historyStart && error < historyEnd);
  const css = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css",
    "utf8",
  );
  assert.match(
    css,
    /\.conversation-module--remote\s*{\s*grid-template-columns: minmax\(0, 1fr\)/,
  );
  assert.match(
    css,
    /\.conversation-module__chat\s*{[^}]*grid-template-rows: auto minmax\(0, 1fr\) auto/s,
  );
  assert.match(
    css,
    /\.conversation-module\s*{[^}]*width: 100%;[^}]*height: 100%;/s,
  );
});

test("server workspace keeps member chat without a local Beichen placeholder", () => {
  const html = renderConversation(serverWorkspace, false);

  assert.match(html, /协作服务器/);
  assert.match(html, /服务器/);
  assert.match(html, /公共聊天室/);
  assert.match(html, /全体成员/);
  assert.match(html, /搜索联系人或角色/);
  assert.match(html, /aria-current="page"/);
  assert.match(html, /发送给服务器公共聊天室/);
  assert.doesNotMatch(html, /北辰中枢/);
  assert.doesNotMatch(html, /安全身份映射尚未启用/);
  assert.match(html, /<hr class="conversation-module__splitter"/);
  assert.match(html, /aria-label="调整联系人列表宽度"/);
  assert.match(html, /aria-valuemin="76"/);
  assert.match(html, /aria-valuemax="420"/);
  assert.match(html, /aria-valuenow="224"/);
  assert.match(html, /--conversation-contacts-width:224px/);
  assert.doesNotMatch(html, /ai-conversation-surface-host/);
});

test("conversation contact pane resizing preserves bounded chat space", () => {
  assert.deepEqual(conversationContactsWidthBounds(1_200), {
    min: 76,
    max: 420,
  });
  assert.deepEqual(conversationContactsWidthBounds(700), {
    min: 76,
    max: 334,
  });
  assert.equal(clampConversationContactsWidth(-50, 1_200), 76);
  assert.equal(clampConversationContactsWidth(900, 700), 334);
  assert.equal(conversationContactsWidthForKey(224, "ArrowLeft", 1_200), 208);
  assert.equal(conversationContactsWidthForKey(224, "ArrowRight", 1_200), 240);
  assert.equal(conversationContactsWidthForKey(224, "Home", 1_200), 76);
  assert.equal(conversationContactsWidthForKey(224, "End", 700), 334);
  assert.equal(conversationContactsWidthForKey(224, "Enter", 700), null);
});

test("avatar-only contact styling cannot override the existing mobile panes", () => {
  const stylesheet = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css",
    "utf8",
  );
  const desktopCompactStart = stylesheet.indexOf(
    "@container (min-width: 621px)",
  );
  const mobileStart = stylesheet.indexOf("@container (max-width: 620px)");
  assert.ok(desktopCompactStart >= 0);
  assert.ok(mobileStart > desktopCompactStart);

  const desktopCompactRules = stylesheet.slice(
    desktopCompactStart,
    mobileStart,
  );
  const mobileRules = stylesheet.slice(mobileStart);
  assert.match(desktopCompactRules, /data-contacts-compact/);
  assert.doesNotMatch(mobileRules, /data-contacts-compact/);
  assert.match(
    mobileRules,
    /conversation-module__splitter\s*{\s*display: none/,
  );
  assert.match(mobileRules, /data-mobile-pane="contacts"/);
  assert.match(mobileRules, /data-mobile-pane="chat"/);
});

test("server workspace hides Beichen when its projection is omitted for this role", () => {
  const html = renderConversation(
    { ...serverWorkspace, fixed_modules: [serverConversationModule] },
    true,
  );

  assert.match(html, /公共聊天室/);
  assert.doesNotMatch(html, /北辰中枢/);
  assert.doesNotMatch(html, /身份映射/);
});

test("conversation contact search excludes self and matches names or roles", () => {
  const members: ServerConversationMember[] = [
    {
      member_id: "1".repeat(32),
      display_name: "林一辰",
      role_id: "owner",
      role_label: "主任室管理员",
      is_self: true,
      presence: null,
    },
    {
      member_id: "2".repeat(32),
      display_name: "北川",
      role_id: "editor",
      role_label: "内容编辑",
      is_self: false,
      presence: null,
    },
    {
      member_id: "3".repeat(32),
      display_name: "青禾",
      role_id: "planner",
      role_label: "项目规划",
      is_self: false,
      presence: null,
    },
  ];

  assert.deepEqual(
    filterConversationMembers(members, "编辑").map(
      (member) => member.display_name,
    ),
    ["北川"],
  );
  assert.deepEqual(
    filterConversationMembers(members, "青禾").map(
      (member) => member.display_name,
    ),
    ["青禾"],
  );
  assert.equal(filterConversationMembers(members, "").length, 2);
});

test("host hides its framework contact without removing remote server access", () => {
  const framework: ServerConversationMember = {
    member_id: "f".repeat(32),
    display_name: "北辰中枢",
    role_id: "framework",
    role_label: "",
    is_self: false,
    presence: null,
  };
  const person: ServerConversationMember = {
    ...framework,
    member_id: "a".repeat(32),
    role_id: "member",
    display_name: "其他成员",
  };
  const directory = [framework, person];
  const local = conversationDirectoryMembers(directory, true);
  assert.deepEqual(local, [person]);
  assert.equal(
    reconcileConversationContact(`server:${framework.member_id}`, local),
    "server:public",
  );
  assert.deepEqual(conversationDirectoryMembers(directory, false), directory);
  assert.deepEqual(directory, [framework, person]);
});

test("framework errors distinguish contention, initialization and identity from connectivity", () => {
  assert.match(
    conversationRefreshErrorMessage(
      new DesktopRuntimeError("beichen.operation_busy", "trace"),
    ),
    /正在处理其他请求/,
  );
  assert.match(
    conversationRefreshErrorMessage(
      new DesktopRuntimeError("beichen.not_ready", "trace"),
    ),
    /正在初始化/,
  );
  assert.match(
    conversationRefreshErrorMessage(
      new DesktopRuntimeError("personal.link_local_binding_conflict", "trace"),
    ),
    /已绑定其他人物/,
  );
  assert.match(
    conversationRefreshErrorMessage(
      new DesktopRuntimeError("remote.session_expired", "trace"),
    ),
    /请重新连接/,
  );
  assert.match(
    conversationRefreshErrorMessage(
      new DesktopRuntimeError("beichen.framework_operation_failed", "trace"),
    ),
    /beichen\.framework_operation_failed/,
  );
});

test("personal compatibility history keeps distinct session message keys", () => {
  const message = {
    message_id: "same-id",
    role: "user" as const,
    text: "",
    created_at_unix_ms: 1,
  };
  assert.notEqual(
    frameworkMessageKey({ ...message, session_id: "native" }),
    frameworkMessageKey({ ...message, session_id: "legacy" }),
  );
  assert.equal(
    frameworkMessageKey(message),
    frameworkMessageKey({ ...message }),
  );
});

test("conversation refresh drops departed contacts and their stale direct threads", () => {
  const activeMember: ServerConversationMember = {
    member_id: "2".repeat(32),
    display_name: "北川",
    role_id: "editor",
    role_label: "内容编辑",
    is_self: false,
    presence: null,
  };
  const directThread: ServerConversationThreadSummary = {
    thread_id: "3".repeat(32),
    kind: "direct",
    display_name: activeMember.display_name,
    peer_member_id: activeMember.member_id,
    peer_role_id: activeMember.role_id,
    peer_role_label: activeMember.role_label,
    latest_thread_sequence: 1,
    latest_workspace_event_sequence: 2,
    last_read_thread_sequence: 0,
    unread_count: 1,
    last_message_preview: "你好",
    updated_at_unix_ms: 1,
  };
  const publicThread: ServerConversationThreadSummary = {
    ...directThread,
    thread_id: "4".repeat(32),
    kind: "public_room",
    display_name: "公共聊天室",
    peer_member_id: null,
    peer_role_id: null,
    peer_role_label: null,
  };

  assert.equal(
    reconcileConversationContact(`server:${activeMember.member_id}`, [
      activeMember,
    ]),
    `server:${activeMember.member_id}`,
  );
  assert.equal(
    reconcileConversationContact(`server:${activeMember.member_id}`, []),
    "server:public",
  );
  assert.deepEqual(
    filterConversationThreadsForMembers([directThread, publicThread], []).map(
      (thread) => thread.thread_id,
    ),
    [publicThread.thread_id],
  );
});

test("only authoritative membership and capability failures invalidate contacts", () => {
  assert.equal(
    conversationAccessInvalidated({ code: "server.membership_required" }),
    true,
  );
  assert.equal(
    conversationAccessInvalidated({ code: "remote.session_expired" }),
    true,
  );
  assert.equal(
    conversationAccessInvalidated({ code: "remote.authentication_rejected" }),
    true,
  );
  assert.equal(
    conversationAccessInvalidated({ code: "remote.peer_identity_rejected" }),
    true,
  );
  assert.equal(
    conversationAccessInvalidated({ code: "remote.connection_timed_out" }),
    false,
  );
  assert.equal(conversationAccessInvalidated(new Error("offline")), false);
});

test("conversation compose request preserves reply context", () => {
  const replyToMessageId = "c".repeat(32);
  assert.deepEqual(
    conversationComposeRequest(
      { kind: "direct_member", member_id: "d".repeat(32) },
      "收到，我接着处理。",
      replyToMessageId,
    ),
    {
      target: { kind: "direct_member", member_id: "d".repeat(32) },
      bodyText: "收到，我接着处理。",
      replyToMessageId,
    },
  );
});

test("server conversation fails closed unless the module is an available workspace service", () => {
  for (const fixedModule of [
    {
      ...serverConversationModule,
      availability: "blocked" as const,
    },
    {
      ...serverConversationModule,
      service_mode: "local_only" as const,
    },
  ]) {
    const html = renderConversation(
      {
        ...serverWorkspace,
        fixed_modules: [fixedModule, serverBeichenModule],
      },
      false,
    );
    assert.doesNotMatch(html, /北辰中枢/);
    assert.doesNotMatch(html, /发送给服务器公共聊天室/);
    assert.match(html, /当前工作区没有可用联系人/);
    assert.doesNotMatch(html, /安全身份映射尚未启用/);
  }
});

test("a server owner Beichen block does not disable member conversation", () => {
  const html = renderConversation(
    {
      ...serverWorkspace,
      fixed_modules: [
        serverConversationModule,
        {
          module_id: "server.beichen_chat",
          display_name: "北辰中枢",
          kind: "beichen_chat",
          availability: "blocked",
          service_mode: "workspace_service",
        },
      ],
    },
    false,
  );

  assert.match(html, /公共聊天室/);
  assert.doesNotMatch(html, /服务器主人已停用/);
  assert.doesNotMatch(html, /ai-conversation-surface-host/);
});
