import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  type AiConversationMessage,
  initialAiFloatingState,
  aiFloatingReducer,
} from "../src/ai/ai-floating-state.js";
import { AiConversationSurface } from "../src/ui/ai-floating-layer.js";

const activityContext = {
  projection: {
    schema_version: 1 as const,
    surface: {
      kind: "full_page" as const,
      surface_id: "subpage:settings",
      title: "易辰设置",
    },
    workspace: null,
    component: null,
    selection: null,
    available_capabilities: [],
    fields: [],
  },
  authorized_objects: [],
};

const noopProps = {
  activityContext,
  dispatch: () => {},
  onSend: async () => {},
  onVoiceCaptured: async () => {},
  onRespondInteraction: async () => {},
  onLoadOlderMessages: async () => {},
  onRefreshAppearance: () => {},
  onCancel: async () => {},
  onPickAttachments: async () => {},
  onDropPaths: async () => {},
  onRemoveAttachment: async () => {},
  onSaveAttachment: async () => {},
};

test("the trusted loop-stalled failure is shown as stopped without progress, not a timeout", () => {
  let state = aiFloatingReducer(initialAiFloatingState, { type: "ai.request_started", requestId: "stalled", sessionId: "session", text: "继续处理", attachments: [] });
  state = aiFloatingReducer(state, { type: "ai.conversation_update", update: { request_id: "stalled", sidecar_sequence: 1,
    kind: "failed", text: null, code: "beichen.agent_tool_loop_stalled", attachment: null, progress: null } });
  const html = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />);
  assert.match(html, /重复活动无进展，已停止/u);
  assert.doesNotMatch(html, /等待北辰回复超时|错误码：beichen\.agent_tool_loop_stalled/u);
  assert.equal(state.activeRequestId, null);
  assert.deepEqual(state.pendingRequestIds, []);
});

test("thinking progress is live only until an actual terminal update, not based on message text", () => {
  for (const [kind, label] of [
    ["failed", "思考失败"], ["cancelled", "已取消"], ["completed", "思考已结束"],
  ] as const) {
    const requestId = `fixture-${kind}`, sessionId = "session";
    let state = aiFloatingReducer(initialAiFloatingState, { type: "ai.request_started", requestId, sessionId,
      text: "提到了一个错误，但不是运行失败", attachments: [] });
    const event = { request_id: requestId, text: null, code: null, attachment: null };
    state = aiFloatingReducer(state, { type: "ai.conversation_update", update: { ...event, sidecar_sequence: 1,
      kind: "started", progress: null } });
    state = aiFloatingReducer(state, { type: "ai.conversation_update", update: { ...event, sidecar_sequence: 2,
      kind: "status", progress: { item_id: "thinking", kind: "thinking", state: "running", label: "正在思考", detail: null } } });
    assert.match(renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />), /data-state="running"[^>]*>[\s\S]*正在思考/u);
    state = aiFloatingReducer(state, { type: "ai.conversation_update", update: { ...event, sidecar_sequence: 3,
      kind, progress: null, code: kind === "failed" ? "beichen.agent_model_budget_exceeded" : null } });
    const html = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />);
    assert.ok(html.includes(`data-state="${kind}" data-progress-id="thinking"`));
    assert.ok(html.includes(label));
    assert.doesNotMatch(html, /正在思考/u);
    assert.equal(state.activeRequestId, null);
  }
});

test("a live question renders once as assistant speech and survives removal of its answered controls", () => {
  let state = aiFloatingReducer(initialAiFloatingState, { type: "ai.request_started", requestId: "ask", sessionId: "session", text: "开始", attachments: [] });
  state = aiFloatingReducer(state, { type: "ai.conversation_update", update: { request_id: "ask", sidecar_sequence: 1, kind: "interaction", text: null, code: null, attachment: null, progress: null,
    interaction: { run_id: "run", interaction_id: "ask-1", kind: "confirmation", prompt: "仅修改指定文件？", subject: "目标审批", metadata: {} } } });
  const waiting = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />);
  assert.doesNotMatch(waiting, /ai-conversation-running/u);
  assert.equal(waiting.split("仅修改指定文件？").length - 1, 1);
  assert.match(waiting, /data-role="assistant"[\s\S]*?目标审批[\s\S]*?仅修改指定文件？/);
  assert.match(waiting, /确认执行/);
  state = aiFloatingReducer(state, { type: "ai.request_started", requestId: "answer", sessionId: "session", text: "确认执行", attachments: [], interactionId: "ask-1" });
  state = aiFloatingReducer(state, { type: "ai.conversation_update", update: { request_id: "answer", sidecar_sequence: 2, kind: "started", text: null, code: null, attachment: null, progress: null } });
  const answered = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />);
  assert.equal(answered.split("仅修改指定文件？").length - 1, 1);
  assert.doesNotMatch(answered, /class="ai-interaction-request"/);
  assert.match(answered, /data-message-id="answer:user"[\s\S]*?确认执行/);
});

test("Beichen shows that the request is still running after a tool finishes", () => {
  const requestId = "tool-follow-up";
  let state = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started", requestId, sessionId: "session", text: "检查记录", attachments: [],
  });
  const event = { request_id: requestId, text: null, code: null, attachment: null };
  state = aiFloatingReducer(state, { type: "ai.conversation_update", update: {
    ...event, sidecar_sequence: 1, kind: "started", progress: null,
  } });
  state = aiFloatingReducer(state, { type: "ai.conversation_update", update: {
    ...event, sidecar_sequence: 2, kind: "status", progress: {
      item_id: "tool", kind: "tool_result", state: "completed", label: "工具已完成", detail: null,
    },
  } });
  const running = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />);
  assert.match(running, /工具已完成[\s\S]*ai-conversation-running" role="status">正在处理中<svg/u);
  state = aiFloatingReducer(state, { type: "ai.conversation_update", update: {
    ...event, sidecar_sequence: 3, kind: "completed", progress: null,
  } });
  const completed = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} />);
  assert.match(completed, /工具已完成/u);
  assert.doesNotMatch(completed, /ai-conversation-running/u);
});

test("durable system history is labeled as the system, not assistant speech", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        assistantAvatar: "avatar-not-for-system.png",
        messages: [{
          id: "boundary:system", requestId: "boundary", role: "system",
          attachments: [], blocks: [{ kind: "text", text: "Real task boundary facts" }],
        }],
      }}
    />,
  );
  assert.match(html, /data-role="system"[\s\S]*?<strong>系统<\/strong>/u);
  assert.ok(html.includes("Real task boundary facts"));
  assert.doesNotMatch(html, /class="ai-message-avatar"/u);
});

test("assistant bubbles omit leading blank lines, render code, and keep the original transcript", () => {
  for (const prefix of ["\n\n", " \t\r\n\t\r\n"]) {
    const body =
      "  Checking the next record.\n\n    indented body\n```\n  code\n```\n";
    const message: AiConversationMessage = {
      id: "check:assistant",
      requestId: "check",
      role: "assistant",
      attachments: [],
      blocks: [
        {
          kind: "progress",
          progress: {
            id: "tool-1",
            kind: "tool_result",
            state: "completed",
            label: "read_records",
            detail: null,
          },
        },
        { kind: "text", text: prefix + body },
        {
          kind: "progress",
          progress: {
            id: "tool-2",
            kind: "tool_result",
            state: "completed",
            label: "read_more",
            detail: null,
          },
        },
        { kind: "text", text: prefix + " \t" },
      ],
    };
    const original = JSON.stringify(message);
    const html = renderToStaticMarkup(
      <AiConversationSurface
        {...noopProps}
        state={{
          ...initialAiFloatingState,
          conversationView: "conversation",
          messages: [message],
        }}
      />,
    );
    assert.match(html, /<p> *Checking the next record\.<\/p>/u);
    assert.match(html, /<code>indented body<\/code>/u);
    assert.match(html, /<code> {2}code<\/code>/u);
    assert.equal((html.match(/class="conversation-markdown"/gu) ?? []).length, 1);
    assert.doesNotMatch(html, /<p>[ \t\r\n]*<\/p>/u);
    assert.doesNotMatch(html, /<p>[ \t]*\r?\n/u);
    assert.equal(JSON.stringify(message), original);
  }
});

test("user bubbles preserve intentional leading whitespace", () => {
  const text = "\n\n    user code\n\nnext paragraph\n";
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        messages: [
          {
            id: "input:user",
            requestId: "input",
            role: "user",
            attachments: [],
            blocks: [{ kind: "text", text }],
          },
        ],
      }}
    />,
  );
  assert.ok(html.includes(`<p>${text}</p>`));
});

test("AI composer renders staged attachments without sending them", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        pendingAttachments: [
          {
            attachmentId: "attachment-01",
            transferId: "transfer-01",
            displayName: "design.png",
            mediaKind: "image",
            mimeType: "image/png",
            sizeBytes: 2048,
            temporary: true,
            capabilities: ["save_as", "favorite", "preview"],
          },
        ],
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /aria-label="待发送附件"/);
  assert.match(html, /design\.png/);
  assert.match(html, /可补充说明，或直接发送附件/);
  assert.match(html, /aria-label="发送消息"/);
});

test("an older Run leaves the next draft's add, remove and send controls enabled", () => {
  const state = aiFloatingReducer({
    ...initialAiFloatingState,
    open: true,
    activeSessionId: "session",
    activeRequestId: "older",
    conversationView: "conversation",
  }, {
    type: "ai.attachments_staged",
    attachments: [{
      attachmentId: "next", transferId: "next-receipt", displayName: "clipboard.png",
      mediaKind: "image", mimeType: "image/png", sizeBytes: 128, temporary: true, capabilities: [],
    }],
  });
  for (const draftAttachmentsLocked of [false, true]) {
    const html = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={state} draftAttachmentsLocked={draftAttachmentsLocked} />);
    for (const control of ["添加附件", "移除 clipboard.png", "发送消息"]) {
      const button = html.match(new RegExp(`<button[^>]*aria-label="${control}"[^>]*>`, "u"))?.[0];
      assert.ok(button, control);
      assert.equal(button.includes(' disabled=""'), draftAttachmentsLocked, control);
    }
    assert.match(html, /aria-label="停止生成"/u);
  }
});

test("an older request's waiting approval remains visible without locking the newer composer", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        activeRequestId: "next",
        draft: "new input",
        requestInteractions: [
          {
            requestId: "old",
            responseRequestId: null,
            interaction: {
              runId: "old-run",
              interactionId: "old-confirm",
              kind: "confirmation",
              prompt: "Old confirmation only.",
              subject: null,
              expectedFormat: null,
              expiresAtUnixMs: null,
              metadata: {},
            },
          },
        ],
        messages: [
          {
            id: "old:assistant",
            requestId: "old",
            role: "assistant",
            blocks: [],
            attachments: [],
          },
        ],
      }}
    />,
  );
  assert.match(html, /Old confirmation only/);
  assert.doesNotMatch(html, /title="确认执行"/);
  assert.doesNotMatch(html, /aria-label="对话输入"[^>]*disabled/);
  assert.doesNotMatch(html, /aria-label="发送消息"[^>]*disabled/);
});

test("submission cards do not claim the delegated task is complete", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        messages: [
          {
            id: "task:assistant",
            requestId: "task",
            role: "assistant",
            attachments: [],
            blocks: ["running", "completed", "failed"].map((state) => ({
              kind: "subagent" as const,
              subagent: {
                id: state,
                toolName: "yichen_invoke_tool",
                task: "Compute 1 + 2.",
                state: state as "running" | "completed" | "failed",
              },
            })),
          },
        ],
      }}
    />,
  );
  assert.match(html, /正在提交子智能体/);
  assert.match(html, /子智能体已提交/);
  assert.match(html, /子智能体提交失败/);
  assert.doesNotMatch(html, /子智能体已完成|子智能体执行失败/);
});

test("AI composer keeps text sending available while one request is active", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        activeRequestId: "request-active",
        draft: "queue this",
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /aria-label="停止生成"/);
  assert.match(html, /aria-label="发送消息"/);
  assert.doesNotMatch(html, /aria-label="对话输入"[^>]*disabled/);
  assert.doesNotMatch(html, /aria-label="按住说话"[^>]*disabled/);
});

test("speech preparation remains cancellable before a Run starts", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        pendingRequestIds: ["preparing-voice"],
        activeRequestId: null,
      }}
      {...noopProps}
    />,
  );
  assert.match(html, /aria-label="停止生成"/);
  assert.doesNotMatch(html, /aria-label="对话输入"[^>]*disabled/);
});

test("a handed-off response keeps its public text and displays continuation separately", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        activeSessionId: "session-handoff",
        activeRequestId: "next",
        messages: [
          {
            id: "old:assistant",
            requestId: "old",
            role: "assistant",
            attachments: [],
            blocks: [
              { kind: "text", text: "第一项已核对。" },
              {
                kind: "progress",
                progress: {
                  id: "old:handoff",
                  kind: "status",
                  state: "completed",
                  label: "已接续",
                  detail: null,
                },
              },
            ],
          },
        ],
      }}
      {...noopProps}
    />,
  );
  assert.match(html, /<p>第一项已核对。<\/p>/);
  assert.match(html, /data-progress-id="old:handoff".*已接续/s);
  assert.doesNotMatch(html, /任务已完成/);
});

test("typed confirmation exposes explicit accept reject and cancel controls", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        activeSessionId: "session-confirm",
        pendingInteraction: {
          runId: "run-confirm",
          interactionId: "wait-confirm",
          kind: "confirmation",
          prompt: "允许写入文件吗？",
          subject: "write_file",
          expectedFormat: null,
          expiresAtUnixMs: Date.now() + 60_000,
          metadata: {},
        },
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /aria-label="等待确认"/);
  assert.match(html, /允许写入文件吗/);
  assert.match(html, /title="确认执行"/);
  assert.match(html, /title="拒绝本次操作"/);
  assert.match(html, /title="取消当前任务"/);
  assert.match(html, /aria-label="对话输入"[^>]*disabled/);
});

test("Beichen keeps the exact host command preview next to the confirmation controls", () => {
  const html = renderToStaticMarkup(<AiConversationSurface {...noopProps} state={{
    ...initialAiFloatingState, open: true, conversationView: "conversation", activeSessionId: "session-host",
    pendingInteraction: { runId: "run-host", interactionId: "wait-host", kind: "confirmation",
      subject: "非沙盒 Windows 命令：git_status", prompt: "工作目录：I:\\工程  甲\n参数：[git, status]",
      expectedFormat: null, expiresAtUnixMs: Date.now() + 60_000, metadata: {} },
  }} />);
  assert.match(html, /data-host-command="true"/u);
  assert.ok(html.includes('class="ai-interaction-prompt">工作目录：I:\\工程  甲\n参数：[git, status]'));
  assert.match(html, /title="确认执行"/u);
});

test("expired typed input is visible but no longer actionable", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        activeSessionId: "session-expired",
        draft: "late response",
        pendingInteraction: {
          runId: "run-expired",
          interactionId: "wait-expired",
          kind: "input",
          prompt: "请补充信息",
          subject: null,
          expectedFormat: null,
          expiresAtUnixMs: Date.now() - 1_000,
          metadata: {},
        },
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /当前交互已过期，等待任务状态刷新/);
  assert.match(html, /title="取消当前任务"[^>]*disabled/);
  assert.match(html, /aria-label="对话输入"[^>]*disabled/);
  assert.match(html, /aria-label="发送消息"[^>]*disabled/);
});

test("embedded AI conversation surface reuses chat content without floating chrome", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: false,
        conversationView: "conversation",
        activeSessionId: "session-preview",
        messages: [
          {
            id: "request-preview:assistant",
            requestId: "request-preview",
            role: "assistant",
            blocks: [{ kind: "text", text: "图片已生成" }],
            attachments: [
              {
                attachmentId: "attachment-preview",
                transferId: "transfer-preview",
                displayName: "answer.png",
                mediaKind: "image",
                mimeType: "image/png",
                sizeBytes: 128,
                temporary: true,
                capabilities: ["save_as", "favorite", "preview"],
              },
            ],
          },
        ],
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /class="ai-conversation-surface-host"/);
  assert.match(html, /data-presentation="embedded"/);
  assert.match(html, /answer\.png/);
  assert.match(html, /class="conversation-content-file-image"[^>]*aria-label="查看answer\.png"/);
  assert.doesNotMatch(html, /移动北辰对话框/);
  assert.doesNotMatch(html, /关闭北辰对话框/);
});

test("inactive embedded AI conversation surface unmounts its active content tree", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      active={false}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        messages: [
          {
            id: "hidden-message",
            requestId: "hidden-request",
            role: "assistant",
            blocks: [{ kind: "text", text: "hidden surface content" }],
            attachments: [],
          },
        ],
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /data-open="false"/);
  assert.doesNotMatch(html, /hidden surface content/);
  assert.doesNotMatch(html, /<aside/);
});

test("assistant attachment cards show size, with save-as and MIME details in the dialog", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        activeSessionId: "session-01",
        messages: [
          {
            id: "request-01:assistant",
            requestId: "request-01",
            role: "assistant",
            blocks: [],
            attachments: [
              {
                attachmentId: "attachment-01",
                transferId: "transfer-01",
                displayName: "report.pdf",
                mediaKind: "file",
                mimeType: "application/pdf",
                sizeBytes: 4096,
                temporary: true,
                capabilities: ["save_as"],
              },
            ],
          },
        ],
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /report\.pdf/);
  assert.match(html, /aria-label="查看report.pdf"/);
  assert.match(html, /PDF · 4\.0 KB/);
  assert.doesNotMatch(html, /title="另存为"|application\/pdf/);
});

test("single process entries render their actual status immediately without a processing box", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      state={{
        ...initialAiFloatingState,
        open: true,
        conversationView: "conversation",
        activeSessionId: "session-01",
        messagesCursor: 31,
        messages: [
          {
            id: "message-31",
            requestId: "request-31",
            role: "assistant",
            blocks: [
              { kind: "text", text: "已加载的回复" },
              {
                kind: "progress",
                progress: {
                  id: "tool-01",
                  kind: "tool_call",
                  state: "running",
                  label: "正在调用工具：read_file",
                  detail: "read_file",
                },
              },
            ],
            attachments: [],
          },
        ],
        progressItems: [],
      }}
      {...noopProps}
    />,
  );

  assert.match(html, /加载更早的 30 条/);
  assert.match(html, /<div class="ai-progress-block">/);
  assert.doesNotMatch(html, /ai-progress-disclosure/);
  assert.match(html, /正在调用工具：read_file/);
  assert.doesNotMatch(html, /处理过程|北辰中枢正在处理/);
  assert.ok(html.includes(`<strong>${initialAiFloatingState.assistantName}</strong>`));
  assert.match(html, /aria-label="传递当前视图" aria-pressed="false"/);
  assert.doesNotMatch(html, /checked=""/);
  assert.doesNotMatch(html, /返回对话列表|加载更多对话|直接输入可开始新对话/);
});

test("process-only fragments are progress, not assistant replies, in both Beichen views", () => {
  function step(requestId: string, id: string): AiConversationMessage {
    return { id, requestId, role: "assistant", attachments: [], blocks: [
      { kind: "text", text: "\n" },
      { kind: "progress", progress: { id, kind: "tool_result", state: "completed", label: id, detail: null } },
    ] };
  }
  const messages: AiConversationMessage[] = [
    step("old", "step-one"), step("old", "step-two"), step("old", "step-three"),
    { id: "pause", requestId: "new", role: "user", blocks: [{ kind: "text", text: "暂停就行" }], attachments: [] },
    step("old", "old-after-input"), step("new", "new-start"),
    { id: "ack", requestId: "new", role: "assistant", blocks: [{ kind: "text", text: "已暂停" }], attachments: [] },
    step("new", "after-ack"),
  ];
  const state = { ...initialAiFloatingState, messages };
  for (const surface of [<AiConversationSurface {...noopProps} state={state} />, <AiConversationSurface displayOnly state={state} />]) {
    const html = renderToStaticMarkup(surface);
    assert.equal((html.match(/data-role="assistant"/g) ?? []).length, 1);
    assert.equal((html.match(/data-role="process"/g) ?? []).length, 4);
    assert.equal((html.match(/<details class="ai-progress-block"/g) ?? []).length, 1);
    assert.match(html, /data-message-id="step-one"[^]*step-two[^]*step-three[^]*data-message-id="pause"/);
    assert.match(html, /data-message-id="old-after-input"[^]*data-message-id="new-start"[^]*<p>已暂停<\/p>[^]*data-message-id="after-ack"/);
    assert.equal((html.match(/role="group" aria-label="处理进度"/g) ?? []).length, 4);
  }
  assert.equal(state.messages.length, 8);
});

test("consecutive process rows group under their first entry and body boundaries split groups", () => {
  const completed = (id: string) => ({
    kind: "progress" as const,
    progress: {
      id,
      kind: "tool_result" as const,
      state: "completed" as const,
      label: id,
      detail: null,
    },
  });
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        messages: [
          {
            id: "task:assistant",
            requestId: "task",
            role: "assistant",
            attachments: [],
            blocks: [
              completed("first-row"),
              completed("second-row"),
              { kind: "text", text: "Public body" },
              completed("third-row"),
              completed("fourth-row"),
            ],
          },
        ],
      }}
    />,
  );
  assert.equal(
    (html.match(/<details class="ai-progress-block"/g) ?? []).length,
    2,
  );
  assert.equal((html.match(/ai-progress-disclosure/g) ?? []).length, 2);
  assert.match(html, /first-row<svg[^>]*ai-progress-disclosure/);
  assert.match(
    html,
    /<summary>[^]*first-row[^]*<\/summary><ol><li>[^]*second-row/,
  );
  assert.ok(html.indexOf("second-row") < html.indexOf("<p>Public body</p>"));
  assert.ok(html.indexOf("<p>Public body</p>") < html.indexOf("third-row"));
  assert.doesNotMatch(html, /处理过程|class="ai-progress-block" open/);
});

test("running process groups expose new entries while the first row stays the disclosure anchor", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        messages: [
          {
            id: "task:assistant",
            requestId: "task",
            role: "assistant",
            attachments: [],
            blocks: [
              {
                kind: "progress",
                progress: {
                  id: "done",
                  kind: "tool_result",
                  state: "completed",
                  label: "Earlier step",
                  detail: null,
                },
              },
              {
                kind: "progress",
                progress: {
                  id: "active",
                  kind: "tool_call",
                  state: "running",
                  label: "Current step",
                  detail: null,
                },
              },
            ],
          },
        ],
      }}
    />,
  );
  assert.match(html, /<details class="ai-progress-block" open="">/);
  assert.match(
    html,
    /<summary>[^]*Earlier step[^]*<\/summary><ol><li>[^]*Current step/,
  );
});

test("reply and internal tool-round reasoning render as small process text, never public body", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        cotEnabled: true,
        cotTruncated: true,
        messages: [
          {
            id: "task:assistant",
            requestId: "task",
            role: "assistant",
            attachments: [],
            blocks: [
              ...(["reply", "tool_round"] as const).map((scope) => ({
                kind: "progress" as const,
                progress: {
                  id: `reasoning:${scope}`,
                  kind: "thinking" as const,
                  state: "completed" as const,
                  label: "Reasoning",
                  detail: null,
                  reasoning: {
                    text: `${scope} debug text`,
                    invocation_id: scope,
                    scope,
                    tool_call_ids: [],
                    observed_at_unix_ms: 1,
                    truncated: false,
                  },
                },
              })),
              { kind: "text", text: "Public body" },
            ],
          },
        ],
      }}
    />,
  );
  assert.match(html, /data-reasoning-scope="reply"/);
  assert.match(html, /data-reasoning-scope="tool_round"/);
  assert.match(html, /class="ai-progress-reasoning">reply debug text/);
  assert.match(html, /class="ai-progress-reasoning">tool_round debug text/);
  assert.doesNotMatch(
    html,
    /<p>[^<]*(?:reply debug text|tool_round debug text)/,
  );
  assert.match(html, /<p>Public body<\/p>/);
  assert.match(html, /CoT 调试记录已截断/);
});

test("request-owned waiting interactions render once on the last chronological fragment", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        activeRequestId: "next",
        requestInteractions: [
          {
            requestId: "old",
            responseRequestId: null,
            interaction: {
              runId: "old-run",
              interactionId: "waiting",
              kind: "input",
              prompt: "Original request input.",
              subject: null,
              expectedFormat: null,
              expiresAtUnixMs: null,
              metadata: {},
            },
          },
        ],
        messages: ["old:assistant", "old:assistant:1"].map((id) => ({
          id,
          requestId: "old",
          role: "assistant" as const,
          attachments: [],
          blocks: [{ kind: "text" as const, text: id }],
        })),
      }}
    />,
  );
  assert.equal((html.match(/Original request input\./g) ?? []).length, 1);
  assert.ok(
    html.indexOf("Original request input.") >
      html.indexOf('data-message-id="old:assistant:1"'),
  );
  assert.equal((html.match(/data-request-id="old"/g) ?? []).length, 2);
});

test("CoT OFF does not render stale supplemental rows or paired reasoning metadata", () => {
  const html = renderToStaticMarkup(
    <AiConversationSurface
      {...noopProps}
      state={{
        ...initialAiFloatingState,
        conversationView: "conversation",
        cotEnabled: false,
        messages: [
          {
            id: "task:assistant",
            requestId: "task",
            role: "assistant",
            attachments: [],
            blocks: [
              {
                kind: "progress",
                progress: {
                  id: "reasoning:stale",
                  kind: "thinking",
                  state: "completed",
                  label: "Hidden reasoning",
                  detail: null,
                  reasoning: {
                    text: "Stale debug text",
                    invocation_id: "stale",
                    scope: "reply",
                    tool_call_ids: [],
                    observed_at_unix_ms: 1,
                    truncated: false,
                  },
                },
              },
              {
                kind: "progress",
                progress: {
                  id: "tool",
                  kind: "tool_result",
                  state: "completed",
                  label: "Normal tool row",
                  detail: "read_file",
                  reasoning: {
                    text: "Paired debug text",
                    invocation_id: "paired",
                    scope: "tool_round",
                    tool_call_ids: ["tool"],
                    observed_at_unix_ms: 1,
                    truncated: false,
                  },
                },
              },
              { kind: "text", text: "Public body" },
            ],
          },
        ],
      }}
    />,
  );
  assert.doesNotMatch(
    html,
    /Stale debug text|Paired debug text|Hidden reasoning/,
  );
  assert.match(html, /Normal tool row/);
  assert.match(html, /<p>Public body<\/p>/);
});
