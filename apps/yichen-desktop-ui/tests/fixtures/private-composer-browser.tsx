import { createRoot } from "react-dom/client";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../../src/modules/conversation/interactive-workbench.js";
import type { InteractiveSession } from "../../src/platform/interactive-conversation-runtime.js";
import { fixtureHistoryPage, type FixtureHistoryFrame } from "./session-history-fixture.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";

const id = (value: number) => value.toString(16).padStart(32, "0");
const workspace = "fixture-workspace";
const person = "1".repeat(64);
const login = "2".repeat(64);
const project = id(1);
const source = id(2);
const other = id(3);
const model = "fixture:model";
const summary = "**Synthetic summary**\n\n" + "\u4e2d\u6587\u{1f4ac}\n\nFinal paragraph.";
const rows = new Map<string, { revision: string; record: string | null }>();
const sessions = [source, other].map((conversation, index): InteractiveSession => ({
  project_id: project, logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
  session: { authority: "workbench", source_workspace_id: workspace, conversation_id: conversation }, target: { kind: "workbench" },
  title: index === 0 ? "Source chat" : "Other chat", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true },
}));
const frames: FixtureHistoryFrame[] = [];
const append = (kind: string, payload: object) => frames.push({ version: 1, sequence: frames.length + 1, event_id: id(30 + frames.length), kind, payload });
const prior = { turn_id: id(10), turn_epoch: id(11) };
append("item.completed", { ...prior, item_id: id(12), item_type: "assistant_message", channel: "final_answer", text: summary, part_index: 0, complete: true });
append("turn.state", { ...prior, state: "completed", final_item_id: id(12) });

let clipboardText = "";
Object.defineProperty(navigator, "clipboard", {
  configurable: true, value: { async writeText(text: string) { clipboardText = text; } },
});
let fault: "busy" | "lost" | "hold" | "denied" | null = null;
let release: (() => void) | null = null;
let exposeReceipt: (() => void) | null = null;
let revision = 0, privateReads = 0, replaceAttempts = 0, sendAttempts = 0;
let requestConfirmedBeforeSend = false;
let loseSendReply = false;
let busyReturned = false;
const sourceRecord = () => JSON.parse(rows.get(source)?.record ?? "null");
const probe = {
  get copiedExactly() { return clipboardText === summary; },
  get clipboardText() { return clipboardText; },
  get metrics() { return { privateReads, replaceAttempts, sendAttempts, requestConfirmedBeforeSend, held: release !== null, busyReturned }; },
  exactDraft(text: string) { return sourceRecord()?.text === text && sourceRecord()?.pending === null; },
  get diskCleared() { return rows.get(source)?.record === null; },
  failNextSave(mode: NonNullable<typeof fault>) { fault = mode; busyReturned = false; },
  releaseSave() { release?.(); release = null; },
  loseNextSend() { loseSendReply = true; },
  revealReceipt() { exposeReceipt?.(); exposeReceipt = null; },
};

type Request = Readonly<{ protocol_version: unknown; command_id: string; command: string; trace: unknown; payload: Record<string, unknown> }>;
const host = window as unknown as { __TAURI_INTERNALS__: unknown; privateProbe: typeof probe };
host.privateProbe = probe;
host.__TAURI_INTERNALS__ = { invoke: async (name: string, { request }: { request: Request }) => {
  const input = request.payload;
  const scope = String(input.conversation_id ?? input.conversation);
  let data: unknown;
  if (name === "desktop_private_composer") {
    if (request.command !== "desktop.private_composer" || input.person !== person || input.workspace !== workspace || input.project !== project ||
      input.owner_epoch !== 1 || (scope !== source && scope !== other)) throw "desktop.private_composer_denied";
    const action = input.action as { kind: "read" } | { kind: "replace"; login: string; expected: string | null; record: string | null };
    if (action.kind === "read") {
      privateReads++;
      data = { login, ...(rows.get(scope) ?? { revision: null, record: null }) };
    } else {
      replaceAttempts++;
      const currentFault = fault;
      fault = null;
      if (currentFault === "busy") { busyReturned = true; throw "identity.commit_admission_busy"; }
      if (currentFault === "denied" || action.login !== login) throw "desktop.private_composer_denied";
      if (currentFault === "hold") await new Promise<void>((done) => { release = done; });
      if (action.expected !== (rows.get(scope)?.revision ?? null)) throw "desktop.private_composer_conflict";
      if (action.record !== null && new TextEncoder().encode(action.record).byteLength > 256 * 1024) throw "desktop.private_composer_invalid";
      const next = { revision: id(++revision), record: action.record };
      rows.set(scope, next);
      if (currentFault === "lost") throw "ipc.transport_closed";
      data = { revision: next.revision };
    }
  } else if (name === "conversation_framework_session_list") data = { sessions, next_cursor: null };
  else if (name === "conversation_framework_project_list") data = { projects: [{ project_id: project, title: "Fixture project",
    parent_project_id: null, revision: 1, has_directory: false, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { create_session: true, create_project: true, rename: true, delete: true } }], next_cursor: null };
  else if (name === "conversation_framework_session_sidebar") data = { workspace_id: workspace, catalog_generation: 1,
    activity: [], projects: [], pinned: input.known_catalog_generation === 1 ? null : [] };
  else if (name === "conversation_framework_agent_view") data = {
    self: { agent_uid: id(7), role: "general", state: "idle", turn_id: null }, manager_uid: null, children: [], active_peers: [], remaining: 0, next_cursor: null };
  else if (name === "llm_interactive_model_options") data = { default_model_option_ref: model, settings_revision: 1, catalog_revision: 1,
    options: [{ model_option_ref: model, display_name: "Synthetic model", operations: ["chat"], capabilities: [], enabled: true, selectable: true, health: "healthy" }] };
  else if (name === "conversation_framework_session_history_read") {
    data = fixtureHistoryPage(input, scope === source ? frames : [], { knownMissing: exposeReceipt === null });
  } else if (name === "llm_interactive_turn_start") {
    sendAttempts++;
    const pending = sourceRecord()?.pending;
    requestConfirmedBeforeSend = scope === source && input.project_id === project && pending?.state === "unknown" &&
      pending?.command.request.request_id === input.request_id && pending?.command.request.text === input.text;
    if (!requestConfirmedBeforeSend) throw "validation.request_rejected";
    const follow = { turn_id: id(70), turn_epoch: id(71) };
    const receipt = { ...follow, action: "start", disposition: "accepted", request_id: input.request_id,
      request_sha256: "c".repeat(64), text: input.text, model_option_ref: model, attachment_ids: [] };
    exposeReceipt = () => {
      append("turn.command", receipt);
      append("turn.state", { ...follow, state: "completed" });
    };
    if (loseSendReply) { loseSendReply = false; throw "ipc.transport_closed"; }
    probe.revealReceipt();
    data = receipt;
  } else throw "fixture.unsupported_command";
  return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
} };

createRoot(document.getElementById("root")!).render(<main className="ui-next" style={{ position: "relative", height: "100dvh",
  ["--next-top" as string]: "36px", ["--next-rail" as string]: "0px", ["--next-sidebar" as string]: "0px" }}>
  <InteractiveConversationProvider active workspaceId={workspace} presentationOwnerId={person} scheduleRuntime={undefined}>
    <header style={{ height: 36 }}><details><summary>Switch chat</summary><div style={{ position: "fixed", zIndex: 30, top: 36,
      left: 0, width: 220, maxHeight: "70dvh", overflow: "auto", background: "var(--color-surface-content)" }}>
      <InteractiveWorkbenchSidebar /></div></details></header>
    <InteractiveWorkbenchPage localAvailable presentationOwnerId={person} />
  </InteractiveConversationProvider>
</main>);
