import {
  AlertTriangle,
  ArrowLeft,
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  CircleX,
  FileText,
  GitBranch,
  History,
  LoaderCircle,
  MessageSquare,
  RefreshCw,
  Wrench,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { runtimeErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import {
  type LlmWorkbenchTaskDelivery,
  type LlmWorkbenchTaskGetResult,
  type LlmWorkbenchTaskListRequest,
  type LlmWorkbenchTaskListResult,
  type LlmWorkbenchTaskObservation,
  type LlmWorkbenchTaskSummary,
  type LlmWorkbenchTaskTranscriptRequest,
  type LlmWorkbenchTaskTranscriptResult,
  type LlmWorkbenchTranscriptEvent,
  terminalRuntime,
} from "../../platform/terminal-runtime.js";
import { WorkbenchActivityRow } from "./workbench-activity-row.js";
import "./workbench-agents-panel.css";

const POLL_INTERVAL_MS = 2_000;
const PAGE_SIZE = 50;
const HISTORY_PAGE_SIZE = 10;
const MAX_TRANSCRIPT_PAGES_PER_POLL = 4;
const MAX_TRANSCRIPT_EVENTS = 400;
// JavaScript strings are UTF-16. 524,288 code units are approximately 1 MiB.
const MAX_TRANSCRIPT_TEXT_UNITS = 524_288;
const TRANSCRIPT_WINDOW_SIZE = 80;
const TRANSCRIPT_AGENT_OPTION_LIMIT = 64;
const TRANSCRIPT_PREVIEW_CHARACTERS = 180;
const TRANSCRIPT_TEXT_SEGMENT_CHARACTERS = 4_096;

export async function loadWorkbenchTaskPage(
  cursor: string | null,
  loadPage: (
    request: LlmWorkbenchTaskListRequest,
  ) => Promise<LlmWorkbenchTaskListResult> = terminalRuntime.llmWorkbenchTasks,
): Promise<LlmWorkbenchTaskListResult> {
  const page = await loadPage({ limit: PAGE_SIZE, cursor });
  if (page.next_cursor !== null && page.next_cursor === cursor) {
    throw new Error("LLM 工作台返回了重复分页游标");
  }
  return page;
}

export type WorkbenchPollScheduler = Readonly<{
  setTimeout: (callback: () => void, delayMs: number) => number;
  clearTimeout: (handle: number) => void;
}>;

const browserPollScheduler: WorkbenchPollScheduler = {
  setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
  clearTimeout: (handle) => window.clearTimeout(handle),
};

export function startWorkbenchPolling(
  request: (isCurrent: () => boolean) => Promise<boolean | undefined>,
  scheduler: WorkbenchPollScheduler = browserPollScheduler,
  intervalMs = POLL_INTERVAL_MS,
): () => void {
  let active = true;
  let timer: number | null = null;
  const poll = async () => {
    let shouldContinue = true;
    try {
      shouldContinue = (await request(() => active)) !== false;
    } finally {
      if (active && shouldContinue) {
        timer = scheduler.setTimeout(() => void poll(), intervalMs);
      }
    }
  };
  void poll();
  return () => {
    active = false;
    if (timer !== null) scheduler.clearTimeout(timer);
  };
}

export type WorkbenchReadGate = Readonly<{
  run: <T>(request: () => Promise<T>) => Promise<T>;
}>;

export function createWorkbenchReadGate(): WorkbenchReadGate {
  let tail = Promise.resolve();
  return {
    run<T>(request: () => Promise<T>): Promise<T> {
      const result = tail.then(request, request);
      tail = result.then(
        () => undefined,
        () => undefined,
      );
      return result;
    },
  };
}

export type WorkbenchTranscriptState = Readonly<{
  events: readonly LlmWorkbenchTranscriptEvent[];
  cursor: string | null;
  disposition: LlmWorkbenchTaskTranscriptResult["disposition"] | null;
  historyState: LlmWorkbenchTaskTranscriptResult["history_state"] | null;
  headEventId: string | null;
  resetRequired: boolean;
  caughtUp: boolean;
  evictedPrefixCount: number;
  error: LlmWorkbenchTaskTranscriptResult["error"];
}>;

export const EMPTY_WORKBENCH_TRANSCRIPT: WorkbenchTranscriptState = {
  events: [],
  cursor: null,
  disposition: null,
  historyState: null,
  headEventId: null,
  resetRequired: false,
  caughtUp: false,
  evictedPrefixCount: 0,
  error: null,
};

export function mergeWorkbenchTranscriptEvents(
  current: readonly LlmWorkbenchTranscriptEvent[],
  incoming: readonly LlmWorkbenchTranscriptEvent[],
): readonly LlmWorkbenchTranscriptEvent[] {
  const byId = new Map(current.map((event) => [event.event_id, event]));
  for (const event of incoming) byId.set(event.event_id, event);
  return [...byId.values()].sort(
    (left, right) =>
      left.sequence - right.sequence ||
      left.occurred_at_unix_ms - right.occurred_at_unix_ms ||
      left.event_id.localeCompare(right.event_id),
  );
}

export function boundWorkbenchTranscriptEvents(
  events: readonly LlmWorkbenchTranscriptEvent[],
): Readonly<{
  events: readonly LlmWorkbenchTranscriptEvent[];
  evictedPrefixCount: number;
  textUnits: number;
}> {
  const sizes = events.map(transcriptEventTextUnits);
  let textUnits = sizes.reduce((total, size) => total + size, 0);
  let firstRetained = Math.max(0, events.length - MAX_TRANSCRIPT_EVENTS);
  for (let index = 0; index < firstRetained; index += 1) {
    textUnits -= sizes[index] ?? 0;
  }
  while (
    firstRetained < events.length &&
    textUnits > MAX_TRANSCRIPT_TEXT_UNITS
  ) {
    textUnits -= sizes[firstRetained] ?? 0;
    firstRetained += 1;
  }
  return {
    events: events.slice(firstRetained),
    evictedPrefixCount: firstRetained,
    textUnits,
  };
}

function transcriptEventTextUnits(event: LlmWorkbenchTranscriptEvent): number {
  let total =
    event.event_id.length +
    event.status.length +
    event.summary.length +
    (event.agent_ref?.length ?? 0) +
    (event.agent_name?.length ?? 0);
  for (const fact of event.facts) {
    total += fact.key.length + String(fact.value).length;
  }
  return total;
}

export async function loadWorkbenchTranscriptDelta(
  executionRef: string,
  previous: WorkbenchTranscriptState,
  loadPage: (
    request: LlmWorkbenchTaskTranscriptRequest,
  ) => Promise<LlmWorkbenchTaskTranscriptResult> = terminalRuntime.llmWorkbenchTaskTranscript,
  isCurrent: () => boolean = () => true,
): Promise<WorkbenchTranscriptState> {
  let events = previous.events;
  let cursor = previous.cursor;
  let disposition = previous.disposition;
  let historyState = previous.historyState;
  let headEventId = previous.headEventId;
  let resetRequired = false;
  let caughtUp = previous.caughtUp;
  let evictedPrefixCount = previous.evictedPrefixCount;
  let error = previous.error;
  const visitedCursors = new Set<string>();
  if (cursor !== null) visitedCursors.add(cursor);

  for (
    let pageIndex = 0;
    pageIndex < MAX_TRANSCRIPT_PAGES_PER_POLL;
    pageIndex += 1
  ) {
    if (!isCurrent()) break;
    const requestedCursor = cursor;
    const page = await loadPage({
      execution_ref: executionRef,
      cursor: requestedCursor,
      limit: PAGE_SIZE,
    });
    if (!isCurrent()) break;
    if (page.execution_ref !== executionRef) {
      throw new Error("LLM 工作台返回了不匹配的任务过程");
    }
    if (page.reset_required) {
      events = [];
      cursor = null;
      resetRequired = true;
      caughtUp = false;
      evictedPrefixCount = 0;
      if (requestedCursor !== null) {
        disposition = page.disposition;
        historyState = page.history_state;
        headEventId = page.head_event_id;
        error = page.error;
        continue;
      }
    }
    const bounded = boundWorkbenchTranscriptEvents(
      mergeWorkbenchTranscriptEvents(events, page.events),
    );
    events = bounded.events;
    evictedPrefixCount += bounded.evictedPrefixCount;
    disposition = page.disposition;
    historyState = page.history_state;
    headEventId = page.head_event_id;
    error = page.error;

    const lastEventId = page.events.at(-1)?.event_id ?? null;
    caughtUp =
      page.events.length === 0 ||
      page.head_event_id === null ||
      lastEventId === page.head_event_id ||
      page.next_cursor === null;
    cursor = page.next_cursor;
    if (caughtUp) break;
    if (
      cursor === requestedCursor ||
      (cursor !== null && visitedCursors.has(cursor))
    ) {
      throw new Error("LLM 工作台返回了重复过程游标");
    }
    if (cursor !== null) visitedCursors.add(cursor);
  }

  return {
    events,
    cursor,
    disposition,
    historyState,
    headEventId,
    resetRequired,
    caughtUp,
    evictedPrefixCount,
    error,
  };
}

export async function loadWorkbenchTranscriptHistoryPage(
  executionRef: string,
  previous: WorkbenchTranscriptState,
  restartFromBeginning: boolean,
  loadPage: (
    request: LlmWorkbenchTaskTranscriptRequest,
  ) => Promise<LlmWorkbenchTaskTranscriptResult> = terminalRuntime.llmWorkbenchTaskTranscript,
  isCurrent: () => boolean = () => true,
): Promise<WorkbenchTranscriptState> {
  if (!isCurrent()) return previous;
  let base = restartFromBeginning ? EMPTY_WORKBENCH_TRANSCRIPT : previous;
  let requestedCursor = restartFromBeginning ? null : previous.cursor;
  let page = await loadPage({
    execution_ref: executionRef,
    cursor: requestedCursor,
    limit: HISTORY_PAGE_SIZE,
  });
  if (!isCurrent()) return previous;
  if (page.execution_ref !== executionRef) {
    throw new Error("LLM 工作台返回了不匹配的任务过程");
  }
  if (page.reset_required && requestedCursor !== null) {
    base = EMPTY_WORKBENCH_TRANSCRIPT;
    requestedCursor = null;
    page = await loadPage({
      execution_ref: executionRef,
      cursor: null,
      limit: HISTORY_PAGE_SIZE,
    });
    if (!isCurrent()) return previous;
    if (page.execution_ref !== executionRef) {
      throw new Error("LLM 工作台返回了不匹配的任务过程");
    }
  }
  const merged = boundWorkbenchTranscriptEvents(
    mergeWorkbenchTranscriptEvents(base.events, page.events),
  );
  const lastEventId = page.events.at(-1)?.event_id ?? null;
  const caughtUp =
    page.events.length === 0 ||
    page.head_event_id === null ||
    lastEventId === page.head_event_id ||
    page.next_cursor === null;
  if (
    !caughtUp &&
    requestedCursor !== null &&
    page.next_cursor === requestedCursor
  ) {
    throw new Error("LLM 工作台返回了重复过程游标");
  }
  return {
    events: merged.events,
    cursor: page.next_cursor,
    disposition: page.disposition,
    historyState: page.history_state,
    headEventId: page.head_event_id,
    resetRequired: page.reset_required,
    caughtUp,
    evictedPrefixCount: base.evictedPrefixCount + merged.evictedPrefixCount,
    error: page.error,
  };
}

export function shouldPollTaskSummary(
  result: LlmWorkbenchTaskGetResult,
): boolean {
  return (
    result.disposition === "active" || result.delivery?.state === "pending"
  );
}

export function shouldPollWorkbenchTranscript(
  transcript: WorkbenchTranscriptState,
): boolean {
  return (
    transcript.historyState === "live" && transcript.disposition === "active"
  );
}

const ACTIVE_STATES = new Set<LlmWorkbenchTaskSummary["lifecycle_state"]>([
  "queued",
  "active",
  "waiting_for_beichen",
  "cancelling",
  "finalizing",
]);

export function WorkbenchAgentsPanel({ compact = false }: Readonly<{ compact?: boolean }> = {}) {
  const [tasks, setTasks] = useState<readonly LlmWorkbenchTaskSummary[] | null>(
    null,
  );
  const [selectedRef, setSelectedRef] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refreshRevision, setRefreshRevision] = useState(0);
  const [pageCursors, setPageCursors] = useState<readonly (string | null)[]>([
    null,
  ]);
  const [pageIndex, setPageIndex] = useState(0);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [compactObservations, setCompactObservations] = useState<ReadonlyMap<string, LlmWorkbenchTaskObservation>>(new Map());
  const requestInFlight = useRef(false);
  const readGateRef = useRef<WorkbenchReadGate | null>(null);
  if (readGateRef.current === null) {
    readGateRef.current = createWorkbenchReadGate();
  }
  const readGate = readGateRef.current;
  const pageCursor = pageCursors[pageIndex] ?? null;
  const viewingLatest = pageIndex === 0;

  // biome-ignore lint/correctness/useExhaustiveDependencies: Manual refresh restarts a stopped observer.
  useEffect(() => {
    if (selectedRef !== null) return;
    return startWorkbenchPolling((isCurrent) =>
      readGate.run(async () => {
        if (!isCurrent()) return false;
        requestInFlight.current = true;
        let shouldContinue = true;
        try {
          const result = compact
            ? await terminalRuntime.llmWorkbenchTasks({ lifecycle_states: [...ACTIVE_STATES], limit: 5, cursor: null })
            : await loadWorkbenchTaskPage(pageCursor);
          if (!isCurrent()) return false;
          setTasks(result.tasks);
          setNextCursor(result.next_cursor);
          setError(null);
          if (compact) {
            const observations = await Promise.allSettled(result.tasks.slice(0, 3).map((task) => terminalRuntime.llmWorkbenchTaskGet(task.execution_ref)));
            if (!isCurrent()) return false;
            const verified = new Map<string, LlmWorkbenchTaskObservation>();
            for (const [index, entry] of observations.entries()) {
              const expected = result.tasks[index]?.execution_ref;
              if (expected && entry.status === "fulfilled" && entry.value.observation?.execution_ref === expected) {
                verified.set(expected, entry.value.observation);
              }
            }
            setCompactObservations(verified);
          }
        } catch (cause) {
          if (isCurrent()) {
            setError(runtimeErrorText(cause, "读取 LLM 工作台任务失败"));
          }
          shouldContinue = false;
        } finally {
          requestInFlight.current = false;
          if (isCurrent()) setLoading(false);
        }
        return viewingLatest && shouldContinue;
      }), undefined, compact ? 6_000 : POLL_INTERVAL_MS,
    );
  }, [compact, pageCursor, readGate, selectedRef, refreshRevision, viewingLatest]);

  if (compact) {
    return <div className="workbench-agents-compact" aria-label="当前身份的全局工作台活动">
      {error !== null ? <p role="alert">{error}</p> : tasks === null ? <p role="status">正在读取工作台活动</p> : <>
        <p>{tasks.length === 0 ? "没有进行中的主任务" : `${nextCursor !== null ? "至少 " : ""}${tasks.length} 个主任务处理中`}</p>
        {tasks.slice(0, 3).map((task) => {
          const observation = compactObservations.get(task.execution_ref);
          return <WorkbenchActivityRow key={task.execution_ref} title={task.display.display_title || task.display.display_name}
            detail={observation === undefined ? undefined : `子任务回报 ${observation.child_results} / ${observation.child_assignments}`}
            status={<TaskStateBadge task={task} />} />;
        })}
      </>}
      {error !== null && <button type="button" className="workbench-agents__icon-button" title="重试工作台活动" aria-label="重试工作台活动" disabled={loading}
        onClick={() => { setLoading(true); setRefreshRevision((value) => value + 1); }}><RefreshCw size={15} /></button>}
    </div>;
  }

  if (selectedRef !== null) {
    return (
      <TaskDetail
        key={selectedRef}
        executionRef={selectedRef}
        initialTask={tasks?.find((task) => task.execution_ref === selectedRef)}
        readGate={readGate}
        onBack={() => setSelectedRef(null)}
      />
    );
  }
  return (
    <section className="workbench-agents" aria-label="LLM 工作台任务">
      <div className="workbench-agents__list">
        <header className="workbench-agents__list-header">
          <Bot size={18} aria-hidden="true" />
          <div>
            <strong>LLM 工作台智能体</strong>
            <small>当前身份 · 全部任务来源</small>
          </div>
          {loading ? (
            <LoaderCircle className="workbench-agents__spin" size={15} />
          ) : (
            <button
              type="button"
              className="workbench-agents__icon-button"
              aria-label="刷新任务列表"
              title="刷新任务列表"
              onClick={() => {
                if (requestInFlight.current) return;
                setLoading(true);
                setRefreshRevision((value) => value + 1);
              }}
              {...effectAttributes("press_feedback")}
            >
              <RefreshCw size={15} aria-hidden="true" />
            </button>
          )}
        </header>
        <WorkbenchTaskListContent
          error={error}
          onSelect={setSelectedRef}
          tasks={tasks}
        />
        <WorkbenchTaskListPager
          busy={loading}
          hasNext={nextCursor !== null}
          pageIndex={pageIndex}
          onLatest={() => {
            if (requestInFlight.current) return;
            setTasks(null);
            setError(null);
            setLoading(true);
            setPageCursors([null]);
            setPageIndex(0);
            setNextCursor(null);
            setRefreshRevision((value) => value + 1);
          }}
          onNext={() => {
            if (requestInFlight.current || nextCursor === null) return;
            setTasks(null);
            setError(null);
            setLoading(true);
            setPageCursors((current) => [
              ...current.slice(0, pageIndex + 1),
              nextCursor,
            ]);
            setPageIndex((value) => value + 1);
            setNextCursor(null);
          }}
          onPrevious={() => {
            if (requestInFlight.current || pageIndex === 0) return;
            setTasks(null);
            setError(null);
            setLoading(true);
            setPageIndex((value) => Math.max(0, value - 1));
            setNextCursor(null);
          }}
        />
      </div>
    </section>
  );
}

export function WorkbenchTaskListPager({
  busy,
  hasNext,
  pageIndex,
  onLatest,
  onNext,
  onPrevious,
}: Readonly<{
  busy: boolean;
  hasNext: boolean;
  pageIndex: number;
  onLatest: () => void;
  onNext: () => void;
  onPrevious: () => void;
}>) {
  return (
    <nav className="workbench-agents__list-pager" aria-label="任务列表分页">
      <span>
        第 {pageIndex + 1} 页 · 每页最多 {PAGE_SIZE} 项
      </span>
      <div>
        {pageIndex > 0 ? (
          <button
            type="button"
            className="workbench-agents__pager-button"
            onClick={onLatest}
            disabled={busy}
          >
            返回最新
          </button>
        ) : null}
        <button
          type="button"
          className="workbench-agents__pager-button"
          aria-label="上一页任务"
          title="上一页"
          onClick={onPrevious}
          disabled={busy || pageIndex === 0}
        >
          <ChevronLeft size={15} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="workbench-agents__pager-button"
          aria-label="下一页任务"
          title="下一页"
          onClick={onNext}
          disabled={busy || !hasNext}
        >
          <ChevronRight size={15} aria-hidden="true" />
        </button>
      </div>
    </nav>
  );
}

export function WorkbenchTaskListContent({
  tasks,
  error,
  onSelect,
}: Readonly<{
  tasks: readonly LlmWorkbenchTaskSummary[] | null;
  error: string | null;
  onSelect: (executionRef: string) => void;
}>) {
  if (tasks === null) {
    return error === null ? null : (
      <p className="workbench-agents__error" role="alert">
        {error}
      </p>
    );
  }
  const active = tasks.filter((task) =>
    ACTIVE_STATES.has(task.lifecycle_state),
  );
  const terminal = tasks.filter(
    (task) => !ACTIVE_STATES.has(task.lifecycle_state),
  );
  return (
    <>
      {error === null ? null : (
        <p className="workbench-agents__error" role="alert">
          {error}
        </p>
      )}
      <TaskGroup title="正在工作" tasks={active} onSelect={onSelect} />
      <TaskGroup title="终态记录" tasks={terminal} onSelect={onSelect} />
    </>
  );
}

function TaskGroup({
  title,
  tasks,
  onSelect,
}: Readonly<{
  title: string;
  tasks: readonly LlmWorkbenchTaskSummary[];
  onSelect: (executionRef: string) => void;
}>) {
  return (
    <section className="workbench-agents__group" aria-label={title}>
      <h2>
        {title}
        <span>{tasks.length}</span>
      </h2>
      {tasks.length === 0 ? (
        <p className="workbench-agents__empty">没有任务记录</p>
      ) : (
        <ul>
          {tasks.map((task) => (
            <li key={task.execution_ref}>
              <button
                type="button"
                title={task.execution_ref}
                onClick={() => onSelect(task.execution_ref)}
                {...effectAttributes("press_feedback")}
              >
                <span
                  className="workbench-agents__agent-icon"
                  aria-hidden="true"
                >
                  {task.lifecycle_state === "terminal" ? (
                    task.terminal_disposition === "completed" ? (
                      <CheckCircle2 size={15} />
                    ) : (
                      <CircleX size={15} />
                    )
                  ) : (
                    <LoaderCircle
                      className="workbench-agents__spin"
                      size={15}
                    />
                  )}
                </span>
                <span className="workbench-agents__agent-main">
                  <strong>{task.display.display_name}</strong>
                  <small>
                    {taskOriginText(task)} · {task.display.display_title}
                  </small>
                  {task.errors[0] ? (
                    <small className="workbench-agents__failure-preview">
                      {task.errors[0].sanitized_summary}
                    </small>
                  ) : null}
                </span>
                <TaskStateBadge task={task} />
                <time>{formatTime(task.updated_at_unix_ms)}</time>
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function TaskDetail({
  executionRef,
  initialTask,
  readGate,
  onBack,
}: Readonly<{
  executionRef: string;
  initialTask: LlmWorkbenchTaskSummary | undefined;
  readGate: WorkbenchReadGate;
  onBack: () => void;
}>) {
  const [task, setTask] = useState<LlmWorkbenchTaskSummary | null>(
    initialTask ?? null,
  );
  const [observation, setObservation] =
    useState<LlmWorkbenchTaskObservation | null>(null);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  const [delivery, setDelivery] = useState<LlmWorkbenchTaskDelivery | null>(
    null,
  );
  const [deliveryError, setDeliveryError] = useState<string | null>(null);
  const transcriptRef = useRef<WorkbenchTranscriptState>(
    EMPTY_WORKBENCH_TRANSCRIPT,
  );
  const [transcript, setTranscript] = useState<WorkbenchTranscriptState>(
    EMPTY_WORKBENCH_TRANSCRIPT,
  );
  const [transcriptError, setTranscriptError] = useState<string | null>(null);
  const [refreshRevision, setRefreshRevision] = useState(0);
  const [loading, setLoading] = useState(true);
  const [historyMode, setHistoryMode] = useState(false);
  const [historyLoading, setHistoryLoading] = useState(false);
  const requestInFlight = useRef(false);
  const historyRequestInFlight = useRef(false);
  const mountedRef = useRef(true);
  const historyRequestGenerationRef = useRef(0);
  const invalidateHistoryRequest = () => {
    historyRequestGenerationRef.current += 1;
    historyRequestInFlight.current = false;
  };
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      historyRequestGenerationRef.current += 1;
      historyRequestInFlight.current = false;
    };
  }, []);
  const refreshDetail = () => {
    if (requestInFlight.current) return;
    setLoading(true);
    setRefreshRevision((value) => value + 1);
  };
  const readHistoryPage = async (restartFromBeginning: boolean) => {
    if (
      requestInFlight.current ||
      historyRequestInFlight.current ||
      historyLoading
    )
      return;
    historyRequestInFlight.current = true;
    const requestGeneration = historyRequestGenerationRef.current + 1;
    historyRequestGenerationRef.current = requestGeneration;
    const isCurrent = () =>
      mountedRef.current &&
      historyRequestGenerationRef.current === requestGeneration;
    setHistoryMode(true);
    setHistoryLoading(true);
    if (restartFromBeginning) {
      transcriptRef.current = EMPTY_WORKBENCH_TRANSCRIPT;
      setTranscript(EMPTY_WORKBENCH_TRANSCRIPT);
    }
    try {
      const next = await readGate.run(() =>
        loadWorkbenchTranscriptHistoryPage(
          executionRef,
          transcriptRef.current,
          restartFromBeginning,
          terminalRuntime.llmWorkbenchTaskTranscript,
          isCurrent,
        ),
      );
      if (!isCurrent()) return;
      transcriptRef.current = next;
      setTranscript(next);
      setTranscriptError(next.error?.message ?? null);
    } catch (cause) {
      if (isCurrent()) {
        setTranscriptError(runtimeErrorText(cause, "回读智能体过程失败"));
      }
    } finally {
      if (isCurrent()) {
        historyRequestInFlight.current = false;
        setHistoryLoading(false);
        setLoading(false);
      }
    }
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: Manual refresh restarts a stopped observer.
  useEffect(() => {
    if (historyMode) return;
    let needsTaskGet = true;
    let needsTranscript = true;
    return startWorkbenchPolling((isCurrent) =>
      readGate.run(async () => {
        if (!isCurrent()) return false;
        requestInFlight.current = true;
        try {
          if (needsTaskGet) {
            try {
              const result =
                await terminalRuntime.llmWorkbenchTaskGet(executionRef);
              if (!isCurrent()) return false;
              setTask(result.task);
              setObservation(result.observation);
              setDelivery(result.delivery ?? null);
              setDeliveryError(result.delivery_error?.message ?? null);
              setSummaryError(
                result.error?.message ??
                  result.observation_error?.message ??
                  null,
              );
              needsTaskGet = shouldPollTaskSummary(result);
            } catch (cause) {
              if (!isCurrent()) return false;
              setSummaryError(runtimeErrorText(cause, "读取任务摘要失败"));
              needsTaskGet = false;
            }
          }

          if (needsTranscript && isCurrent()) {
            try {
              const next = await loadWorkbenchTranscriptDelta(
                executionRef,
                transcriptRef.current,
                terminalRuntime.llmWorkbenchTaskTranscript,
                isCurrent,
              );
              if (!isCurrent()) return false;
              transcriptRef.current = next;
              setTranscript(next);
              setTranscriptError(next.error?.message ?? null);
              needsTranscript = shouldPollWorkbenchTranscript(next);
            } catch (cause) {
              if (!isCurrent()) return false;
              setTranscriptError(runtimeErrorText(cause, "读取智能体过程失败"));
              needsTranscript = false;
            }
          }
          return needsTaskGet || needsTranscript;
        } finally {
          requestInFlight.current = false;
          if (isCurrent()) setLoading(false);
        }
      }),
    );
  }, [executionRef, historyMode, readGate, refreshRevision]);

  return (
    <section
      className="workbench-agents__detail"
      aria-label="LLM 工作台任务详情"
    >
      <header className="workbench-agents__detail-header">
        <button
          type="button"
          className="workbench-agents__back-button"
          onClick={() => {
            invalidateHistoryRequest();
            onBack();
          }}
          title="返回任务列表"
          aria-label="返回任务列表"
          {...effectAttributes("press_feedback")}
        >
          <ArrowLeft size={16} aria-hidden="true" />
        </button>
        <strong>{task?.display.display_name ?? "任务过程"}</strong>
        {task ? <TaskStateBadge task={task} /> : null}
        <button
          type="button"
          className="workbench-agents__icon-button"
          aria-label="刷新任务详情"
          title="刷新任务详情"
          disabled={loading || historyLoading}
          onClick={() =>
            historyMode ? void readHistoryPage(false) : refreshDetail()
          }
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw
            className={
              loading || historyLoading ? "workbench-agents__spin" : undefined
            }
            size={15}
            aria-hidden="true"
          />
        </button>
      </header>
      <div className="workbench-agents__detail-body">
        <WorkbenchTranscript
          transcript={transcript}
          observation={observation}
          loading={loading || historyLoading}
          historyMode={historyMode}
          onContinue={() =>
            historyMode ? void readHistoryPage(false) : refreshDetail()
          }
          onReadFromBeginning={() => void readHistoryPage(true)}
          onReturnLatest={() => {
            invalidateHistoryRequest();
            setHistoryLoading(false);
            setHistoryMode(false);
            setLoading(true);
            setRefreshRevision((value) => value + 1);
          }}
        />
        {transcriptError === null ? null : (
          <p className="workbench-agents__error" role="alert">
            {transcriptError}
          </p>
        )}
        {summaryError === null ? null : (
          <p className="workbench-agents__error" role="alert">
            {summaryError}
          </p>
        )}
        {task === null ? (
          <p className="workbench-agents__empty">
            {loading ? "正在读取任务摘要" : "任务摘要不可用"}
          </p>
        ) : (
          <>
            {task.errors.length === 0 ? null : (
              <section
                className="workbench-agents__task-errors"
                aria-label="任务错误"
              >
                <h2>错误 · {task.error_count}</h2>
                {Array.from(
                  new Map(
                    task.errors.map((item) => [
                      `${item.code}:${item.sanitized_summary}`,
                      item,
                    ]),
                  ).entries(),
                ).map(([key, item]) => (
                  <p key={key} className="workbench-agents__error-block">
                    <strong>{item.code}</strong>
                    <br />
                    {item.sanitized_summary}
                  </p>
                ))}
                {task.errors_truncated ? (
                  <small>仅显示前 {task.errors.length} 条错误</small>
                ) : null}
              </section>
            )}
            {task.lifecycle_state === "terminal" ? (
              <WorkbenchDelivery delivery={delivery} error={deliveryError} />
            ) : null}
            <details className="workbench-agents__card">
              <summary>任务摘要 · {task.display.display_title}</summary>
              <dl className="workbench-agents__meta">
                <div>
                  <dt>来源</dt>
                  <dd>{taskOriginText(task)}</dd>
                </div>
                <div>
                  <dt>工作台结果</dt>
                  <dd>{taskStateText(task)}</dd>
                </div>
                <div>
                  <dt>阶段</dt>
                  <dd>
                    {task.lifecycle_state === "terminal"
                      ? "终态已发布"
                      : phaseText(task)}
                  </dd>
                </div>
                <div>
                  <dt>建立时间</dt>
                  <dd>{formatTime(task.created_at_unix_ms)}</dd>
                </div>
                <div>
                  <dt>
                    {task.finalized_at_unix_ms === null ? "已运行" : "总历时"}
                  </dt>
                  <dd>
                    {formatDuration(
                      (task.finalized_at_unix_ms ?? Date.now()) -
                        task.created_at_unix_ms,
                    )}
                  </dd>
                </div>
                <div>
                  <dt>更新时间</dt>
                  <dd>{formatTime(task.updated_at_unix_ms)}</dd>
                </div>
              </dl>
            </details>
            <details className="workbench-agents__card">
              <summary>智能体状态</summary>
              <WorkbenchAgentActivity observation={observation} task={task} />
            </details>
            <details className="workbench-agents__card">
              <summary>产物 · {task.artifact_count}</summary>
              {task.artifacts.length === 0 ? (
                <p className="workbench-agents__empty">没有公开产物</p>
              ) : (
                <ul className="workbench-agents__artifacts">
                  {task.artifacts.map((artifact) => (
                    <li key={artifact.artifact_ref}>
                      <FileText size={15} />
                      <span>
                        <strong>{artifactTypeText(artifact.media_type)}</strong>
                        <small>
                          {artifact.media_type} ·{" "}
                          {formatBytes(artifact.size_bytes)}
                        </small>
                      </span>
                    </li>
                  ))}
                </ul>
              )}
              {task.artifacts_truncated ? (
                <small>仅显示前 {task.artifacts.length} 个产物</small>
              ) : null}
            </details>
            <details className="workbench-agents__card">
              <summary>诊断标识</summary>
              <code className="workbench-agents__reference">
                {task.execution_ref}
              </code>
            </details>
          </>
        )}
      </div>
    </section>
  );
}

export function WorkbenchTranscript({
  transcript,
  observation = null,
  loading,
  historyMode = false,
  onContinue,
  onReadFromBeginning,
  onReturnLatest,
}: Readonly<{
  transcript: WorkbenchTranscriptState;
  observation?: LlmWorkbenchTaskObservation | null;
  loading: boolean;
  historyMode?: boolean;
  onContinue?: () => void;
  onReadFromBeginning?: () => void;
  onReturnLatest?: () => void;
}>) {
  const [selectedAgentRef, setSelectedAgentRef] = useState<string>("all");
  const [windowOffset, setWindowOffset] = useState(0);
  const entries = useMemo(
    () => buildWorkbenchTranscriptEntries(transcript.events),
    [transcript.events],
  );
  const allAgentOptions = useMemo(
    () => transcriptAgentOptions(transcript.events, observation),
    [transcript.events, observation],
  );
  const agentOptions = allAgentOptions.slice(0, TRANSCRIPT_AGENT_OPTION_LIMIT);
  const effectiveAgentRef =
    selectedAgentRef === "all" ||
    agentOptions.some((agent) => agent.ref === selectedAgentRef)
      ? selectedAgentRef
      : "all";
  const filteredEntries =
    effectiveAgentRef === "all"
      ? entries
      : entries.filter((entry) => entry.event.agent_ref === effectiveAgentRef);
  const maximumWindowOffset = Math.max(
    0,
    Math.ceil(filteredEntries.length / TRANSCRIPT_WINDOW_SIZE) - 1,
  );
  const effectiveWindowOffset = Math.min(windowOffset, maximumWindowOffset);
  const windowEnd = Math.max(
    0,
    filteredEntries.length - effectiveWindowOffset * TRANSCRIPT_WINDOW_SIZE,
  );
  const windowStart = Math.max(0, windowEnd - TRANSCRIPT_WINDOW_SIZE);
  const visibleEntries = filteredEntries.slice(windowStart, windowEnd);
  const historyMessage =
    transcript.disposition === "not_found"
      ? "任务记录不存在或已被清理，无法读取运行过程。"
      : transcript.resetRequired
        ? "运行历史已重置；先前读取的记录已失效，当前仅显示后端仍保留的真实记录。"
        : transcript.historyState === "cleaned"
          ? "逐步历史已清理；这里只显示仍被保留的真实记录。"
          : transcript.historyState === "unavailable"
            ? "此任务没有可读取的安全过程记录。"
            : null;
  return (
    <section
      className="workbench-agents__transcript"
      aria-label="智能体实际运行过程"
    >
      <h2>
        实际运行过程
        <span>
          {entries.length} 条
          {entries.length === transcript.events.length
            ? ""
            : ` · ${transcript.events.length} 段`}
        </span>
      </h2>
      {agentOptions.length <= 1 ? null : (
        <label className="workbench-agents__transcript-agent-filter">
          <span>查看智能体</span>
          <select
            value={effectiveAgentRef}
            onChange={(event) => {
              setSelectedAgentRef(event.currentTarget.value);
              setWindowOffset(0);
            }}
          >
            <option value="all">全部智能体</option>
            {agentOptions.map((agent) => (
              <option key={agent.ref} value={agent.ref}>
                {agent.role === "main" ? "主智能体" : "子智能体"} · {agent.name}
              </option>
            ))}
            {allAgentOptions.length <= agentOptions.length ? null : (
              <option disabled>
                另有 {allAgentOptions.length - agentOptions.length} 个智能体
              </option>
            )}
          </select>
        </label>
      )}
      {historyMessage === null ? null : (
        <p className="workbench-agents__history-notice">
          <History size={14} aria-hidden="true" />
          {historyMessage}
        </p>
      )}
      {transcript.evictedPrefixCount > 0 ? (
        <p className="workbench-agents__history-notice">
          <History size={14} aria-hidden="true" />
          当前内存窗口已淘汰较早的 {transcript.evictedPrefixCount} 条记录；
          未清理前可从头分页回读。
        </p>
      ) : null}
      <div className="workbench-agents__transcript-read-actions">
        {!historyMode &&
        transcript.historyState === "live" &&
        (transcript.evictedPrefixCount > 0 ||
          transcript.disposition === "final") ? (
          <button
            type="button"
            disabled={loading || onReadFromBeginning === undefined}
            onClick={onReadFromBeginning}
          >
            <History size={14} aria-hidden="true" />
            从头回读
          </button>
        ) : null}
        {historyMode ? (
          <button
            type="button"
            disabled={loading || onReturnLatest === undefined}
            onClick={onReturnLatest}
          >
            <ChevronRight size={14} aria-hidden="true" />
            返回最新
          </button>
        ) : null}
        {transcript.historyState === "live" && !transcript.caughtUp ? (
          <button
            type="button"
            disabled={loading || onContinue === undefined}
            onClick={onContinue}
          >
            <ChevronDown size={14} aria-hidden="true" />
            {loading ? "正在读取后续过程" : "继续读取后续过程"}
          </button>
        ) : null}
      </div>
      {filteredEntries.length === 0 ? (
        <p className="workbench-agents__empty">
          {transcript.events.length > 0
            ? "该智能体尚未产生可展示的运行消息"
            : loading
              ? "正在读取安全过程记录"
              : transcript.historyState === "cleaned"
                ? "逐步历史已清理，未保留可展示事件"
                : transcript.historyState === "unavailable"
                  ? "没有可展示的运行消息"
                  : "尚未产生可展示的运行消息"}
        </p>
      ) : (
        <>
          <TranscriptWindowNavigation
            position="before"
            hiddenEarlier={windowStart}
            hiddenLater={filteredEntries.length - windowEnd}
            onEarlier={() => setWindowOffset(effectiveWindowOffset + 1)}
            onLater={() =>
              setWindowOffset(Math.max(0, effectiveWindowOffset - 1))
            }
          />
          <ol className="workbench-agents__transcript-list" aria-live="polite">
            {visibleEntries.map((entry) => (
              <WorkbenchTranscriptEvent key={entry.key} entry={entry} />
            ))}
          </ol>
          <TranscriptWindowNavigation
            position="after"
            hiddenEarlier={windowStart}
            hiddenLater={filteredEntries.length - windowEnd}
            onEarlier={() => setWindowOffset(effectiveWindowOffset + 1)}
            onLater={() =>
              setWindowOffset(Math.max(0, effectiveWindowOffset - 1))
            }
          />
        </>
      )}
    </section>
  );
}

type WorkbenchTranscriptEntry = Readonly<{
  key: string;
  event: LlmWorkbenchTranscriptEvent;
  summary: string;
  loadedChunks: number;
  expectedChunks: number;
  sourceTruncated: boolean;
}>;

export function buildWorkbenchTranscriptEntries(
  events: readonly LlmWorkbenchTranscriptEvent[],
): readonly WorkbenchTranscriptEntry[] {
  const entries: WorkbenchTranscriptEntry[] = [];
  const chunkGroups = new Map<
    string,
    {
      firstEvent: LlmWorkbenchTranscriptEvent;
      chunks: Map<number, string>;
      expectedChunks: number;
    }
  >();
  for (const event of events) {
    const chunk = transcriptChunkIdentity(event);
    if (chunk === null) {
      entries.push({
        key: event.event_id,
        event,
        summary: event.summary,
        loadedChunks: 1,
        expectedChunks: 1,
        sourceTruncated: event.summary_truncated,
      });
      continue;
    }
    const existing = chunkGroups.get(chunk.key);
    if (existing === undefined) {
      chunkGroups.set(chunk.key, {
        firstEvent: event,
        chunks: new Map([[chunk.index, event.summary]]),
        expectedChunks: chunk.count,
      });
      entries.push({
        key: chunk.key,
        event,
        summary: "",
        loadedChunks: 0,
        expectedChunks: chunk.count,
        sourceTruncated: false,
      });
    } else {
      existing.chunks.set(chunk.index, event.summary);
      existing.expectedChunks = Math.max(existing.expectedChunks, chunk.count);
    }
  }
  return entries.map((entry) => {
    const group = chunkGroups.get(entry.key);
    if (group === undefined) return entry;
    const orderedChunks = [...group.chunks.entries()].sort(
      ([left], [right]) => left - right,
    );
    return {
      ...entry,
      event: group.firstEvent,
      summary: orderedChunks.map(([, summary]) => summary).join(""),
      loadedChunks: orderedChunks.length,
      expectedChunks: group.expectedChunks,
    };
  });
}

function transcriptChunkIdentity(event: LlmWorkbenchTranscriptEvent): Readonly<{
  key: string;
  index: number;
  count: number;
}> | null {
  const facts = new Map(event.facts.map((fact) => [fact.key, fact.value]));
  const turnIndex = facts.get("turn_index");
  const contentKind = facts.get("content_kind");
  const chunkIndex = facts.get("chunk_index");
  const chunkCount = facts.get("chunk_count");
  const runtimeGeneration = facts.get("runtime_generation");
  if (
    typeof turnIndex !== "number" ||
    typeof contentKind !== "string" ||
    typeof chunkIndex !== "number" ||
    typeof chunkCount !== "number" ||
    !Number.isSafeInteger(chunkIndex) ||
    !Number.isSafeInteger(chunkCount) ||
    chunkIndex < 0 ||
    chunkCount < 1 ||
    chunkIndex >= chunkCount
  ) {
    return null;
  }
  return {
    key: [
      "child-turn",
      event.agent_ref ?? "unknown",
      typeof runtimeGeneration === "number" ? runtimeGeneration : "unknown",
      turnIndex,
      contentKind,
    ].join(":"),
    index: chunkIndex,
    count: chunkCount,
  };
}

function transcriptAgentOptions(
  events: readonly LlmWorkbenchTranscriptEvent[],
  observation: LlmWorkbenchTaskObservation | null,
): readonly Readonly<{ ref: string; name: string; role: "main" | "child" }>[] {
  const mainRef = observation?.main_agent?.agent_ref ?? null;
  const agents = new Map<
    string,
    Readonly<{ ref: string; name: string; role: "main" | "child" }>
  >();
  for (const event of events) {
    const ref = event.agent_ref;
    const name = event.agent_name?.trim();
    if (!ref || !name || agents.has(ref)) continue;
    agents.set(ref, {
      ref,
      name,
      role: ref === mainRef ? "main" : "child",
    });
  }
  return [...agents.values()];
}

function TranscriptWindowNavigation({
  position,
  hiddenEarlier,
  hiddenLater,
  onEarlier,
  onLater,
}: Readonly<{
  position: "before" | "after";
  hiddenEarlier: number;
  hiddenLater: number;
  onEarlier: () => void;
  onLater: () => void;
}>) {
  if (hiddenEarlier === 0 && hiddenLater === 0) return null;
  return (
    <nav
      className="workbench-agents__transcript-window-nav"
      data-position={position}
      aria-label="运行过程分段浏览"
    >
      {hiddenEarlier === 0 ? null : (
        <button type="button" onClick={onEarlier}>
          <ChevronLeft size={13} aria-hidden="true" />
          较早一段 · {hiddenEarlier} 条
        </button>
      )}
      {hiddenLater === 0 ? null : (
        <button type="button" onClick={onLater}>
          较新一段 · {hiddenLater} 条
          <ChevronRight size={13} aria-hidden="true" />
        </button>
      )}
    </nav>
  );
}

function WorkbenchTranscriptEvent({
  entry,
}: Readonly<{ entry: WorkbenchTranscriptEntry }>) {
  const event = entry.event;
  const tone = transcriptEventTone(event);
  const agentName = event.agent_name?.trim() || null;
  const toolName = transcriptFactString(event, "tool_name", "tool_ref");
  return (
    <li className="workbench-agents__transcript-event" data-tone={tone}>
      <span className="workbench-agents__transcript-marker" aria-hidden="true">
        <TranscriptEventIcon kind={event.kind} />
      </span>
      <article>
        <header>
          <strong>{agentName ?? transcriptKindText(event.kind)}</strong>
          {agentName === null ? null : (
            <span>{transcriptKindText(event.kind)}</span>
          )}
          {event.kind === "tool" && toolName !== null ? (
            <span className="workbench-agents__transcript-tool-name">
              {toolName}
            </span>
          ) : null}
          <span>{statusText(event.status)}</span>
          <time>{formatTime(event.occurred_at_unix_ms)}</time>
        </header>
        {event.agent_ref ? (
          <p className="workbench-agents__transcript-context">
            {event.agent_ref}
          </p>
        ) : null}
        <TranscriptExpandableText value={entry.summary} />
        {entry.expectedChunks > 1 ? (
          <p className="workbench-agents__transcript-chunks">
            已载入 {entry.loadedChunks}/{entry.expectedChunks} 段
            {entry.loadedChunks < entry.expectedChunks
              ? "；后续段仍在运行过程分页中"
              : ""}
          </p>
        ) : null}
        {entry.sourceTruncated ? (
          <p className="workbench-agents__transcript-truncated">
            <AlertTriangle size={13} aria-hidden="true" />
            此条记录在来源端已截断，没有可继续读取的正文
          </p>
        ) : null}
        {event.facts.length === 0 ? null : (
          <TranscriptFacts facts={event.facts} />
        )}
      </article>
    </li>
  );
}

function transcriptFactString(
  event: LlmWorkbenchTranscriptEvent,
  ...keys: readonly string[]
): string | null {
  for (const key of keys) {
    const value = event.facts.find((fact) => fact.key === key)?.value;
    if (typeof value === "string" && value.trim()) return value.trim();
  }
  return null;
}

function TranscriptExpandableText({ value }: Readonly<{ value: string }>) {
  const [segmentIndex, setSegmentIndex] = useState<number | null>(null);
  if (value.length <= TRANSCRIPT_PREVIEW_CHARACTERS) {
    return <p className="workbench-agents__transcript-content">{value}</p>;
  }
  const segmentCount = Math.ceil(
    value.length / TRANSCRIPT_TEXT_SEGMENT_CHARACTERS,
  );
  if (segmentIndex === null) {
    return (
      <button
        type="button"
        className="workbench-agents__transcript-expand"
        onClick={() => setSegmentIndex(0)}
        aria-label="展开此条运行消息"
      >
        <span>{summaryPreview(value)}</span>
        <ChevronDown size={14} aria-hidden="true" />
      </button>
    );
  }
  const start = segmentIndex * TRANSCRIPT_TEXT_SEGMENT_CHARACTERS;
  const segment = value.slice(
    start,
    start + TRANSCRIPT_TEXT_SEGMENT_CHARACTERS,
  );
  return (
    <div className="workbench-agents__transcript-expanded">
      <p className="workbench-agents__transcript-content">{segment}</p>
      <div>
        <button
          type="button"
          disabled={segmentIndex === 0}
          onClick={() => setSegmentIndex(Math.max(0, segmentIndex - 1))}
          aria-label="上一段正文"
          title="上一段正文"
        >
          <ChevronLeft size={13} aria-hidden="true" />
        </button>
        <span>
          {segmentIndex + 1}/{segmentCount}
        </span>
        <button
          type="button"
          disabled={segmentIndex + 1 >= segmentCount}
          onClick={() =>
            setSegmentIndex(Math.min(segmentCount - 1, segmentIndex + 1))
          }
          aria-label="下一段正文"
          title="下一段正文"
        >
          <ChevronRight size={13} aria-hidden="true" />
        </button>
        <button
          type="button"
          onClick={() => setSegmentIndex(null)}
          aria-label="收起此条运行消息"
          title="收起"
        >
          <ChevronUp size={13} aria-hidden="true" />
        </button>
      </div>
    </div>
  );
}

function TranscriptFacts({
  facts,
}: Readonly<{ facts: LlmWorkbenchTranscriptEvent["facts"] }>) {
  const [open, setOpen] = useState(false);
  return (
    <section className="workbench-agents__transcript-facts">
      <button type="button" onClick={() => setOpen((value) => !value)}>
        {open ? <ChevronUp size={13} /> : <ChevronDown size={13} />}
        运行详情 · {facts.length} 项
      </button>
      {open ? (
        <dl>
          {facts.map((fact) => (
            <div key={fact.key}>
              <dt>{factKeyText(fact.key)}</dt>
              <dd>{factValueText(fact.key, fact.value)}</dd>
            </div>
          ))}
        </dl>
      ) : null}
    </section>
  );
}

function TranscriptEventIcon({
  kind,
}: Readonly<{ kind: LlmWorkbenchTranscriptEvent["kind"] }>) {
  if (kind === "assistant" || kind === "provider")
    return <MessageSquare size={13} />;
  if (kind === "tool") return <Wrench size={13} />;
  if (kind === "child") return <GitBranch size={13} />;
  if (kind === "error") return <AlertTriangle size={13} />;
  if (kind === "terminal") return <CheckCircle2 size={13} />;
  if (kind === "history") return <History size={13} />;
  return <Bot size={13} />;
}

export function WorkbenchAgentActivity({
  observation,
  task,
}: Readonly<{
  observation: LlmWorkbenchTaskObservation | null;
  task?: LlmWorkbenchTaskSummary;
}>) {
  if (observation === null) {
    return <p className="workbench-agents__empty">智能体状态尚未确认</p>;
  }
  const main = observation.main_agent;
  return (
    <section className="workbench-agents__activity" aria-label="智能体工作情况">
      <h2>主智能体</h2>
      {main === null ? (
        <p className="workbench-agents__empty">没有主智能体状态记录</p>
      ) : (
        <div className="workbench-agents__activity-row">
          <Bot size={16} aria-hidden="true" />
          <strong>{main.display_name}</strong>
          <span>
            {task?.lifecycle_state === "terminal"
              ? taskStateText(task)
              : agentStateText(main.logical_state)}
          </span>
          <span>
            会话：
            {main.session_state === null && task?.lifecycle_state === "terminal"
              ? "历史会话状态未保留"
              : agentStateText(main.session_state)}
          </span>
        </div>
      )}
      <h2>子智能体 · {observation.child_assignments}</h2>
      <p className="workbench-agents__empty">
        已返回结果：{observation.child_results}
      </p>
      {observation.child_assignments === 0 ? (
        <p className="workbench-agents__empty">没有子智能体</p>
      ) : (
        <ul className="workbench-agents__child-list">
          {observation.children.map((child) => (
            <li key={child.agent_ref}>
              <div className="workbench-agents__activity-row">
                <Bot size={15} aria-hidden="true" />
                <strong>{child.display_name}</strong>
                <span>{agentStateText(child.work_disposition)}</span>
                {child.updated_at_unix_ms === null ? null : (
                  <time>{formatTime(child.updated_at_unix_ms)}</time>
                )}
              </div>
              <dl className="workbench-agents__meta">
                <div>
                  <dt>交付</dt>
                  <dd>{agentStateText(child.delivery_state)}</dd>
                </div>
                <div>
                  <dt>资源</dt>
                  <dd>{agentStateText(child.resource_state)}</dd>
                </div>
                <div>
                  <dt>主智能体审查</dt>
                  <dd>{agentStateText(child.parent_review)}</dd>
                </div>
              </dl>
              {child.report_missing ? (
                <p className="workbench-agents__error-block">
                  子智能体报告缺失
                </p>
              ) : null}
            </li>
          ))}
        </ul>
      )}
      {observation.children_truncated ? (
        <p className="workbench-agents__empty">
          当前显示 {observation.children.length}/{observation.child_assignments}{" "}
          个子智能体
        </p>
      ) : null}
    </section>
  );
}

function transcriptKindText(kind: LlmWorkbenchTranscriptEvent["kind"]): string {
  return {
    lifecycle: "任务状态",
    assistant: "智能体消息",
    provider: "模型响应",
    tool: "工具调用",
    child: "子智能体",
    error: "错误",
    terminal: "终态结果",
    history: "历史状态",
  }[kind];
}

function transcriptEventTone(
  event: LlmWorkbenchTranscriptEvent,
): "neutral" | "success" | "warning" | "danger" {
  const status = event.status.toLowerCase();
  if (
    event.kind === "error" ||
    /(fail|error|denied|dropped|blocked|cancel)/u.test(status)
  ) {
    return "danger";
  }
  if (/(warn|partial|retry|waiting|pending)/u.test(status)) return "warning";
  if (
    event.kind === "terminal" ||
    /(complete|success|accepted|consumed|released|ok)/u.test(status)
  ) {
    return "success";
  }
  return "neutral";
}

function statusText(status: string): string {
  const normalized = status.trim();
  return normalized === "" ? "状态未确认" : agentStateText(normalized);
}

function summaryPreview(summary: string): string {
  const normalized = summary.replace(/\s+/gu, " ").trim();
  return normalized.length <= 180
    ? normalized
    : `${normalized.slice(0, 180)}...`;
}

function factKeyText(key: string): string {
  const labels: Record<string, string> = {
    tool_name: "工具",
    correction_ordinal: "协议修正次数",
    failure_category: "失败类别",
    field_hints: "字段提示",
    failure_class: "失败类型",
    failure_code: "失败代码",
    retryable: "可重试",
    next_actions: "后续动作",
    stop_conditions: "停止条件",
    child_allocations: "子任务分配",
    child_result_reviews: "子任务审查",
    tool_descriptor_ref: "工具标识",
    generation: "步骤代次",
    attempt_state: "调用状态",
    disposition: "处置结果",
    outcome_known: "结果已确认",
    executed: "已执行",
    effect: "执行效果",
    detail_available: "详情可用",
    source_count: "来源数",
    document_heading: "文档标题",
    direct_read_limitation: "直接读取限制",
    terminal_disposition: "终态结果",
    report_missing: "报告缺失",
    recommendations: "建议",
    unresolved: "未解决事项",
    history_state: "历史状态",
    parent_review: "主智能体审查",
    acceptance_verified: "验收已核对",
    evidence_verified: "证据已核对",
    self_review_verified: "自检已核对",
    command: "命令",
    result: "结果",
    outcome: "结果",
    error_code: "错误码",
    child_agent: "子智能体",
    task_name: "任务",
    artifact: "产物",
    duration_ms: "耗时（毫秒）",
    runtime_generation: "运行代次",
    turn_index: "对话轮次",
    content_kind: "内容类型",
    chunk_index: "当前分段",
    chunk_count: "分段总数",
    action: "本轮动作",
    tool_ref: "工具标识",
    request_kind: "请求类型",
  };
  return labels[key] ?? key;
}

function factValueText(key: string, value: string | number | boolean): string {
  if (typeof value === "boolean") return value ? "是" : "否";
  if (typeof value === "number") return String(value);
  if (/(?:state|disposition|review)$/u.test(key) || key === "history_state") {
    return agentStateText(value);
  }
  return value;
}

function taskOriginText(task: LlmWorkbenchTaskSummary): string {
  if (task.task_port_ref === "port:llm-workbench-resource-structure-v2") {
    return "资源管理器";
  }
  const labels = {
    workbench_user: "工作台",
    beichen: "北辰中枢",
    module: "模块",
    component: "组件",
    legacy_adapter: "兼容入口",
  };
  return labels[task.origin_kind] ?? "来源未确认";
}

function agentStateText(state: string | null): string {
  if (state === null) return "未确认";
  const labels: Record<string, string> = {
    active: "进行中",
    final: "已结束",
    started: "已开始",
    succeeded: "成功",
    warning: "需注意",
    unavailable: "不可用",
    source_unavailable: "来源不可用",
    detail_unavailable: "详情不可用",
    cleaned: "历史已清理",
    not_found: "未找到",
    invoked: "已调用",
    requested: "已请求",
    progress: "进行中",
    step_prepared: "步骤已就绪",
    reserved: "已预留",
    ready: "就绪",
    running: "运行中",
    waiting: "等待中",
    cancelling: "取消中",
    finalizing: "收尾中",
    terminal: "已结束",
    created: "已建立",
    leased: "已分配",
    releasing: "释放中",
    released: "已释放",
    lost: "已丢失",
    starting: "启动中",
    reporting: "回报中",
    completed: "已完成",
    failed: "失败",
    cancelled: "已取消",
    none: "尚未交付",
    committed: "已提交",
    notified: "已通知",
    consumed: "已接收",
    reconciled: "已核对",
    pending: "待审查",
    accepted: "已采纳",
    partially_accepted: "部分采纳",
    rejected: "未采纳",
    no_longer_needed: "不再需要",
    not_reviewed_due_fuse: "熔断后未审查",
  };
  return labels[state] ?? state;
}

export function taskStateText(task: LlmWorkbenchTaskSummary): string {
  if (task.lifecycle_state !== "terminal") return phaseText(task);
  if (!task.terminal_disposition) return "终态结果未确认";
  return {
    completed: "工作台完成",
    failed: "执行失败",
    blocked: "受阻结束",
    cancelled: "已取消",
  }[task.terminal_disposition];
}

function phaseText(task: LlmWorkbenchTaskSummary): string {
  const labels: Record<string, string> = {
    queued: "排队中",
    active: "运行中",
    waiting_for_beichen: "等待北辰回应",
    cancelling: "取消中",
    finalizing: "正在收尾",
    initializing: "初始化",
    planning: "规划中",
    executing: "执行中",
    reviewing: "自检中",
    reconciling: "核对结果",
  };
  const state =
    task.lifecycle_state === "active"
      ? (task.phase ?? "active")
      : task.lifecycle_state;
  return labels[state] ?? "状态未确认";
}

function TaskStateBadge({ task }: Readonly<{ task: LlmWorkbenchTaskSummary }>) {
  return (
    <span
      className="workbench-agents__state"
      data-state={task.terminal_disposition ?? task.lifecycle_state}
    >
      {taskStateText(task)}
    </span>
  );
}

export function WorkbenchDelivery({
  delivery,
  error,
}: Readonly<{
  delivery: LlmWorkbenchTaskDelivery | null;
  error: string | null;
}>) {
  return (
    <section className="workbench-agents__card" aria-label="终态报告交付">
      <h2>终态报告交付</h2>
      <p
        className={
          delivery?.state === "dropped"
            ? "workbench-agents__error-block"
            : "workbench-agents__delivery"
        }
      >
        {delivery === null
          ? "交付状态未确认"
          : {
              pending: "等待接收方确认",
              accepted: "接收方已确认报告",
              dropped: "接收方已丢弃报告",
            }[delivery.state]}
        {delivery?.acknowledged_at_unix_ms ? (
          <time>{formatTime(delivery.acknowledged_at_unix_ms)}</time>
        ) : null}
      </p>
      {delivery?.reason ? (
        <p className="workbench-agents__error-block">{delivery.reason}</p>
      ) : null}
      {error ? (
        <p className="workbench-agents__error" role="alert">
          {error}
        </p>
      ) : null}
      {delivery?.result_summary ? (
        <details>
          <summary>
            工作台返回摘要
            {delivery.result_summary_truncated ? "（已截断）" : ""}
          </summary>
          <pre className="workbench-agents__result-summary">
            {delivery.result_summary}
          </pre>
        </details>
      ) : null}
    </section>
  );
}

function formatDuration(milliseconds: number): string {
  const seconds = Math.max(0, Math.floor(milliseconds / 1000));
  if (seconds < 60) return `${seconds} 秒`;
  if (seconds < 3600)
    return `${Math.floor(seconds / 60)} 分 ${seconds % 60} 秒`;
  return `${Math.floor(seconds / 3600)} 小时 ${Math.floor((seconds % 3600) / 60)} 分`;
}
function formatBytes(bytes: number): string {
  return bytes < 1024
    ? `${bytes} B`
    : bytes < 1024 * 1024
      ? `${(bytes / 1024).toFixed(1)} KiB`
      : `${(bytes / 1024 / 1024).toFixed(1)} MiB`;
}
function artifactTypeText(mediaType: string): string {
  if (mediaType === "application/vnd.yichen.output-projection+json")
    return "执行输出记录";
  if (mediaType === "application/vnd.yichen.provider-result+json")
    return "模型响应记录";
  return "任务产物";
}

function formatTime(unixMs: number): string {
  if (!Number.isFinite(unixMs) || unixMs <= 0) return "--:--:--";
  return new Intl.DateTimeFormat("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(new Date(unixMs));
}
