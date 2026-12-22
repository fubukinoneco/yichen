import {
  BookOpenText,
  GraduationCap,
  ListChecks,
  RefreshCw,
  Settings2,
  Unplug,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  failureCode,
  invalidWorkspaceResponse,
  unconfirmedWorkspaceResponse,
} from "../../platform/resource-index-workspace-runtime.js";
import { useIndexCatalogRefresh } from "./index-workspace/catalog-change.js";
import { useSettingsDirtyNotification } from "./index-workspace/profile-data.js";
import {
  useWorkList,
  WorkListPager,
  WorkListSearch,
} from "./index-workspace/work-list-controls.js";
import {
  isActiveKnowledgeTask,
  type KnowledgeEntry,
  type KnowledgeSourceKind,
  type KnowledgeSourceRef,
  type KnowledgeSourceResult,
  type KnowledgeTask,
  type KnowledgeTaskKind,
  type KnowledgeWorkspace,
  knowledgeDiagnostic,
  knowledgeSourceKey,
  loadKnowledgeWorkspace,
  startKnowledgeTask,
} from "./resource-knowledge/port.js";
import { useKnowledgeProfile } from "./resource-knowledge/profile.js";
import { KnowledgeSettingsPage } from "./resource-knowledge/settings.js";
import {
  KnowledgeEntries,
  KnowledgeEntryDetails,
  KnowledgeSourceList,
} from "./resource-knowledge/tables.js";
import "./index-workspace/workspace-tabs.css";
import "./resource-knowledge/workspace.css";

const tabs = [
  { id: "learning", label: "学习材料" },
  { id: "temporary", label: "临时知识库" },
  { id: "formal", label: "正式知识库" },
  { id: "settings", label: "学习设置" },
] as const;
const phases: Record<KnowledgeTask["phase"], string> = {
  queued: "排队中",
  running: "处理中",
  completed: "已完成",
  failed: "失败",
  interrupted: "已中断",
  unconfirmed: "结果未确认",
};
const taskNames: Record<KnowledgeTaskKind, string> = {
  learn: "学习",
  internalize: "内化整理",
};
const sourceResultLabels: Record<KnowledgeSourceResult["status"], string> = {
  learned: "本次已学习",
  failed: "本次未完成",
  unconfirmed: "本次结果未确认",
};
const sourceKinds = ["local", "external"] as const;
const taskPhase = (task: KnowledgeTask) =>
  task.beichen_phase === "waiting_for_confirmation"
    ? "等待北辰中枢（AI）确认"
    : task.beichen_phase === "waiting_for_input"
      ? "等待北辰中枢（AI）输入"
      : phases[task.phase];

type KnowledgeTab = (typeof tabs)[number]["id"];

function useKnowledgeWorkspace(active: boolean) {
  const [workspace, setWorkspace] = useState<KnowledgeWorkspace | null>(null);
  const [loading, setLoading] = useState(true);
  const [readError, setReadError] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const [readRevision, setReadRevision] = useState(0);
  // A late source listing is not manual reconciliation of an unknown submit.
  const [sourceRevision, setSourceRevision] = useState(0);
  useIndexCatalogRefresh(() => setSourceRevision((value) => value + 1));

  useEffect(() => {
    if (!active) return;
    let current = true;
    let timer: number | undefined;
    let generation = 0;
    async function read() {
      const request = ++generation;
      window.clearTimeout(timer);
      try {
        const data = await loadKnowledgeWorkspace();
        if (!current || request !== generation) return;
        setWorkspace(data);
        setReadError(null);
        setReadRevision(revision);
        if (data.tasks.some(isActiveKnowledgeTask))
          timer = window.setTimeout(() => {
            if (!document.hidden) void read();
          }, 5000);
      } catch (error) {
        if (current && request === generation) setReadError(failureCode(error));
      } finally {
        if (current && request === generation) setLoading(false);
      }
    }
    setLoading(true);
    void read();
    const onVisibilityChange = () => {
      window.clearTimeout(timer);
      if (!document.hidden) void read();
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      current = false;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [active, revision, sourceRevision]);

  return {
    workspace,
    loading,
    readError,
    readRevision,
    refresh: () => setRevision((value) => value + 1),
  };
}

function TaskActivity({
  workspace,
}: Readonly<{ workspace: KnowledgeWorkspace }>) {
  const titleId = useId();
  const { tasks, sources } = workspace;
  const titles = useMemo(
    () =>
      new Map(
        sourceKinds.flatMap((kind) =>
          sources[kind].rows.map(
            (row) => [knowledgeSourceKey(kind, row.id), row.title] as const,
          ),
        ),
      ),
    [sources],
  );
  const terms = useCallback(
    (task: KnowledgeTask) => [
      taskNames[task.kind],
      taskPhase(task),
      task.id,
      task.error,
      ...(task.source_results?.map(
        (result) =>
          titles.get(knowledgeSourceKey(result.origin, result.id)) ?? result.id,
      ) ?? []),
    ],
    [titles],
  );
  const { query, changeQuery, rows, pager } = useWorkList(tasks, terms, 5);
  if (tasks.length === 0) return null;
  return (
    <section className="resource-knowledge__activity" aria-labelledby={titleId}>
      <header className="resource-knowledge__section-header">
        <h2 id={titleId}>知识库任务</h2>
        <WorkListSearch
          label="筛选知识库任务"
          value={query}
          onQuery={changeQuery}
        />
      </header>
      {rows.length ? (
        <ul className="resource-knowledge__jobs" aria-labelledby={titleId}>
          {rows.map((task) => (
            <li key={task.id}>
              <strong>{taskNames[task.kind]}</strong>
              <span data-phase={task.phase}>{taskPhase(task)}</span>
              {task.error && (
                <small>{knowledgeDiagnostic("任务未完成。", task.error)}</small>
              )}
              <details className="resource-knowledge__task-details">
                <summary>
                  {task.source_results?.length
                    ? `逐项结果（${task.source_results.length}）`
                    : "任务详情"}
                </summary>
                <div>
                  任务编号 <code>{task.id}</code>
                </div>
                {task.beichen_run_id && (
                  <div>
                    北辰中枢（AI）运行编号 <code>{task.beichen_run_id}</code>
                  </div>
                )}
                {task.source_results?.length ? (
                  <ul>
                    {task.source_results.map((result) => {
                      const key = knowledgeSourceKey(result.origin, result.id);
                      return (
                        <li key={key}>
                          <span>
                            {result.origin === "local" ? "本地" : "外部"}：
                            {titles.get(key) ?? result.id}
                          </span>
                          <strong data-result={result.status}>
                            {sourceResultLabels[result.status] ?? "状态未知"}
                          </strong>
                          {result.reason && <small>{result.reason}</small>}
                        </li>
                      );
                    })}
                  </ul>
                ) : null}
              </details>
            </li>
          ))}
        </ul>
      ) : (
        <p className="resource-knowledge__empty">没有匹配的任务。</p>
      )}
      <WorkListPager {...pager} label="知识库任务分页" unit="条" />
    </section>
  );
}

function selectedSources(
  workspace: KnowledgeWorkspace | null,
  selected: ReadonlySet<string>,
): KnowledgeSourceRef[] {
  if (!workspace || selected.size === 0) return [];
  return sourceKinds.flatMap((kind) => {
    const table = workspace.sources[kind];
    if (table.state !== "ready") return [];
    return table.rows
      .filter(
        (row) =>
          row.supported && selected.has(knowledgeSourceKey(kind, row.id)),
      )
      .map(({ id }) => ({ kind, id }));
  });
}

export function ResourceKnowledgePage({
  initialTab = "learning",
  onSettingsDirtyChange,
}: Readonly<{
  initialTab?: KnowledgeTab;
  onSettingsDirtyChange?: (dirty: boolean) => void;
}> = {}) {
  const titleId = useId();
  const [tab, setTab] = useState<KnowledgeTab>(initialTab);
  const [selected, setSelected] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [openedEntry, setOpenedEntry] = useState<KnowledgeEntry | null>(null);
  const [posting, setPosting] = useState<KnowledgeTaskKind | null>(null);
  const inflight = useRef(false);
  const [lastTask, setLastTask] = useState<Readonly<{
    kind: KnowledgeTaskKind;
    id: string;
  }> | null>(null);
  const [postError, setPostError] = useState<string | null>(null);
  const [unconfirmedAt, setUnconfirmedAt] = useState<number | null>(null);
  const { workspace, loading, readError, readRevision, refresh } =
    useKnowledgeWorkspace(tab !== "settings");
  const profile = useKnowledgeProfile(tab === "settings");
  useSettingsDirtyNotification(profile.dirty, onSettingsDirtyChange);
  const sources = selectedSources(workspace, selected);
  const pendingCount =
    workspace?.temporary.state === "ready"
      ? workspace.temporary.pending_count
      : undefined;
  const workspaceBusy = workspace?.tasks.some(isActiveKnowledgeTask);
  const unreconciledInternalization = workspace?.tasks.some(
    (task) => task.kind === "internalize" && task.phase === "unconfirmed",
  );
  const routeReady =
    workspace?.route.state === "ready" && workspace.route.kind === "beichen";
  const entriesRevision = `${readRevision}:${workspace?.tasks.map(({ id, phase }) => `${id}:${phase}`).join("|") ?? ""}`;
  const writesPaused = unconfirmedAt === readRevision || readError !== null;

  function toggleSource(kind: KnowledgeSourceKind, id: string) {
    const key = knowledgeSourceKey(kind, id);
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  async function submit(kind: KnowledgeTaskKind) {
    if (
      inflight.current ||
      !routeReady ||
      writesPaused ||
      loading ||
      workspaceBusy ||
      (kind === "learn"
        ? sources.length === 0
        : !pendingCount || unreconciledInternalization)
    )
      return;
    inflight.current = true;
    setPosting(kind);
    setPostError(null);
    setLastTask(null);
    setUnconfirmedAt(null);
    try {
      const id = await startKnowledgeTask(kind, sources);
      setLastTask({ kind, id });
      if (kind === "learn") {
        setSelected((current) => {
          const next = new Set(current);
          for (const source of sources)
            next.delete(knowledgeSourceKey(source.kind, source.id));
          return next;
        });
      }
      refresh();
    } catch (error) {
      const code = failureCode(error);
      const unknown =
        code === unconfirmedWorkspaceResponse ||
        code === invalidWorkspaceResponse;
      if (unknown) setUnconfirmedAt(readRevision);
      setPostError(
        knowledgeDiagnostic(
          unknown
            ? "未能确认任务是否提交，请先刷新查看任务记录。"
            : `无法提交${taskNames[kind]}任务。`,
          code,
        ),
      );
    } finally {
      inflight.current = false;
      setPosting(null);
    }
  }

  return (
    <section
      className="resource-knowledge resource-table-page"
      aria-labelledby={titleId}
      data-page="knowledgeBase"
    >
      <nav className="resource-workspace-tabs" aria-label="知识库子页面">
        {tabs.map(({ id, label }) => (
          <button
            key={id}
            type="button"
            className={tab === id ? "is-active" : undefined}
            aria-current={tab === id ? "page" : undefined}
            aria-label={label}
            onClick={() => setTab(id)}
          >
            {id === "settings" && <Settings2 size={15} aria-hidden="true" />}
            {label}
            {(id === "temporary" || id === "formal") &&
              workspace?.[id].state === "ready" && (
                <small className="resource-knowledge__tab-count">
                  {workspace[id].total}
                </small>
              )}
          </button>
        ))}
      </nav>
      <div className="resource-knowledge__body">
        <header className="resource-knowledge__header">
          <h1 id={titleId}>
            <BookOpenText size={20} aria-hidden="true" /> 知识库
          </h1>
          {tab !== "settings" && (
            <button
              type="button"
              className="resource-knowledge__button resource-knowledge__icon-button"
              title="刷新知识库"
              aria-label="刷新知识库"
              disabled={loading}
              onClick={refresh}
            >
              <RefreshCw size={16} aria-hidden="true" />
            </button>
          )}
        </header>
        {tab === "settings" ? (
          <KnowledgeSettingsPage profile={profile} />
        ) : (
          <>
            {!workspace && loading && (
              <p role="status" className="resource-knowledge__notice">
                正在读取知识库。
              </p>
            )}
            {readError && (
              <p role="alert" className="resource-knowledge__notice" data-error>
                {knowledgeDiagnostic(
                  workspace
                    ? "刷新失败，显示上次读取的结果。"
                    : "知识库读取失败。",
                  readError,
                )}
              </p>
            )}
            {workspace && (
              <>
                {(tab === "learning" || tab === "temporary") && (
                  <div className="resource-knowledge__toolbar">
                    <span className="resource-knowledge__muted">
                      {tab === "learning"
                        ? `已选 ${sources.length} 项`
                        : workspace.temporary.state !== "ready"
                          ? "临时知识库不可读"
                          : pendingCount === undefined
                            ? "待内化数量未确认"
                            : `待内化 ${pendingCount} 条`}
                    </span>
                    {routeReady ? (
                      <span className="resource-knowledge__muted">
                        任务渠道：北辰中枢
                      </span>
                    ) : (
                      <span className="resource-knowledge__route">
                        <Unplug size={15} aria-hidden="true" />
                        {knowledgeDiagnostic(
                          "北辰中枢（AI）知识任务暂不可用。",
                          workspace.route.reason,
                        )}
                      </span>
                    )}
                    {tab === "learning" ? (
                      <button
                        type="button"
                        className="resource-knowledge__button resource-knowledge__primary"
                        disabled={
                          !routeReady ||
                          sources.length === 0 ||
                          posting !== null ||
                          writesPaused ||
                          loading ||
                          workspaceBusy
                        }
                        onClick={() => void submit("learn")}
                      >
                        <GraduationCap size={15} aria-hidden="true" />{" "}
                        {posting === "learn" ? "提交中" : "学习"}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="resource-knowledge__button resource-knowledge__primary"
                        disabled={
                          !routeReady ||
                          !pendingCount ||
                          workspaceBusy ||
                          unreconciledInternalization ||
                          posting !== null ||
                          writesPaused ||
                          loading
                        }
                        onClick={() => void submit("internalize")}
                      >
                        <ListChecks size={15} aria-hidden="true" />{" "}
                        {posting === "internalize" ? "提交中" : "完成内化整理"}
                      </button>
                    )}
                  </div>
                )}
                {postError && (
                  <p
                    role="alert"
                    className="resource-knowledge__notice"
                    data-error
                  >
                    {postError}
                  </p>
                )}
                {lastTask &&
                  !workspace.tasks.some((task) => task.id === lastTask.id) && (
                    <details className="resource-knowledge__notice">
                      <summary>已提交{taskNames[lastTask.kind]}任务</summary>
                      <code>{lastTask.id}</code>
                    </details>
                  )}
                {tab === "learning" ? (
                  sourceKinds.map((kind) => (
                    <KnowledgeSourceList
                      key={kind}
                      kind={kind}
                      table={workspace.sources[kind]}
                      selected={selected}
                      onToggle={toggleSource}
                    />
                  ))
                ) : (
                  <KnowledgeEntries
                    key={tab}
                    scope={tab}
                    table={workspace[tab]}
                    revision={entriesRevision}
                    onOpen={setOpenedEntry}
                  />
                )}
                <TaskActivity workspace={workspace} />
              </>
            )}
          </>
        )}
      </div>
      {openedEntry && (
        <KnowledgeEntryDetails
          entry={openedEntry}
          onDismiss={() => setOpenedEntry(null)}
        />
      )}
    </section>
  );
}
