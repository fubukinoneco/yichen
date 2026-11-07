import {
  ChevronLeft,
  ChevronRight,
  Eye,
  LoaderCircle,
  RefreshCw,
  RotateCcw,
  Search,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { runtimeErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import type { ExternalComponentOpenPort } from "./external-index-view.js";
import { ExternalResourceDatabaseTable } from "./external-resource-tables.js";
import type { ResourceKnowledgeViewTarget } from "./resource-knowledge-page.js";
import {
  type ResourceSelectionState,
  type ResourceSelectionStateResult,
  resourceItemSelectionKey,
  resourceManagerKnowledgeIndexTargets,
  resourceManagerNextItemSelection,
  resourceManagerNextPackageSelection,
} from "./resource-selection.js";
import "./resource-knowledge-control-page.css";

type Catalog = Awaited<ReturnType<ResourceManagerRuntimePort["load"]>>;
type Resource = Catalog["resources"][number];
type ResourceItem = Resource["items"][number];

export type ResourceKnowledgeLocalItemDisplayName = (
  resource: Resource,
  item: ResourceItem,
) => string;

export type ResourceKnowledgeLocalItemsForDisplay = (
  resource: Resource,
) => readonly ResourceItem[];

export type ResourceKnowledgeSelectionKey = typeof resourceItemSelectionKey;
export type ResourceKnowledgeSelectionState = ResourceSelectionState;
export type ResourceKnowledgeSelectionStateResult =
  ResourceSelectionStateResult;
export type ResourceKnowledgeNextPackageSelection =
  typeof resourceManagerNextPackageSelection;
export type ResourceKnowledgeNextItemSelection =
  typeof resourceManagerNextItemSelection;

function fallbackItemLabel(item: ResourceItem): string {
  return item.source_labels[0] ?? item.item_id;
}

function formatTime(value: number | null | undefined): string {
  if (value === null || value === undefined) return "未记录";
  return new Intl.DateTimeFormat("zh-CN", {
    dateStyle: "short",
    timeStyle: "short",
    hour12: false,
  }).format(new Date(value));
}

function batchNotice(
  mode: "index" | "reindex",
  result: Awaited<
    ReturnType<ResourceManagerRuntimePort["startStage3KnowledgeBatch"]>
  >,
): string {
  const queued = result.packages.reduce(
    (total, item) =>
      total +
      item.targets.filter((target) => target.disposition === "queued").length,
    0,
  );
  return queued === 0
    ? "没有需要处理的资源项"
    : `${mode === "reindex" ? "数据库重建" : "数据库索引"}已受理：${queued} 个资源项已进入任务队列（批次 ${result.batch_id}）。`;
}

function viewTarget(
  resource: Resource,
  item: ResourceItem,
  getItemDisplayName: ResourceKnowledgeLocalItemDisplayName,
): ResourceKnowledgeViewTarget {
  return {
    display_name: getItemDisplayName(resource, item),
    resource_id: resource.resource_id,
    entry_id: resource.entry_id,
    item_id: item.item_id,
  };
}

function retainSelection(
  result: Catalog,
  selectionKey: ResourceKnowledgeSelectionKey,
  setters: Readonly<{
    setSelectedEntryIds: React.Dispatch<React.SetStateAction<Set<string>>>;
    setSelectedItemKeys: React.Dispatch<React.SetStateAction<Set<string>>>;
    setWholePackageEntryIds: React.Dispatch<React.SetStateAction<Set<string>>>;
  }>,
): void {
  const entries = new Set(
    result.resources.map((resource) => resource.entry_id),
  );
  const items = new Set(
    result.resources.flatMap((resource) =>
      resource.items.map((item) =>
        selectionKey(resource.entry_id, item.item_id),
      ),
    ),
  );
  setters.setSelectedEntryIds(
    (current) =>
      new Set([...current].filter((entryId) => entries.has(entryId))),
  );
  setters.setWholePackageEntryIds(
    (current) =>
      new Set([...current].filter((entryId) => entries.has(entryId))),
  );
  setters.setSelectedItemKeys(
    (current) => new Set([...current].filter((itemKey) => items.has(itemKey))),
  );
}

export function ResourceKnowledgeControlPage({
  runtime,
  onViewResource,
  onOpenComponent,
  getItemDisplayName = (_resource, item) => fallbackItemLabel(item),
  getItemsForDisplay = (resource) => resource.items,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  workspaceId: string;
  onViewResource?: (target: ResourceKnowledgeViewTarget) => void;
  onOpenComponent?: ExternalComponentOpenPort;
  getItemDisplayName?: ResourceKnowledgeLocalItemDisplayName;
  getItemsForDisplay?: ResourceKnowledgeLocalItemsForDisplay;
}>) {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<"index" | "reindex" | null>(null);
  const [pendingAction, setPendingAction] = useState<
    "index" | "reindex" | null
  >(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [selectedEntryIds, setSelectedEntryIds] = useState<Set<string>>(
    () => new Set(),
  );
  const [selectedItemKeys, setSelectedItemKeys] = useState<Set<string>>(
    () => new Set(),
  );
  const [wholePackageEntryIds, setWholePackageEntryIds] = useState<Set<string>>(
    () => new Set(),
  );
  const [packagePage, setPackagePage] = useState(0);
  const [packagePageSize, setPackagePageSize] = useState(10);
  const requestRef = useRef(0);

  const loadCatalog = useCallback(
    async (resetPage = false): Promise<void> => {
      const request = requestRef.current + 1;
      requestRef.current = request;
      setLoading(true);
      setError(null);
      try {
        const result = await runtime.load({});
        if (requestRef.current !== request) return;
        setCatalog(result);
        retainSelection(result, resourceItemSelectionKey, {
          setSelectedEntryIds,
          setSelectedItemKeys,
          setWholePackageEntryIds,
        });
        if (resetPage) setPackagePage(0);
      } catch (cause) {
        if (requestRef.current !== request) return;
        setError(runtimeErrorText(cause, "本地资源目录读取失败"));
      } finally {
        if (requestRef.current === request) setLoading(false);
      }
    },
    [runtime],
  );

  useEffect(() => {
    void loadCatalog(true);
    return () => {
      requestRef.current += 1;
    };
  }, [loadCatalog]);

  const resources = catalog?.resources ?? [];
  const packageCount = resources.length;
  const pageCount = Math.max(1, Math.ceil(packageCount / packagePageSize));
  const visibleResources = useMemo(
    () =>
      resources.slice(
        packagePage * packagePageSize,
        packagePage * packagePageSize + packagePageSize,
      ),
    [packagePage, packagePageSize, resources],
  );

  useEffect(() => {
    setPackagePage((current) => Math.min(current, pageCount - 1));
  }, [pageCount]);

  const visibleItemKeys = useMemo(
    () =>
      visibleResources.flatMap((resource) =>
        resource.items.map((item) =>
          resourceItemSelectionKey(resource.entry_id, item.item_id),
        ),
      ),
    [visibleResources],
  );
  const selectedItemCount = selectedItemKeys.size;
  const allVisiblePackagesSelected =
    visibleResources.length > 0 &&
    visibleResources.every((resource) =>
      wholePackageEntryIds.has(resource.entry_id),
    );
  const someVisiblePackagesSelected = visibleResources.some((resource) =>
    selectedEntryIds.has(resource.entry_id),
  );
  const allVisibleItemsSelected =
    visibleItemKeys.length > 0 &&
    visibleItemKeys.every((key) => selectedItemKeys.has(key));
  const someVisibleItemsSelected = visibleItemKeys.some((key) =>
    selectedItemKeys.has(key),
  );

  function applySelection(next: ResourceKnowledgeSelectionStateResult): void {
    setSelectedEntryIds(next.selectedEntryIds);
    setSelectedItemKeys(next.selectedItemKeys);
    setWholePackageEntryIds(next.wholePackageEntryIds);
  }

  function packageItemKeys(resource: Resource): Set<string> {
    return new Set(
      resource.items.map((item) =>
        resourceItemSelectionKey(resource.entry_id, item.item_id),
      ),
    );
  }

  function updatePackageSelection(resource: Resource, checked: boolean): void {
    const next = resourceManagerNextPackageSelection(
      {
        selectedEntryIds,
        selectedItemKeys,
        wholePackageEntryIds,
      },
      resource.entry_id,
      packageItemKeys(resource),
      checked,
    );
    applySelection(next);
  }

  function updateItemSelection(
    resource: Resource,
    item: ResourceItem,
    checked: boolean,
  ): void {
    const next = resourceManagerNextItemSelection(
      {
        selectedEntryIds,
        selectedItemKeys,
        wholePackageEntryIds,
      },
      resource.entry_id,
      resourceItemSelectionKey(resource.entry_id, item.item_id),
      packageItemKeys(resource),
      checked,
    );
    applySelection(next);
  }

  function updateVisiblePackages(checked: boolean): void {
    let next: ResourceKnowledgeSelectionStateResult = {
      selectedEntryIds: new Set(selectedEntryIds),
      selectedItemKeys: new Set(selectedItemKeys),
      wholePackageEntryIds: new Set(wholePackageEntryIds),
    };
    for (const resource of visibleResources) {
      next = resourceManagerNextPackageSelection(
        next,
        resource.entry_id,
        packageItemKeys(resource),
        checked,
      );
    }
    applySelection(next);
  }

  function updateVisibleItems(checked: boolean): void {
    let next: ResourceKnowledgeSelectionStateResult = {
      selectedEntryIds: new Set(selectedEntryIds),
      selectedItemKeys: new Set(selectedItemKeys),
      wholePackageEntryIds: new Set(wholePackageEntryIds),
    };
    for (const resource of visibleResources) {
      for (const item of resource.items) {
        next = resourceManagerNextItemSelection(
          next,
          resource.entry_id,
          resourceItemSelectionKey(resource.entry_id, item.item_id),
          packageItemKeys(resource),
          checked,
        );
      }
    }
    applySelection(next);
  }

  async function submitPendingAction(): Promise<void> {
    if (pendingAction === null || busy !== null) return;
    const selections = [
      ...resourceManagerKnowledgeIndexTargets(
        resources,
        selectedEntryIds,
        selectedItemKeys,
      ),
    ];
    if (selections.length === 0) {
      setError("请选择至少一个资源包或资源项");
      setPendingAction(null);
      return;
    }
    const mode = pendingAction;
    setPendingAction(null);
    setBusy(mode);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.startStage3KnowledgeBatch({
        selections,
        reindex: mode === "reindex",
      });
      setNotice(batchNotice(mode, result));
      await loadCatalog();
    } catch (cause) {
      setError(runtimeErrorText(cause, "数据库索引任务提交失败"));
    } finally {
      setBusy(null);
    }
  }

  return (
    <div className="resource-knowledge-control-page">
      <section className="resource-knowledge-control-page__panel resource-knowledge-control-page__panel--local">
        <header className="resource-knowledge-control-page__heading">
          <div>
            <h2>本地资源索引控制</h2>
            <span>
              {selectedEntryIds.size} 个资源包 · {selectedItemCount} 个资源项 ·{" "}
              {packageCount} 个资源包
            </span>
          </div>
          <div className="resource-knowledge-control-page__actions">
            <button
              type="button"
              title="刷新本地资源目录"
              aria-label="刷新本地资源目录"
              disabled={loading || busy !== null}
              onClick={() => void loadCatalog()}
              {...effectAttributes("press_feedback")}
            >
              {loading ? (
                <LoaderCircle
                  className="resource-knowledge-control-page__spin"
                  size={15}
                />
              ) : (
                <RefreshCw size={15} />
              )}
            </button>
            <button
              type="button"
              disabled={selectedEntryIds.size === 0 || busy !== null}
              onClick={() => setPendingAction("index")}
              {...effectAttributes("press_feedback")}
            >
              {busy === "index" ? (
                <LoaderCircle
                  className="resource-knowledge-control-page__spin"
                  size={15}
                />
              ) : (
                <Search size={15} />
              )}
              开始索引
            </button>
            <button
              type="button"
              disabled={selectedEntryIds.size === 0 || busy !== null}
              onClick={() => setPendingAction("reindex")}
              {...effectAttributes("press_feedback")}
            >
              {busy === "reindex" ? (
                <LoaderCircle
                  className="resource-knowledge-control-page__spin"
                  size={15}
                />
              ) : (
                <RotateCcw size={15} />
              )}
              重建索引
            </button>
          </div>
        </header>
        {error === null ? null : (
          <p
            className="resource-knowledge-control-page__message is-error"
            role="alert"
          >
            {error}
          </p>
        )}
        {notice === null ? null : (
          <p className="resource-knowledge-control-page__message" role="status">
            {notice}
          </p>
        )}
        <div className="resource-knowledge-control-page__table-wrap">
          <table aria-label="数据库本地资源索引控制">
            <thead>
              <tr>
                <th className="resource-knowledge-control-page__select-column">
                  <input
                    type="checkbox"
                    aria-label="选择当前页全部资源包"
                    aria-checked={
                      someVisiblePackagesSelected && !allVisiblePackagesSelected
                        ? "mixed"
                        : undefined
                    }
                    checked={allVisiblePackagesSelected}
                    ref={(input) => {
                      if (input !== null) {
                        input.indeterminate =
                          someVisiblePackagesSelected &&
                          !allVisiblePackagesSelected;
                      }
                    }}
                    disabled={visibleResources.length === 0}
                    onChange={(event) =>
                      updateVisiblePackages(event.currentTarget.checked)
                    }
                  />
                </th>
                <th className="resource-knowledge-control-page__select-column">
                  <input
                    type="checkbox"
                    aria-label="选择当前页全部资源项"
                    aria-checked={
                      someVisibleItemsSelected && !allVisibleItemsSelected
                        ? "mixed"
                        : undefined
                    }
                    checked={allVisibleItemsSelected}
                    ref={(input) => {
                      if (input !== null) {
                        input.indeterminate =
                          someVisibleItemsSelected && !allVisibleItemsSelected;
                      }
                    }}
                    disabled={visibleItemKeys.length === 0}
                    onChange={(event) =>
                      updateVisibleItems(event.currentTarget.checked)
                    }
                  />
                </th>
                <th>资源包</th>
                <th>资源项</th>
                <th>格式</th>
                <th>源修改时间</th>
                <th>数据库状态</th>
                <th>查看</th>
              </tr>
            </thead>
            {visibleResources.length === 0 ? (
              <tbody>
                <tr>
                  <td
                    colSpan={8}
                    className="resource-knowledge-control-page__empty"
                  >
                    {loading ? "正在读取资源目录" : "当前没有本地资源包"}
                  </td>
                </tr>
              </tbody>
            ) : (
              visibleResources.map((resource) => {
                const items = getItemsForDisplay(resource);
                const displayRows: readonly (ResourceItem | null)[] =
                  items.length === 0 ? [null] : items;
                const packageSelected = wholePackageEntryIds.has(
                  resource.entry_id,
                );
                const packageMixed =
                  selectedEntryIds.has(resource.entry_id) && !packageSelected;
                return (
                  <tbody
                    key={resource.entry_id}
                    className="resource-knowledge-control-page__package-body"
                    aria-label={`资源包 ${resource.package_name}`}
                  >
                    {displayRows.map((item, index) => {
                      const first = index === 0;
                      if (item === null) {
                        return (
                          <tr key={`${resource.entry_id}:empty`}>
                            <td>
                              <input
                                type="checkbox"
                                checked={packageSelected}
                                aria-checked={
                                  packageMixed ? "mixed" : undefined
                                }
                                ref={(input) => {
                                  if (input !== null)
                                    input.indeterminate = packageMixed;
                                }}
                                aria-label={`选择资源包 ${resource.package_name}`}
                                onChange={(event) =>
                                  updatePackageSelection(
                                    resource,
                                    event.currentTarget.checked,
                                  )
                                }
                              />
                            </td>
                            <td>
                              <input
                                type="checkbox"
                                disabled
                                aria-label={`资源包 ${resource.package_name} 尚无资源项`}
                              />
                            </td>
                            <th scope="rowgroup">
                              {resource.package_name}
                              <small>空包</small>
                            </th>
                            <td>尚未确定资源项</td>
                            <td>—</td>
                            <td>
                              {formatTime(
                                resource.script_facts
                                  .folder_modified_at_unix_ms,
                              )}
                            </td>
                            <td>
                              {resource.knowledge_indexed ? "已建立" : "未建立"}
                            </td>
                            <td>—</td>
                          </tr>
                        );
                      }
                      const itemKey = resourceItemSelectionKey(
                        resource.entry_id,
                        item.item_id,
                      );
                      const label = getItemDisplayName(resource, item);
                      return (
                        <tr key={item.item_id}>
                          {first ? (
                            <td rowSpan={displayRows.length}>
                              <input
                                type="checkbox"
                                checked={packageSelected}
                                aria-checked={
                                  packageMixed ? "mixed" : undefined
                                }
                                ref={(input) => {
                                  if (input !== null)
                                    input.indeterminate = packageMixed;
                                }}
                                aria-label={`选择资源包 ${resource.package_name}`}
                                onChange={(event) =>
                                  updatePackageSelection(
                                    resource,
                                    event.currentTarget.checked,
                                  )
                                }
                              />
                            </td>
                          ) : null}
                          <td>
                            <input
                              type="checkbox"
                              checked={selectedItemKeys.has(itemKey)}
                              aria-label={`选择资源项 ${label}`}
                              onChange={(event) =>
                                updateItemSelection(
                                  resource,
                                  item,
                                  event.currentTarget.checked,
                                )
                              }
                            />
                          </td>
                          {first ? (
                            <th scope="rowgroup" rowSpan={displayRows.length}>
                              {resource.package_name}
                              <small>{resource.items.length} 项</small>
                            </th>
                          ) : null}
                          <th scope="row">
                            <strong>{label}</strong>
                            <code>{item.item_id}</code>
                          </th>
                          <td>
                            {item.script_facts.detected_formats.join("、") ||
                              "未识别"}
                          </td>
                          <td>
                            {formatTime(item.script_facts.modified_at_unix_ms)}
                          </td>
                          <td>
                            {item.knowledge_indexed ? "已建立" : "未建立"}
                          </td>
                          <td>
                            {onViewResource === undefined ? (
                              "—"
                            ) : (
                              <button
                                type="button"
                                className="resource-knowledge-control-page__icon-button"
                                title={`查看资源项 ${label}`}
                                aria-label={`查看资源项 ${label}`}
                                onClick={() =>
                                  onViewResource(
                                    viewTarget(
                                      resource,
                                      item,
                                      getItemDisplayName,
                                    ),
                                  )
                                }
                              >
                                <Eye size={15} aria-hidden="true" />
                              </button>
                            )}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                );
              })
            )}
          </table>
        </div>
        <footer className="resource-knowledge-control-page__pagination">
          <span>
            第 {packageCount === 0 ? 0 : packagePage + 1} /{" "}
            {packageCount === 0 ? 0 : pageCount} 页 · 每页
          </span>
          <select
            value={packagePageSize}
            onChange={(event) => {
              setPackagePageSize(Number(event.currentTarget.value));
              setPackagePage(0);
            }}
            aria-label="每页资源包数量"
          >
            <option value={10}>10</option>
            <option value={20}>20</option>
            <option value={50}>50</option>
          </select>
          <button
            type="button"
            title="上一页资源包"
            aria-label="上一页资源包"
            disabled={packagePage === 0 || loading}
            onClick={() => {
              setPackagePage((current) => Math.max(0, current - 1));
              void loadCatalog();
            }}
          >
            <ChevronLeft size={15} aria-hidden="true" />
          </button>
          <button
            type="button"
            title="下一页资源包"
            aria-label="下一页资源包"
            disabled={packagePage >= pageCount - 1 || loading}
            onClick={() => {
              setPackagePage((current) => Math.min(pageCount - 1, current + 1));
              void loadCatalog();
            }}
          >
            <ChevronRight size={15} aria-hidden="true" />
          </button>
        </footer>
        {pendingAction === null ? null : (
          <div
            className="resource-knowledge-control-page__confirm"
            role="dialog"
            aria-modal="true"
            aria-label="确认数据库索引"
          >
            <div>
              <strong>
                {pendingAction === "reindex"
                  ? "确认重建数据库索引？"
                  : "确认开始数据库索引？"}
              </strong>
              <p>将按当前选择提交任务，已有索引项不会被误报为已完成。</p>
            </div>
            <div>
              <button type="button" onClick={() => setPendingAction(null)}>
                取消
              </button>
              <button
                type="button"
                onClick={() => void submitPendingAction()}
                {...effectAttributes("press_feedback")}
              >
                确认
              </button>
            </div>
          </div>
        )}
      </section>

      <ExternalResourceDatabaseTable
        runtime={runtime}
        {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
      />
    </div>
  );
}
