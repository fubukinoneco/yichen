import { Database, LoaderCircle, Maximize2, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import type {
  XingshiKnowledgeMaterialSliceEntry as ContractSliceEntry,
  XingshiKnowledgeMaterialSlicePageRequest as ContractSlicePageRequest,
  XingshiKnowledgeMaterialSlicePageResult as ContractSlicePageResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { ResourceFullTextDialog } from "./resource-full-text-dialog.js";
import "./resource-knowledge-slice-page.css";

export type ResourceKnowledgeSliceTarget = Readonly<{
  resource_id: number;
  item_id: string;
  display_name: string;
  package_name?: string;
}>;

export type ResourceKnowledgeSliceEntry = ContractSliceEntry;
export type ResourceKnowledgeSlicePageRequest = ContractSlicePageRequest;
export type ResourceKnowledgeSlicePageResult = ContractSlicePageResult;

export type ResourceKnowledgeSlicePageLoader = (
  request: ResourceKnowledgeSlicePageRequest,
) => Promise<ResourceKnowledgeSlicePageResult>;

function targetKey(
  target: Pick<ResourceKnowledgeSliceTarget, "resource_id" | "item_id">,
): string {
  return JSON.stringify([target.resource_id, target.item_id]);
}

function displayValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  return JSON.stringify(value) ?? String(value);
}

function formatTime(value: number | null): string {
  if (value === null) return "未发布";
  return new Intl.DateTimeFormat("zh-CN", {
    dateStyle: "short",
    timeStyle: "short",
    hour12: false,
  }).format(new Date(value));
}

function errorCode(error: unknown): string | null {
  return typeof error === "object" && error !== null && "code" in error
    ? String((error as { code: unknown }).code)
    : null;
}

export function resourceKnowledgeSliceRequestIsCurrent(
  requestRevision: number,
  currentRevision: number,
  requestTargetKey: string,
  currentTargetKey: string,
): boolean {
  return (
    requestRevision === currentRevision && requestTargetKey === currentTargetKey
  );
}

export function ResourceKnowledgeSlicePage({
  workspaceId,
  targets,
  loadPage,
  onRefreshTargets,
  initialTarget = null,
}: Readonly<{
  workspaceId: string;
  targets: readonly ResourceKnowledgeSliceTarget[];
  loadPage?: ResourceKnowledgeSlicePageLoader;
  onRefreshTargets?: () => Promise<void>;
  initialTarget?: ResourceKnowledgeSliceTarget | null;
}>) {
  const [selectedKey, setSelectedKey] = useState<string>(() =>
    initialTarget === null ? "" : targetKey(initialTarget),
  );
  const [targetQuery, setTargetQuery] = useState("");
  const [pageSize, setPageSize] = useState(20);
  const [offset, setOffset] = useState(0);
  const [page, setPage] = useState<ResourceKnowledgeSlicePageResult | null>(
    null,
  );
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [refreshingTargets, setRefreshingTargets] = useState(false);
  const [fullText, setFullText] = useState<Readonly<{
    title: string;
    value: string;
    sourceKey: string;
  }> | null>(null);
  const knowledgeVersionRef = useRef<number | null>(null);
  const requestRevisionRef = useRef(0);
  const activeTargetKeyRef = useRef(selectedKey);

  const selectedTarget = useMemo(
    () => targets.find((target) => targetKey(target) === selectedKey) ?? null,
    [selectedKey, targets],
  );
  const visibleTargets = useMemo(() => {
    const query = targetQuery.trim().toLocaleLowerCase();
    if (query === "") return targets;
    return targets.filter((target) =>
      `${target.display_name} ${target.package_name ?? ""} ${target.item_id}`
        .toLocaleLowerCase()
        .includes(query),
    );
  }, [targetQuery, targets]);

  const load = useCallback(
    async (nextOffset: number, resetVersion = false): Promise<void> => {
      const target = selectedTarget;
      if (target === null || loadPage === undefined) return;
      const targetKeyAtStart = selectedKey;
      const revision = requestRevisionRef.current + 1;
      requestRevisionRef.current = revision;
      setLoading(true);
      setError(null);
      setNotice(null);
      try {
        const result = await loadPage({
          workspace_id: workspaceId,
          resource_id: target.resource_id,
          item_id: target.item_id,
          expected_knowledge_version:
            resetVersion || nextOffset === 0
              ? null
              : knowledgeVersionRef.current,
          offset: nextOffset,
          limit: pageSize,
        });
        if (
          !resourceKnowledgeSliceRequestIsCurrent(
            revision,
            requestRevisionRef.current,
            targetKeyAtStart,
            activeTargetKeyRef.current,
          )
        ) {
          return;
        }
        setPage(result);
        knowledgeVersionRef.current = result.knowledge_version;
        setOffset(nextOffset);
      } catch (cause) {
        if (
          !resourceKnowledgeSliceRequestIsCurrent(
            revision,
            requestRevisionRef.current,
            targetKeyAtStart,
            activeTargetKeyRef.current,
          )
        ) {
          return;
        }
        if (errorCode(cause)?.endsWith("knowledge_changed")) {
          setPage(null);
          setOffset(0);
          knowledgeVersionRef.current = null;
          setNotice("数据库版本已变化，已回到第 1 页，请重新读取");
        } else {
          setError("数据库分片读取失败");
        }
      } finally {
        if (requestRevisionRef.current === revision) setLoading(false);
      }
    },
    [loadPage, pageSize, selectedKey, selectedTarget, workspaceId],
  );

  useEffect(() => {
    activeTargetKeyRef.current = selectedKey;
    requestRevisionRef.current += 1;
    setPage(null);
    knowledgeVersionRef.current = null;
    setOffset(0);
    setError(null);
    setNotice(null);
    if (selectedTarget !== null) void load(0, true);
    return () => {
      requestRevisionRef.current += 1;
    };
  }, [load, selectedKey, selectedTarget]);

  function changeTarget(value: string): void {
    if (value === selectedKey) {
      void load(0, true);
      return;
    }
    // Invalidate the previous request before React commits the new selection.
    // This closes the small window in which a late response could otherwise
    // repaint the old item while the selection state is still being flushed.
    activeTargetKeyRef.current = value;
    requestRevisionRef.current += 1;
    setLoading(false);
    setPage(null);
    knowledgeVersionRef.current = null;
    setOffset(0);
    setError(null);
    setNotice(null);
    setFullText(null);
    setSelectedKey(value);
  }

  function changePageSize(value: number): void {
    if (value === pageSize) return;
    requestRevisionRef.current += 1;
    setLoading(false);
    setPageSize(value);
    setOffset(0);
    setPage(null);
    knowledgeVersionRef.current = null;
    setFullText(null);
  }

  async function refreshTargets(): Promise<void> {
    if (onRefreshTargets === undefined || refreshingTargets) return;
    setRefreshingTargets(true);
    try {
      await onRefreshTargets();
    } finally {
      setRefreshingTargets(false);
    }
  }

  const pageNumber = Math.floor(offset / pageSize) + 1;
  const hasPrevious = offset > 0;
  const hasNext = page?.next_offset !== null && page?.next_offset !== undefined;

  return (
    <section className="resource-knowledge-slice-page" aria-label="数据库分片">
      <header className="resource-knowledge-slice-page__header">
        <div className="resource-knowledge-slice-page__header-primary">
          <Database size={18} aria-hidden="true" />
          <div className="resource-knowledge-slice-page__header-title">
            <h1>数据库分片</h1>
            <span>
              {page === null
                ? (selectedTarget?.display_name ?? "未选择资源项")
                : `${page.total_entries} 个分片 · 第 ${pageNumber} 页`}
            </span>
          </div>
        </div>
        <button
          type="button"
          title="刷新当前资源项"
          aria-label="刷新当前资源项"
          disabled={
            loading || selectedTarget === null || loadPage === undefined
          }
          onClick={() => void load(0, true)}
          {...effectAttributes("press_feedback")}
        >
          {loading ? (
            <LoaderCircle
              className="resource-knowledge-slice-page__spin"
              size={16}
            />
          ) : (
            <RefreshCw size={16} aria-hidden="true" />
          )}
        </button>
      </header>

      <div className="resource-knowledge-slice-page__workspace">
        <aside
          className="resource-knowledge-slice-page__targets"
          aria-label="资源项选择"
        >
          <div className="resource-knowledge-slice-page__target-search">
            <div className="resource-knowledge-slice-page__target-search-heading">
              <label htmlFor="resource-knowledge-slice-target-search">
                资源项
              </label>
              {onRefreshTargets === undefined ? null : (
                <button
                  type="button"
                  title="刷新资源项目录"
                  aria-label="刷新资源项目录"
                  disabled={refreshingTargets}
                  onClick={() => void refreshTargets()}
                  {...effectAttributes("press_feedback")}
                >
                  {refreshingTargets ? (
                    <LoaderCircle
                      className="resource-knowledge-slice-page__spin"
                      size={14}
                    />
                  ) : (
                    <RefreshCw size={14} aria-hidden="true" />
                  )}
                </button>
              )}
            </div>
            <input
              id="resource-knowledge-slice-target-search"
              type="search"
              value={targetQuery}
              placeholder="搜索资源项"
              onChange={(event) => setTargetQuery(event.currentTarget.value)}
            />
          </div>
          <div className="resource-knowledge-slice-page__target-list">
            {visibleTargets.length === 0 ? (
              <p>没有匹配的资源项</p>
            ) : (
              visibleTargets.map((target) => {
                const key = targetKey(target);
                return (
                  <button
                    key={key}
                    type="button"
                    className={key === selectedKey ? "is-selected" : undefined}
                    aria-current={key === selectedKey ? "true" : undefined}
                    onClick={() => changeTarget(key)}
                  >
                    <strong>{target.display_name}</strong>
                    <small>
                      {target.package_name ?? "未分组"} · {target.item_id}
                    </small>
                  </button>
                );
              })
            )}
          </div>
        </aside>

        <section className="resource-knowledge-slice-page__content-shell">
          <div className="resource-knowledge-slice-page__toolbar">
            <label>
              <span>每页</span>
              <select
                value={pageSize}
                onChange={(event) =>
                  changePageSize(Number(event.currentTarget.value))
                }
              >
                <option value={20}>20</option>
                <option value={50}>50</option>
                <option value={100}>100</option>
              </select>
            </label>
            {page === null ? null : (
              <span className="resource-knowledge-slice-page__metadata">
                发布版本 {page.knowledge_version ?? "未发布"} · 发布于{" "}
                {formatTime(page.indexed_at_unix_ms)}
              </span>
            )}
          </div>

          {loadPage === undefined ? (
            <p className="resource-knowledge-slice-page__empty">
              数据库分片接口尚未接入
            </p>
          ) : null}
          {error === null ? null : (
            <p
              className="resource-knowledge-slice-page__message is-error"
              role="alert"
            >
              {error}
            </p>
          )}
          {notice === null ? null : (
            <p className="resource-knowledge-slice-page__message" role="status">
              {notice}
            </p>
          )}
          {selectedTarget === null && loadPage !== undefined ? (
            <p className="resource-knowledge-slice-page__empty">
              请选择左侧资源项
            </p>
          ) : null}
          {selectedTarget !== null &&
          page === null &&
          error === null &&
          notice === null ? (
            <p className="resource-knowledge-slice-page__empty">
              {loading ? "正在读取已发布分片" : "当前资源项没有已发布数据库"}
            </p>
          ) : null}

          {page === null || page.entries.length === 0 ? null : (
            <div className="resource-knowledge-slice-page__list">
              {page.entries.map((entry, index) => (
                <article
                  className="resource-knowledge-slice-page__slice"
                  key={entry.node_key}
                >
                  <header>
                    <span className="resource-knowledge-slice-page__reading-number">
                      {entry.reading_ordinal || offset + index + 1}
                    </span>
                    <div className="resource-knowledge-slice-page__slice-header-content">
                      <strong>{entry.title || "未命名分片"}</strong>
                      <span>
                        {entry.node_type} · 原序号 {entry.ordinal}
                        {entry.parent_node_key === null
                          ? " · 根节点"
                          : ` · 父节点 ${entry.parent_node_key}`}
                      </span>
                    </div>
                  </header>
                  <div className="resource-knowledge-slice-page__slice-body">
                    <div className="resource-knowledge-slice-page__content">
                      <p
                        title="双击查看全文"
                        onDoubleClick={() =>
                          setFullText({
                            title:
                              entry.title || `分片 ${entry.reading_ordinal}`,
                            value: entry.content_text,
                            sourceKey: `slice:${workspaceId}:${selectedKey}:${entry.node_key}`,
                          })
                        }
                      >
                        {entry.content_text || "（无正文）"}
                      </p>
                      <button
                        type="button"
                        className="resource-knowledge-slice-page__full-text"
                        title="查看切片全文"
                        aria-label="查看切片全文"
                        onClick={() =>
                          setFullText({
                            title:
                              entry.title || `分片 ${entry.reading_ordinal}`,
                            value: entry.content_text,
                            sourceKey: `slice:${workspaceId}:${selectedKey}:${entry.node_key}`,
                          })
                        }
                      >
                        <Maximize2 size={14} aria-hidden="true" />
                      </button>
                      {entry.summary === null ? null : (
                        <small>{entry.summary}</small>
                      )}
                      {entry.tags.length === 0 ? null : (
                        <small>标签：{entry.tags.join("、")}</small>
                      )}
                    </div>
                    <dl className="resource-knowledge-slice-page__attributes">
                      <div>
                        <dt>节点键</dt>
                        <dd>{entry.node_key}</dd>
                      </div>
                      {Object.entries(entry.attributes).map(([key, value]) => (
                        <div key={key}>
                          <dt>{key}</dt>
                          <dd>{displayValue(value)}</dd>
                        </div>
                      ))}
                      {Object.keys(entry.source_locator).length === 0 ? null : (
                        <div>
                          <dt>来源定位</dt>
                          <dd>{displayValue(entry.source_locator)}</dd>
                        </div>
                      )}
                    </dl>
                  </div>
                </article>
              ))}
            </div>
          )}

          <footer className="resource-knowledge-slice-page__pagination">
            <span>
              {page === null
                ? ""
                : `第 ${pageNumber} 页 · ${page.total_entries} 个分片`}
            </span>
            <div>
              <button
                type="button"
                disabled={!hasPrevious || loading}
                onClick={() => void load(Math.max(0, offset - pageSize))}
              >
                上一页
              </button>
              <button
                type="button"
                disabled={!hasNext || loading}
                onClick={() => void load(page?.next_offset ?? offset)}
              >
                下一页
              </button>
            </div>
          </footer>
        </section>
      </div>
      {fullText === null ? null : (
        <ResourceFullTextDialog
          title={fullText.title}
          value={fullText.value}
          sourceKey={fullText.sourceKey}
          sourceKind="artifact"
          onClose={() => setFullText(null)}
        />
      )}
    </section>
  );
}
