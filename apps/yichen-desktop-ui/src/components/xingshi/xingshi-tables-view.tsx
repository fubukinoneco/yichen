import { Check, Database, RefreshCw, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import type {
  CollectionFieldDefinition,
  CollectionQueryRequest,
  CollectionQueryResult,
  CollectionValueKind,
  CollectionViewDefinition,
  ConfirmationBinding,
  XingshiKnowledgeReviewAction,
  XingshiKnowledgeReviewItem,
  XingshiKnowledgeReviewPlan,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { ConfirmationViewModel } from "../../core/confirmation-view.js";
import { effectAttributes } from "../../design/effects.js";
import {
  type XingshiTableRuntimePort,
  xingshiTableRuntime,
} from "../../platform/xingshi-table-runtime.js";
import type { XingshiExternalAccessStatus } from "../../platform/xingshi-formal-runtime.js";
import { requireStandardCollectionTool } from "../../tools/standard-tools/collection.js";
import { ConfirmationLayer } from "../../ui/confirmation-layer.js";

const collectionTool = requireStandardCollectionTool();
const CollectionViewTool = collectionTool.renderer;
const appendCollectionPage = collectionTool.appendPage;
const createCollectionQuery = collectionTool.createQuery;

type TableTarget = "pending" | "knowledge";

const tabs: ReadonlyArray<Readonly<{ target: TableTarget; label: string }>> = [
  { target: "pending", label: "待审核知识" },
  { target: "knowledge", label: "正式知识" },
];

const definitions: Readonly<Record<TableTarget, CollectionViewDefinition>> = {
  pending: tableDefinition("xingshi.pending_knowledge", [
    field("pending.id", "ID", "integer"),
    field("pending.resource_id", "资源 ID", "integer"),
    field("pending.review_status", "审核状态", "text"),
    field("pending.revision", "修订", "integer"),
    field("pending.source_kind", "来源", "text"),
    field("pending.title", "标题", "text", true),
    field("pending.updated_at", "更新时间", "integer"),
  ]),
  knowledge: tableDefinition("xingshi.knowledge_base", [
    field("knowledge.id", "ID", "integer"),
    field("knowledge.tags", "标签", "text"),
    field("knowledge.title", "标题", "text", true),
    field("knowledge.updated_at", "更新时间", "integer"),
    field("knowledge.version", "版本", "integer"),
  ]),
};

export function XingshiTablesView({
  workspaceId,
  runtime = xingshiTableRuntime,
}: Readonly<{
  workspaceId: string;
  runtime?: XingshiTableRuntimePort;
}>) {
  const [target, setTarget] = useState<TableTarget>("pending");
  const [query, setQuery] = useState(() => createCollectionQuery(50));
  const [result, setResult] = useState<CollectionQueryResult | null>(null);
  const [selected, setSelected] = useState<ReadonlyArray<string>>([]);
  const [error, setError] = useState<string | null>(null);
  const [reviewPlan, setReviewPlan] =
    useState<XingshiKnowledgeReviewPlan | null>(null);
  const [reviewBusy, setReviewBusy] = useState(false);
  const [reviewError, setReviewError] = useState<string | null>(null);
  const requestSequence = useRef(0);
  const root = useRef<HTMLElement>(null);
  const presented = useRef(true);
  const accessEpoch = useRef(0);
  const scope = useRef({ workspaceId, runtime });
  scope.current = { workspaceId, runtime };
  const [access, setAccess] = useState<XingshiExternalAccessStatus | null>(null);
  const accessRef = useRef<XingshiExternalAccessStatus | null>(null);
  const observation = useRef<Promise<XingshiExternalAccessStatus> | null>(null);
  const accessKey = access?.state === "available" ? externalAccessKey(access) : null;
  const accessReason = access?.state === "locked"
    ? "认知整理尚未结束，暂不能浏览或修改数据。"
    : "暂不能确认认知整理状态，已暂停数据访问。";
  const observeAccess = useCallback(() => {
    if (document.hidden || !presented.current) return Promise.reject(new Error("数据页面当前不可见"));
    if (observation.current) return observation.current;
    const epoch = accessEpoch.current;
    const flight: Promise<XingshiExternalAccessStatus> = runtime.externalAccessStatus().then(next => {
      if (scope.current.runtime !== runtime || scope.current.workspaceId !== workspaceId
        || document.hidden || !presented.current || accessEpoch.current !== epoch)
        throw new Error("数据页面身份或显示状态已变化");
      if (next.schema_version !== 1 || next.personal_workspace_id !== workspaceId
        || !["available", "locked", "unknown"].includes(next.state)
        || (next.state !== "unknown" && typeof next.lifecycle_token !== "string"))
        throw new Error("认知整理状态不可确认");
      if (externalAccessKey(accessRef.current) !== externalAccessKey(next)) {
        requestSequence.current += 1;
      }
      accessRef.current = next;
      setAccess(next);
      return next;
    }).catch(error => {
      if (accessEpoch.current === epoch) {
        requestSequence.current += 1;
        accessRef.current = null;
        setAccess(null);
      }
      throw error;
    }).finally(() => { if (observation.current === flight) observation.current = null; });
    observation.current = flight;
    return flight;
  }, [runtime, workspaceId]);

  useEffect(() => {
    let active = true, timer: ReturnType<typeof setTimeout> | null = null;
    const stop = () => { if (timer !== null) clearTimeout(timer); timer = null; };
    const poll = async () => {
      if (!active || document.hidden || !presented.current) return;
      try { await observeAccess(); } catch { /* Fail closed; no task operation. */ }
      if (active && !document.hidden && presented.current) timer = setTimeout(() => void poll(), 2000);
    };
    const visibility = () => {
      stop(); accessEpoch.current += 1; requestSequence.current += 1;
      accessRef.current = null; setAccess(null);
      if (active && !document.hidden && presented.current) void poll();
    };
    const intersection = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(entries => {
      const next = entries.some(entry => entry.target === root.current && entry.isIntersecting);
      if (next !== presented.current) { presented.current = next; visibility(); }
    });
    if (root.current) intersection?.observe(root.current);
    document.addEventListener("visibilitychange", visibility);
    visibility();
    return () => {
      active = false; stop(); accessEpoch.current += 1; requestSequence.current += 1;
      accessRef.current = null; observation.current = null;
      intersection?.disconnect(); document.removeEventListener("visibilitychange", visibility);
    };
  }, [observeAccess]);

  const load = useCallback(
    async (
      table: TableTarget,
      nextQuery: CollectionQueryRequest,
      append: boolean,
    ) => {
      let sequence: number | null = null;
      try {
        const before = await observeAccess();
        if (before.state !== "available") return;
        sequence = ++requestSequence.current;
        setError(null);
        if (!append) setResult(null);
        const nextResult = await queryTable(runtime, table, nextQuery);
        const after = await observeAccess();
        if (requestSequence.current !== sequence) return;
        if (after.state !== "available" || externalAccessKey(before) !== externalAccessKey(after)) return;
        setResult((current) =>
          append && current !== null
            ? appendCollectionPage(current, nextResult)
            : nextResult,
        );
        setQuery(nextQuery);
        if (!append) setSelected([]);
      } catch {
        if (sequence !== null && requestSequence.current === sequence) {
          setError("无法读取星识的待审核知识和知识库");
        }
      }
    },
    [runtime, observeAccess],
  );

  useEffect(() => {
    if (accessKey === null) return;
    const initialQuery = createCollectionQuery(50);
    void load(target, initialQuery, false);
    return () => {
      requestSequence.current += 1;
    };
  }, [target, load, accessKey]);

  const planReview = useCallback(
    async (action: XingshiKnowledgeReviewAction) => {
      if (target !== "pending" || result === null || accessKey === null) return;
      const items = reviewItems(result, selected, action);
      if (items.length === 0) {
        setError("请选择仍处于待审核状态的知识");
        return;
      }
      setReviewError(null);
      try {
        const before = await observeAccess();
        if (before.state !== "available") return;
        const plan = await runtime.reviewPlan({ items });
        const after = await observeAccess();
        if (after.state === "available" && externalAccessKey(before) === externalAccessKey(after)) setReviewPlan(plan);
      } catch {
        setError("无法创建知识审核确认计划");
      }
    },
    [result, runtime, selected, target, accessKey, observeAccess],
  );

  const confirmReview = useCallback(
    async (confirmation: ConfirmationBinding) => {
      setReviewBusy(true);
      setReviewError(null);
      try {
        if ((await observeAccess()).state !== "available") throw new Error(accessReason);
        await runtime.reviewConfirm({ confirmation });
        setReviewPlan(null);
        setSelected([]);
        await load("pending", createCollectionQuery(50), false);
      } catch {
        setReviewError("知识审核未提交，列表可能已发生变化");
      } finally {
        setReviewBusy(false);
      }
    },
    [load, runtime, observeAccess, accessReason],
  );

  return (
    <section
      ref={root}
      className="system-surface xingshi-tables"
      aria-labelledby="xingshi-tables-title"
    >
      <header className="xingshi-tables__header">
        <div>
          <Database size={20} aria-hidden="true" />
          <h1 id="xingshi-tables-title">知识审核与知识库（星识）</h1>
        </div>
        <div className="xingshi-tables__actions">
          {target === "pending" ? (
            <>
              <button
                type="button"
                aria-label="批准选中的待审核知识"
                data-tooltip="批准"
                disabled={selected.length === 0 || accessKey === null}
                onClick={() => void planReview("approve")}
                {...effectAttributes("press_feedback")}
              >
                <Check size={16} aria-hidden="true" />
              </button>
              <button
                type="button"
                aria-label="拒绝选中的待审核知识"
                data-tooltip="拒绝"
                disabled={selected.length === 0 || accessKey === null}
                onClick={() => void planReview("reject")}
                {...effectAttributes("press_feedback")}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </>
          ) : null}
          <button
            type="button"
            aria-label="刷新当前数据表"
            data-tooltip="刷新"
            disabled={accessKey === null}
            onClick={() => void load(target, createCollectionQuery(50), false)}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw size={16} aria-hidden="true" />
          </button>
        </div>
      </header>
      <nav className="xingshi-tables__tabs" aria-label="知识审核与知识库（星识）">
        {tabs.map((tab) => (
          <button
            key={tab.target}
            type="button"
            aria-current={target === tab.target ? "page" : undefined}
            disabled={accessKey === null}
            onClick={() => setTarget(tab.target)}
            {...effectAttributes("press_feedback")}
          >
            {tab.label}
          </button>
        ))}
      </nav>
      {accessKey === null ? <p className="xingshi-tables__status" role="status">{accessReason}</p> : null}
      <div className="xingshi-tables__content">
        {result === null ? (
          <div className="xingshi-tables__status" role="status">
            {accessKey === null ? accessReason : error ?? "正在读取数据表…"}
          </div>
        ) : (
          <CollectionViewTool
            capabilities={{
              search: accessKey !== null,
              filter: accessKey !== null,
              sort: accessKey !== null,
              multiSelect: accessKey !== null,
            }}
            definition={definitions[target]}
            query={query}
            result={result}
            selectedItemIds={selected}
            onQuery={(nextQuery) =>
              void load(target, nextQuery, nextQuery.page.cursor !== null)
            }
            onSelectionChange={setSelected}
          />
        )}
      </div>
      {result === null || error === null ? null : (
        <p className="xingshi-tables__error" role="alert">
          {error}
        </p>
      )}
      {reviewPlan === null ? null : (
        <ConfirmationLayer
          model={reviewConfirmationModel(reviewPlan)}
          busy={reviewBusy || accessKey === null}
          error={reviewError}
          onCancel={() => {
            if (!reviewBusy) {
              setReviewPlan(null);
              setReviewError(null);
            }
          }}
          onConfirm={confirmReview}
        />
      )}
    </section>
  );
}

function externalAccessKey(value: XingshiExternalAccessStatus | null): string {
  return value ? JSON.stringify([value.person_id, value.personal_workspace_id,
    value.runtime_generation, value.lifecycle_token, value.state]) : "unknown";
}

export function reviewItems(
  result: CollectionQueryResult,
  selected: ReadonlyArray<string>,
  action: XingshiKnowledgeReviewAction,
): Array<XingshiKnowledgeReviewItem> {
  const selectedIds = new Set(selected);
  return result.page.items
    .filter((row) => selectedIds.has(row.item_id))
    .map((row) => ({
      pending_id: numericCell(row, "pending.id"),
      expected_revision: numericCell(row, "pending.revision"),
      status: textCell(row, "pending.review_status"),
    }))
    .filter(
      (item) =>
        item.pending_id > 0 &&
        item.expected_revision > 0 &&
        item.status === "pending",
    )
    .map(({ pending_id, expected_revision }) => ({
      pending_id,
      expected_revision,
      action,
    }))
    .sort((left, right) => left.pending_id - right.pending_id)
    .slice(0, 100);
}

function numericCell(
  row: CollectionQueryResult["page"]["items"][number],
  fieldId: string,
): number {
  const value = row.cells.find((cell) => cell.field_id === fieldId)?.value;
  return typeof value === "number" && Number.isSafeInteger(value) ? value : 0;
}

function textCell(
  row: CollectionQueryResult["page"]["items"][number],
  fieldId: string,
): string {
  const value = row.cells.find((cell) => cell.field_id === fieldId)?.value;
  return typeof value === "string" ? value : "";
}

export function reviewConfirmationModel(
  plan: XingshiKnowledgeReviewPlan,
): ConfirmationViewModel {
  return {
    binding: plan.confirmation,
    risk: "consequential",
    title: "确认知识审核",
    summary: `将批准 ${plan.approved_count} 项，拒绝 ${plan.rejected_count} 项。`,
    details: [`共 ${plan.items.length} 项待审核知识`],
    confirmLabel: "提交审核",
    cancelLabel: "取消",
  };
}

function queryTable(
  runtime: XingshiTableRuntimePort,
  target: TableTarget,
  query: CollectionQueryRequest,
): Promise<CollectionQueryResult> {
  return target === "pending"
    ? runtime.pending(query)
    : runtime.knowledge(query);
}

function tableDefinition(
  viewId: string,
  fields: ReadonlyArray<CollectionFieldDefinition>,
): CollectionViewDefinition {
  return {
    view_id: viewId,
    kind: "table",
    fields: [...fields],
    selectable: true,
    multi_select: true,
  };
}

function field(
  fieldId: string,
  label: string,
  valueKind: CollectionValueKind,
  primary = false,
): CollectionFieldDefinition {
  return {
    field_id: fieldId,
    label,
    value_kind: valueKind,
    sortable: true,
    filterable: true,
    primary,
  };
}
