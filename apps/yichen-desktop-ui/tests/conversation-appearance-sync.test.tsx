import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, useState } from "react";
import { aiFloatingReducer, initialAiFloatingState, type AiConversationMessage } from "../src/ai/ai-floating-state.js";
import { conversationThreadAuthority } from "../src/modules/conversation/conversation-authority.js";
import { ConversationSurface } from "../src/modules/conversation/conversation-surface.js";
import { PersonalConversationSurface } from "../src/modules/conversation/personal-conversation.js";
import type { ConversationProjectionTarget } from "../src/modules/conversation/projection-target.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { nativeConversationDirectory, type ConversationSessionSummary } from "../src/platform/conversation-session-runtime.js";
import {
  createPersonalConversationRuntime,
  type PersonalConversationContact,
  type PersonalConversationIntent,
  type PersonalConversationProfile,
  type PersonalConversationRuntimePort,
} from "../src/platform/personal-conversation-runtime.js";
import type { RuntimeModeStatus, WorkspacePageDeclaration, WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";
import { AiConversationSurface } from "../src/ui/ai-floating-layer.js";
import { ConversationWindowSurface, type ConversationWindowSurfaceProps } from "../src/ui/conversation-window-surface.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const workspaceId = "1".repeat(32);
const avatar = "data:image/png;base64,aGVsbG8=";
const page: WorkspacePageDeclaration = {
  schema_version: 1, workspace_id: workspaceId, display_name: "Personal fixture",
  kind: "local_personal", fixed_modules: [], components: [], missing_components: [],
};
const contact: PersonalConversationContact = {
  actor_id: "2".repeat(32), actor_kind: "ai", display_name: "Directory AI",
  source_device_id: "3".repeat(32), source_workspace_id: "4".repeat(32),
  conversation_id: "5".repeat(32), profile_revision: "1",
};

function runtimeFixture(contacts: () => readonly PersonalConversationContact[]) {
  return createPersonalConversationRuntime(async <TRequest, TResponse>(_tauri: string, _protocol: string, raw: TRequest) => {
    const request = raw as WorkspaceRemoteCapabilityInvokeRequest;
    let data: unknown;
    if (request.action === "personal.context") data = {
      workspace_id: workspaceId, binding_fence: "6".repeat(64), can_manage_groups: false,
      native_author: { actor_id: "7".repeat(64), actor_kind: "human", display_name: "Owner",
        source_device_id: "8".repeat(32), source_workspace_id: workspaceId, avatar_data_url: null },
    };
    else if (request.action === "pdi.directory") data = {
      public_conversation_id: "9".repeat(32), directory_revision: "1", contacts: contacts(), next_cursor: null,
    };
    else if (request.action === "pdi.groups") data = { groups: [], directory_revision: "1", next_cursor: null };
    else if (request.action === "personal.pending") data = { intents: [], group_intents: [], file_intents: [], content_intents: [] };
    else throw new Error(`Unexpected fixture action: ${request.action}`);
    return { content_id: "conversation.personal", action: request.action, data } as TResponse;
  });
}

async function mountedFixture(clipboard?: Pick<Clipboard, "writeText">) {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  if (clipboard !== undefined) Object.defineProperty(dom.window.navigator, "clipboard", { value: clipboard });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    ...(clipboard === undefined ? {} : { navigator: dom.window.navigator }),
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const document = dom.window.document as Document;
  const host = document.getElementById("root");
  assert.ok(host);
  const root = createRoot(host);
  return {
    root, host,
    refresh: async () => {
      const button = host.querySelector<HTMLButtonElement>('button[aria-label="刷新对话与回执"]');
      assert.ok(button);
      await act(async () => button.click());
    },
    close: async () => {
      await act(async () => root.unmount());
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
      dom.window.close();
    },
  };
}

test("a slow previous connection cannot block the new server directory, identity or refresh", async () => {
  const fixture = await mountedFixture();
  const base = createAuthenticatedServerRuntimeBundle("directory-switch", async () => {
    throw new Error("No live IPC in the fixture");
  });
  const server: WorkspacePageDeclaration = {
    ...page, kind: "server", fixed_modules: [{
      module_id: "server.conversation", display_name: "对话", kind: "conversation",
      availability: "available", service_mode: "workspace_service",
    }],
  };
  let resume: () => void = () => {};
  const slow = new Promise<void>((resolve) => { resume = resolve; });
  const reads: string[] = [];
  const guests: string[] = [];
  function connection(id: string, slowAt: number) {
    let count = 0;
    const remoteConversation: typeof base.remoteConversation = {
      ...base.remoteConversation,
      listDisplayCache: async () => [],
      contentCapabilities: async () => null,
      fileCapabilities: async () => null,
      async directory() {
        reads.push(id);
        const held = ++count === slowAt;
        if (held) await slow;
        return {
          public_history_visibility: "all_active_members", current_business_account_id: id.repeat(64),
          members: held ? [{ member_id: "f".repeat(32), display_name: "旧访客", role_id: "guest_framework",
            role_label: "访客", is_self: false, presence: null }] : [],
          next_after_member_id: null,
        };
      },
      async threads() {
        return { threads: [], snapshot_workspace_event_sequence: 0,
          next_before_workspace_event_sequence: null, next_before_thread_id: null };
      },
      async guestActors() { guests.push(id); return []; },
    };
    return { ...base, remoteConversation, remotePresence: {
      ...base.remotePresence, acquireOnline: () => () => {},
    } };
  }
  const show = async (serverRuntimes: typeof base, active = false, presentation: "split" | "contacts" = "contacts") =>
    act(async () => fixture.root.render(
    <ConversationSurface active={active} presentation={presentation} workspacePage={server}
      serverRuntimes={serverRuntimes} beichenEnabled={false} assistantName="北辰"
      assistantAvatar={null} beichenConversation={null} />,
  ));
  const refresh = () => {
    const button = fixture.host.querySelector<HTMLButtonElement>('button[aria-label="刷新服务器对话"]');
    assert.ok(button);
    return button;
  };
  try {
    const first = connection("a", 1);
    await show(first);
    await show(first, false, "split");
    assert.deepEqual(reads, ["a"]);
    assert.equal(refresh().disabled, true);
    await show(connection("b", 2));
    assert.deepEqual(reads, ["a", "b"]);
    assert.equal(fixture.host.querySelector("code")?.textContent, "b".repeat(64));
    assert.equal(refresh().disabled, false);
    await act(async () => refresh().click());
    assert.equal(refresh().disabled, true);
    const last = connection("c", 0);
    conversationThreadAuthority(last.remoteConversation, workspaceId, "server:directory").notifyAcceptedMutation();
    await show(last, true);
    assert.equal(refresh().disabled, false);
    assert.equal(fixture.host.querySelector("code")?.textContent, "c".repeat(64));
    await act(async () => resume());
    assert.deepEqual(reads, ["a", "b", "b", "c"]);
    assert.deepEqual(guests, []);
    assert.equal(fixture.host.querySelector("code")?.textContent, "c".repeat(64));
    assert.equal(refresh().disabled, false);
  } finally {
    await fixture.close();
  }
});

test("local conversation refresh updates the existing persona name and avatar without leaking them to trusted pages", async () => {
  const fixture = await mountedFixture();
  const runtime = { ...runtimeFixture(() => []), listDisplayCache: async () => [] };
  const serverRuntimes = createAuthenticatedServerRuntimeBundle("appearance-fixture");
  let appearanceReads = 0;
  let failRefresh = false;
  function Harness({ trusted = false }: { trusted?: boolean }) {
    const [appearance, setAppearance] = useState({ name: "Local before", avatar });
    return <ConversationSurface active={!trusted} workspacePage={trusted ? { ...page, kind: "trusted_device" } : page}
      serverRuntimes={serverRuntimes} personalRuntime={runtime} beichenEnabled
      assistantName={appearance.name} assistantAvatar={appearance.avatar}
      beichenConversation={<div>native fixture</div>}
      onRefreshAiAppearance={() => {
        appearanceReads++;
        if (failRefresh) throw new Error("appearance fixture failed");
        setAppearance({ name: "Local after", avatar: "" });
      }} />;
  }
  try {
    await act(async () => fixture.root.render(<Harness />));
    assert.match(fixture.host.textContent ?? "", /Local before/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar")?.getAttribute("src"), avatar);
    await fixture.refresh();
    assert.equal(appearanceReads, 1);
    assert.match(fixture.host.textContent ?? "", /Local after/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
    failRefresh = true;
    await fixture.refresh();
    assert.equal(fixture.host.querySelector('[role="alert"]')?.textContent, "暂时无法读取共享对话。");
    await act(async () => fixture.root.render(<Harness trusted />));
    await fixture.refresh();
    assert.equal(appearanceReads, 2, "trusted refresh must never read this device's persona");
    assert.doesNotMatch(fixture.host.textContent ?? "", /Local before|Local after|native fixture/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
  } finally {
    await fixture.close();
  }
});

test("native Beichen copies only the displayed message's exact request number, including a read-only history", async (t) => {
  const writes: string[] = [];
  let clipboardFails = false;
  const fixture = await mountedFixture({ async writeText(text: string) {
    if (clipboardFails) throw new Error("Clipboard denied");
    writes.push(text);
  } });
  const sessionId = "qa-native-copy";
  const firstId = "conversation-0123456789abcdef";
  const secondId = "conversation-fedcba9876543210";
  const failureId = "conversation-0011223344556677";
  const messages: readonly AiConversationMessage[] = [
    { id: "one:user", requestId: firstId, role: "user", blocks: [{ kind: "text", text: "Private fixture text" }], attachments: [] },
    { id: "two:assistant", requestId: secondId, role: "assistant", blocks: [{ kind: "text", text: "Private fixture reply" }], attachments: [] },
    { id: "three:system", requestId: "system-notice", role: "system", blocks: [], attachments: [] },
    { id: "bad:user", requestId: "not-a-single-line\n", role: "user", blocks: [{ kind: "text", text: "Copyable body without a valid diagnostic number" }], attachments: [] },
  ];
  const base = {
    ...initialAiFloatingState, activeSessionId: sessionId, conversationView: "conversation" as const,
    messages, lastRequestId: secondId,
  };
  t.mock.method(nativeConversationDirectory, "list", async ({ state }: { state: "open" | "closed" }) => ({
    sessions: [{
      session: { authority: "native", source_workspace_id: workspaceId, conversation_id: sessionId },
      target: { kind: "beichen" }, title: "Fixture native conversation", state, revision: 1,
      created_at_unix_ms: 100, updated_at_unix_ms: 100,
      capabilities: { send: state === "open", rename: state === "open", close: state === "open" },
    }] satisfies readonly ConversationSessionSummary[], next_cursor: null,
  }));
  t.mock.method(nativeConversationDirectory, "mutate", async () => { throw new Error("Unexpected mutation"); });
  const noop = async () => {};
  const props: ConversationWindowSurfaceProps = {
    presentation: "full_page", workspacePage: page,
    serverRuntimes: createAuthenticatedServerRuntimeBundle("local-request-copy-fixture", async () => { throw new Error("No live IPC in the fixture"); }),
    modeStatus: { mode: "personal", revision: 0, capability_policy: {
      desktop_workspace: true, personal_workspace: true, workspace_client: true, personal_device_service: true,
      personal_browser: true, personal_beichen: true, circle_service: false, member_registration: false, server_forum: false, service_gateway: false,
    } },
    aiActivityContext: { projection: { schema_version: 1, surface: { kind: "desktop", surface_id: "fixture", title: "Fixture" },
      workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] },
    aiConversation: { state: base, nativeDirectoryReadyWorkspaceId: workspaceId, dispatch: () => {},
      onSend: noop, onVoiceCaptured: noop, onRespondInteraction: noop, onLoadOlderMessages: noop, onRefreshAppearance: noop,
      onCancel: noop, onPickAttachments: noop, onDropPaths: noop, onRemoveAttachment: noop, onSaveAttachment: noop },
  };
  const action = 'button[aria-label="复制请求编号"]';
  const copyBody = 'button[aria-label="复制消息正文"]';
  const noNativeCopy = () => assert.equal(fixture.host.querySelector(`${action}, ${copyBody}`), null);
  const render = async (next: Partial<ConversationWindowSurfaceProps> = {}) =>
    act(async () => fixture.root.render(<ConversationWindowSurface {...props} {...next} />));
  const click = async (selector: string) => {
    const button = fixture.host.querySelector<HTMLButtonElement>(selector);
    assert.ok(button, selector);
    await act(async () => button.click());
  };
  try {
    await render();
    assert.equal(fixture.host.querySelectorAll(action).length, 2);
    assert.equal(fixture.host.querySelectorAll(copyBody).length, 3);
    assert.ok(fixture.host.querySelector('[data-message-id="bad:user"] ' + copyBody));
    assert.equal(fixture.host.querySelector('[data-message-id="bad:user"] ' + action), null);
    await click('[data-message-id="one:user"] ' + action);
    await click('[data-message-id="two:assistant"] ' + action);
    assert.deepEqual(writes, [firstId, secondId]);
    assert.match(fixture.host.textContent ?? "", /已复制请求编号/u);

    clipboardFails = true;
    await click('[data-message-id="one:user"] ' + action);
    assert.equal(fixture.host.querySelector('[data-message-id="one:user"] [role="alert"]')?.textContent, "无法写入剪贴板。");
    assert.deepEqual(writes, [firstId, secondId]);
    clipboardFails = false;

    await click('button[aria-label="显示已关闭会话"]');
    assert.equal(fixture.host.querySelector('textarea[aria-label="对话输入"]'), null);
    await click('[data-message-id="one:user"] ' + action);
    await click('button[aria-label="返回开放会话"]');

    const started = aiFloatingReducer(base, { type: "ai.request_started", requestId: failureId,
      sessionId, text: "Restored fixture draft", attachments: [] });
    const failed = aiFloatingReducer(started, { type: "ai.request_submit_failed", requestId: failureId, code: "beichen.request_failed" });
    assert.equal(failed.messages.some((message) => message.requestId === failureId), false);
    await render({ aiConversation: { ...props.aiConversation, state: failed } });
    await click(".ai-conversation-error + span " + action);
    assert.deepEqual(writes, [firstId, secondId, firstId, failureId]);

    for (const state of [{ ...failed, errorRequestId: secondId }, { ...failed, errorRequestId: null }, { ...failed, errorCode: null }]) {
      await render({ aiConversation: { ...props.aiConversation, state } });
      assert.equal(fixture.host.querySelector(".ai-conversation-error + span " + action), null);
    }
    await render({ aiConversation: { ...props.aiConversation, nativeDirectoryReadyWorkspaceId: "another-workspace" } });
    noNativeCopy();
    assert.match(fixture.host.textContent ?? "", /Private fixture text/u);
    await render({ active: false });
    noNativeCopy();
    await render({ workspacePage: { ...page, kind: "trusted_device" } });
    noNativeCopy();
    await render({ aiConversation: { ...props.aiConversation, repairMode: true } });
    noNativeCopy();
    await act(async () => fixture.root.render(<AiConversationSurface displayOnly state={base} />));
    noNativeCopy();
    assert.match(fixture.host.textContent ?? "", /Private fixture text/u);
    await render({ presentation: "split" });
    await click('.conversation-module__contact[title="北辰中枢 · 本机"]');
    await click('[data-message-id="two:assistant"] ' + action);
    assert.deepEqual(writes, [firstId, secondId, firstId, failureId, secondId]);
  } finally {
    await fixture.close();
  }
});

for (const scenario of ["unchanged", "edited-back", "old-retry", "restored-intent"] as const) {
  test(`Personal receipt owns only its original submission: ${scenario}`, async () => {
    const fixture = await mountedFixture();
    const id = "9".repeat(32);
    const source = runtimeFixture(() => []);
    const { native_author: author } = await source.context(workspaceId);
    assert.ok(author);
    let pending: PersonalConversationIntent | undefined;
    let ready = false;
    const sent: string[] = [];
    const runtime: PersonalConversationRuntimePort = {
      ...source,
      async history() { return { messages: [], next_cursor: null }; },
      async fileCapabilities() { return null; },
      async contentCapabilities() { return null; },
      async presentationCapabilities() { return null; },
      async pending() { return pending ? [pending] : []; },
      async receipt(_workspace, key) {
        assert.equal(key, pending?.request.mutation_id);
        if (!ready || !pending) return { status: "not_found", mutation_id: key };
        const { request } = pending;
        pending = undefined;
        return { status: "published", mutation_id: key,
          message: { ...request, message_id: "a".repeat(32), created_at_ms: 100 } };
      },
      async publish(_workspace, intent) {
        sent.push(intent.mutation_id);
        if (!pending) pending = { request: { ...intent, author }, created_at_ms: 99 };
        if (!ready) throw new Error("lost response");
        return runtime.receipt(workspaceId, intent.mutation_id);
      },
    };
    const authority = conversationThreadAuthority(runtime, workspaceId, `personal:${id}`);
    const edit = async (draft: string) => act(async () => authority.setDraft(draft));
    try {
      await act(async () => fixture.root.render(<PersonalConversationSurface active localHost
        workspaceId={workspaceId} workspaceName="Personal fixture" runtime={runtime} />));
      const area = fixture.host.querySelector<HTMLTextAreaElement>(".conversation-module__composer textarea");
      assert.ok(area?.form);
      const submit = async () => act(async () => area.form?.requestSubmit());
      await edit("A");
      if (scenario === "restored-intent") {
        pending = { request: { conversation_id: id, body: "A", mutation_id: "b".repeat(32), author }, created_at_ms: 99 };
      } else {
        await submit();
        assert.equal(sent.length, 1);
        assert.equal(area.value, "A", "the first outcome was unknown");
        if (scenario !== "unchanged") {
          await edit("B");
          await edit("A");
        }
      }
      const originalKey = pending?.request.mutation_id;
      assert.ok(originalKey);
      ready = true;
      if (scenario === "old-retry") {
        const retry = fixture.host.querySelector<HTMLButtonElement>('button[aria-label="重试原消息"]');
        assert.ok(retry);
        await act(async () => retry.click());
        assert.deepEqual(sent, [originalKey, originalKey]);
      } else {
        await fixture.refresh();
        assert.equal(sent.length, scenario === "restored-intent" ? 0 : 1);
      }
      assert.equal(pending, undefined, "the original receipt was found");
      assert.equal(area.value, scenario === "unchanged" ? "" : "A");
      if (scenario === "edited-back") {
        await submit();
        assert.equal(sent.length, 2);
        assert.notEqual(sent[1], originalKey, "a confirmed operation cannot absorb a later explicit submission");
        assert.equal(area.value, "");
      }
    } finally {
      await fixture.close();
    }
  });
}

test("unselected Personal contacts refresh by source revision, clear avatars and reject superseded source responses", async () => {
  const fixture = await mountedFixture();
  let currentContact = contact;
  const runtime = { ...runtimeFixture(() => [currentContact]) };
  let reads = 0;
  let release: ((profile: PersonalConversationProfile) => void) | undefined;
  const profile = (source: PersonalConversationContact, name: string, image: string | null): PersonalConversationProfile => ({
    actor_id: source.actor_id, source_device_id: source.source_device_id, source_workspace_id: source.source_workspace_id,
    revision: source.profile_revision, display_name: name, avatar_data_url: image,
  });
  runtime.profile = async (_workspace, source) => {
    reads++;
    if (source.profile_revision === "2") return new Promise((resolve) => { release = resolve; });
    return profile(source, source.profile_revision === "1" ? "Original profile" : "Replacement source", source.profile_revision === "1" ? avatar : null);
  };
  try {
    await act(async () => fixture.root.render(<PersonalConversationSurface active workspaceId={workspaceId}
      workspaceName="Personal fixture" runtime={runtime} localHost
      nativeConversation={{ label: "Native", projection: { kind: "native", workspaceId, conversationId: "native" }, render: () => <div>native body</div> }} />));
    assert.equal(reads, 1, "contact profile loads even while native conversation stays selected");
    assert.match(fixture.host.textContent ?? "", /Original profile/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar")?.getAttribute("src"), avatar);
    await fixture.refresh();
    assert.equal(reads, 1, "unchanged revisions do not refetch avatars every poll");
    currentContact = { ...contact, profile_revision: "2", display_name: "Updated directory" };
    await fixture.refresh();
    assert.equal(reads, 2);
    assert.doesNotMatch(fixture.host.textContent ?? "", /Original profile/u);
    assert.match(fixture.host.textContent ?? "", /Updated directory/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
    assert.ok(release);
    await act(async () => release?.(profile(currentContact, "Updated profile", null)));
    assert.match(fixture.host.textContent ?? "", /Updated profile/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
    currentContact = { ...currentContact, profile_revision: "2-again" };
    runtime.profile = async (_workspace, source) => {
      reads++;
      if (source.source_device_id === contact.source_device_id) return new Promise((resolve) => { release = resolve; });
      return profile(source, "Replacement source", null);
    };
    await fixture.refresh();
    const superseded = release;
    assert.ok(superseded);
    currentContact = { ...currentContact, source_device_id: "a".repeat(32), profile_revision: "3" };
    await fixture.refresh();
    assert.match(fixture.host.textContent ?? "", /Replacement source/u);
    await act(async () => superseded(profile({ ...contact, profile_revision: "2-again" }, "Obsolete source", avatar)));
    assert.doesNotMatch(fixture.host.textContent ?? "", /Obsolete source|Updated profile/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
  } finally {
    await fixture.close();
  }
});

test("normal Personal AI contacts open only their explicit sessions and keep a per-thread draft when returning", async () => {
  const other = { ...contact, actor_id: "a".repeat(32), conversation_id: "b".repeat(32), display_name: "Other AI" };
  const [session, otherSession] = [contact, other].map((peer, index): ConversationSessionSummary => ({
    session: { authority: "personal", source_workspace_id: workspaceId, conversation_id: (index ? "d" : "c").repeat(32) },
    target: { kind: "actor", actor_id: peer.actor_id }, title: `${peer.display_name} session`,
    state: "open", revision: 1, created_at_unix_ms: 100, updated_at_unix_ms: 100,
    capabilities: { send: true, rename: true, close: true },
  }));
  assert.ok(session && otherSession);
  const selectedId = session.session.conversation_id;
  const reads: string[] = [], sends: string[] = [];
  const projections: Array<ConversationProjectionTarget | null> = [];
  const runtime: PersonalConversationRuntimePort = {
    ...runtimeFixture(() => [contact, other]),
    async profile(_workspace, peer) {
      return { actor_id: peer.actor_id, source_device_id: peer.source_device_id, source_workspace_id: peer.source_workspace_id,
        revision: peer.profile_revision, display_name: peer.display_name, avatar_data_url: null };
    },
    async contentCapabilities() { return null; },
    async fileCapabilities() { return null; },
    async history(workspace, id) {
      assert.equal(workspace, workspaceId);
      reads.push(id);
      return { messages: [], next_cursor: null };
    },
    sessionDirectory(workspace) {
      assert.equal(workspace, workspaceId);
      return {
        async list(request) { return { sessions: request.state === "open" ? [session, otherSession] : [], next_cursor: null }; },
        async mutate() { throw new Error("Unexpected session mutation"); },
      };
    },
    async publish(workspace, intent) {
      assert.equal(workspace, workspaceId);
      sends.push(intent.conversation_id);
      const { native_author: author } = await runtime.context(workspaceId);
      assert.ok(author);
      return { status: "published", mutation_id: intent.mutation_id,
        message: { ...intent, message_id: "e".repeat(32), created_at_ms: 100, author } };
    },
  };
  const mode: RuntimeModeStatus = { mode: "personal", revision: 0, capability_policy: {
    desktop_workspace: true, personal_workspace: true, workspace_client: true, personal_device_service: true,
    personal_browser: true, personal_beichen: false, circle_service: false, member_registration: false, server_forum: false, service_gateway: false,
  } };
  const noop = async () => {};
  const fixture = await mountedFixture();
  const button = (container: ParentNode, text: string) => {
    const found = [...container.querySelectorAll<HTMLButtonElement>("button")].find((item) => item.textContent?.includes(text));
    assert.ok(found, `Missing ${text}`);
    return found;
  };
  try {
    await act(async () => fixture.root.render(<ConversationWindowSurface modeStatus={mode} workspacePage={page}
      serverRuntimes={{ ...createAuthenticatedServerRuntimeBundle("personal-session-fixture"), personalConversation: runtime }}
      onProjectionTarget={(target) => projections.push(target)}
      aiConversation={{ state: initialAiFloatingState, dispatch: () => {}, onSend: noop, onVoiceCaptured: noop, onRespondInteraction: noop,
        onLoadOlderMessages: noop, onRefreshAppearance: noop, onCancel: noop, onPickAttachments: noop, onDropPaths: noop, onRemoveAttachment: noop, onSaveAttachment: noop }}
      aiActivityContext={{ projection: { schema_version: 1, surface: { kind: "desktop", surface_id: "fixture", title: "Fixture" },
        workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] }} />));
    const sidebar = fixture.host.querySelector(".conversation-module__contacts");
    assert.ok(sidebar);
    await act(async () => button(sidebar, contact.display_name).click());
    const chat = fixture.host.querySelector(".unified-conversation[data-embedded='true']");
    assert.ok(chat);
    assert.match(chat.textContent ?? "", /Directory AI session/u);
    assert.doesNotMatch(chat.textContent ?? "", /Other AI session/u);
    assert.equal(reads.includes(contact.conversation_id), false);
    await act(async () => button(chat, session.title).click());
    assert.equal(reads.includes(selectedId), true);
    assert.equal(projections.at(-1)?.conversationId, selectedId);
    await act(async () => conversationThreadAuthority(runtime, workspaceId, `personal:${selectedId}`).setDraft("Kept on this thread"));
    const back = chat.querySelector<HTMLButtonElement>('button[aria-label="返回个人工作区对话"]');
    assert.ok(back);
    const beforeBack = projections.length;
    await act(async () => back.click());
    assert.equal(fixture.host.querySelector(".unified-conversation[data-embedded='true']"), null);
    assert.ok(projections.slice(beforeBack).includes(null), "the session projection is released");
    assert.deepEqual(projections.at(-1), { kind: "personal-thread", workspaceId, runtime, conversationId: "9".repeat(32) });
    const restored = fixture.host.querySelector(".conversation-module__contacts");
    assert.ok(restored);
    await act(async () => button(restored, contact.display_name).click());
    await act(async () => button(fixture.host, session.title).click());
    const composer = fixture.host.querySelector<HTMLTextAreaElement>(".unified-conversation__main textarea");
    assert.equal(composer?.value, "Kept on this thread");
    assert.ok(composer?.form);
    const Event = composer.ownerDocument.defaultView?.Event;
    assert.ok(Event);
    await act(async () => composer.form?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
    assert.deepEqual(sends, [selectedId]);
    assert.equal(reads.includes(contact.conversation_id), false);
  } finally {
    await fixture.close();
  }
});
