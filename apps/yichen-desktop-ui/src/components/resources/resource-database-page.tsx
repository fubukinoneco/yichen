import {
  Database,
  Eye,
  FileText,
  ListTree,
  LocateFixed,
  RefreshCw,
  Settings2,
  Square,
} from "lucide-react";
import {
  type Dispatch,
  type SetStateAction,
  useId,
  useRef,
  useState,
} from "react";
import {
  failureCode,
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
  requestIndexWorkspace,
} from "../../platform/resource-index-workspace-runtime.js";
import { ResourceWorkspaceDialog } from "./index-workspace/dialog.js";
import { useSettingsDirtyNotification } from "./index-workspace/profile-data.js";
import {
  useWorkList,
  WorkListPager,
  WorkListSearch,
} from "./index-workspace/work-list-controls.js";
import { DatabaseCollections } from "./resource-database/database-collections.js";
import {
  type DatabaseTarget,
  databaseReply,
  isDatabaseTarget,
  isNamedDatabaseTarget,
  type NamedDatabaseTarget,
  targetArgs,
  targetKey,
  targetName,
  databaseReadError,
  useDatabaseRead,
} from "./resource-database/database-data.js";
import { DatabaseSlicesDialog } from "./resource-database/database-slices.js";
import type {
  SliceMethod,
  SlicePublication,
} from "./resource-database/database-slices-data.js";
import { useDatabaseProfile } from "./resource-database/profile.js";
import { DatabaseSettingsPage } from "./resource-database/settings.js";
import "./index-workspace/workspace-tabs.css";
import "./resource-database/database-page.css";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";

const tabs = [
  ["control", "索引控制", ListTree],
  ["settings", "索引设置", Settings2],
  ["collections", "数据库页", Database],
] as const;
type Tab = (typeof tabs)[number][0];
type Phase = "prepare" | "slice";
type PhaseStatus =
  | "idle"
  | "queued"
  | "running"
  | "completed"
  | "failed"
  | "interrupted"
  | "cancelling"
  | "cancelled";
type Recovery = "reconcile_original" | "fresh_only";
type PhaseState = Readonly<{
  status: PhaseStatus;
  error: string | null;
  done?: number | null;
  total?: number | null;
  ocr_resumable?: true;
  outcome_unknown?: boolean;
  recovery?: Recovery;
  job_id?: string;
}>;
type IndexItem = NamedDatabaseTarget &
  Readonly<{
    format: string | null;
    supported: boolean;
    reason: string | null;
    method: string | null;
    prepare: PhaseState;
    slice: PhaseState;
    published_methods?: readonly SlicePublication[];
    has_current_publication?: boolean;
    database_indexed?: boolean;
  }>;
type Method = SliceMethod & Readonly<{ description: string }>;
type UnresolvedItem = DatabaseTarget &
  Readonly<{
    item_name: string;
    package_name?: string | null;
    job_id?: string;
    status: PhaseStatus;
    error?: string | null;
    phase?: Phase;
  }>;
type IndexSnapshot = Readonly<{
  items: readonly IndexItem[];
  methods: readonly Method[];
  active: boolean;
  unresolved?: readonly UnresolvedItem[];
}>;
type Rejected = DatabaseTarget & Readonly<{ error: string }>;
type EnqueueReply = Readonly<{
  accepted: readonly DatabaseTarget[];
  rejected: readonly Rejected[];
}>;
type QueueCommand =
  | "database_enqueue"
  | "database_cancel"
  | "database_reconcile";
type QueueTarget = DatabaseTarget & Readonly<{ original_job_id?: string }>;
type ConfirmQueue = Readonly<{
  kind: "rebuild" | "fresh" | "ocr";
  items: readonly (IndexItem & QueueTarget)[];
}>;
type Notice = Readonly<{
  text: string;
  error?: boolean;
  rejected?: readonly Rejected[];
}>;

const phases = { prepare: "整理材料", slice: "切片索引" } as const;
const statusLabels = {
  queued: "排队中",
  running: "执行中",
  failed: "失败",
  interrupted: "已中断",
  cancelling: "正在取消",
  cancelled: "已取消",
} as const;
const isPhaseStatus = (value: unknown): value is PhaseStatus =>
  value === "idle" ||
  value === "completed" ||
  (typeof value === "string" && Object.hasOwn(statusLabels, value));
const validPhase = (value: unknown) =>
  isRecord(value) &&
  isPhaseStatus(value.status) &&
  (value.error === null || typeof value.error === "string") &&
  (value.outcome_unknown === undefined ||
    typeof value.outcome_unknown === "boolean") &&
  (value.ocr_resumable === undefined ||
    (value.ocr_resumable === true &&
      value.outcome_unknown !== true &&
      (value.status === "failed" ||
        value.status === "interrupted" ||
        value.status === "cancelled"))) &&
  (value.job_id === undefined ||
    (value.recovery === "fresh_only" && typeof value.job_id === "string")) &&
  (value.recovery === undefined ||
    (value.outcome_unknown === true &&
      value.status === "interrupted" &&
      (value.recovery === "reconcile_original" ||
        value.recovery === "fresh_only")));
const validPublication = (value: unknown) =>
  isRecord(value) &&
  typeof value.method === "string" &&
  typeof value.published_at === "number" &&
  Number.isFinite(value.published_at);
const validUnresolved = (value: unknown) =>
  isRecord(value) &&
  typeof value.item_name === "string" &&
  (value.job_id === undefined || typeof value.job_id === "string") &&
  (value.phase === undefined || value.phase === "prepare" || value.phase === "slice") &&
  isPhaseStatus(value.status) &&
  isDatabaseTarget(value);

async function readIndex(): Promise<IndexSnapshot> {
  const data = await databaseReply<IndexSnapshot>("database_status", {}, [
    "items",
    "methods",
  ]);
  if (
    typeof data.active !== "boolean" ||
    !data.items.every(
      (item) =>
        isRecord(item) &&
        isNamedDatabaseTarget(item) &&
        typeof item.supported === "boolean" &&
        (item.format === null || typeof item.format === "string") &&
        (item.method === null || typeof item.method === "string") &&
        validPhase(item.prepare) &&
        validPhase(item.slice) &&
        (item.published_methods === undefined ||
          (Array.isArray(item.published_methods) &&
            item.published_methods.every(validPublication))),
    ) ||
    !data.methods.every(
      (method) =>
        isRecord(method) &&
        typeof method.id === "string" &&
        typeof method.label === "string",
    ) ||
    (data.unresolved !== undefined &&
      (!Array.isArray(data.unresolved) ||
        !data.unresolved.every(validUnresolved)))
  ) {
    throw new IndexWorkspaceError(invalidWorkspaceResponse);
  }
  return data;
}

async function changeQueue(
  command: QueueCommand,
  phase: Phase,
  items: readonly QueueTarget[],
  rebuild: boolean,
) {
  const result = await databaseReply<EnqueueReply>(
    command,
    {
      phase,
      items,
      ...(rebuild ? { rebuild: true } : {}),
    },
    ["accepted", "rejected"],
  );
  const pending = new Set(items.map(targetKey));
  const confirms = (candidate: unknown) =>
    isDatabaseTarget(candidate) && pending.delete(targetKey(candidate));
  if (
    !result.accepted.every(confirms) ||
    !result.rejected.every(
      (candidate) => confirms(candidate) && typeof candidate.error === "string",
    ) ||
    pending.size !== 0
  )
    throw new IndexWorkspaceError(invalidWorkspaceResponse);
  return result;
}

const hasActiveWork = (snapshot: IndexSnapshot) => snapshot.active;
const phaseCancellable = ({ status }: PhaseState) =>
  status === "queued" || status === "running";
const phaseActive = (state: PhaseState) =>
  phaseCancellable(state) || state.status === "cancelling";
const canReplaceSlice = (state: PhaseState) =>
  !phaseActive(state) &&
  (!state.outcome_unknown || state.recovery === "fresh_only");
const noItems: readonly IndexItem[] = [];
const noPublications: readonly SlicePublication[] = [];
const indexTerms = (item: IndexItem) => [targetName(item), item.format];

function publishedMethods(item: IndexItem): readonly SlicePublication[] {
  return item.published_methods ?? noPublications;
}

function hasOldPublication(item: IndexItem) {
  return (
    item.has_current_publication === false && publishedMethods(item).length > 0
  );
}

function hasPublication(item: IndexItem) {
  return (
    item.database_indexed === true ||
    item.has_current_publication === true ||
    publishedMethods(item).length > 0
  );
}

function prepareHint({ prepare, slice }: IndexItem) {
  if (prepare.status === "queued") return "已排队，等待整理。";
  if (prepare.status === "running") return "正在整理，等本次任务结束。";
  if (prepare.status === "cancelling") return "正在取消，等待原任务结束。";
  if (!prepare.recovery && !prepare.ocr_resumable) return null;
  if (!canReplaceSlice(slice)) return "请先处理该项的原切片任务，再继续整理。";
  if (prepare.recovery === "fresh_only")
    return "原 OCR 任务已离线。点「继续 OCR 整理」确认后，只补未核实的扫描页。";
  if (prepare.recovery === "reconcile_original")
    return "原 OCR 结果未确认。点「整理材料」先核对原任务，不重发未确认的任务。";
  return `${prepare.error ?? "已核实的扫描页会保留。"}点「整理材料」继续，只补未核实的扫描页。`;
}

function StepState({
  phase,
  state,
}: Readonly<{ phase: Phase; state: PhaseState }>) {
  const label =
    state.outcome_unknown && state.status === "interrupted"
      ? "结果未确认"
      : state.status === "idle"
        ? phase === "prepare"
          ? "未整理"
          : "未切片"
        : state.status === "completed"
          ? phase === "prepare"
            ? "已整理"
            : "已切片"
          : statusLabels[state.status];
  return (
    <>
      <span className="resource-database__state" data-status={state.status}>
        {label ?? "状态未确认"}
        {state.status !== "idle" &&
        state.done != null &&
        state.total != null &&
        state.total > 0 &&
        state.status !== "completed"
          ? ` · ${state.done}/${state.total}`
          : null}
      </span>
      {state.error && (phase === "prepare" || !state.outcome_unknown) ? (
        <small className="resource-database__minor">{state.error}</small>
      ) : null}
    </>
  );
}

function IndexControl({
  selection,
  setSelection,
  onViewResource,
}: Readonly<{
  selection: ReadonlySet<string>;
  setSelection: Dispatch<SetStateAction<ReadonlySet<string>>>;
  onViewResource?: ((target: DatabaseTarget) => void) | undefined;
}>) {
  const { data, error, reading, refresh } = useDatabaseRead(
    readIndex,
    hasActiveWork,
  );
  const [writing, setWriting] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [viewing, setViewing] = useState<IndexItem | null>(null);
  const [confirmQueue, setConfirmQueue] = useState<ConfirmQueue | null>(null);
  const inflight = useRef(false);
  const headingId = useId();
  const prepareHintId = useId();
  const items = data?.items ?? noItems;
  const viewed =
    viewing && items.find((item) => targetKey(item) === targetKey(viewing));
  const unresolved = data?.unresolved ?? [];
  const methodIds = new Set(data?.methods.map(({ id }) => id));
  const names = new Map(
    items.map((item) => [targetKey(item), targetName(item)]),
  );
  const {
    query,
    changeQuery,
    filtered,
    rows: visible,
    pager,
    pageKey,
  } = useWorkList(items, indexTerms, 20, (item) => item.entry_id);
  const selected = items.filter(
    (item) => item.supported && selection.has(targetKey(item)),
  );
  const prepareHints = selected.flatMap((item) => {
    const hint = prepareHint(item);
    return hint === null ? [] : [{ item, hint }];
  });
  const [firstPrepareHint] = prepareHints;
  const unselectedOcr = selected.length
    ? 0
    : items.filter(
        ({ supported, prepare }) =>
          supported && (prepare.recovery || prepare.ocr_resumable),
      ).length;
  const showPrepareHint = prepareHints.length > 0 || unselectedOcr > 0;
  const filteredSelected = filtered.filter(
    (item) => item.supported && selection.has(targetKey(item)),
  ).length;
  const visibleSupported = visible.filter((item) => item.supported);
  const visibleSelected = visibleSupported.filter((item) =>
    selection.has(targetKey(item)),
  ).length;
  const allVisibleSelected =
    visibleSupported.length > 0 && visibleSupported.length === visibleSelected;
  const sliceable = selected.filter(
    ({ prepare, slice, method }) =>
      prepare.status === "completed" &&
      method !== null &&
      methodIds.has(method) &&
      canReplaceSlice(slice),
  );
  const queueable = {
    prepare: selected.filter(
      ({ prepare, slice }) =>
        !phaseActive(prepare) &&
        prepare.recovery !== "fresh_only" &&
        canReplaceSlice(slice),
    ),
    ocr: selected.flatMap((item) =>
      item.prepare.recovery === "fresh_only" &&
      item.prepare.job_id &&
      canReplaceSlice(item.slice)
        ? [{ ...item, original_job_id: item.prepare.job_id }]
        : [],
    ),
    slice: sliceable.filter(
      (item) =>
        !hasPublication(item) &&
        !item.slice.outcome_unknown &&
        item.slice.status !== "completed",
    ),
    reindex: sliceable.filter((item) => publishedMethods(item).length > 0),
    fresh: sliceable.filter(
      (item) => !hasPublication(item) && item.slice.recovery === "fresh_only",
    ),
    reconcile: selected.filter(
      ({ slice }) => slice.recovery === "reconcile_original",
    ),
  };
  const cancellable = {
    prepare: selected.filter(({ prepare }) => phaseCancellable(prepare)),
    slice: selected.filter(({ slice }) => phaseCancellable(slice)),
  };
  const canWrite = !writing && !reading && !error;
  const queued = items.reduce(
    (count, { prepare, slice }) =>
      count +
      Number(prepare.status === "queued") +
      Number(slice.status === "queued"),
    0,
  );
  const running = items.reduce(
    (count, { prepare, slice }) =>
      count +
      Number(prepare.status === "running") +
      Number(slice.status === "running"),
    0,
  );

  function toggle(targets: readonly IndexItem[], checked: boolean) {
    setSelection((previous) => {
      const next = new Set(previous);
      for (const target of targets) {
        if (checked) next.add(targetKey(target));
        else next.delete(targetKey(target));
      }
      return next;
    });
  }

  async function bind(target: IndexItem, method: string | null) {
    if (!canWrite || inflight.current) return;
    inflight.current = true;
    setWriting(true);
    setNotice(null);
    try {
      await requestIndexWorkspace("database_bind", {
        ...targetArgs(target),
        method,
      });
    } catch (cause) {
      setNotice({
        text: `还不能确认内容片段分类是否更新（${failureCode(cause)}）`,
        error: true,
      });
    } finally {
      await refresh();
      setWriting(false);
      inflight.current = false;
    }
  }

  async function submit(
    command: QueueCommand,
    phase: Phase,
    items: readonly QueueTarget[],
    rebuild = false,
    fresh = false,
  ) {
    const targets = items.map((item) => ({
      ...targetArgs(item),
      ...(item.original_job_id ? { original_job_id: item.original_job_id } : {}),
    }));
    if (!targets.length || !canWrite || inflight.current) return;
    inflight.current = true;
    const cancel = command === "database_cancel";
    const label = cancel
      ? `取消${phases[phase]}`
      : command === "database_reconcile"
        ? "复核原切片任务"
        : rebuild
          ? "重建数据库"
          : fresh
            ? phase === "prepare" ? "继续 OCR 整理" : "新建切片任务"
            : phases[phase];
    setWriting(true);
    setNotice(null);
    try {
      const result = await changeQueue(command, phase, targets, rebuild);
      setNotice({
        text: `${label}：${cancel ? "已受理" : "已排队"} ${result.accepted.length} 项${result.rejected.length ? `，未受理 ${result.rejected.length} 项` : ""}`,
        error: result.accepted.length === 0,
        rejected: result.rejected,
      });
    } catch (cause) {
      setNotice({
        text: `${label}请求未确认（${failureCode(cause)}）`,
        error: true,
      });
    } finally {
      await refresh();
      setWriting(false);
      inflight.current = false;
    }
  }

  return (
    <section aria-labelledby={headingId}>
      <header className="resource-database__toolbar">
        <h2 id={headingId}>数据库索引控制</h2>
        {data ? (
          <WorkListSearch
            label="筛选资源项"
            value={query}
            onQuery={changeQuery}
          />
        ) : null}
        <button
          className="resource-database__icon-button"
          type="button"
          aria-label="刷新索引状态"
          title="刷新索引状态"
          disabled={reading || writing}
          onClick={() => void refresh("reconnect")}
        >
          <RefreshCw size={16} aria-hidden="true" />
        </button>
      </header>
      {error ? (
        <p
          role="status"
          className="resource-database__notice"
          data-error="true"
        >
          {databaseReadError(error, "数据库索引读取失败")}
          {data ? "，下方为上次结果" : null}（
          <code>{error}</code>）
        </p>
      ) : null}
      {!data && !error ? (
        <p className="resource-database__empty" role="status">
          正在读取索引状态…
        </p>
      ) : null}
      {data ? (
        <>
          {unresolved.length ? (
            <div className="resource-database__notice" data-error="true">
              <span role="status">
                有 {unresolved.length} 个{unresolved.some(({ phase }) => phase === "prepare") ? "" : "切片"}任务的结果尚未确认。
              </span>
              <ul className="resource-database__unresolved">
                {unresolved.map((item) => (
                  <li key={item.job_id ?? targetKey(item)}>
                    {names.get(targetKey(item)) ??
                      (item.package_name
                        ? `${item.package_name} · ${item.item_name}`
                        : item.item_name)}
                    {item.status in statusLabels &&
                    item.status !== "interrupted"
                      ? ` · ${statusLabels[item.status as keyof typeof statusLabels]}`
                      : null}
                    {item.phase === "prepare" ? " · OCR 整理" : null}
                    {item.job_id && (
                      <small className="resource-database__minor">
                        任务编号 <code>{item.job_id}</code>
                      </small>
                    )}
                    {item.error ? (
                      <small className="resource-database__minor">
                        {item.error}
                      </small>
                    ) : null}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          <div className="resource-database__actions">
            <span className="resource-database__counts">
              已选 {selected.length} 项
              {selected.length > visibleSelected
                ? `（本页 ${visibleSelected}${
                    selected.length > filteredSelected
                      ? `，筛选外 ${selected.length - filteredSelected}`
                      : ""
                  }）`
                : ""}
              {queued || running ? ` · 排队 ${queued} · 执行 ${running}` : ""}
            </span>
            <button
              type="button"
              disabled={!canWrite || !queueable.prepare.length}
              title="整理选中项的标准材料"
              aria-describedby={showPrepareHint ? prepareHintId : undefined}
              onClick={() =>
                void submit("database_enqueue", "prepare", queueable.prepare)
              }
            >
              <FileText size={15} aria-hidden="true" /> 整理材料{" "}
              <small>{queueable.prepare.length}</small>
            </button>
            {queueable.ocr.length > 0 && (
              <button
                type="button"
                disabled={!canWrite}
                aria-describedby={prepareHintId}
                onClick={() => setConfirmQueue({ kind: "ocr", items: queueable.ocr })}
              >
                <FileText size={15} aria-hidden="true" /> 继续 OCR 整理{" "}
                <small>{queueable.ocr.length}</small>
              </button>
            )}
            <button
              type="button"
              disabled={!canWrite || !queueable.slice.length}
              title="切片已整理并绑定分类的选中项"
              onClick={() =>
                void submit("database_enqueue", "slice", queueable.slice)
              }
            >
              <ListTree size={15} aria-hidden="true" /> 切片索引{" "}
              <small>{queueable.slice.length}</small>
            </button>
            {selected.some(hasPublication) ? (
              <button
                type="button"
                disabled={!canWrite || !queueable.reindex.length}
                onClick={() =>
                  setConfirmQueue({ kind: "rebuild", items: queueable.reindex })
                }
              >
                <RefreshCw size={15} aria-hidden="true" /> 重建数据库{" "}
                <small>{queueable.reindex.length}</small>
              </button>
            ) : null}
            {queueable.reconcile.length > 0 && (
              <button
                type="button"
                disabled={!canWrite}
                onClick={() =>
                  void submit(
                    "database_reconcile",
                    "slice",
                    queueable.reconcile,
                  )
                }
              >
                <RefreshCw size={15} aria-hidden="true" /> 复核原切片任务{" "}
                <small>{queueable.reconcile.length}</small>
              </button>
            )}
            {queueable.fresh.length > 0 && (
              <button
                type="button"
                disabled={!canWrite}
                onClick={() =>
                  setConfirmQueue({ kind: "fresh", items: queueable.fresh })
                }
              >
                <ListTree size={15} aria-hidden="true" /> 新建切片任务{" "}
                <small>{queueable.fresh.length}</small>
              </button>
            )}
            {(["prepare", "slice"] as const).map(
              (phase) =>
                cancellable[phase].length > 0 && (
                  <button
                    key={phase}
                    type="button"
                    disabled={!canWrite}
                    onClick={() =>
                      void submit("database_cancel", phase, cancellable[phase])
                    }
                  >
                    <Square size={14} aria-hidden="true" /> 取消{phases[phase]}{" "}
                    <small>{cancellable[phase].length}</small>
                  </button>
                ),
            )}
          </div>
          {showPrepareHint ? (
            <div
              id={prepareHintId}
              className="resource-database__notice"
              role="status"
            >
              {unselectedOcr ? (
                <span>有 {unselectedOcr} 项 OCR 待继续处理，勾选相应资源项。</span>
              ) : firstPrepareHint && prepareHints.length === 1 ? (
                <span>
                  <strong>{targetName(firstPrepareHint.item)}</strong>：
                  {firstPrepareHint.hint}
                </span>
              ) : (
                <ul>
                  {prepareHints.slice(0, 3).map(({ item, hint }) => (
                    <li key={targetKey(item)}>
                      <strong>{targetName(item)}</strong>：{hint}
                    </li>
                  ))}
                  {prepareHints.length > 3 && (
                    <li>另 {prepareHints.length - 3} 项见表内状态。</li>
                  )}
                </ul>
              )}
            </div>
          ) : null}
          {notice ? (
            <div
              role="status"
              className="resource-database__notice"
              data-error={notice.error || undefined}
            >
              {!notice.error ? "上次提交：" : null}
              <span>{notice.text}</span>
              {notice.rejected?.length ? (
                <details>
                  <summary>查看未受理项</summary>
                  <ul>
                    {notice.rejected.map((item) => (
                      <li key={targetKey(item)}>
                        {names.get(targetKey(item)) ?? item.item_id}：
                        {item.error}
                      </li>
                    ))}
                  </ul>
                </details>
              ) : null}
            </div>
          ) : null}
          {visible.length ? (
              <ResourceTable
                label="索引控制表格"
                viewportClassName="resource-database__scroll resource-database__index-scroll"
                className="resource-database__table resource-database__index"
                aria-label="数据库资源项"
                loading={reading}
                scrollKey={pageKey}
                pager={<WorkListPager {...pager} label="索引控制分页" />}
                columns={[
                  { id: "select", label: "勾选", width: 48, min: 44, className: "resource-database__check", heading: (
                      <label><input
                        type="checkbox"
                        aria-label="勾选本页支持的资源项"
                        checked={allVisibleSelected}
                        ref={(node) => {
                          if (node)
                            node.indeterminate =
                              visibleSelected > 0 && !allVisibleSelected;
                        }}
                        disabled={writing || !visibleSupported.length}
                        onChange={(event) =>
                          toggle(visibleSupported, event.currentTarget.checked)
                        }
                      /></label>
                  ) },
                  ...resourceTableColumns([
                    ["资源项", 218, 104], ["格式", 68, 60], ["内容片段分类", 152, 120],
                    ["整理材料", 128, 84], ["切片索引", 128, 84],
                  ]),
                  { id: "view", label: "查看", width: 88, min: 58, className: "resource-database__table-action resource-database__slice-action" },
                ]}
              >
                <tbody>
                  {visible.map((item) => {
                    const key = targetKey(item);
                    const name = names.get(key) ?? targetName(item);
                    const checked = item.supported && selection.has(key);
                    const canView = publishedMethods(item).length > 0;
                    const viewLabel = canView
                      ? `查看 ${name} 的已发布切片`
                      : hasPublication(item)
                        ? `${name} 的已发布切片暂不可读`
                        : `${name} 暂无已发布切片`;
                    return (
                      <tr
                        key={key}
                        data-unsupported={item.supported ? undefined : true}
                        data-selected={checked || undefined}
                      >
                        <td className="resource-database__check">
                          {item.supported ? (
                            <label><input
                              aria-label={`勾选 ${name}`}
                              type="checkbox"
                              checked={checked}
                              disabled={writing}
                              onChange={(event) =>
                                toggle([item], event.currentTarget.checked)
                              }
                            /></label>
                          ) : null}
                        </td>
                        <th scope="row">
                          {item.package_name ? (
                            <span className="resource-database__prefix">
                              {item.package_name} ·{" "}
                            </span>
                          ) : null}
                          {item.item_name}
                        </th>
                        <td>{item.format?.toUpperCase() || "—"}</td>
                        <td>
                          {item.supported ? (
                            <select
                              aria-label={`${name} 的内容片段分类`}
                              value={item.method ?? ""}
                              disabled={
                                !canWrite || !canReplaceSlice(item.slice)
                              }
                              onChange={(event) =>
                                void bind(
                                  item,
                                  event.currentTarget.value || null,
                                )
                              }
                            >
                              <option value="">未选择</option>
                              {data.methods.map(({ id, label }) => (
                                <option key={id} value={id}>
                                  {label}
                                </option>
                              ))}
                            </select>
                          ) : (
                            "—"
                          )}
                        </td>
                        {item.supported ? (
                          <>
                            <td>
                              <StepState phase="prepare" state={item.prepare} />
                            </td>
                            <td>
                              <StepState phase="slice" state={item.slice} />
                              {hasOldPublication(item) ? (
                                <small className="resource-database__minor">
                                  上次发布仍可查看
                                </small>
                              ) : null}
                              {!canView && hasPublication(item) && (
                                <small className="resource-database__minor">
                                  上次发布暂不可读
                                </small>
                              )}
                            </td>
                          </>
                        ) : (
                          <>
                            <td>
                              不支持
                              {item.reason ? (
                                <small className="resource-database__minor">
                                  {item.reason}
                                </small>
                              ) : null}
                            </td>
                            <td>—</td>
                          </>
                        )}
                        <td className="resource-database__table-action resource-database__slice-action">
                          {onViewResource && (
                            <button
                              className="resource-database__icon-button"
                              type="button"
                              aria-label={`定位 ${name}`}
                              title="定位到资源索引表"
                              onClick={() => onViewResource(targetArgs(item))}
                            >
                              <LocateFixed size={15} aria-hidden="true" />
                            </button>
                          )}
                          <button
                            className="resource-database__icon-button"
                            type="button"
                            aria-label={viewLabel}
                            title={viewLabel}
                            disabled={!canView}
                            aria-haspopup="dialog"
                            onClick={() => setViewing(item)}
                          >
                            <Eye size={16} aria-hidden="true" />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </ResourceTable>
          ) : (
            <>
              <p className="resource-database__empty">
                {items.length ? "没有匹配的资源项。" : "本地索引暂无资源项。"}
              </p>
              <WorkListPager {...pager} label="索引控制分页" />
            </>
          )}
          {viewing ? (
            <DatabaseSlicesDialog
              key={targetKey(viewing)}
              target={viewed ?? viewing}
              binding={viewed?.method ?? null}
              publications={viewed ? publishedMethods(viewed) : []}
              close={() => setViewing(null)}
            />
          ) : null}
          {confirmQueue ? (
            <ResourceWorkspaceDialog
              title={
                confirmQueue.kind === "rebuild"
                  ? "重建数据库"
                  : confirmQueue.kind === "ocr"
                    ? "继续 OCR 整理"
                    : "新建切片任务"
              }
              testId={`database-${confirmQueue.kind}-confirmation`}
              onDismiss={() => setConfirmQueue(null)}
            >
              {confirmQueue.kind === "rebuild" && (
                <p>
                  确定按当前切片设置重建以下资源项？新版本发布前，保留已有版本。
                </p>
              )}
              {confirmQueue.kind === "ocr" && (
                <p>
                  原 OCR 任务已离线，结果未确认。保留原记录和已核实的扫描页；新任务只补未核实的页，不重发原任务。
                </p>
              )}
              {confirmQueue.kind !== "ocr" && confirmQueue.items.some(
                ({ slice }) => slice.outcome_unknown,
              ) && (
                <p>
                  上次任务仍标为结果未确认。本次为以下资源项发起新任务，不会重放旧任务或使用其未发布结果。
                </p>
              )}
              <ul className="resource-database__rebuild-targets">
                {confirmQueue.items.map((item) => (
                  <li key={targetKey(item)}>{targetName(item)}</li>
                ))}
              </ul>
              <div className="resource-database-dialog__actions">
                <button type="button" onClick={() => setConfirmQueue(null)}>
                  取消
                </button>
                <button
                  type="button"
                  disabled={!canWrite}
                  onClick={() => {
                    setConfirmQueue(null);
                    void submit(
                      "database_enqueue",
                      confirmQueue.kind === "ocr" ? "prepare" : "slice",
                      confirmQueue.items,
                      confirmQueue.kind === "rebuild",
                      confirmQueue.kind !== "rebuild",
                    );
                  }}
                >
                  {confirmQueue.kind === "rebuild"
                    ? "确认重建"
                    : "确认新建任务"}
                </button>
              </div>
            </ResourceWorkspaceDialog>
          ) : null}
        </>
      ) : null}
    </section>
  );
}

export function ResourceDatabasePage({
  initialSettings = false,
  onViewResource,
  onSettingsDirtyChange,
}: Readonly<{
  initialSettings?: boolean;
  onViewResource?: (target: DatabaseTarget) => void;
  onSettingsDirtyChange?: (dirty: boolean) => void;
}> = {}) {
  const titleId = useId();
  const [tab, setTab] = useState<Tab>(initialSettings ? "settings" : "control");
  const [selection, setSelection] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const profile = useDatabaseProfile(tab === "settings");
  useSettingsDirtyNotification(profile.dirty, onSettingsDirtyChange);

  return (
    <section
      className="resource-database resource-table-page"
      aria-labelledby={titleId}
      data-page="database"
    >
      <nav className="resource-workspace-tabs" aria-label="数据库子页面">
        {tabs.map(([key, label, Icon]) => (
          <button
            key={key}
            type="button"
            aria-current={tab === key ? "page" : undefined}
            className={tab === key ? "is-active" : undefined}
            onClick={() => setTab(key)}
          >
            <Icon size={15} aria-hidden="true" /> {label}
          </button>
        ))}
      </nav>
      <div className="resource-database__main" data-section={tab}>
        <h1 id={titleId}>
          <Database size={21} aria-hidden="true" /> 数据库
        </h1>
        {tab === "collections" ? (
          <DatabaseCollections onViewResource={onViewResource} />
        ) : tab === "settings" ? (
          <DatabaseSettingsPage profile={profile} />
        ) : (
          <IndexControl
            selection={selection}
            setSelection={setSelection}
            onViewResource={onViewResource}
          />
        )}
      </div>
    </section>
  );
}
