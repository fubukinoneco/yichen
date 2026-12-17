import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import {
  CircleAlert,
  Check,
  Eye,
  FileText,
  FolderTree,
  Plus,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import {
  contentCellState,
  contentCellText,
  contentFields,
  contentIndexTargetKey,
  contentSearchKey,
  contentSummaryField,
  contentTags,
  contentTemplateLabel,
  contentTitle,
  contentUncertainty,
  isContentRecord,
  sameContentCell,
  type ContentIndexDefinition,
  type ContentIndexField,
  type ContentIndexTarget,
  type ContentIndexValue,
  type ContentIndexValues,
  type ContentIndexView,
  type ContentSourceDocument,
  type ResourceContentIndexPort,
} from "./resource-content-index-model.js";
import {
  contentIndexErrorText,
  finishedTask,
  reviewClassification,
  reviewTemplateOptions,
  waitingTask,
  type ResourceContentIndexState,
} from "./resource-content-index-state.js";
import {
  contentFieldIsTag,
  retiredContentLabel,
  type ContentCellState,
} from "./resource-content-index-model.js";
import { ResourceContentModal } from "./resource-content-modal.js";
import { ResourceIndexTable } from "./resource-content-index-table.js";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";
import {
  PackageSourcePath,
  ResourceItemLocalFacts,
  type ItemLocalFacts,
} from "./resource-content-item-details.js";
import {
  INFORMATION_SOURCES_FIELD,
  LEGACY_WIKI_PAGES_FIELD,
  editedInformationSources,
  informationSourcesText,
  InformationSourceLinks,
  SourceDocumentText,
} from "./resource-content-source-text.js";
import {
  indexMaterialCount,
  indexSnapshotLabel,
  isIndexSnapshotReference,
  IndexSnapshotText,
  IndexSourcesFieldValue,
} from "./resource-content-snapshots.js";

import { ExtraIndexPromptAction } from "./resource-content-extra-prompt.js";
type Item = Readonly<{
  target: ContentIndexTarget;
  name: string;
  icon: ReactNode;
  packageName: string;
  credentialRevision?: number;
}>;
type CatalogPackage = Readonly<{
  entryId: string;
  resourceId: number;
  name: string;
  size: string;
  items: readonly Item[];
}>;
type CandidateRow = Readonly<{
  item: Item;
  view: ContentIndexView;
  candidate: NonNullable<ContentIndexView["candidate"]>;
  classification: ReturnType<typeof reviewClassification>;
  key: string;
}>;

const emptyDefinition: ContentIndexDefinition = {
  revision: "",
  templates: [],
  fields: [],
};
const noValues: ContentIndexValues = {};
const attributionFields = [
  ["author", "作者"],
  ["date", "日期"],
  ["url", "出处"],
] as const;

function viewFor(state: ResourceContentIndexState, item: Item) {
  if (Object.hasOwn(state.packageErrors, item.target.entry_id))
    return undefined;
  const view = state.packages[item.target.entry_id]?.[item.target.item_id];
  return view !== undefined &&
    (item.credentialRevision === undefined ||
      view.credential_revision === item.credentialRevision)
    ? view
    : undefined;
}

function SummaryField({
  definition,
  values,
  role,
}: {
  definition: ContentIndexDefinition;
  values: ContentIndexValues;
  role: "template" | "credits" | "intro";
}) {
  const field = contentSummaryField(definition, values, role);
  if (!field) return <span className="resource-content__muted">—</span>;
  return (
    <FieldValue
      values={values}
      id={field.id}
      text={
        role === "template" && contentCellState(values, field.id) === "provided"
          ? contentTemplateLabel(definition, values)
          : undefined
      }
    />
  );
}

function requiresReviewAnswer(field: ContentIndexField) {
  return (
    field.required === true ||
    (field.template === "*" && field.summary === "template")
  );
}

function FieldRule({ field }: { field: ContentIndexField }) {
  return (
    <small className="resource-content__field-rule">
      {requiresReviewAnswer(field) ? "须确认" : "选填"}
      {field.when ? " · 条件项" : ""}
    </small>
  );
}

function ReviewFieldResponse({
  field,
  state,
}: {
  field: ContentIndexField;
  state: ContentCellState;
}) {
  if (state === "not-available")
    return (
      <span
        className="resource-content__not-available"
        data-review-cell-tone="optional"
      >
        暂无
      </span>
    );
  if (state === "provided")
    return requiresReviewAnswer(field) ? (
      <small className="resource-content__field-answered">已填写</small>
    ) : null;
  if (state === "blank" && field.allowBlank)
    return <span className="resource-content__muted">可留空</span>;
  return requiresReviewAnswer(field) ? (
    <span className="resource-content__field-missing">未作答</span>
  ) : (
    <span className="resource-content__muted">未填写</span>
  );
}

function FieldValue({
  values,
  id,
  text,
  field,
}: {
  values: ContentIndexValues;
  id: string;
  text?: string | undefined;
  field?: ContentIndexField;
}) {
  const state = contentCellState(values, id);
  if (field && state !== "provided")
    return <ReviewFieldResponse field={field} state={state} />;
  if (state === "not-available")
    return (
      <span
        className="resource-content__not-available"
        data-review-cell-tone="optional"
      >
        暂无
      </span>
    );
  if (state === "unfilled")
    return <span className="resource-content__muted">未填写</span>;
  const uncertainty = contentUncertainty(values[id]);
  if (uncertainty) return <UncertainFieldValue note={uncertainty.note} />;
  const display = text ?? contentCellText(values[id]);
  const content =
    id === INFORMATION_SOURCES_FIELD ? (
      <InformationSourceLinks value={values[id]} fallback={display} />
    ) : (
      display
    );
  return display === "" ? (
    <span className="resource-content__muted">空值</span>
  ) : (
    <>
      {content}
      {field && <ReviewFieldResponse field={field} state={state} />}
    </>
  );
}

function UncertainFieldValue({ note }: { note: string | undefined }) {
  return (
    <span>
      <span
        className="resource-content__uncertain"
        data-review-cell-tone="uncertain"
      >
        待核实
      </span>
      {note ? (
        <span className="resource-content__uncertain-note">{note}</span>
      ) : null}
    </span>
  );
}

export { FieldValue as ResourceContentFieldValue };

function previousFieldNote(
  previous: ContentIndexValues,
  values: ContentIndexValues,
  id: string,
  text?: string,
) {
  if (!Object.hasOwn(previous, id)) return null;
  const provided = Object.hasOwn(values, id);
  if (provided && sameContentCell(values[id], previous[id])) return null;
  const uncertainty = contentUncertainty(previous[id]);
  const display = uncertainty
    ? uncertainty.note
      ? `待核实：${uncertainty.note}`
      : "待核实"
    : (text ?? contentCellText(previous[id])) || "空值";
  return (
    <small className="resource-content__comparison">
      {provided ? "原值：" : "批准后保留："}
      {id === INFORMATION_SOURCES_FIELD ? (
        <InformationSourceLinks
          value={previous[id]}
          legacy={previous[LEGACY_WIKI_PAGES_FIELD]}
          fallback={display}
        />
      ) : (
        display
      )}
    </small>
  );
}

export function fieldLines(value: ContentIndexValue | undefined): string[] {
  return (Array.isArray(value) ? value : [value])
    .map(contentCellText)
    .filter((text) => text !== "");
}

function Lines({ lines }: { lines: readonly string[] }) {
  return (
    <ul className="resource-content-index__lines">
      {lines.map((line, index) => (
        <li key={index}>{line}</li>
      ))}
    </ul>
  );
}

export function IndexFieldLines({
  definition,
  values,
  role,
}: {
  definition: ContentIndexDefinition;
  values: ContentIndexValues;
  role: "title" | "credits";
}) {
  const field = contentSummaryField(definition, values, role);
  if (!field) return <span className="resource-content__muted">—</span>;
  const raw = values[field.id];
  const lines = fieldLines(raw);
  return Array.isArray(raw) && lines.length > 0 ? (
    <Lines lines={lines} />
  ) : (
    <FieldValue values={values} id={field.id} />
  );
}

export function classificationLines(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
): string[] {
  const field = contentSummaryField(definition, values, "template");
  const id = field && values[field.id];
  if (typeof id !== "string" || id === "暂无") return [];
  const template = definition.templates.find((entry) => entry.id === id);
  const browse =
    template && "browse" in template && typeof template.browse === "string"
      ? template.browse
      : "";
  const kind = contentFields(definition, values).find(
    (entry) => entry.id === "kind",
  );
  const subtypes =
    kind &&
    contentCellState(values, kind.id) === "provided" &&
    !contentUncertainty(values[kind.id])
      ? fieldLines(values[kind.id])
      : [];
  return [
    ...new Set(
      [
        browse,
        template?.label ?? contentTemplateLabel(definition, values),
        ...subtypes,
      ].filter(Boolean),
    ),
  ];
}

export function IndexClassification({
  definition,
  values,
}: {
  definition: ContentIndexDefinition;
  values: ContentIndexValues;
}) {
  const lines = classificationLines(definition, values);
  return lines.length ? (
    <Lines lines={lines} />
  ) : (
    <SummaryField definition={definition} values={values} role="template" />
  );
}

export function IndexNotes({ values }: { values: ContentIndexValues }) {
  const text = values.notes;
  return (
    <span
      className="resource-content__brief"
      title={typeof text === "string" ? text : undefined}
    >
      <FieldValue values={values} id="notes" />
    </span>
  );
}

export function TagSummary({
  definition,
  values,
  applicability = values,
  onExpand,
  emptyLabel = "—",
}: {
  definition: ContentIndexDefinition;
  values: ContentIndexValues;
  applicability?: ContentIndexValues;
  onExpand: () => void;
  emptyLabel?: string;
}) {
  const tags = contentTags(definition, values, applicability);
  if (tags.length === 0) {
    const fields = contentFields(definition, applicability).filter(
      contentFieldIsTag,
    );
    const confirmed =
      fields.length > 0 &&
      fields.every(
        (field) => contentCellState(values, field.id) === "not-available",
      );
    return confirmed ? (
      <span
        className="resource-content__not-available"
        data-review-cell-tone="optional"
      >
        暂无
      </span>
    ) : (
      <span className="resource-content__muted">{emptyLabel}</span>
    );
  }
  return (
    <span className="resource-content__tags" title={tags.join(" · ")}>
      {tags.slice(0, 4).map((tag) => (
        <span key={tag}>{tag}</span>
      ))}
      {tags.length > 4 ? (
        <button
          type="button"
          className="resource-content__inline-action resource-content__tags-more"
          aria-label={`查看另外 ${tags.length - 4} 个标签`}
          onClick={onExpand}
        >
          +{tags.length - 4}
        </button>
      ) : null}
    </span>
  );
}

function BulkCheckbox({
  label,
  title,
  all,
  some,
  disabled,
  onChange,
}: {
  label: string;
  title?: string;
  all: boolean;
  some?: boolean;
  disabled?: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <input
      type="checkbox"
      aria-label={label}
      title={title}
      aria-checked={some && !all ? "mixed" : undefined}
      checked={all}
      disabled={disabled}
      ref={(input) => {
        if (input) input.indeterminate = Boolean(some && !all);
      }}
      onChange={(event) => onChange(event.currentTarget.checked)}
    />
  );
}

function SearchField({
  value,
  onChange,
  label,
}: {
  value: string;
  onChange: (value: string) => void;
  label: string;
}) {
  return (
    <search className="resource-content__search">
      <Search size={15} aria-hidden="true" />
      <input
        type="search"
        aria-label={label}
        placeholder={label}
        value={value}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </search>
  );
}

function Feedback({ state }: { state: ResourceContentIndexState }) {
  return (
    <>
      {state.definitionError ? (
        <p className="resource-content__error" role="alert">
          {state.definitionError}
        </p>
      ) : null}
      {state.operationError ? (
        <p className="resource-content__error" role="alert">
          {state.operationError}
        </p>
      ) : null}
      {state.activityError ? (
        <p className="resource-content__error" role="alert">
          {state.activityError}{" "}
          <button type="button" onClick={state.refreshActivities}>
            重新读取任务状态
          </button>
        </p>
      ) : null}
      {state.notice ? (
        <p className="resource-content__notice" role="status">
          {state.notice}
        </p>
      ) : null}
    </>
  );
}

function RowStatus({
  item,
  state,
}: {
  item: Item;
  state: ResourceContentIndexState;
}) {
  const task = state.tasks[contentIndexTargetKey(item.target)];
  if (task && task.phase !== "received") {
    const title =
      [task.error, task.executionRef].filter(Boolean).join(" · ") || undefined;
    if (task.phase === "waiting_dispatch" || task.phase === "dispatching") {
      return (
        <span className="resource-content__status" data-tone="pending">
          {task.phase === "waiting_dispatch" ? "等待派发" : "正在派发"}
        </span>
      );
    }
    if (task.phase === "historical_unconfirmed") {
      return (
        <span className="resource-content__status" title={title}>
          历史结果未知
        </span>
      );
    }
    if (
      task.phase === "dispatch_failed" ||
      task.phase === "dispatch_blocked" ||
      task.phase === "not_dispatched"
    ) {
      return (
        <span
          className="resource-content__status"
          data-tone={task.phase === "dispatch_failed" ? "error" : undefined}
          title={title}
        >
          {task.phase === "dispatch_failed"
            ? "派发失败"
            : task.phase === "not_dispatched"
              ? "未派发 · 可重选"
              : "未派发 · 可重选"}
        </span>
      );
    }
    if (finishedTask(task.phase)) {
      return (
        <span
          className="resource-content__status"
          data-tone={
            task.phase === "cancelled" || task.phase === "canceled"
              ? undefined
              : "error"
          }
          title={title}
        >
          {task.phase === "cancelled" || task.phase === "canceled"
            ? "任务取消"
            : task.phase === "rejected"
              ? "任务被拒绝"
              : "任务未完成"}
        </span>
      );
    }
    if (!waitingTask(task.phase)) {
      if (!task.executionRef)
        return (
          <span className="resource-content__status" title={title}>
            任务未确认
          </span>
        );
      return (
        <button
          type="button"
          className="resource-content__inline-action"
          title={title}
          onClick={() => void state.status(item.target)}
        >
          读取任务状态
        </button>
      );
    }
    return (
      <span className="resource-content__status" title={title}>
        任务处理中
      </span>
    );
  }
  return <span className="resource-content__muted">未读取</span>;
}

export function catalogRowTone(
  view: ContentIndexView | undefined,
  phase: string | undefined,
) {
  if (view?.candidate) return undefined;
  if (phase === "dispatch_failed" || phase === "failed" || phase === "rejected")
    return "failed";
  return view?.published === false ? "unindexed" : undefined;
}

export function ResourceContentCatalogTable({
  packages,
  state,
  loading,
  selectedEntries,
  wholePackages,
  selectedItems,
  onSelectPackage,
  onSelectItem,
  onClearSelection,
  onStructure,
  onView,
  onUseOriginal,
  onOpenReview,
  extraPromptPort,
}: {
  packages: readonly CatalogPackage[];
  state: ResourceContentIndexState;
  loading: boolean;
  selectedEntries: ReadonlySet<string>;
  wholePackages: ReadonlySet<string>;
  selectedItems: (item: Item) => boolean;
  onSelectPackage: (entryId: string, checked: boolean) => void;
  onSelectItem: (target: ContentIndexTarget, checked: boolean) => void;
  onClearSelection: () => void;
  onStructure?: ((entryId: string) => void) | undefined;
  onView: (entryId: string, itemId: string | null) => void;
  onUseOriginal: (item: Item) => void;
  onOpenReview: () => void;
  extraPromptPort?: ResourceContentIndexPort | undefined;
}) {
  const [query, setQuery] = useState("");
  const statusPrefix = useId();
  const openDetail = ({ target }: Item) =>
    onView(target.entry_id, target.item_id);
  const definition = state.definition ?? emptyDefinition;
  const term = contentSearchKey(query);
  const visible = packages.flatMap((pack) => {
    const itemCount = pack.items.length;
    if (!term || contentSearchKey(pack.name).includes(term))
      return [{ ...pack, itemCount }];
    const items = pack.items.filter((item) => {
      const view = viewFor(state, item);
      const values = view?.published ? view.values : noValues;
      const title = contentSummaryField(definition, values, "title");
      return [
        item.name,
        ...fieldLines(title && values[title.id]),
        ...classificationLines(definition, values),
        ...contentTags(definition, values),
      ].some((value) => contentSearchKey(value).includes(term));
    });
    return items.length === 0 ? [] : [{ ...pack, items, itemCount }];
  });
  const visibleItems = visible.flatMap((pack) => pack.items);
  const page = useResourceTablePages(visible, {
    scope: term,
    countItems: (pack) => pack.items.length,
  });
  const hasRefreshSelection = selectedEntries.size > 0;
  const refreshItems = hasRefreshSelection
    ? packages.flatMap((pack) => pack.items.filter(selectedItems))
    : visibleItems;
  const hiddenSelected =
    term && hasRefreshSelection
      ? refreshItems.length - visibleItems.filter(selectedItems).length
      : 0;
  return (
    <section
      className="resource-content resource-content--catalog"
      aria-label="本地资源索引表"
    >
      <header className="resource-content__toolbar">
        <SearchField value={query} onChange={setQuery} label="搜索本地资源" />
        <span className="resource-content__count">
          {visible.length} 个资源包 · {visibleItems.length} 项
        </span>
        {hiddenSelected > 0 ? (
          <span className="resource-content__count" role="status">
            筛选隐藏 {hiddenSelected} 个已选项
          </span>
        ) : null}
        <div className="resource-content__tools">
          {hasRefreshSelection ? (
            <button type="button" onClick={onClearSelection}>
              <X size={15} aria-hidden="true" />
              清空选择
            </button>
          ) : null}
          <button
            type="button"
            disabled={state.busy || refreshItems.length === 0}
            onClick={() =>
              void state.refresh(
                refreshItems.map((item) => item.target),
                !term && !hasRefreshSelection ? "packages" : "items",
              )
            }
          >
            <RefreshCw size={15} aria-hidden="true" />
            刷新索引资料
          </button>
        </div>
      </header>
      <Feedback state={state} />
        <ResourceIndexTable
          view="catalog"
          loading={loading}
          scrollKey={page.pageKey}
          pager={<WorkListPager {...page.pager} label="本地资源索引表分页" loading={loading} />}
          extraPrompt={Boolean(
            extraPromptPort?.extraPrompt && extraPromptPort.saveExtraPrompt,
          )}
          checks={[
                <BulkCheckbox
                  key="packages"
                  label="选择全部可见资源包"
                  title="选择全部匹配资源包（含其他页）"
                  all={
                    visible.length > 0 &&
                    visible.every((pack) => wholePackages.has(pack.entryId))
                  }
                  some={visible.some((pack) =>
                    selectedEntries.has(pack.entryId),
                  )}
                  disabled={visible.length === 0}
                  onChange={(checked) => {
                    for (const pack of visible)
                      onSelectPackage(pack.entryId, checked);
                  }}
                />,
                <BulkCheckbox
                  key="items"
                  label="选择全部可见资源项"
                  title="选择全部匹配资源项（含其他页）"
                  all={
                    visibleItems.length > 0 && visibleItems.every(selectedItems)
                  }
                  some={visibleItems.some(selectedItems)}
                  disabled={visibleItems.length === 0}
                  onChange={(checked) => {
                    for (const item of visibleItems)
                      onSelectItem(item.target, checked);
                  }}
                />,
          ]}
        >
          {visible.length === 0 ? (
            <tbody>
              <tr>
                <td colSpan={10} className="resource-content__empty">
                  {loading
                    ? "正在读取资源目录…"
                    : term
                      ? "没有匹配的资源"
                      : "暂无资源包"}
                </td>
              </tr>
            </tbody>
          ) : null}
          {page.rows.map((pack, packIndex) => (
            <tbody
              key={pack.entryId}
              aria-label={`资源包 ${pack.name}`}
              data-resource-entry-id={pack.entryId}
              data-resource-item-count={pack.itemCount}
            >
              <tr
                className="resource-content__package"
                data-resource-level="package"
              >
                <td className="resource-content__check">
                  <BulkCheckbox
                    label={`选择资源包 ${pack.name}`}
                    all={wholePackages.has(pack.entryId)}
                    some={selectedEntries.has(pack.entryId)}
                    onChange={(checked) =>
                      onSelectPackage(pack.entryId, checked)
                    }
                  />
                </td>
                <td />
                <th scope="rowgroup" colSpan={7}>
                  <span className="resource-content__package-name">
                    <FolderTree size={15} aria-hidden="true" />
                    {pack.name}
                  </span>
                  <small>
                    {pack.itemCount} 项 · {pack.size}
                  </small>
                  {state
                    .originalActions(pack.entryId, pack.resourceId)
                    .map((action) => (
                      <button
                        key={action.runRef}
                        type="button"
                        className="resource-content__inline-action"
                        title={action.executionRef ?? action.runRef}
                        disabled={state.busy || !state.activityReady}
                        onClick={() => {
                          if (
                            action.kind === "history" &&
                            !window.confirm(
                              "原任务已不能核对，结果仍未知。确认不会重发任务，之后可另行选择资源发起新任务。确认继续？",
                            )
                          )
                            return;
                          void state.actOnOriginal(action);
                        }}
                      >
                        {action.kind === "reconcile"
                          ? "核对原任务"
                          : "确认旧结果未知"}
                      </button>
                    ))}
                  {state.packageErrors[pack.entryId] ? (
                    <span className="resource-content__error" role="alert">
                      读取索引失败：{state.packageErrors[pack.entryId]}
                    </span>
                  ) : null}
                </th>
                <td className="resource-content__actions">
                  <button
                    type="button"
                    className="resource-content__icon"
                    aria-label={`调整 ${pack.name} 的资源结构`}
                    title={`调整 ${pack.name} 的资源结构`}
                    disabled={!onStructure}
                    onClick={() => onStructure?.(pack.entryId)}
                  >
                    <FolderTree size={16} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    className="resource-content__icon"
                    aria-label={`查看资源包 ${pack.name}`}
                    title={`查看资源包 ${pack.name}`}
                    onClick={() => onView(pack.entryId, null)}
                  >
                    <Eye size={16} aria-hidden="true" />
                  </button>
                  <ExtraIndexPromptAction
                    entry_id={pack.entryId}
                    resource_id={pack.resourceId}
                    item_id={null}
                    name={pack.name}
                    port={extraPromptPort}
                  />
                </td>
              </tr>
              {pack.items.map((item, itemIndex) => {
                const view = viewFor(state, item);
                const values = view?.published ? view.values : noValues;
                const task = state.tasks[contentIndexTargetKey(item.target)];
                const idleState =
                  view &&
                  !view.candidate &&
                  (!task || task.phase === "received")
                    ? view.published
                      ? "published"
                      : "unindexed"
                    : undefined;
                const stateLabel =
                  idleState === "published" ? "已入索引" : "未索引";
                const descriptionId = idleState
                  ? `${statusPrefix}-${packIndex}-${itemIndex}`
                  : undefined;
                const name = contentTitle(definition, values, item.name);
                return (
                  <tr
                    key={item.target.item_id}
                    data-resource-level="item"
                    data-parent-entry-id={pack.entryId}
                    data-resource-item-id={item.target.item_id}
                    data-index-state={catalogRowTone(view, task?.phase)}
                    className="resource-content__item"
                    data-selected={selectedItems(item) || undefined}
                    onDoubleClick={(event) => {
                      if (
                        event.target instanceof Element &&
                        event.target.closest("button, input")
                      )
                        return;
                      onUseOriginal(item);
                    }}
                  >
                    <td />
                    <td className="resource-content__check">
                      <BulkCheckbox
                        label={`选择资源项 ${name}`}
                        all={selectedItems(item)}
                        onChange={(checked) =>
                          onSelectItem(item.target, checked)
                        }
                      />
                    </td>
                    <th scope="row">
                      <button
                        type="button"
                        className="resource-content__inline-action resource-content__title"
                        title={
                          idleState ? `${item.name}\n${stateLabel}` : item.name
                        }
                        aria-describedby={descriptionId}
                        data-index-description={idleState}
                        onClick={() => openDetail(item)}
                      >
                        {item.icon}
                        <span>{item.name}</span>
                      </button>
                      {descriptionId ? (
                        <span id={descriptionId} hidden>
                          {stateLabel}
                        </span>
                      ) : (
                        <div className="resource-content-index__row-status">
                          {view?.candidate ? (
                            <button
                              type="button"
                              className="resource-content__inline-action"
                              data-tone={
                                view.candidate.stale ? "error" : undefined
                              }
                              title={view.candidate.execution_ref}
                              onClick={onOpenReview}
                            >
                              {view.candidate.stale
                                ? "待审结果已失配"
                                : "待审查"}
                            </button>
                          ) : (
                            <RowStatus item={item} state={state} />
                          )}
                          {view?.candidate &&
                          task &&
                          task.phase !== "received" &&
                          !(
                            task.phase === "delivered" &&
                            task.executionRef === view.candidate.execution_ref
                          ) ? (
                            <RowStatus item={item} state={state} />
                          ) : null}
                          {state.needsLoanCheck(item.target) ? (
                            <small data-review-cell-tone="blocked">
                              工具归还待核对
                            </small>
                          ) : null}
                        </div>
                      )}
                    </th>
                    <td>
                      {view?.published ? (
                        <IndexFieldLines
                          definition={definition}
                          values={values}
                          role="title"
                        />
                      ) : (
                        "—"
                      )}
                    </td>
                    <td>
                      {view?.published ? (
                        <IndexClassification
                          definition={definition}
                          values={values}
                        />
                      ) : (
                        "—"
                      )}
                    </td>
                    <td>
                      {view?.published ? (
                        <IndexFieldLines
                          definition={definition}
                          values={values}
                          role="credits"
                        />
                      ) : (
                        "—"
                      )}
                    </td>
                    <td>
                      <TagSummary
                        definition={definition}
                        values={values}
                        onExpand={() => openDetail(item)}
                      />
                    </td>
                    <td className="resource-content__number">
                      {view?.published
                        ? indexMaterialCount(view.references)
                        : "—"}
                    </td>
                    <td>
                      {view?.published ? <IndexNotes values={values} /> : "—"}
                    </td>
                    <td className="resource-content__actions">
                      <button
                        type="button"
                        className="resource-content__icon"
                        title={`查看资源项 ${item.name}`}
                        aria-label={`查看资源项 ${item.name}`}
                        onClick={() => openDetail(item)}
                      >
                        <Eye size={16} aria-hidden="true" />
                      </button>
                      <ExtraIndexPromptAction
                        {...item.target}
                        name={item.name}
                        port={extraPromptPort}
                      />
                    </td>
                  </tr>
                );
              })}
            </tbody>
          ))}
        </ResourceIndexTable>
    </section>
  );
}

export function ResourceContentReviewTable({
  items,
  state,
  onBack,
  onHistory,
  getItemLocalFacts,
  onDirtyChange,
  writesDisabledReason,
}: {
  items: readonly Item[];
  state: ResourceContentIndexState;
  onBack: () => void;
  onHistory: () => void;
  getItemLocalFacts?: (
    target: ContentIndexTarget,
  ) => ItemLocalFacts | undefined;
  onDirtyChange?: ((dirty: boolean) => void) | undefined;
  writesDisabledReason?: string | undefined;
}) {
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [detail, setDetail] = useState<CandidateRow | null>(null);
  const [rejecting, setRejecting] = useState<readonly CandidateRow[] | null>(
    null,
  );
  const definition = state.definition ?? emptyDefinition;
  const term = contentSearchKey(query);
  const rows = items.flatMap((item): CandidateRow[] => {
    const view = viewFor(state, item);
    const candidate = view?.candidate;
    if (!view || !candidate) return [];
    const classification = reviewClassification(
      definition,
      candidate.values,
      view.published ? view.values : noValues,
    );
    return [
      {
        item,
        view,
        candidate,
        classification,
        key: JSON.stringify([
          contentIndexTargetKey(item.target),
          candidate.execution_ref,
        ]),
      },
    ];
  });
  const loading = items.some(
    ({ target }) =>
      !Object.hasOwn(state.packages, target.entry_id) &&
      !Object.hasOwn(state.packageErrors, target.entry_id),
  );
  const visible = rows.filter(
    ({ item, classification: { type, values, scope } }) => {
      if (!term) return true;
      const title = contentSummaryField(definition, values, "title");
      return [
        item.name,
        item.packageName,
        ...fieldLines(title && values[title.id]),
        ...(type
          ? classificationLines(definition, values)
          : [retiredContentLabel(definition, values) || "未分类"]),
        ...contentTags(definition, values, scope),
      ].some((value) => contentSearchKey(value).includes(term));
    },
  );
  const selectedRows = visible.filter((row) => selected.has(row.key));
  const page = useResourceTablePages(visible, {
    scope: term,
    groupBy: (row) => row.item.target.entry_id,
  });
  const availableRows =
    writesDisabledReason !== undefined
      ? []
      : selectedRows.filter(
          ({ item }) => !candidateChangeInProgress(state, item.target),
        );
  const approvableRows = availableRows.filter(
    ({ candidate, classification }) =>
      !candidate.stale && classification.type !== undefined,
  );
  const selectionFor = (rows: readonly CandidateRow[]) =>
    rows.map(({ item, candidate }) => ({
      target: item.target,
      executionRef: candidate.execution_ref,
    }));
  const refreshRows = selectedRows.length > 0 ? selectedRows : visible;
  const currentDetail = detail
    ? rows.find((row) => row.key === detail.key)
    : undefined;
  function check(keys: readonly string[], checked: boolean) {
    setSelected((current) => {
      const next = new Set(current);
      for (const key of keys) checked ? next.add(key) : next.delete(key);
      return next;
    });
  }
  return (
    <section
      className="resource-content resource-content--review resource-table-page"
      aria-label="资源审查表"
    >
      <header className="resource-content__toolbar">
        <h2>资源审查表</h2>
        <SearchField
          value={query}
          onChange={(next) => {
            setQuery(next);
            setSelected(new Set());
          }}
          label="搜索待审资源"
        />
        <span className="resource-content__count">
          待审 {rows.length} · 已选 {selectedRows.length}
        </span>
        <div className="resource-content__tools">
          <button type="button" onClick={onBack}>
            返回索引表
          </button>
          <button type="button" onClick={onHistory}>
            历史审核
          </button>
          <button
            type="button"
            className="resource-content__icon"
            aria-label="刷新索引资料"
            title={
              selectedRows.length > 0
                ? "刷新所选待审项的本地资料"
                : "刷新当前可见待审项的本地资料"
            }
            disabled={state.busy || refreshRows.length === 0}
            onClick={() =>
              void state.refresh(refreshRows.map(({ item }) => item.target))
            }
          >
            <RefreshCw size={16} aria-hidden="true" />
          </button>
          <button
            type="button"
            className="resource-content__primary"
            disabled={state.busy || availableRows.length === 0}
            onClick={() =>
              void state.approve(
                selectionFor(approvableRows),
                selectedRows.length - approvableRows.length,
              )
            }
          >
            <Check size={16} aria-hidden="true" />
            批准所选
          </button>
          <button
            type="button"
            disabled={
              state.busy || availableRows.length === 0 || !state.canDiscard
            }
            onClick={() => setRejecting(availableRows)}
          >
            <X size={16} aria-hidden="true" />
            拒绝所选
          </button>
          <button
            type="button"
            disabled={
              state.busy ||
              availableRows.length === 0 ||
              !state.canReindexReview
            }
            title={
              state.canReindexReview
                ? "新结果收齐前保留原待审结果"
                : "当前宿主不支持待审重索引"
            }
            onClick={() =>
              void state.reindexReview(selectionFor(availableRows))
            }
          >
            <RefreshCw size={16} aria-hidden="true" />
            重新索引所选
          </button>
        </div>
      </header>
      {writesDisabledReason ? (
        <p className="resource-content__muted" role="status">
          {writesDisabledReason}
        </p>
      ) : null}
      {selectedRows.length > 0 &&
      !state.canReindexReview &&
      !state.unavailableReason ? (
        <p className="resource-content__muted">当前宿主不支持待审重索引。</p>
      ) : null}
      <Feedback state={state} />
      {Object.entries(state.packageErrors).map(([key, message]) => (
        <p className="resource-content__error" role="alert" key={key}>
          审查表读取失败：{message}
        </p>
      ))}
        <ResourceIndexTable
          view="review"
          loading={loading}
          scrollKey={page.pageKey}
          pager={<WorkListPager {...page.pager} label="待审资源表分页" loading={loading} />}
          checks={[
              <BulkCheckbox
                key="review-items"
                label="选择全部可见待审项"
                title="选择全部匹配待审项（含其他页）"
                all={
                  visible.length > 0 &&
                  visible.every((row) => selected.has(row.key))
                }
                some={visible.some((row) => selected.has(row.key))}
                disabled={state.busy || visible.length === 0}
                onChange={(checked) =>
                  check(
                    visible.map((row) => row.key),
                    checked,
                  )
                }
              />,
          ]}
        >
          <tbody>
            {page.rows.map((row) => {
              const { type, values } = row.classification;
              const name = contentTitle(definition, values, row.item.name);
              return (
                <tr
                  className="resource-content__item"
                  key={row.key}
                  data-execution-ref={row.candidate.execution_ref}
                  data-selected={selected.has(row.key) || undefined}
                >
                  <td className="resource-content__check">
                    <BulkCheckbox
                      label={`选择待审项 ${name}`}
                      all={selected.has(row.key)}
                      disabled={state.busy}
                      onChange={(checked) => check([row.key], checked)}
                    />
                  </td>
                  <th scope="row" className="resource-content__name-cell">
                    <button
                      type="button"
                      className="resource-content__inline-action resource-content__title"
                      title={row.item.name}
                      onClick={() => setDetail(row)}
                    >
                      {row.item.icon}
                      <span>{row.item.name}</span>
                    </button>
                    <small>{row.item.packageName}</small>
                    {row.candidate.stale ? (
                      <small
                        className="resource-content__row-error"
                        data-review-cell-tone="blocked"
                      >
                        <CircleAlert size={12} aria-hidden="true" />
                        结果版本已变更
                      </small>
                    ) : null}
                    {candidateChangeInProgress(state, row.item.target) ? (
                      <RowStatus item={row.item} state={state} />
                    ) : null}
                    {state.needsLoanCheck(row.item.target) ? (
                      <small data-review-cell-tone="blocked">
                        工具归还待核对
                      </small>
                    ) : null}
                  </th>
                  <td>
                    <IndexFieldLines
                      definition={definition}
                      values={values}
                      role="title"
                    />
                  </td>
                  <td
                    className="resource-content__classification"
                    data-review-cell-tone={type ? undefined : "blocked"}
                  >
                    {type ? (
                      <IndexClassification
                        definition={definition}
                        values={values}
                      />
                    ) : (
                      retiredContentLabel(definition, values) || "未分类"
                    )}
                  </td>
                  <td>
                    <IndexFieldLines
                      definition={definition}
                      values={values}
                      role="credits"
                    />
                  </td>
                  <td>
                    <TagSummary
                      definition={definition}
                      values={values}
                      applicability={row.classification.scope}
                      emptyLabel="无检索标签"
                      onExpand={() => setDetail(row)}
                    />
                  </td>
                  <td className="resource-content__number">
                    {indexMaterialCount(row.candidate.references)}
                  </td>
                  <td>
                    <IndexNotes values={values} />
                  </td>
                  <td className="resource-content__actions">
                    <button
                      type="button"
                      className="resource-content__icon"
                      title={`审查 ${name}`}
                      aria-label={`审查 ${name}`}
                      onClick={() => setDetail(row)}
                    >
                      <Eye size={16} aria-hidden="true" />
                    </button>
                  </td>
                </tr>
              );
            })}
            {visible.length === 0 ? (
              <tr>
                <td colSpan={9} className="resource-content__empty">
                  {loading
                    ? "正在读取审查表…"
                    : term
                      ? "没有匹配的待审资源"
                      : "暂无待审资源"}
                </td>
              </tr>
            ) : null}
          </tbody>
        </ResourceIndexTable>
      {currentDetail && (
        <ContentItemDialog
          key={currentDetail.key}
          item={currentDetail.item}
          view={currentDetail.view}
          state={state}
          itemLocalFacts={getItemLocalFacts?.(currentDetail.item.target)}
          onDirtyChange={onDirtyChange}
          readOnly={writesDisabledReason !== undefined}
          onClose={() => setDetail(null)}
        />
      )}
      {rejecting && (
        <ResourceContentModal
          title="拒绝所选待审结果"
          testId="resource-content-reject-review"
          onDismiss={() => setRejecting(null)}
        >
          <p>
            移出 {rejecting.length}{" "}
            项待审结果。已批准值和磁盘上的资料文件保持不变。
          </p>
          {rejecting.some(
            ({ view, candidate }) =>
              !view.published && candidate.references.length > 0,
          ) ? (
            <p>尚未批准的项目中，文件仍在磁盘，但不再属于这条待审记录。</p>
          ) : null}
          <footer className="resource-content-actions">
            <button type="button" onClick={() => setRejecting(null)}>
              取消
            </button>
            <button
              type="button"
              disabled={
                state.busy ||
                writesDisabledReason !== undefined ||
                rejecting.some(({ item }) =>
                  candidateChangeInProgress(state, item.target),
                )
              }
              onClick={() => {
                setRejecting(null);
                void state.rejectSelected(selectionFor(rejecting));
              }}
            >
              <X size={16} aria-hidden="true" />
              确认拒绝
            </button>
          </footer>
        </ResourceContentModal>
      )}
    </section>
  );
}

const recordEditorKeys: Record<string, readonly string[]> = {
  names: ["name", "role"],
  credits: ["name", "role"],
  pairs: ["type", "value"],
};
const recordEditorLabels: Record<string, string> = {
  name: "名称",
  role: "角色",
  relation: "关系",
  type: "类别",
  value: "内容",
};

function RecordListEditor({
  id,
  field,
  records,
  onChange,
}: {
  id: string;
  field: ContentIndexField;
  records: readonly ContentIndexValue[];
  onChange: (value: ContentIndexValue) => void;
}) {
  const keys = recordEditorKeys[field.format] ?? [];
  const update = (index: number, value: ContentIndexValue) =>
    onChange(records.map((row, i) => (i === index ? value : row)));
  return (
    <div
      className="resource-content__record-editor"
      id={id}
      role="group"
      aria-label={field.label}
    >
      {records.map((row, index) => (
        <div className="resource-content__record" key={index}>
          {typeof row === "string" ? (
            <input
              type="text"
              aria-label={`${field.label} ${index + 1}`}
              value={row}
              onChange={(event) => update(index, event.currentTarget.value)}
            />
          ) : isContentRecord(row) && keys.length > 0 ? (
            (keys.includes("type") &&
            ("relation" in row || ("name" in row && !("value" in row)))
              ? ["relation", "name"]
              : keys
            ).map((key) => (
              <input
                key={key}
                type="text"
                aria-label={`${field.label} ${index + 1} ${recordEditorLabels[key]}`}
                placeholder={recordEditorLabels[key]}
                value={typeof row[key] === "string" ? row[key] : ""}
                onChange={(event) => {
                  update(index, { ...row, [key]: event.currentTarget.value });
                }}
              />
            ))
          ) : (
            <span>{contentCellText(row)}</span>
          )}
          <button
            type="button"
            className="resource-content__icon"
            title="移除本项"
            aria-label={`移除 ${field.label} ${index + 1}`}
            onClick={() => onChange(records.filter((_, i) => i !== index))}
          >
            <X size={14} aria-hidden="true" />
          </button>
        </div>
      ))}
      <button
        type="button"
        className="resource-content__inline-action"
        onClick={() =>
          onChange([
            ...records,
            Object.fromEntries(keys.map((key) => [key, ""])),
          ])
        }
      >
        <Plus size={14} aria-hidden="true" />
        添加一项
      </button>
    </div>
  );
}

function ContentFieldEditor({
  field,
  definition,
  values,
  answerValues,
  comparison,
  changed,
  onChange,
  onUndo,
}: {
  field: ContentIndexField;
  definition: ContentIndexDefinition;
  values: ContentIndexValues;
  answerValues: ContentIndexValues;
  comparison: ReactNode;
  changed: boolean;
  onChange: (value: ContentIndexValue) => void;
  onUndo: () => void;
}) {
  const id = useId();
  const uncertainty = contentUncertainty(answerValues[field.id]);
  const value = uncertainty ? undefined : values[field.id];
  const classificationField =
    field.summary === "template" && field.template === "*";
  const options = field.options.map((option) => ({
    key: option,
    label: option,
  }));
  const tag = contentFieldIsTag(field);
  const sequence =
    Array.isArray(value) &&
    value.every(
      (part) => typeof part === "string" || (tag && typeof part === "number"),
    );
  const multi =
    field.format !== "choice" &&
    (tag ||
      field.format === "subjects" ||
      field.format.includes("多选") ||
      sequence);
  const scalar =
    value == null ||
    typeof value === "string" ||
    (tag && typeof value === "number");
  const state = contentCellState(answerValues, field.id);
  const recordList =
    !classificationField &&
    Object.hasOwn(recordEditorKeys, field.format) &&
    (Array.isArray(value) || value == null || state === "not-available");
  const infoSources = field.id === INFORMATION_SOURCES_FIELD;
  const legacyWiki = values[LEGACY_WIKI_PAGES_FIELD];
  const sourceText = infoSources
    ? informationSourcesText(value, legacyWiki)
    : undefined;
  let input: ReactNode;
  if (infoSources && (value == null || sourceText !== undefined)) {
    input = (
      <textarea
        id={id}
        rows={3}
        value={sourceText ?? ""}
        onChange={(event) =>
          onChange(
            editedInformationSources(
              event.currentTarget.value,
              value,
              legacyWiki,
            ),
          )
        }
      />
    );
  } else if (classificationField) {
    const templates = reviewTemplateOptions(definition);
    const active = templates.find(({ id }) => id === value)?.id ?? "";
    input = (
      <select
        id={id}
        value={active}
        aria-invalid={active === "" || undefined}
        className="resource-content__classification"
        data-review-cell-tone={active === "" ? "blocked" : undefined}
        onChange={(event) => onChange(event.currentTarget.value)}
      >
        <option value="" disabled>
          请选择分类
        </option>
        {templates.map(({ id, label }) => (
          <option key={id} value={id}>
            {label}
          </option>
        ))}
      </select>
    );
  } else if (recordList) {
    input = (
      <RecordListEditor
        id={id}
        field={field}
        records={Array.isArray(value) && state !== "not-available" ? value : []}
        onChange={onChange}
      />
    );
  } else if (!multi && options.length > 0 && scalar) {
    const active = typeof value === "string" ? value : "";
    input = (
      <select
        id={id}
        value={active}
        onChange={(event) => onChange(event.currentTarget.value)}
      >
        <option value="">空白</option>
        <option value="暂无">暂无</option>
        {active !== "" &&
        active !== "暂无" &&
        !options.some(({ key }) => key === active) ? (
          <option value={active}>{active}</option>
        ) : null}
        {options
          .filter(({ key }) => key !== "" && key !== "暂无")
          .map(({ key, label }) => (
            <option key={key} value={key}>
              {label}
            </option>
          ))}
      </select>
    );
  } else if (multi && (scalar || sequence)) {
    input = (
      <textarea
        id={id}
        rows={2}
        value={
          Array.isArray(value)
            ? value.join("\n")
            : value == null
              ? ""
              : String(value)
        }
        onChange={(event) => {
          const text = event.currentTarget.value;
          onChange(
            text === "暂无" ? text : text === "" ? [] : text.split(/\r?\n/u),
          );
        }}
      />
    );
  } else if (scalar) {
    input = (
      <textarea
        id={id}
        rows={field.summary === "intro" ? 4 : 2}
        value={typeof value === "string" ? value : ""}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    );
  } else {
    input = (
      <pre id={id} className="resource-content__field-value">
        {JSON.stringify(value, null, 2)}
      </pre>
    );
  }
  return (
    <div className="resource-content__field">
      {recordList ? (
        <span title={field.meaning}>
          {field.label}
          <FieldRule field={field} />
        </span>
      ) : (
        <label htmlFor={id} title={field.meaning}>
          {field.label}
          <FieldRule field={field} />
        </label>
      )}
      <div className="resource-content__field-control">
        {input}
        <div className="resource-content__field-actions">
          {uncertainty ? (
            <UncertainFieldValue note={uncertainty.note} />
          ) : (
            <ReviewFieldResponse field={field} state={state} />
          )}
          {!classificationField && state !== "not-available" ? (
            <button
              type="button"
              className="resource-content__inline-action"
              aria-label={`将 ${field.label} 标为暂无`}
              onClick={() => onChange("暂无")}
            >
              标为暂无
            </button>
          ) : null}
          {changed ? (
            <button
              type="button"
              className="resource-content__inline-action"
              onClick={onUndo}
            >
              撤销修改
            </button>
          ) : null}
        </div>
        {comparison}
      </div>
    </div>
  );
}

function candidateChangeInProgress(
  state: ResourceContentIndexState,
  target: ContentIndexTarget,
): boolean {
  return (
    state.packageTaskInProgress(target) ||
    !state.activityReady ||
    state.activityError !== null
  );
}

function ContentItemDialog({
  item,
  view,
  state,
  itemLocalFacts,
  onDirtyChange,
  onClose,
  readOnly,
}: {
  item: Item;
  view: ContentIndexView | undefined;
  state: ResourceContentIndexState;
  itemLocalFacts: ItemLocalFacts | undefined;
  onDirtyChange?: ((dirty: boolean) => void) | undefined;
  onClose: () => void;
  readOnly: boolean;
}) {
  const [edits, setEdits] = useState<ContentIndexValues>({});
  const [editing, setEditing] = useState(false);
  const [sourceRef, setSourceRef] = useState<string | null>(null);
  const [source, setSource] = useState<ContentSourceDocument | null>(null);
  const [sourceError, setSourceError] = useState<string | null>(null);
  const readSequence = useRef(0);
  const dialog = useRef<HTMLDialogElement>(null);
  const dirty = Object.keys(edits).length > 0;
  const headingId = useId();
  const definition = state.definition ?? emptyDefinition;
  const candidate = view?.candidate;
  const task = state.tasks[contentIndexTargetKey(item.target)];
  const locked =
    readOnly || state.busy || candidateChangeInProgress(state, item.target);
  const proposed: ContentIndexValues = {
    ...(candidate?.values ?? view?.values ?? noValues),
    ...edits,
  };
  const previous = candidate && view?.published ? view.values : noValues;
  const classification = candidate
    ? reviewClassification(definition, proposed, previous)
    : undefined;
  const classificationBlocked =
    classification !== undefined && classification.type === undefined;
  const values = classification?.values ?? proposed;
  const allReferences = candidate?.references ?? view?.references ?? [];
  const references = allReferences.filter(
    (ref) => !isIndexSnapshotReference(ref),
  );
  const referencesPage = useResourceTablePages(references);
  const snapshot = allReferences.find(
    (ref) => ref.relative_ref === sourceRef && isIndexSnapshotReference(ref),
  );
  const snapshotLabel = snapshot ? indexSnapshotLabel(snapshot) : null;
  const name = contentTitle(definition, values, item.name);
  const applicable = contentFields(
    definition,
    classification?.scope ?? values,
  ).filter(({ id }) => id !== LEGACY_WIKI_PAGES_FIELD);
  const shownIds = new Set(applicable.map(({ id }) => id));
  const other = [
    ...new Set([...Object.keys(values), ...Object.keys(previous)]),
  ].filter((id) => id !== LEGACY_WIKI_PAGES_FIELD && !shownIds.has(id));
  const previousFields = new Map(
    contentFields(definition, previous).map((field) => [field.id, field]),
  );
  const comparison = (id: string) =>
    previousFieldNote(
      previous,
      proposed,
      id,
      previousFields.get(id)?.summary === "template" &&
        contentCellState(previous, id) === "provided"
        ? contentTemplateLabel(definition, previous)
        : undefined,
    );
  const metadata = source?.metadata ?? {};
  const metaString = (id: string) =>
    typeof metadata[id] === "string" ? metadata[id] : "";

  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => {
      ++readSequence.current;
    };
  }, []);

  useEffect(() => {
    onDirtyChange?.(dirty);
    return () => onDirtyChange?.(false);
  }, [dirty, onDirtyChange]);

  function closeDetail() {
    if (
      !state.busy &&
      (!dirty || window.confirm("审核编辑尚未保存。放弃修改并关闭？"))
    )
      onClose();
  }

  function closeReader() {
    ++readSequence.current;
    setSourceRef(null);
    setSource(null);
    setSourceError(null);
  }

  async function openReader(relativeRef: string) {
    const sequence = ++readSequence.current;
    setSourceRef(relativeRef);
    setSource(null);
    setSourceError(null);
    try {
      const result = await state.open(item.target, relativeRef);
      if (result.relative_ref !== relativeRef)
        throw new Error("返回的资料引用不匹配");
      if (readSequence.current === sequence) setSource(result);
    } catch (cause) {
      if (readSequence.current === sequence)
        setSourceError(`未能读取这份资料：${contentIndexErrorText(cause)}`);
    }
  }

  return (
    <dialog
      ref={dialog}
      className="resource-content__dialog"
      aria-labelledby={headingId}
      onCancel={(event) => {
        event.preventDefault();
        if (sourceRef) closeReader();
        else closeDetail();
      }}
    >
      <header>
        <div>
          <p>
            {sourceRef
              ? snapshotLabel
                ? snapshotLabel + "快照"
                : "索引资料"
              : "资源审查"}
          </p>
          <h2 id={headingId}>
            {sourceRef
              ? metaString("title") ||
                (snapshotLabel ? "本地" + snapshotLabel : "本地资料")
              : name}
          </h2>
          <span>{item.packageName}</span>
        </div>
        <button
          type="button"
          className="resource-content__icon"
          title="关闭"
          aria-label="关闭"
          disabled={state.busy}
          onClick={sourceRef ? closeReader : closeDetail}
        >
          <X size={18} aria-hidden="true" />
        </button>
      </header>
      <div className="resource-content__dialog-body resource-table-page">
        {sourceRef ? (
          <>
            <PackageSourcePath
              packageName={item.packageName}
              path={sourceRef}
              label={
                snapshotLabel ? `本地${snapshotLabel}引用` : "本地资料引用"
              }
            />
            {sourceError ? (
              <p className="resource-content__error" role="alert">
                {sourceError}
              </p>
            ) : source ? (
              <>
                {attributionFields.some(([key]) => metaString(key)) ? (
                  <dl className="resource-content__attribution">
                    {attributionFields.map(([key, label]) =>
                      metaString(key) ? (
                        <div key={key}>
                          <dt>{label}</dt>
                          <dd>{metaString(key)}</dd>
                        </div>
                      ) : null,
                    )}
                  </dl>
                ) : null}
                {snapshot ? (
                  <IndexSnapshotText document={source} reference={snapshot} />
                ) : (
                  <SourceDocumentText
                    text={source.text}
                    url={metadata.url}
                    coverage={metadata.coverage}
                    scope={metadata.scope}
                  />
                )}
              </>
            ) : (
              <p role="status">正在读取资料…</p>
            )}
          </>
        ) : (
          <>
            {state.operationError ? (
              <p className="resource-content__error" role="alert">
                {state.operationError}
              </p>
            ) : null}
            {candidate?.stale ? (
              <p
                className="resource-content__error"
                role="alert"
                data-review-cell-tone="blocked"
              >
                资源或凭证已经变更，此候选不能批准。
              </p>
            ) : null}
            {classificationBlocked && !candidate?.stale ? (
              <p
                className="resource-content__error"
                role="alert"
                data-review-cell-tone="blocked"
              >
                {retiredContentLabel(definition, values)
                  ? "原分类已停用，请选择当前分类后再批准。"
                  : "未分类，不能批准。"}
              </p>
            ) : null}
            {candidate || task?.executionRef ? (
              <p className="resource-content__execution">
                任务编号{" "}
                <code>{candidate?.execution_ref ?? task?.executionRef}</code>
              </p>
            ) : null}
            {itemLocalFacts && (
              <section
                className="resource-content__detail-group"
                aria-label="本地属性"
              >
                <h3>
                  本地属性 <small>脚本采集 · 只读</small>
                </h3>
                <ResourceItemLocalFacts facts={itemLocalFacts} />
              </section>
            )}
            <section
              className="resource-content__detail-group"
              aria-label="索引字段"
            >
              <h3>索引字段</h3>
              <div className="resource-content__fields">
                {applicable.map((field) =>
                  editing && !candidate?.stale ? (
                    <ContentFieldEditor
                      key={field.id}
                      field={field}
                      definition={definition}
                      values={values}
                      answerValues={proposed}
                      comparison={comparison(field.id)}
                      changed={Object.hasOwn(edits, field.id)}
                      onChange={(value) =>
                        setEdits((current) => ({
                          ...current,
                          [field.id]: value,
                          ...(field.id === INFORMATION_SOURCES_FIELD &&
                          Object.hasOwn(proposed, LEGACY_WIKI_PAGES_FIELD)
                            ? { [LEGACY_WIKI_PAGES_FIELD]: null }
                            : {}),
                        }))
                      }
                      onUndo={() =>
                        setEdits((current) =>
                          Object.fromEntries(
                            Object.entries(current).filter(
                              ([id]) =>
                                id !== field.id &&
                                (field.id !== INFORMATION_SOURCES_FIELD ||
                                  id !== LEGACY_WIKI_PAGES_FIELD),
                            ),
                          ),
                        )
                      }
                    />
                  ) : (
                    <dl className="resource-content__field" key={field.id}>
                      <dt title={field.meaning}>
                        {field.label}
                        <FieldRule field={field} />
                      </dt>
                      <dd>
                        {field.id === INFORMATION_SOURCES_FIELD ? (
                          <IndexSourcesFieldValue
                            value={proposed[field.id]}
                            legacy={proposed[LEGACY_WIKI_PAGES_FIELD]}
                            references={allReferences}
                            onRead={(ref) => void openReader(ref.relative_ref)}
                            fallback={
                              <FieldValue
                                field={field}
                                values={proposed}
                                id={field.id}
                              />
                            }
                          />
                        ) : (
                          <FieldValue
                            field={field}
                            values={proposed}
                            id={field.id}
                            text={
                              field.summary === "template" &&
                              contentCellState(proposed, field.id) ===
                                "provided"
                                ? contentTemplateLabel(definition, proposed)
                                : undefined
                            }
                          />
                        )}
                        {comparison(field.id)}
                      </dd>
                    </dl>
                  ),
                )}
                {other.map((id) => (
                  <dl className="resource-content__field" key={id}>
                    <dt>{previousFields.get(id)?.label ?? id}</dt>
                    <dd>
                      <FieldValue values={values} id={id} />
                      {comparison(id)}
                    </dd>
                  </dl>
                ))}
              </div>
            </section>
            <section
              className="resource-content__detail-group"
              aria-label="本地索引资料"
            >
              <h3>
                本地索引资料 <small>{references.length}</small>
              </h3>
              {view?.source_directory ? (
                <PackageSourcePath
                  packageName={item.packageName}
                  path={view.source_directory}
                />
              ) : null}
              {references.length ? (
                <ResourceTable
                  className="resource-content__references"
                  label="本地资料引用表格"
                  aria-label="本地资料引用"
                  columns={resourceTableColumns([["类型", 104, 56], ["本地引用", 280, 96], ["操作", 76, 64]])}
                  scrollKey={referencesPage.pageKey}
                  pager={referencesPage.pager.total > referencesPage.pager.limit ? <WorkListPager {...referencesPage.pager} label="本地资料引用分页" /> : null}
                >
                  <tbody>
                    {referencesPage.rows.map((ref) => (
                      <tr key={ref.relative_ref}>
                        <td>{ref.kind || "资料"}</td>
                        <td>
                          <code>{ref.relative_ref}</code>
                        </td>
                        <td>
                          <button
                            type="button"
                            className="resource-content__inline-action"
                            onClick={() => void openReader(ref.relative_ref)}
                          >
                            <FileText size={15} aria-hidden="true" />
                            阅读
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </ResourceTable>
              ) : (
                <p className="resource-content__muted">没有本地资料引用</p>
              )}
            </section>
          </>
        )}
      </div>
      <footer>
        {sourceRef ? (
          <button type="button" onClick={closeReader}>
            返回详情
          </button>
        ) : (
          <>
            {candidate && state.canDiscard ? (
              <button
                type="button"
                disabled={locked}
                onClick={async () => {
                  if (
                    !window.confirm(
                      "拒绝本项待审结果？已批准值和已保存资料不会被删除。",
                    )
                  )
                    return;
                  if (
                    await state.discard({
                      target: item.target,
                      executionRef: candidate.execution_ref,
                    })
                  )
                    onClose();
                }}
              >
                放弃候选
              </button>
            ) : null}
            <div className="resource-content__tools">
              {candidate ? (
                <>
                  <button
                    type="button"
                    disabled={locked || candidate.stale}
                    onClick={() => {
                      if (editing) setEdits({});
                      setEditing(!editing);
                    }}
                  >
                    {editing ? "取消编辑" : "编辑字段"}
                  </button>
                  <button
                    type="button"
                    className="resource-content__primary"
                    disabled={
                      locked || candidate.stale || classificationBlocked
                    }
                    onClick={async () => {
                      const result = await state.approve([
                        {
                          target: item.target,
                          executionRef: candidate.execution_ref,
                          edits,
                        },
                      ]);
                      if (result) onClose();
                    }}
                  >
                    <Check size={16} aria-hidden="true" />
                    {editing ? "保存并批准" : "批准"}
                  </button>
                </>
              ) : (
                <button type="button" onClick={closeDetail}>
                  关闭详情
                </button>
              )}
            </div>
          </>
        )}
      </footer>
    </dialog>
  );
}
