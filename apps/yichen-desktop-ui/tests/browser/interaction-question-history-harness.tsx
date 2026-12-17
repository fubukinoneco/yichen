import { useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/design/tokens.css";
import "../../src/styles.css";
import type { BeichenConversationUpdate } from "../../../../.tmp/yichen-contracts/index.js";
import { aiFloatingReducer, initialAiFloatingState, type AiFloatingState, type AiFloatingAction, type AiConversationInteractionTarget } from "../../src/ai/ai-floating-state.js";
import { interactionQuestionText } from "../../src/ai/conversation-interaction-text.js";
import { AiConversationSurface } from "../../src/ui/ai-floating-layer.js";
import { RemoteBeichenConversation } from "../../src/modules/conversation/remote-beichen-conversation.js";
import { FrameworkRunControls } from "../../src/modules/conversation/framework-run-controls.js";
import type { FrameworkMessage, FrameworkRun } from "../../src/platform/framework-conversation-runtime.js";
import type { WorkspaceCapabilityRuntimePort } from "../../src/platform/remote-capability-runtime.js";
import { frameworkRun } from "../fixtures/framework-run.js";

const parameters = new URLSearchParams(location.search);
const confirmation = parameters.get("kind") === "confirmation";
const surface = parameters.get("surface") ?? "native";
const scenario = parameters.get("case") ?? "";
const key = `question-fixture:${surface}:${confirmation}:${parameters.get("legacy") ?? ""}:${scenario}`;
const trace: unknown[] = [];
const question = { prompt: "请指定本次处理的目标文件", subject: confirmation ? "目标文件审批" : null };
const questionText = interactionQuestionText(question);
const event = (kind: BeichenConversationUpdate["kind"], fields: Partial<BeichenConversationUpdate> = {}): BeichenConversationUpdate => ({ request_id: "ask", sidecar_sequence: null,
  kind, text: null, code: null, attachment: null, progress: null, ...fields });
const questionEvent = event("interaction", { interaction: { run_id: "fixture-run", interaction_id: "fixture-ask", kind: confirmation ? "confirmation" : "input",
  prompt: question.prompt, ...(question.subject ? { subject: question.subject } : { options: ["保留原格式", "改用 Markdown", "仅输出清单"] }), metadata: {} } });
const context = { projection: { schema_version: 1 as const, surface: { kind: "full_page" as const, surface_id: "question-fixture", title: "对话" },
  workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] };
const initialRequest = { type: "ai.request_started" as const, requestId: "ask", sessionId: "session", text: "请检查这个任务", attachments: [] };

function nativeInitial(): AiFloatingState {
  const stored = sessionStorage.getItem(key);
  if (stored) return aiFloatingReducer({ ...initialAiFloatingState, activeSessionId: "session", conversationView: "conversation" }, {
    type: "ai.history_messages_loaded", sessionId: "session", messages: JSON.parse(stored), nextCursor: null, prepend: false,
  });
  return aiFloatingReducer(aiFloatingReducer(initialAiFloatingState, initialRequest), { type: "ai.conversation_update", update: questionEvent });
}

function NativeQuestion() {
  const [state, setState] = useState(nativeInitial);
  const dispatch = (action: AiFloatingAction) => setState(current => aiFloatingReducer(current, action));
  const respond = async (text: string, target: AiConversationInteractionTarget | undefined, preserveComposer: boolean,
    decision?: string, feedback?: string) => {
    if (!state.pendingInteraction || state.interactionResponseRequestId) throw new Error("Synthetic answer is no longer pending");
    if (target?.runId !== state.pendingInteraction.runId || target?.interactionId !== state.pendingInteraction.interactionId) {
      throw new Error("Synthetic answer did not include its exact request target");
    }
    trace.push({ runId: target.runId, interactionId: target.interactionId, text, ...(decision ? { decision } : {}), ...(feedback ? { feedback } : {}) });
    setState(current => {
      let next = aiFloatingReducer(current, { type: "ai.request_started", requestId: "answer", sessionId: "session", text, attachments: [],
        interactionId: target.interactionId, preserveComposer });
      if (scenario === "retry-approval" && trace.length === 1) {
        return aiFloatingReducer(next, { type: "ai.request_submit_failed", requestId: "answer", code: "beichen.request_failed", preserveComposer });
      }
      for (const value of [event("started", { request_id: "answer" }), event("delta", { request_id: "answer", text: "已按回答继续" }), event("completed", { request_id: "answer" })])
        next = aiFloatingReducer(next, { type: "ai.conversation_update", update: value });
      sessionStorage.setItem(key, JSON.stringify(next.messages));
      return next;
    });
  };
  Object.assign(window, { questionFixture: { trace, state: () => state,
    replay() { dispatch({ type: "ai.terminal_delivery_received", delivery: { delivery_id: "ask", session_id: "session", user_text: initialRequest.text,
      attachments: [], created_at_unix_ms: 100, updates: [questionEvent] } }); },
  } });
  return <AiConversationSurface state={state} activityContext={context} dispatch={dispatch}
    onSend={async (text, _, _context, _pageInfo, preserveComposer, target) => { await respond(text, target, preserveComposer === true); }}
    onRespondInteraction={async (decision, _, _pageInfo, target, feedback) => {
      const label = decision === "accepted" ? "确认执行" : decision === "rejected" ? "拒绝执行" : "取消任务";
      await respond(feedback ? `${label}：${feedback}` : label, target, true, decision, feedback);
    }}
    onVoiceCaptured={async () => { throw new Error("Voice is outside this fixture"); }} onLoadOlderMessages={async () => {}}
    onRefreshAppearance={() => {}} onCancel={async () => {}} onPickAttachments={async () => {}}
    onDropPaths={async () => {}} onRemoveAttachment={async () => {}} onSaveAttachment={async () => {}} />;
}

const pendingRun = frameworkRun({ status: confirmation ? "waiting_for_confirmation" : "waiting_for_input", delivery_status: "delivered", request_id: "request-1",
  interaction: { interaction_id: "fixture-ask", kind: confirmation ? "confirmation" : "input", ...question, expected_format: null, expires_at: null } });

function remoteStore(): { messages: FrameworkMessage[]; run: FrameworkRun } {
  const saved = sessionStorage.getItem(key);
  return saved ? JSON.parse(saved) : { run: pendingRun, messages: [
    { message_id: "request-1:user", request_id: "request-1", role: "user", text: "请检查这个任务", created_at_unix_ms: 100 },
    ...(parameters.get("legacy") ? [] : [{ message_id: "question:assistant", request_id: "request-1", role: "assistant" as const,
      text: confirmation ? `已核对附件。${questionText}` : questionText, created_at_unix_ms: 101,
      ...(confirmation ? { content: { version: 1 as const, parts: [{ kind: "text" as const, part_id: "intro", text: "已核对附件。" }, { kind: "text" as const, part_id: "question", text: questionText }] } } : {}),
      response_id: "question", response_ordinal: 0, response_segment_count: 1, response_delivery_status: "delivered" as const },
    ]),
  ] };
}
const remote = remoteStore();
const runtime: WorkspaceCapabilityRuntimePort = { async invoke(request) {
  trace.push(structuredClone(request));
  let data: unknown;
  switch (request.action) {
    case "framework.profile": data = { enabled: true, display_name: "测试北辰", avatar_data_url: null }; break;
    case "framework.content_messages_v1": data = { messages: structuredClone(remote.messages), next_cursor: null, framework_runs: [structuredClone(remote.run)] }; break;
    case "framework.respond": {
      if (!remote.run.interaction) throw new Error("Synthetic interaction already answered");
      remote.run = { ...remote.run, status: "completed", terminal: true, revision: remote.run.revision + 1, interaction: null };
      remote.messages.push({ message_id: "continued:assistant", request_id: "request-1", role: "assistant", text: "已按回答继续", created_at_unix_ms: 102 });
      sessionStorage.setItem(key, JSON.stringify(remote)); data = { accepted: true, run_id: remote.run.run_id }; break;
    }
    default: throw new Error(`Unsupported synthetic conversation operation: ${request.action}`);
  }
  return { content_id: request.content_id, action: request.action, data };
} };

function StaleProjectionControls() {
  const [failure, setFailure] = useState<string | null>(null);
  const rejectFirst = parameters.get("reject") === "1";
  Object.assign(window, { questionFixture: { trace } });
  return <section><article data-role="assistant">{questionText}</article><FrameworkRunControls run={pendingRun} questionVisible
    onRespond={async (_run, answer) => { trace.push(answer); if (rejectFirst && trace.length === 1) { setFailure("Synthetic submission rejected"); throw new Error("Rejected"); } setFailure(null); }}
    onCancel={async () => { throw new Error("Cancellation is outside this fixture"); }} />{failure ? <p role="alert">{failure}</p> : null}</section>;
}

if (surface === "remote") Object.assign(window, { questionFixture: { trace } });
createRoot(document.getElementById("root")!).render(surface === "native" ? <NativeQuestion /> : surface === "remote"
  ? <RemoteBeichenConversation runtime={runtime} workspaceId={"a".repeat(32)} active /> : <StaleProjectionControls />);
