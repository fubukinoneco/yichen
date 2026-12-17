import {
  AlertTriangle,
  Ban,
  ChevronRight,
  FilterX,
  LoaderCircle,
  LockKeyhole,
  RefreshCw,
  RotateCcw,
  UnlockKeyhole,
} from "lucide-react";

import type {
  ResourceReviewAnomalyFlag,
  ResourceReviewCursor,
  ResourceReviewHeader,
  ResourceReviewInvalidEntry,
  ResourceReviewListFilter,
  ResourceReviewPage,
  ResourceReviewStage,
  ResourceReviewState,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";
import "./resource-review-queue-view.css";

export type ResourceReviewDirectoryEntry = Readonly<{
  resource_id: number;
  package_name: string;
  items: readonly Readonly<{
    item_id: string;
    display_name: string;
    containing_group: string | null;
  }>[];
}>;

export type ResourceReviewQueueViewProps = Readonly<{
  page: ResourceReviewPage | null;
  filter: ResourceReviewListFilter;
  resourceDirectory?: readonly ResourceReviewDirectoryEntry[];
  fixedStage?: ResourceReviewStage;
  /** Hides service-level lease and repair controls from the Stage 2 operator flow. */
  stage2SimpleMode?: boolean;
  currentActorId?: string | null;
  selectedReviewId?: string | null;
  selectedBatchReviewIds?: readonly string[];
  loading?: boolean;
  batchBusy?: boolean;
  busyReviewId?: string | null;
  error?: string | null;
  onFilterChange: (filter: ResourceReviewListFilter) => void;
  onRefresh?: () => void | Promise<void>;
  onLoadMore?: (cursor: ResourceReviewCursor) => void | Promise<void>;
  onToggleBatchReview?: (reviewId: string, selected: boolean) => void;
  onToggleAllBatchReviews?: (
    reviewIds: readonly string[],
    selected: boolean,
  ) => void;
  onBatchClaim?: () => void | Promise<void>;
  onBatchRelease?: () => void | Promise<void>;
  onSelect: (header: ResourceReviewHeader) => void;
  onClaim?: (header: ResourceReviewHeader) => void | Promise<void>;
  onRelease?: (header: ResourceReviewHeader) => void | Promise<void>;
  onReconcile?: (header: ResourceReviewHeader) => void | Promise<void>;
  onQuarantine?: (entry: ResourceReviewInvalidEntry) => void | Promise<void>;
}>;

const REVIEW_STATE_LABELS: Readonly<Record<ResourceReviewState, string>> = {
  pending: "待审核",
  publishing: "发布中",
  published: "已发布",
  returned: "已退回",
  rejected: "已排除",
  stale: "来源过期",
  integrity_blocked: "完整性阻断",
};

const REVIEW_STAGE_LABELS: Readonly<Record<ResourceReviewStage, string>> = {
  stage2: "第二阶段 · 信息索引",
  stage3: "历史数据库索引记录（不可操作）",
};

const ANOMALY_LABELS: Readonly<Record<ResourceReviewAnomalyFlag, string>> = {
  missing_stage_payload: "阶段载荷缺失",
  candidate_digest_mismatch: "候选摘要不一致",
  source_fence_stale: "来源围栏已变化",
  publication_receipt_missing: "发布回执缺失",
  publication_receipt_mismatch: "发布回执不一致",
  legacy_unreconciled: "旧记录未对账",
};

export function resourceReviewQuarantineBlockedReason(
  entry: ResourceReviewInvalidEntry,
): "publication_uncertain" | "record_label_missing" | null {
  const serviceReason =
    (
      entry as ResourceReviewInvalidEntry & {
        quarantine_blocked_reason?: "publication_uncertain" | null;
      }
    ).quarantine_blocked_reason ?? null;
  if (serviceReason !== null) return serviceReason;
  return entry.record_label === null ? "record_label_missing" : null;
}

export function resourceReviewDefaultFilter(
  stage?: ResourceReviewStage,
): ResourceReviewListFilter {
  return {
    stages: stage ? [stage] : [],
    states: ["pending", "publishing", "stale", "integrity_blocked"],
    resource_id: null,
    item_id: null,
    classification_id: null,
    pipeline_id: null,
    claimed_by: null,
    has_anomaly: null,
    page_size: 50,
    before: null,
  };
}

function formatTime(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "-";
  return new Intl.DateTimeFormat("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  }).format(new Date(value));
}

function filterValue(values: readonly string[]): string {
  return values.length === 1 ? (values[0] ?? "all") : "all";
}

function normalizedText(value: string): string | null {
  const trimmed = value.trim();
  return trimmed === "" ? null : trimmed;
}

export type ResourceReviewQueueGroup = Readonly<{
  resourceId: number;
  entries: readonly ResourceReviewHeader[];
}>;

export function resourceReviewQueueGroups(
  entries: readonly ResourceReviewHeader[],
): readonly ResourceReviewQueueGroup[] {
  const groups = new Map<number, ResourceReviewHeader[]>();
  for (const entry of entries) {
    const group = groups.get(entry.resource_id);
    if (group === undefined) {
      groups.set(entry.resource_id, [entry]);
    } else {
      group.push(entry);
    }
  }
  return [...groups].map(([resourceId, groupedEntries]) => ({
    resourceId,
    entries: groupedEntries,
  }));
}

function resourceReviewPackageLabel(
  directoryEntry: ResourceReviewDirectoryEntry | undefined,
  resourceId: number,
): string {
  const label = directoryEntry?.package_name.trim() ?? "";
  return label === "" ? `资源包 #${resourceId}` : label;
}

function resourceReviewItemDirectoryEntry(
  directoryEntry: ResourceReviewDirectoryEntry | undefined,
  itemId: string,
) {
  return directoryEntry?.items.find((item) => item.item_id === itemId);
}

export function ResourceReviewQueueView({
  page,
  filter,
  resourceDirectory = [],
  fixedStage,
  stage2SimpleMode = false,
  currentActorId = null,
  selectedReviewId = null,
  selectedBatchReviewIds = [],
  loading = false,
  batchBusy = false,
  busyReviewId = null,
  error = null,
  onFilterChange,
  onRefresh,
  onLoadMore,
  onToggleBatchReview,
  onToggleAllBatchReviews,
  onBatchClaim,
  onBatchRelease,
  onSelect,
  onClaim,
  onRelease,
  onReconcile,
  onQuarantine,
}: ResourceReviewQueueViewProps) {
  const simplifiedStage2 = stage2SimpleMode && fixedStage === "stage2";
  const tableColumnCount = simplifiedStage2 ? 7 : 9;
  const updateFilter = (update: Partial<ResourceReviewListFilter>) =>
    onFilterChange({ ...filter, ...update, before: null });
  const invalidEntries = page?.invalid_entries ?? [];
  const reviewGroups = resourceReviewQueueGroups(page?.entries ?? []);
  const directoryByResourceId = new Map(
    resourceDirectory.map((entry) => [entry.resource_id, entry]),
  );
  const visibleReviewIds = (page?.entries ?? []).map(
    (entry) => entry.review_id,
  );
  const selectedBatchIds = new Set(selectedBatchReviewIds);
  const allVisibleSelected =
    visibleReviewIds.length > 0 &&
    visibleReviewIds.every((reviewId) => selectedBatchIds.has(reviewId));

  return (
    <section className="resource-review-queue" aria-label="资源审核队列">
      <header className="resource-review-queue__header">
        <div>
          <h2>资源审核队列</h2>
          <span>
            {page === null
              ? "尚未载入"
              : `${page.entries.length} 个审核对象${
                  invalidEntries.length > 0
                    ? ` · ${invalidEntries.length} 条系统诊断`
                    : ""
                }`}
          </span>
        </div>
        <button
          type="button"
          title="刷新审核队列"
          aria-label="刷新审核队列"
          disabled={loading || !onRefresh}
          onClick={() => void onRefresh?.()}
          {...effectAttributes("press_feedback")}
        >
          {loading ? (
            <LoaderCircle
              className="resource-review-queue__spin"
              size={16}
              aria-hidden="true"
            />
          ) : (
            <RefreshCw size={16} aria-hidden="true" />
          )}
        </button>
      </header>

      <fieldset
        className="resource-review-queue__filters"
        aria-label="服务端审核筛选条件"
      >
        <label>
          阶段
          <select
            value={filterValue(filter.stages)}
            disabled={fixedStage !== undefined}
            onChange={(event) =>
              updateFilter({
                stages:
                  event.target.value === "all"
                    ? []
                    : [event.target.value as ResourceReviewStage],
              })
            }
          >
            <option value="all">全部阶段</option>
            <option value="stage2">第二阶段</option>
          </select>
        </label>
        <label>
          状态
          <select
            value={filterValue(filter.states)}
            onChange={(event) =>
              updateFilter({
                states:
                  event.target.value === "all"
                    ? []
                    : [event.target.value as ResourceReviewState],
              })
            }
          >
            <option value="all">全部状态</option>
            {Object.entries(REVIEW_STATE_LABELS).map(([state, label]) => (
              <option key={state} value={state}>
                {label}
              </option>
            ))}
          </select>
        </label>
        <label>
          资源 ID
          <input
            type="number"
            min={1}
            value={filter.resource_id ?? ""}
            onChange={(event) => {
              const value = Number(event.target.value);
              updateFilter({
                resource_id:
                  event.target.value !== "" &&
                  Number.isSafeInteger(value) &&
                  value > 0
                    ? value
                    : null,
              });
            }}
          />
        </label>
        <label>
          资源项
          <input
            value={filter.item_id ?? ""}
            onChange={(event) =>
              updateFilter({ item_id: normalizedText(event.target.value) })
            }
          />
        </label>
        <label>
          分类
          <input
            value={filter.classification_id ?? ""}
            onChange={(event) =>
              updateFilter({
                classification_id: normalizedText(event.target.value),
              })
            }
          />
        </label>
        <label>
          管道
          <input
            value={filter.pipeline_id ?? ""}
            onChange={(event) =>
              updateFilter({ pipeline_id: normalizedText(event.target.value) })
            }
          />
        </label>
        {simplifiedStage2 ? null : (
          <label>
            领取人
            <input
              value={filter.claimed_by ?? ""}
              onChange={(event) =>
                updateFilter({
                  claimed_by: normalizedText(event.target.value),
                })
              }
            />
          </label>
        )}
        <label>
          异常
          <select
            value={
              filter.has_anomaly === null
                ? "all"
                : filter.has_anomaly
                  ? "yes"
                  : "no"
            }
            onChange={(event) =>
              updateFilter({
                has_anomaly:
                  event.target.value === "all"
                    ? null
                    : event.target.value === "yes",
              })
            }
          >
            <option value="all">全部</option>
            <option value="yes">仅异常</option>
            <option value="no">仅正常</option>
          </select>
        </label>
        <label>
          每页
          <select
            value={String(filter.page_size)}
            onChange={(event) =>
              updateFilter({ page_size: Number(event.target.value) })
            }
          >
            <option value="25">25</option>
            <option value="50">50</option>
            <option value="100">100</option>
          </select>
        </label>
        <button
          type="button"
          className="resource-review-queue__reset"
          onClick={() =>
            onFilterChange(resourceReviewDefaultFilter(fixedStage))
          }
          {...effectAttributes("press_feedback")}
        >
          <FilterX size={15} aria-hidden="true" />
          清除筛选
        </button>
      </fieldset>

      {simplifiedStage2 ? null : (
        <div className="resource-review-queue__batch-toolbar">
          <label>
            <input
              type="checkbox"
              checked={allVisibleSelected}
              disabled={batchBusy || visibleReviewIds.length === 0}
              onChange={(event) =>
                onToggleAllBatchReviews?.(
                  visibleReviewIds,
                  event.target.checked,
                )
              }
            />
            当前页
          </label>
          <span>{selectedBatchReviewIds.length} 条已选</span>
          <button
            type="button"
            disabled={
              batchBusy || selectedBatchReviewIds.length === 0 || !onBatchClaim
            }
            onClick={() => void onBatchClaim?.()}
            {...effectAttributes("press_feedback")}
          >
            <LockKeyhole size={15} aria-hidden="true" />
            批量领取
          </button>
          <button
            type="button"
            disabled={
              batchBusy ||
              selectedBatchReviewIds.length === 0 ||
              !onBatchRelease
            }
            onClick={() => void onBatchRelease?.()}
            {...effectAttributes("press_feedback")}
          >
            <UnlockKeyhole size={15} aria-hidden="true" />
            批量释放
          </button>
        </div>
      )}

      {error ? (
        <div className="resource-review-queue__error" role="alert">
          <AlertTriangle size={17} aria-hidden="true" />
          <span>{error}</span>
        </div>
      ) : null}

      <ResourceTable
        label="资源审核队列表格"
        viewportClassName="resource-review-queue__table-wrap"
        loading={loading}
        scrollKey={JSON.stringify(filter)}
        columns={[
          ...(simplifiedStage2 ? [] : [{ id: "select", label: "批量选择", width: 34, min: 32, heading: null }]),
          ...resourceTableColumns([["阶段 / 状态", 118, 68], ["审核对象", 190, 106], ["分类 / 管道", 138, 82], ["修订", 74, 54]]),
          ...(simplifiedStage2 ? [] : resourceTableColumns([["领取", 102, 62]])),
          ...resourceTableColumns([["异常", 98, 62], ["更新时间", 115, 72]]),
          { id: "actions", label: "操作", width: 84, min: 68, heading: null },
        ]}
        pager={(
          <footer className="resource-review-queue__footer">
            <span>筛选与分页由审核服务执行</span>
            <button
              type="button"
              disabled={loading || page?.next_cursor === null || !page || !onLoadMore}
              onClick={() => { if (page?.next_cursor) void onLoadMore?.(page.next_cursor); }}
              {...effectAttributes("press_feedback")}
            >
              加载更早记录
            </button>
          </footer>
        )}
      >
          {reviewGroups.length > 0 ? (
            reviewGroups.map((group) => {
              const directoryEntry = directoryByResourceId.get(
                group.resourceId,
              );
              const packageLabel = resourceReviewPackageLabel(
                directoryEntry,
                group.resourceId,
              );
              const stage2Count = group.entries.filter(
                (entry) => entry.stage === "stage2",
              ).length;
              const stage3Count = group.entries.length - stage2Count;
              return (
                <tbody
                  key={group.resourceId}
                  className="resource-review-queue__resource-group"
                  aria-label={`资源包 ${packageLabel}`}
                  data-resource-id={group.resourceId}
                >
                  <tr
                    className="resource-review-queue__package-row"
                    data-resource-level="package-group"
                  >
                    <th scope="rowgroup" colSpan={tableColumnCount}>
                      <span className="resource-review-queue__package-kicker">
                        资源包
                      </span>
                      <strong>{packageLabel}</strong>
                      <span className="resource-review-queue__package-id">
                        ID {group.resourceId}
                      </span>
                      <span className="resource-review-queue__package-summary">
                        {[
                          stage2Count > 0
                            ? `${stage2Count} 个资源项待处理`
                            : null,
                          stage3Count > 0
                            ? `${stage3Count} 项资源包审核`
                            : null,
                        ]
                          .filter((value) => value !== null)
                          .join(" · ")}
                      </span>
                    </th>
                  </tr>
                  {group.entries.map((entry) => (
                    <ResourceReviewQueueRow
                      key={entry.review_id}
                      entry={entry}
                      packageLabel={packageLabel}
                      itemDirectoryEntry={
                        entry.item_id === null
                          ? undefined
                          : resourceReviewItemDirectoryEntry(
                              directoryEntry,
                              entry.item_id,
                            )
                      }
                      currentActorId={currentActorId}
                      simplifiedStage2={simplifiedStage2}
                      selected={selectedReviewId === entry.review_id}
                      batchSelected={selectedBatchIds.has(entry.review_id)}
                      busy={batchBusy || busyReviewId === entry.review_id}
                      batchBusy={batchBusy}
                      onToggleBatchReview={onToggleBatchReview}
                      onSelect={onSelect}
                      onClaim={onClaim}
                      onRelease={onRelease}
                      onReconcile={onReconcile}
                    />
                  ))}
                </tbody>
              );
            })
          ) : (
            <tbody>
              <tr>
                <td
                  className="resource-review-queue__empty"
                  colSpan={tableColumnCount}
                >
                  {loading
                    ? "正在读取审核记录..."
                    : invalidEntries.length > 0
                      ? "当前没有可审核的资源对象"
                      : "当前筛选条件下没有审核记录"}
                </td>
              </tr>
            </tbody>
          )}
          {invalidEntries.length > 0 ? (
            <tbody
              className="resource-review-queue__diagnostics"
              aria-label="系统诊断"
            >
              <tr className="resource-review-queue__diagnostics-header">
                <th scope="rowgroup" colSpan={tableColumnCount}>
                  <AlertTriangle size={15} aria-hidden="true" />
                  <strong>系统诊断</strong>
                  <span>
                    {invalidEntries.length}{" "}
                    条无法解码的活动记录，不替代资源包或资源项
                  </span>
                </th>
              </tr>
              {invalidEntries.map((entry) => (
                <ResourceReviewInvalidQueueRow
                  key={entry.invalid_id}
                  entry={entry}
                  simplifiedStage2={simplifiedStage2}
                  busy={busyReviewId === entry.invalid_id}
                  onQuarantine={onQuarantine}
                />
              ))}
            </tbody>
          ) : null}
      </ResourceTable>
    </section>
  );
}

function ResourceReviewInvalidQueueRow({
  entry,
  simplifiedStage2,
  busy,
  onQuarantine,
}: Readonly<{
  entry: ResourceReviewInvalidEntry;
  simplifiedStage2: boolean;
  busy: boolean;
  onQuarantine: ResourceReviewQueueViewProps["onQuarantine"];
}>) {
  const quarantineBlockedReason = resourceReviewQuarantineBlockedReason(entry);
  const quarantineBlocked = quarantineBlockedReason !== null;
  return (
    <tr data-invalid="true" data-review-id={entry.invalid_id}>
      {simplifiedStage2 ? null : <td aria-label="异常记录不可批量处理" />}
      <td>
        <strong>
          {entry.stage ? REVIEW_STAGE_LABELS[entry.stage] : "资源审核"}
        </strong>
        <span className="resource-review-queue__state is-integrity_blocked">
          记录异常
        </span>
      </td>
      <td>
        <strong>{entry.resource_id ?? "无法识别"}</strong>
        <span>{entry.entry_id ?? "来源标识不可用"}</span>
      </td>
      <td>
        <strong>不可审核</strong>
        <span>{entry.record_label ?? entry.invalid_id}</span>
      </td>
      <td>
        <strong>R{entry.expected_revision}</strong>
        <span>等待人工处理</span>
      </td>
      {simplifiedStage2 ? null : (
        <td>
          <strong>未领取</strong>
          <span>-</span>
        </td>
      )}
      <td>
        <span className="resource-review-queue__anomaly">
          <AlertTriangle size={14} aria-hidden="true" />
          {entry.diagnostic_code}
        </span>
        {quarantineBlockedReason === "publication_uncertain" ? (
          <span>
            {simplifiedStage2
              ? "发布状态未确定，等待系统确认"
              : "发布状态未确定，只能保留诊断并进行对账"}
          </span>
        ) : quarantineBlockedReason === "record_label_missing" ? (
          <span>活动记录定位字段缺失，禁止提交不完整的隔离请求</span>
        ) : null}
      </td>
      <td>
        <time dateTime={new Date(entry.updated_at_unix_ms).toISOString()}>
          {formatTime(entry.updated_at_unix_ms)}
        </time>
      </td>
      <td>
        <div className="resource-review-queue__actions">
          <button
            type="button"
            title={
              quarantineBlockedReason === "publication_uncertain"
                ? "发布状态未确定，禁止隔离"
                : quarantineBlockedReason === "record_label_missing"
                  ? "活动记录定位字段缺失，禁止隔离"
                  : "从活动审核队列隔离此异常记录"
            }
            aria-label={`隔离系统诊断记录 ${entry.invalid_id}`}
            disabled={busy || quarantineBlocked || !onQuarantine}
            onClick={() => void onQuarantine?.(entry)}
            {...effectAttributes("press_feedback")}
          >
            <Ban size={15} aria-hidden="true" />
          </button>
        </div>
      </td>
    </tr>
  );
}

function ResourceReviewQueueRow({
  entry,
  packageLabel,
  itemDirectoryEntry,
  currentActorId,
  simplifiedStage2,
  selected,
  batchSelected,
  busy,
  batchBusy,
  onToggleBatchReview,
  onSelect,
  onClaim,
  onRelease,
  onReconcile,
}: Readonly<{
  entry: ResourceReviewHeader;
  packageLabel: string;
  itemDirectoryEntry: ResourceReviewDirectoryEntry["items"][number] | undefined;
  currentActorId: string | null;
  simplifiedStage2: boolean;
  selected: boolean;
  batchSelected: boolean;
  busy: boolean;
  batchBusy: boolean;
  onToggleBatchReview: ResourceReviewQueueViewProps["onToggleBatchReview"];
  onSelect: (header: ResourceReviewHeader) => void;
  onClaim: ResourceReviewQueueViewProps["onClaim"];
  onRelease: ResourceReviewQueueViewProps["onRelease"];
  onReconcile: ResourceReviewQueueViewProps["onReconcile"];
}>) {
  const claimExpired =
    entry.claimed_by !== null &&
    entry.claim_expires_at_unix_ms !== null &&
    entry.claim_expires_at_unix_ms <= Date.now();
  const hasActiveClaim = entry.claimed_by !== null && !claimExpired;
  const claimedByCurrent =
    hasActiveClaim &&
    currentActorId !== null &&
    entry.claimed_by === currentActorId;
  const claimAvailable =
    entry.state === "pending" && !hasActiveClaim && Boolean(onClaim);
  const releaseAvailable =
    entry.state === "pending" && claimedByCurrent && Boolean(onRelease);
  const reconcileAvailable =
    entry.stage === "stage2" &&
    (entry.state === "publishing" ||
      entry.state === "integrity_blocked" ||
      entry.anomaly_flags.length > 0);
  const isPackageReview = entry.stage === "stage3";
  const itemDisplayName =
    itemDirectoryEntry?.display_name.trim() ||
    entry.item_id ||
    "资源项标识缺失";
  const itemRelationship = [
    itemDirectoryEntry?.containing_group?.trim() || null,
    `属于 ${packageLabel}`,
    entry.item_id === null ? null : `ID ${entry.item_id}`,
  ]
    .filter((value) => value !== null)
    .join(" · ");
  return (
    <tr
      data-review-id={entry.review_id}
      data-review-state={entry.state}
      data-resource-level={isPackageReview ? "package" : "item"}
      data-resource-id={entry.resource_id}
      data-item-id={entry.item_id ?? undefined}
      data-selected={selected ? "true" : "false"}
    >
      {simplifiedStage2 ? null : (
        <td>
          <input
            type="checkbox"
            aria-label={`批量选择审核记录 ${entry.review_id}`}
            checked={batchSelected}
            disabled={batchBusy}
            onChange={(event) =>
              onToggleBatchReview?.(entry.review_id, event.target.checked)
            }
          />
        </td>
      )}
      <td>
        <strong>{REVIEW_STAGE_LABELS[entry.stage]}</strong>
        <span className={`resource-review-queue__state is-${entry.state}`}>
          {REVIEW_STATE_LABELS[entry.state]}
        </span>
      </td>
      <td className="resource-review-queue__target-cell">
        <span className="resource-review-queue__target-kind">
          {isPackageReview ? "资源包" : "资源项"}
        </span>
        <strong title={isPackageReview ? packageLabel : itemDisplayName}>
          {isPackageReview ? packageLabel : itemDisplayName}
        </strong>
        <span
          className="resource-review-queue__target-relationship"
          title={
            isPackageReview
              ? `资源包 ID ${entry.resource_id}`
              : itemRelationship
          }
        >
          {isPackageReview
            ? `资源包 ID ${entry.resource_id}`
            : itemRelationship}
        </span>
      </td>
      <td>
        <strong>{entry.classification_id ?? "-"}</strong>
        <span>{entry.pipeline_id ?? "-"}</span>
      </td>
      <td>
        <strong>R{entry.revision}</strong>
        <span>
          P{entry.pending_revision} / D{entry.draft_revision}
        </span>
      </td>
      {simplifiedStage2 ? null : (
        <td>
          <strong>{entry.claimed_by ?? "未领取"}</strong>
          <span>{formatTime(entry.claim_expires_at_unix_ms ?? 0)}</span>
        </td>
      )}
      <td>
        {entry.anomaly_flags.length > 0 ? (
          <span
            className="resource-review-queue__anomaly"
            title={entry.anomaly_flags.join("\n")}
          >
            <AlertTriangle size={14} aria-hidden="true" />
            {entry.anomaly_flags
              .map((flag) =>
                simplifiedStage2 && flag === "legacy_unreconciled"
                  ? "旧记录状态异常"
                  : ANOMALY_LABELS[flag],
              )
              .join("、")}
          </span>
        ) : (
          <span>-</span>
        )}
      </td>
      <td>
        <time dateTime={new Date(entry.updated_at_unix_ms).toISOString()}>
          {formatTime(entry.updated_at_unix_ms)}
        </time>
      </td>
      <td>
        <div className="resource-review-queue__actions">
          {simplifiedStage2 ? null : !hasActiveClaim ? (
            <button
              type="button"
              title="领取审核记录"
              aria-label={`领取审核记录 ${entry.review_id}`}
              disabled={!claimAvailable || busy}
              onClick={() => void onClaim?.(entry)}
              {...effectAttributes("press_feedback")}
            >
              <LockKeyhole size={15} aria-hidden="true" />
            </button>
          ) : claimedByCurrent ? (
            <button
              type="button"
              title="释放审核记录"
              aria-label={`释放审核记录 ${entry.review_id}`}
              disabled={!releaseAvailable || busy}
              onClick={() => void onRelease?.(entry)}
              {...effectAttributes("press_feedback")}
            >
              <UnlockKeyhole size={15} aria-hidden="true" />
            </button>
          ) : null}
          {!simplifiedStage2 && reconcileAvailable ? (
            <button
              type="button"
              title="对账修复"
              aria-label={`对账修复 ${entry.review_id}`}
              disabled={!onReconcile || busy}
              onClick={() => void onReconcile?.(entry)}
              {...effectAttributes("press_feedback")}
            >
              <RotateCcw size={15} aria-hidden="true" />
            </button>
          ) : null}
          <button
            type="button"
            title="打开审核详情"
            aria-label={`打开审核详情 ${entry.review_id}`}
            disabled={busy}
            onClick={() => onSelect(entry)}
            {...effectAttributes("press_feedback")}
          >
            <ChevronRight size={16} aria-hidden="true" />
          </button>
        </div>
      </td>
    </tr>
  );
}
