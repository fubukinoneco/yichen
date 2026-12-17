import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act } from "react";
import { ConversationTargets } from "../src/ai/conversation-targets.js";
import { DesignChat } from "../src/modules/conversation/design/design-chat.js";
import { useDesignFiles } from "../src/modules/conversation/design/use-design-files.js";
import { InteractiveConversationProvider } from "../src/modules/conversation/interactive-workbench.js";
import { interactiveAttachmentRuntime } from "../src/platform/interactive-attachment-runtime.js";
import type { InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";
import { interactiveDesignRuntime, type DesignFile } from "../src/platform/interactive-design-runtime.js";
import { fixtureHistoryPage, type FixtureHistoryFrame } from "./fixtures/session-history-fixture.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const workspaceId = "design-test-workspace";
const person = "a".repeat(64);
const login = "b".repeat(64);
const sessionOf = (value: number, title: string): InteractiveSession => ({
  project_id: id(value), logical_project: true, owner_epoch: 1, permission_mode: "user_approval", can_branch: true,
  session: { authority: "workbench", source_workspace_id: workspaceId, conversation_id: id(value + 1) },
  target: { kind: "workbench" }, title, state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true },
});
const first = sessionOf(10, "First design");
const other = sessionOf(20, "Second design");
const turn = { turn_id: id(31), turn_epoch: id(32) };
const earlier = { turn_id: id(33), turn_epoch: id(34) };
const approval = { ...turn, approval_id: id(41), action_sha256: "c".repeat(64), permission_revision: "d".repeat(64) };
const attachmentNames = ["Book one.txt", "Book two.md"];
const models = ["main", "writing"].map((model, index) => ({ model_option_ref: model, display_name: index === 0 ? "Main" : "Writer",
  operations: ["chat"], capabilities: [], enabled: true, selectable: true, health: "healthy" }));
type Request = Readonly<{ protocol_version: unknown; command_id: string; trace: unknown; payload: Record<string, unknown> }>;

test("design chat keeps the mounted private Workbench exchange, and only confirmed progress refreshes the document", { timeout: 10_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const frames: FixtureHistoryFrame[] = [];
  const calls: { name: string; payload: Record<string, unknown> }[] = [];
  const drafts = new Map<string, { revision: string; record: string | null }>();
  const attachments: { id: string; name: string; size: number; kind: "copy" }[] = [];
  let activity = 0;
  let liveRevision = 0;
  let liveItems: unknown[] = [];
  let revision = 0;
  let storedBeforeSend = false;
  let inheritedLinks = 0;
  const append = (kind: string, payload: object) => frames.push({ version: 1, sequence: frames.length + 1, event_id: id(160 + frames.length), kind, payload });
  const answer = { ...turn, item_id: id(43), item_type: "assistant_message", channel: "final_answer" };
  append("item.completed", { ...earlier, item_id: id(42), item_type: "assistant_message", channel: "final_answer", complete: true, part_index: 0,
    text: `Original history: yichen://workbench/${workspaceId}/${other.project_id}/${other.session.conversation_id}?agent_uid=${id(66)}` });
  append("turn.state", { ...earlier, state: "completed", final_item_id: id(42) });

  dom.window.__TAURI_INTERNALS__ = { invoke: async (name: string, { request }: { request: Request }) => {
    const payload = request.payload;
    const conversation = String(payload?.conversation_id ?? payload?.conversation);
    const isFirst = conversation === first.session.conversation_id;
    calls.push({ name, payload });
    let data: unknown;
    switch (name) {
      case "conversation_framework_session_history_read":
        data = fixtureHistoryPage(payload, isFirst ? frames : [], { liveRevision: isFirst ? liveRevision : 0, liveItems: isFirst ? liveItems : [] });
        break;
      case "desktop_private_composer": {
        assert.equal(payload.design, true, "ordinary sidebar pins deliberately exclude private designs");
        const action = payload.action as Readonly<{ kind: "read" | "replace"; expected: string | null; record: string | null }>;
        const before = drafts.get(conversation);
        if (action.kind === "read") data = { login, ...(before ?? { revision: null, record: null }) };
        else {
          if (action.expected !== (before?.revision ?? null)) throw "desktop.private_composer_conflict";
          const next = { revision: id(++revision), record: action.record };
          drafts.set(conversation, next);
          data = { revision: next.revision };
        }
        break;
      }
      case "llm_interactive_model_options":
        data = { default_model_option_ref: "main", settings_revision: 1, catalog_revision: 1, options: models };
        break;
      case "conversation_framework_presentation_read":
        data = { projection_id: payload.projection_id, intent: null };
        break;
      case "conversation_framework_attachment_select":
        data = { request_id: payload.request_id, status: "selected", items: attachmentNames.map((name, index) => ({ selection_ref: id(50 + index), name, size: 12 })) };
        break;
      case "conversation_framework_attachment_add": {
        const item = { id: String(payload.request_id), name: attachmentNames[payload.selection_ref === id(50) ? 0 : 1]!, size: 12, kind: "copy" as const };
        attachments.push(item);
        data = { request_id: payload.request_id, attachment: item };
        break;
      }
      case "llm_interactive_turn_start": {
        const pending = JSON.parse(drafts.get(conversation)?.record ?? "null")?.pending;
        storedBeforeSend = pending?.state === "unknown" && pending?.command.request.request_id === payload.request_id;
        const receipt = { ...turn, action: "start", disposition: "accepted", request_id: payload.request_id, request_sha256: "e".repeat(64),
          text: payload.text, model_option_ref: payload.model_option_ref, attachment_ids: payload.attachment_ids };
        append("turn.command", receipt);
        append("turn.state", { ...turn, state: "waiting_model" });
        append("item.started", answer);
        data = receipt;
        break;
      }
      case "conversation_framework_approval_resolve": {
        const result = { approval_id: approval.approval_id, action_sha256: approval.action_sha256, permission_revision: approval.permission_revision, status: "denied" };
        append("approval.resolved", result);
        data = result;
        break;
      }
      default: throw "fixture.unsupported_command";
    }
    return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
  } };

  const render = (session: InteractiveSession, active = true, expanded = false) => act(async () => root.render(
    <InteractiveConversationProvider active={false} workspaceId={workspaceId} presentationOwnerId={person}
      attachmentRuntime={interactiveAttachmentRuntime} scheduleRuntime={undefined}>
      <ConversationTargets.Provider value={{ openConversation: async () => { inheritedLinks++; } }}>
        <div data-expanded={expanded}><DesignChat session={session} workspaceId={workspaceId} active={active} onChange={() => { activity++; }} /></div>
      </ConversationTargets.Provider>
    </InteractiveConversationProvider>,
  ));
  const composer = () => doc.querySelector<HTMLTextAreaElement>(".conversation-module__composer-input textarea")!;
  const messages = () => doc.querySelector(".interactive-session__messages");
  const button = (name: string) => [...doc.querySelectorAll<HTMLButtonElement>("button")].find((element) =>
    (element.getAttribute("aria-label") ?? element.textContent?.trim()) === name)!;
  const until = async (condition: () => boolean, problem: string) => {
    const deadline = Date.now() + 2_000;
    while (!condition() && Date.now() < deadline) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
    assert.ok(condition(), problem);
  };
  try {
    await render(first);
    await until(() => !!composer() && !composer().readOnly, "private design composer is ready without opening the Workbench directory");
    assert.match(doc.body.textContent ?? "", /Original history/u);
    assert.equal(doc.querySelector('[role="link"], [aria-label="从这里创建分支"], [aria-label="项目与会话"]'), null);
    assert.equal(inheritedLinks, 0);
    assert.equal(activity, 1);

    await act(async () => button("添加附件").click());
    await until(() => !!button("移除Book two.md"), "the standard attachment picker retained both books");
    const textarea = composer();
    const transcript = messages();
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set?.call(textarea, "Lecture outline");
      textarea.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
      doc.querySelector<HTMLButtonElement>(".conversation-model-picker__trigger")?.click();
    });
    await act(async () => [...doc.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((option) => option.textContent?.includes("Writer"))?.click());
    assert.ok(button("选择模型：Writer"));
    await render({ ...first, revision: 2 }, false, true);
    await render({ ...first, revision: 2 }, true, true);
    assert.equal(composer(), textarea);
    assert.equal(messages(), transcript);
    assert.equal(composer().value, "Lecture outline");

    await render(other);
    await until(() => !!composer() && !composer().readOnly, "separate design has its own private draft");
    assert.equal(composer().value, "");
    assert.equal(button("移除Book two.md"), undefined);
    await render(first);
    await until(() => !!button("发送消息") && !button("发送消息").disabled, "original design restored draft and selected model");
    assert.equal(composer().value, "Lecture outline");
    assert.ok(button("选择模型：Writer"));
    await act(async () => button("发送消息").click());
    await until(() => activity === 2, "admitted turn refreshes the active document once");
    const writes = calls.filter((call) => call.name === "llm_interactive_turn_start");
    assert.equal(writes.length, 1);
    assert.equal(storedBeforeSend, true);
    assert.deepEqual(writes[0]?.payload, { project_id: first.project_id, conversation_id: first.session.conversation_id,
      request_id: writes[0]?.payload.request_id, text: "Lecture outline", model_option_ref: "writing", question_ui: true,
      attachment_ids: attachments.map((item) => item.id) });

    liveRevision = 1;
    liveItems = [{ ...answer, text: "Uncommitted live text" }];
    await until(() => doc.body.textContent?.includes("Uncommitted live text") === true, "the live text reached the standard transcript");
    assert.equal(activity, 2, "live text is not a document change signal");

    append("turn.state", { ...turn, state: "waiting_approval" });
    append("approval.requested", { ...approval, action: "tool", ref: "workbench.fixture.write", mode: "user_approval",
      expires_at_unix_ms: Date.now() + 60_000, preview: { operation: "write", target: "drawing" } });
    liveRevision++;
    liveItems = [];
    await until(() => !!button("拒绝") && !button("拒绝").disabled, "the original scoped approval is actionable");
    await act(async () => button("拒绝").click());
    assert.deepEqual(calls.find((call) => call.name === "conversation_framework_approval_resolve")?.payload,
      { project_id: first.project_id, conversation_id: first.session.conversation_id, approval_id: approval.approval_id,
        action_sha256: approval.action_sha256, permission_revision: approval.permission_revision, decision: "deny" });

    append("item.completed", { ...answer, text: "Which layout?", part_index: 0, complete: true });
    append("turn.state", { ...turn, state: "completed", final_item_id: answer.item_id,
      workbench_question: { question_id: answer.item_id, prompt: "Which layout?", options: [{ option_id: "a", label: "One page" }] } });
    await until(() => doc.querySelector(".interactive-question")?.textContent?.includes("One page") === true, "the existing clarification card is rendered");
    assert.equal(activity, 4);
    assert.ok(calls.filter((call) => call.name === "desktop_private_composer").every(({ payload }) =>
      payload.person === person && payload.workspace === workspaceId && payload.owner_epoch === 1));

    const beforeMismatch = calls.length;
    await render({ ...first, session: { ...first.session, source_workspace_id: "not-local" } });
    assert.equal(doc.querySelector(".interactive-session"), null);
    assert.equal(calls.length, beforeMismatch, "a mismatched workspace does not read or send");
    assert.equal(calls.some(({ name }) => /(?:^|_)(?:session_list|session_link|project_list|beichen)/u.test(name)), false);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key);
    }
  }
});

test("a course reuses its selected file while conversations keep independent drafts and history", { timeout: 10_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const sibling: InteractiveSession = { ...first, title: "Second conversation", owner_epoch: 2,
    session: { ...first.session, conversation_id: id(94) } };
  const created: InteractiveSession = { ...sibling, title: "Third conversation", session: { ...sibling.session, conversation_id: id(95) } };
  const files: DesignFile[] = [1, 2].map((number) => ({ file_id: id(95 + number), title: `Shared file ${number}`,
    format: "chat", revision: 1, page_count: 1, updated_at_ms: 3, pages: [{ title: "", body: `Shared page ${number}` }] }));
  let activeFile = files[0]!;
  const entry = () => ({ session: first, active_file_id: activeFile.file_id, files: files.map(({ pages: _, ...info }) => info) });
  const history = (label: string): FixtureHistoryFrame[] => [
    { version: 1, sequence: 1, event_id: id(201), kind: "item.completed", payload: { ...turn, item_id: id(203),
      item_type: "assistant_message", channel: "final_answer", complete: true, part_index: 0, text: label } },
    { version: 1, sequence: 2, event_id: id(202), kind: "turn.state", payload: { ...turn, state: "completed", final_item_id: id(203) } },
  ];
  const drafts = new Map<string, { revision: string; record: string | null }>();
  let draftRevision = 0;
  const calls: { name: string; payload: Record<string, unknown> }[] = [];
  const creations: unknown[] = [];

  dom.window.__TAURI_INTERNALS__ = { invoke: async (name: string, { request }: { request: Request }) => {
    const payload = request.payload;
    const conversation = String(payload.conversation_id ?? payload.conversation);
    calls.push({ name, payload });
    let data: unknown;
    switch (name) {
      case "conversation_framework_design_list": data = { entries: [entry()], next_cursor: null }; break;
      case "conversation_framework_design_view": {
        const unchanged = payload.known_file_id === activeFile.file_id && payload.known_revision === activeFile.revision;
        data = { entry: entry(), file: unchanged ? null : activeFile, unchanged };
        break;
      }
      case "conversation_framework_design_select": {
        activeFile = files.find((file) => file.file_id === payload.file_id)!;
        data = { entry: entry(), file: activeFile, unchanged: false };
        break;
      }
      case "conversation_framework_design_sessions_list": data = { sessions: [first, sibling] }; break;
      case "conversation_framework_design_session": data = conversation === first.session.conversation_id ? first : sibling; break;
      case "conversation_framework_design_sessions_create": {
        creations.push(payload.mutation_id);
        if (creations.length === 1) throw "fixture.result_unknown";
        data = { session: created };
        break;
      }
      case "conversation_framework_session_history_read": data = fixtureHistoryPage(payload, conversation === first.session.conversation_id
        ? history("Original conversation history") : conversation === sibling.session.conversation_id ? history("Sibling conversation history") : []); break;
      case "desktop_private_composer": {
        const action = payload.action as Readonly<{ kind: "read" | "replace"; record: string | null }>;
        const previous = drafts.get(conversation);
        if (conversation === sibling.session.conversation_id) assert.equal(payload.owner_epoch, sibling.owner_epoch);
        if (action.kind === "read") data = { login, ...(previous ?? { revision: null, record: null }) };
        else {
          const next = { revision: id(++draftRevision), record: action.record };
          drafts.set(conversation, next);
          data = { revision: next.revision };
        }
        break;
      }
      case "llm_interactive_model_options": data = { default_model_option_ref: "main", settings_revision: 1, catalog_revision: 1, options: models }; break;
      case "conversation_framework_presentation_read": data = { projection_id: payload.projection_id, intent: null }; break;
      default: throw "fixture.unsupported_command";
    }
    return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
  } };

  function Course() {
    const host = useDesignFiles(interactiveDesignRuntime, true);
    if (host.current === null) return null;
    const { entry, file } = host.current;
    return <><p data-shared-file>{file?.title}</p><button type="button" onClick={() => void host.open(entry, files[1]!.file_id)}>Select shared file</button>
      <DesignChat session={entry.session} directory={host.chat} workspaceId={workspaceId} active={!host.error}
        onChange={host.refresh} /></>;
  }

  const composer = () => doc.querySelector<HTMLTextAreaElement>(".conversation-module__composer-input textarea");
  const button = (name: string) => [...doc.querySelectorAll<HTMLButtonElement>("button")].find((element) =>
    (element.getAttribute("aria-label") ?? element.getAttribute("title") ?? element.textContent?.trim()) === name);
  const until = async (condition: () => boolean) => {
    const deadline = Date.now() + 2_000;
    while (!condition() && Date.now() < deadline) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 15)); });
    assert.ok(condition());
  };
  const click = async (name: string) => {
    const item = button(name);
    assert.ok(item && !item.disabled, name);
    await act(async () => item.click());
  };
  const enter = async (field: HTMLTextAreaElement | HTMLInputElement, value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), "value")?.set?.call(field, value);
    field.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });

  try {
    await act(async () => root.render(<InteractiveConversationProvider active={false} workspaceId={workspaceId} presentationOwnerId={person}
      scheduleRuntime={undefined}><Course /></InteractiveConversationProvider>));
    await until(() => composer()?.readOnly === false);
    await enter(composer()!, "Original unsent draft");
    await click("返回对话列表");
    await until(() => button(sibling.title)?.disabled === false);
    assert.equal(composer(), null, "returning to the directory detaches the transcript");
    await click(sibling.title);
    await until(() => composer()?.readOnly === false);
    assert.equal(composer()?.value, "");
    assert.match(doc.body.textContent ?? "", /Sibling conversation history/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /Original conversation history/u);
    await enter(composer()!, "Sibling unsent draft");

    await click("Select shared file");
    await until(() => doc.querySelector("[data-shared-file]")?.textContent === files[1]!.title);
    assert.equal(composer()?.value, "Sibling unsent draft", "selecting a file never resets the selected conversation");
    await click("返回对话列表");
    await until(() => button(first.title)?.disabled === false);
    await click(first.title);
    await until(() => composer()?.readOnly === false);
    assert.equal(composer()?.value, "Original unsent draft");
    assert.equal(doc.querySelector("[data-shared-file]")?.textContent, files[1]!.title);

    await click("返回对话列表");
    await until(() => button("新建对话")?.disabled === false);
    await click("新建对话");
    await enter(doc.querySelector<HTMLInputElement>(".design-chat__directory input")!, created.title);
    await click("创建");
    await until(() => button("核对原请求")?.disabled === false);
    assert.equal(creations.length, 1, "unknown creation should not be retried automatically");
    await click("核对原请求");
    await until(() => composer()?.readOnly === false);
    assert.equal(composer()?.value, "");
    assert.equal(creations.length, 2);
    assert.equal(creations[0], creations[1], "explicit recovery must reuse the original creation ID");
    assert.equal(doc.querySelector("[data-shared-file]")?.textContent, files[1]!.title);
    assert.ok(calls.filter(({ name }) => /_design_(?:view|select|sessions_list|sessions_create)$/u.test(name))
      .every(({ payload }) => payload.conversation_id === first.session.conversation_id && payload.owner_epoch === first.owner_epoch));
    assert.equal(calls.some(({ name }) => name === "llm_interactive_turn_interrupt"), false);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key);
    }
  }
});
