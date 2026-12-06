import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import {
  boundWorkbenchTranscriptEvents,
  buildWorkbenchTranscriptEntries,
  createWorkbenchReadGate,
  EMPTY_WORKBENCH_TRANSCRIPT,
  loadWorkbenchTaskPage,
  loadWorkbenchTranscriptDelta,
  loadWorkbenchTranscriptHistoryPage,
  shouldPollTaskSummary,
  shouldPollWorkbenchTranscript,
  startWorkbenchPolling,
  taskStateText,
  WorkbenchAgentActivity,
  WorkbenchAgentsPanel,
  WorkbenchDelivery,
  WorkbenchTaskListContent,
  WorkbenchTaskListPager,
  WorkbenchTranscript,
} from "../src/components/terminal/workbench-agents-panel.js";
import type {
  LlmWorkbenchTaskGetResult,
  LlmWorkbenchTaskSummary,
  LlmWorkbenchTaskTranscriptResult,
  LlmWorkbenchTranscriptEvent,
} from "../src/platform/terminal-runtime.js";

test("workbench agents loads one bounded V2 task page", async () => {
  const requests: Array<{ limit?: number; cursor?: string | null }> = [];
  const page = await loadWorkbenchTaskPage("cursor:one", async (request) => {
    requests.push(request);
    return {
      schema_version: "2.0",
      operation: "llm.control.observation.task.list.result",
      tasks: [{ execution_ref: "task:two" }] as never[],
      next_cursor: null,
    };
  });

  assert.deepEqual(requests, [{ limit: 50, cursor: "cursor:one" }]);
  assert.deepEqual(
    page.tasks.map((task) => task.execution_ref),
    ["task:two"],
  );
});

test("workbench agents does not claim an empty task list before the first V2 response", () => {
  const html = renderToStaticMarkup(<WorkbenchAgentsPanel />);
  assert.match(html, /LLM 工作台智能体/u);
  assert.match(html, /当前身份 · 全部任务来源/u);
  assert.doesNotMatch(html, /正在工作|已经停止|没有任务记录/u);
});

test("workbench observation lists component, Beichen and direct tasks together", () => {
  const origins = ["component", "beichen", "workbench_user"] as const;
  const tasks: LlmWorkbenchTaskSummary[] = origins.map((origin) => ({
    execution_ref: `task:${origin}`,
    task_port_ref: `port:${origin}`,
    origin_kind: origin,
    lifecycle_state: "active",
    phase: "executing",
    terminal_disposition: null,
    display: {
      display_locale: "zh-CN",
      display_name: origin,
      display_title: "任务",
    },
    created_at_unix_ms: 1,
    updated_at_unix_ms: 2,
    finalized_at_unix_ms: null,
    artifacts: [],
    artifact_count: 0,
    artifacts_truncated: false,
    errors: [],
    error_count: 0,
    errors_truncated: false,
  }));
  const html = renderToStaticMarkup(
    <WorkbenchTaskListContent tasks={tasks} error={null} onSelect={() => {}} />,
  );
  assert.match(html, /组件/u);
  assert.match(html, /北辰中枢/u);
  assert.match(html, /工作台/u);
  assert.equal((html.match(/<li>/gu) ?? []).length, 3);
});

test("workbench observation displays canonical main and child states without mutation controls", () => {
  const html = renderToStaticMarkup(
    <WorkbenchAgentActivity
      observation={{
        execution_ref: "task:one",
        child_assignments: 2,
        child_results: 1,
        main_agent: {
          agent_ref: "agent:main",
          display_name: "天枢",
          logical_state: "waiting",
          session_state: "released",
        },
        children: [
          {
            agent_ref: "agent:child",
            display_name: "月球",
            work_disposition: "completed",
            delivery_state: "consumed",
            resource_state: "released",
            parent_review: "accepted",
            report_missing: true,
            updated_at_unix_ms: null,
          },
        ],
        children_truncated: true,
      }}
    />,
  );
  assert.match(html, /天枢/u);
  assert.match(html, /等待中/u);
  assert.match(html, /月球/u);
  assert.match(html, /已采纳/u);
  assert.match(html, /子智能体报告缺失/u);
  assert.match(html, /当前显示 1\/2 个子智能体/u);
  assert.doesNotMatch(html, /<button|<input/u);
  const missing = renderToStaticMarkup(
    <WorkbenchAgentActivity observation={null} />,
  );
  assert.match(missing, /智能体状态尚未确认/u);
  assert.doesNotMatch(missing, /没有子智能体/u);
});

test("workbench observation rejects a repeated current-page cursor", async () => {
  await assert.rejects(
    loadWorkbenchTaskPage("cursor:a", async () => ({
      schema_version: "2.0",
      operation: "llm.control.observation.task.list.result",
      tasks: [],
      next_cursor: "cursor:a",
    })),
    /重复分页游标/u,
  );
});

test("workbench task pager keeps older tasks reachable without rendering every page", () => {
  const first = renderToStaticMarkup(
    <WorkbenchTaskListPager
      busy={false}
      hasNext
      pageIndex={0}
      onLatest={() => {}}
      onNext={() => {}}
      onPrevious={() => {}}
    />,
  );
  assert.match(first, /第 1 页 · 每页最多 50 项/u);
  assert.match(first, /下一页任务/u);
  assert.doesNotMatch(first, /返回最新/u);

  const history = renderToStaticMarkup(
    <WorkbenchTaskListPager
      busy={false}
      hasNext={false}
      pageIndex={2}
      onLatest={() => {}}
      onNext={() => {}}
      onPrevious={() => {}}
    />,
  );
  assert.match(history, /第 3 页/u);
  assert.match(history, /返回最新/u);
  assert.match(history, /上一页任务/u);
});

test("workbench agents distinguishes an unavailable runtime from a confirmed empty snapshot", () => {
  const unavailable = renderToStaticMarkup(
    <WorkbenchTaskListContent
      error="读取 LLM 工作台任务失败（beichen.runtime_unavailable）"
      onSelect={() => undefined}
      tasks={null}
    />,
  );
  assert.match(unavailable, /role="alert"/u);
  assert.match(unavailable, /beichen\.runtime_unavailable/u);
  assert.doesNotMatch(unavailable, /正在工作|已经停止|没有任务记录/u);

  const empty = renderToStaticMarkup(
    <WorkbenchTaskListContent
      error={null}
      onSelect={() => undefined}
      tasks={[]}
    />,
  );
  assert.match(empty, /正在工作/u);
  assert.match(empty, /终态记录/u);
  assert.match(empty, /没有任务记录/u);
});

test("workbench agents retains a loaded snapshot when a later poll fails", () => {
  const html = renderToStaticMarkup(
    <WorkbenchTaskListContent
      error="读取 LLM 工作台任务失败（beichen.runtime_unavailable）"
      onSelect={() => undefined}
      tasks={[]}
    />,
  );
  assert.match(html, /role="alert"/u);
  assert.match(html, /正在工作/u);
  assert.match(html, /终态记录/u);
  assert.match(html, /没有任务记录/u);
});

test("workbench polling stops scheduling after cleanup", async () => {
  let callback: (() => void) | null = null;
  const cleared: number[] = [];
  const stop = startWorkbenchPolling(async () => {}, {
    setTimeout(next) {
      callback = next;
      return 7;
    },
    clearTimeout(handle) {
      cleared.push(handle);
    },
  });
  await Promise.resolve();
  assert.notEqual(callback, null);
  stop();
  assert.deepEqual(cleared, [7]);
});

test("workbench polling does not schedule another read after a stable result", async () => {
  let scheduled = false;
  startWorkbenchPolling(async () => false, {
    setTimeout() {
      scheduled = true;
      return 1;
    },
    clearTimeout() {},
  });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(scheduled, false);
});

test("workbench read gate serializes list and detail reads", async () => {
  const gate = createWorkbenchReadGate();
  const order: string[] = [];
  let releaseFirst: (() => void) | undefined;
  const first = gate.run(
    () =>
      new Promise<void>((resolve) => {
        order.push("list:start");
        releaseFirst = () => {
          order.push("list:end");
          resolve();
        };
      }),
  );
  const second = gate.run(async () => {
    order.push("detail:start");
  });
  await Promise.resolve();
  assert.deepEqual(order, ["list:start"]);
  releaseFirst?.();
  await Promise.all([first, second]);
  assert.deepEqual(order, ["list:start", "list:end", "detail:start"]);
});

test("stable terminal details stop polling and expose bounded manual transcript continuation", () => {
  const finalAccepted = taskGetResult("accepted");
  assert.equal(shouldPollTaskSummary(finalAccepted), false);
  assert.equal(shouldPollTaskSummary(taskGetResult("pending")), true);
  assert.equal(
    shouldPollWorkbenchTranscript({
      ...EMPTY_WORKBENCH_TRANSCRIPT,
      disposition: "final",
      historyState: "cleaned",
    }),
    false,
  );
  assert.equal(
    shouldPollWorkbenchTranscript({
      ...EMPTY_WORKBENCH_TRANSCRIPT,
      disposition: "final",
      historyState: "live",
      caughtUp: false,
    }),
    false,
  );
  assert.equal(
    shouldPollWorkbenchTranscript({
      ...EMPTY_WORKBENCH_TRANSCRIPT,
      disposition: "final",
      historyState: "live",
      caughtUp: true,
    }),
    false,
  );
  const incompleteFinal = renderToStaticMarkup(
    <WorkbenchTranscript
      loading={false}
      onContinue={() => {}}
      transcript={{
        ...EMPTY_WORKBENCH_TRANSCRIPT,
        disposition: "final",
        historyState: "live",
        caughtUp: false,
      }}
    />,
  );
  assert.match(incompleteFinal, /继续读取后续过程/u);
  assert.equal(
    shouldPollWorkbenchTranscript({
      ...EMPTY_WORKBENCH_TRANSCRIPT,
      disposition: "active",
      historyState: "unavailable",
    }),
    false,
  );
});

test("workbench transcript pages incrementally, orders events, and deduplicates overlap", async () => {
  const one = transcriptEvent("event:one", 1, "assistant", "开始检查");
  const two = transcriptEvent("event:two", 2, "tool", "读取文件");
  const three = transcriptEvent("event:three", 3, "assistant", "检查完成");
  const requests: Array<{ cursor?: string | null; limit?: number }> = [];
  const result = await loadWorkbenchTranscriptDelta(
    "task:one",
    EMPTY_WORKBENCH_TRANSCRIPT,
    async (request) => {
      requests.push(request);
      return transcriptPage({
        events: request.cursor === null ? [two, one] : [two, three],
        next_cursor: request.cursor === null ? "cursor:one" : "cursor:tail",
        head_event_id: three.event_id,
      });
    },
  );

  assert.deepEqual(
    requests.map((request) => ({
      cursor: request.cursor,
      limit: request.limit,
    })),
    [
      { cursor: null, limit: 50 },
      { cursor: "cursor:one", limit: 50 },
    ],
  );
  assert.deepEqual(
    result.events.map((event) => event.event_id),
    [one.event_id, two.event_id, three.event_id],
  );
  assert.equal(result.cursor, "cursor:tail");
});

test("workbench transcript reset discards vanished live history", async () => {
  const retained = transcriptEvent("event:retained", 8, "terminal", "任务完成");
  const result = await loadWorkbenchTranscriptDelta(
    "task:one",
    {
      ...EMPTY_WORKBENCH_TRANSCRIPT,
      events: [transcriptEvent("event:old", 1, "assistant", "旧消息")],
      cursor: "cursor:old",
    },
    async () =>
      transcriptPage({
        disposition: "final",
        history_state: "cleaned",
        events: [retained],
        next_cursor: "cursor:retained",
        head_event_id: retained.event_id,
        reset_required: true,
      }),
  );

  assert.deepEqual(
    result.events.map((event) => event.event_id),
    [retained.event_id],
  );
  assert.equal(result.historyState, "cleaned");
  assert.equal(result.resetRequired, true);
});

test("cleanup reset drops the invalid prefix and reloads current retained records", async () => {
  const live = transcriptEvent("event:live", 1, "assistant", "已完成资料核对");
  const terminal = transcriptEvent("event:terminal", 2, "terminal", "任务完成");
  const result = await loadWorkbenchTranscriptDelta(
    "task:one",
    {
      ...EMPTY_WORKBENCH_TRANSCRIPT,
      events: [live],
      cursor: "cursor:live",
      disposition: "active",
      historyState: "live",
    },
    async () =>
      transcriptPage({
        disposition: "final",
        history_state: "cleaned",
        events: [terminal],
        next_cursor: "cursor:terminal",
        head_event_id: terminal.event_id,
        reset_required: true,
      }),
  );

  assert.deepEqual(
    result.events.map((event) => event.event_id),
    [terminal.event_id],
  );
  assert.equal(result.historyState, "cleaned");
  assert.equal(result.resetRequired, true);
});

test("transcript memory is bounded by event count and UTF-16 text units", () => {
  const countBound = boundWorkbenchTranscriptEvents(
    Array.from({ length: 450 }, (_, index) =>
      transcriptEvent(`event:${index}`, index, "assistant", `消息 ${index}`),
    ),
  );
  assert.equal(countBound.events.length, 400);
  assert.equal(countBound.evictedPrefixCount, 50);
  assert.equal(countBound.events[0]?.event_id, "event:50");

  const textBound = boundWorkbenchTranscriptEvents(
    Array.from({ length: 100 }, (_, index) =>
      transcriptEvent(
        `event:large:${index}`,
        index,
        "assistant",
        "文".repeat(8_192),
      ),
    ),
  );
  assert.ok(textBound.textUnits <= 524_288);
  assert.ok(textBound.evictedPrefixCount > 0);
  assert.ok(textBound.events.length < 100);
});

test("manual history reads one small page, appends by cursor, and restarts after reset", async () => {
  const requests: Array<{ cursor?: string | null; limit?: number }> = [];
  const one = transcriptEvent("event:one", 1, "assistant", "第一条");
  const two = transcriptEvent("event:two", 2, "assistant", "第二条");
  const load = async (request: {
    execution_ref: string;
    cursor?: string | null;
    limit?: number;
  }) => {
    requests.push(request);
    return transcriptPage({
      events: request.cursor === null ? [one] : [two],
      next_cursor: request.cursor === null ? "cursor:one" : "cursor:two",
      head_event_id: two.event_id,
    });
  };
  const first = await loadWorkbenchTranscriptHistoryPage(
    "task:one",
    EMPTY_WORKBENCH_TRANSCRIPT,
    true,
    load,
  );
  const second = await loadWorkbenchTranscriptHistoryPage(
    "task:one",
    first,
    false,
    load,
  );
  assert.deepEqual(
    requests.map((request) => ({
      cursor: request.cursor,
      limit: request.limit,
    })),
    [
      { cursor: null, limit: 10 },
      { cursor: "cursor:one", limit: 10 },
    ],
  );
  assert.deepEqual(
    second.events.map((event) => event.event_id),
    [one.event_id, two.event_id],
  );
  assert.equal(second.caughtUp, true);

  const resetRequests: Array<string | null | undefined> = [];
  const reset = await loadWorkbenchTranscriptHistoryPage(
    "task:one",
    first,
    false,
    async (request) => {
      resetRequests.push(request.cursor);
      return request.cursor === null
        ? transcriptPage({
            events: [two],
            next_cursor: "cursor:new",
            head_event_id: two.event_id,
          })
        : transcriptPage({ reset_required: true });
    },
  );
  assert.deepEqual(resetRequests, ["cursor:one", null]);
  assert.deepEqual(
    reset.events.map((event) => event.event_id),
    [two.event_id],
  );
});

test("manual history ignores a response after its request generation is invalidated", async () => {
  const previous = {
    ...EMPTY_WORKBENCH_TRANSCRIPT,
    events: [transcriptEvent("event:current", 1, "assistant", "当前过程")],
    cursor: "cursor:current",
  };
  let current = true;
  let resolvePage!: (page: LlmWorkbenchTaskTranscriptResult) => void;
  const pending = loadWorkbenchTranscriptHistoryPage(
    "task:one",
    previous,
    false,
    () =>
      new Promise<LlmWorkbenchTaskTranscriptResult>((resolve) => {
        resolvePage = resolve;
      }),
    () => current,
  );

  current = false;
  resolvePage(
    transcriptPage({
      events: [transcriptEvent("event:late", 2, "assistant", "迟到过程")],
      next_cursor: "cursor:late",
      head_event_id: "event:late",
    }),
  );

  assert.deepEqual(await pending, previous);
});

test("workbench transcript renders safe chronological content without an input", () => {
  const html = renderToStaticMarkup(
    <WorkbenchTranscript
      loading={false}
      transcript={{
        ...EMPTY_WORKBENCH_TRANSCRIPT,
        disposition: "final",
        historyState: "cleaned",
        events: [
          {
            ...transcriptEvent(
              "event:tool",
              2,
              "tool",
              "安全工具结果：找到 3 个文件",
            ),
            status: "completed",
            agent_ref: "agent:child:one",
            agent_name: "检索智能体",
            facts: [{ key: "tool_name", value: "rg" }],
          },
        ],
      }}
    />,
  );
  assert.match(html, /逐步历史已清理/u);
  assert.match(html, /检索智能体/u);
  assert.match(html, /安全工具结果：找到 3 个文件/u);
  assert.match(html, /agent:child:one/u);
  assert.match(html, /rg/u);
  assert.doesNotMatch(html, /<input|<textarea|正在思考/u);
});

test("child transcript chunks form one readable turn without losing loaded text", () => {
  const chunks = ["先检查约束。", "调用工具后核对结果。", "任务已完成。"].map(
    (summary, chunkIndex) => ({
      ...transcriptEvent(
        `event:child:${chunkIndex}`,
        10 + chunkIndex,
        "assistant",
        summary,
      ),
      agent_ref: "agent:child:one",
      agent_name: "宝瓶座",
      summary_truncated: chunkIndex < 2,
      facts: [
        { key: "runtime_generation", value: 1 },
        { key: "turn_index", value: 2 },
        { key: "content_kind", value: "message" },
        { key: "chunk_index", value: chunkIndex },
        { key: "chunk_count", value: 3 },
      ],
    }),
  );
  const entries = buildWorkbenchTranscriptEntries(chunks);

  assert.equal(entries.length, 1);
  assert.equal(
    entries[0]?.summary,
    chunks.map((item) => item.summary).join(""),
  );
  assert.equal(entries[0]?.loadedChunks, 3);
  assert.equal(entries[0]?.expectedChunks, 3);
  assert.equal(entries[0]?.sourceTruncated, false);
});

test("transcript defaults to bounded previews and a bounded recent DOM window", () => {
  const hiddenTail = "FULL_TEXT_MUST_NOT_RENDER_BY_DEFAULT";
  const events = Array.from({ length: 100 }, (_, index) =>
    transcriptEvent(
      `event:${index}`,
      index,
      "assistant",
      `消息 ${index} ${"内容".repeat(120)}${index === 99 ? hiddenTail : ""}`,
    ),
  );
  const html = renderToStaticMarkup(
    <WorkbenchTranscript
      loading={false}
      transcript={{
        ...EMPTY_WORKBENCH_TRANSCRIPT,
        disposition: "active",
        historyState: "live",
        events,
      }}
    />,
  );

  assert.equal(
    (html.match(/workbench-agents__transcript-event/g) ?? []).length,
    80,
  );
  assert.doesNotMatch(html, /消息 0 /u);
  assert.match(html, /消息 99 /u);
  assert.doesNotMatch(html, new RegExp(hiddenTail, "u"));
  assert.match(html, /展开此条运行消息/u);
  assert.match(html, /较早一段/u);
});

test("transcript exposes real agent selection and keeps tool identity visible", () => {
  const html = renderToStaticMarkup(
    <WorkbenchTranscript
      loading={false}
      observation={{
        execution_ref: "task:one",
        child_assignments: 1,
        child_results: 0,
        main_agent: {
          agent_ref: "agent:main",
          display_name: "天枢",
          logical_state: "active",
          session_state: "running",
        },
        children: [
          {
            agent_ref: "agent:child:one",
            display_name: "宝瓶座",
            work_disposition: "active",
            delivery_state: "pending",
            resource_state: "active",
            parent_review: "pending",
            report_missing: false,
            updated_at_unix_ms: 1,
          },
        ],
        children_truncated: false,
      }}
      transcript={{
        ...EMPTY_WORKBENCH_TRANSCRIPT,
        disposition: "active",
        historyState: "live",
        events: [
          {
            ...transcriptEvent("event:main", 1, "assistant", "主任务进行中"),
            agent_ref: "agent:main",
            agent_name: "天枢",
          },
          {
            ...transcriptEvent("event:child", 2, "tool", "读取资料完成"),
            agent_ref: "agent:child:one",
            agent_name: "宝瓶座",
            facts: [{ key: "tool_name", value: "resource.read" }],
          },
        ],
      }}
    />,
  );

  assert.match(html, /查看智能体/u);
  assert.match(html, /主智能体 · 天枢/u);
  assert.match(html, /子智能体 · 宝瓶座/u);
  assert.match(html, /resource\.read/u);
  assert.doesNotMatch(html, /<input|<textarea/u);
});

test("evicted transcript history remains explicitly recoverable without background loading", () => {
  const latest = renderToStaticMarkup(
    <WorkbenchTranscript
      loading={false}
      onReadFromBeginning={() => {}}
      transcript={{
        ...EMPTY_WORKBENCH_TRANSCRIPT,
        disposition: "final",
        historyState: "live",
        caughtUp: true,
        evictedPrefixCount: 12,
      }}
    />,
  );
  assert.match(latest, /已淘汰较早的 12 条记录/u);
  assert.match(latest, /从头回读/u);
  assert.doesNotMatch(latest, /继续读取后续过程/u);

  const history = renderToStaticMarkup(
    <WorkbenchTranscript
      historyMode
      loading={false}
      onContinue={() => {}}
      onReturnLatest={() => {}}
      transcript={{
        ...EMPTY_WORKBENCH_TRANSCRIPT,
        disposition: "final",
        historyState: "live",
        caughtUp: false,
      }}
    />,
  );
  assert.match(history, /继续读取后续过程/u);
  assert.match(history, /返回最新/u);
  assert.doesNotMatch(history, /从头回读/u);
});

test("terminal outcome labels distinguish all outcomes and keep finalizing separate", () => {
  const state = (
    lifecycle_state: string,
    terminal_disposition: string | null,
  ) =>
    taskStateText({
      lifecycle_state,
      terminal_disposition,
      phase: null,
    } as LlmWorkbenchTaskSummary);
  assert.equal(state("terminal", "completed"), "工作台完成");
  assert.equal(state("terminal", "failed"), "执行失败");
  assert.equal(state("terminal", "blocked"), "受阻结束");
  assert.equal(state("terminal", "cancelled"), "已取消");
  assert.equal(state("finalizing", "completed"), "正在收尾");
  assert.equal(state("terminal", null), "终态结果未确认");
});

test("delivery ACK is not presented as business success and dropped reason stays visible", () => {
  for (const state of ["pending", "accepted", "dropped"] as const) {
    const html = renderToStaticMarkup(
      <WorkbenchDelivery
        error={null}
        delivery={{
          state,
          acknowledged_at_unix_ms: state === "pending" ? null : 1000,
          reason: state === "dropped" ? "灵感表未通过结构校验" : null,
          result_summary: "The task claimed completion.",
          result_summary_truncated: false,
        }}
      />,
    );
    assert.doesNotMatch(html, /业务成功|验收通过|结果正确|已采纳/u);
    if (state === "dropped")
      assert.match(html, /接收方已丢弃报告.*灵感表未通过结构校验/u);
    if (state === "accepted") assert.match(html, /接收方已确认报告/u);
  }
});

function transcriptEvent(
  event_id: string,
  sequence: number,
  kind: LlmWorkbenchTranscriptEvent["kind"],
  summary: string,
): LlmWorkbenchTranscriptEvent {
  return {
    event_id,
    sequence,
    occurred_at_unix_ms: sequence * 1000,
    kind,
    status: "running",
    summary,
    summary_truncated: false,
    facts: [],
    agent_ref: null,
    agent_name: null,
  };
}

function transcriptPage(
  overrides: Partial<LlmWorkbenchTaskTranscriptResult>,
): LlmWorkbenchTaskTranscriptResult {
  return {
    schema_version: "2.0",
    operation: "llm.control.observation.task.transcript.result",
    execution_ref: "task:one",
    disposition: "active",
    history_state: "live",
    events: [],
    next_cursor: null,
    head_event_id: null,
    reset_required: false,
    error: null,
    ...overrides,
  };
}

function taskGetResult(
  deliveryState: "pending" | "accepted" | "dropped",
): LlmWorkbenchTaskGetResult {
  return {
    schema_version: "2.0",
    operation: "llm.control.observation.task.get.result",
    execution_ref: "task:one",
    disposition: "final",
    task: null,
    observation: null,
    observation_error: null,
    delivery: {
      state: deliveryState,
      acknowledged_at_unix_ms: null,
      reason: null,
      result_summary: "",
      result_summary_truncated: false,
    },
    delivery_error: null,
    error: null,
  };
}
