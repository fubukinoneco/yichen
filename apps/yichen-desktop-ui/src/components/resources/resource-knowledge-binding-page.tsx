import { LoaderCircle, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";

import { runtimeErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import "./resource-knowledge-binding-page.css";

type Catalog = Awaited<ReturnType<ResourceManagerRuntimePort["load"]>>;
type Resource = Catalog["resources"][number];
type ResourceItem = Resource["items"][number];
type ClassificationCatalog = Awaited<
  ReturnType<ResourceManagerRuntimePort["loadStage3SliceClassificationCatalog"]>
>;

function fallbackItemLabel(item: ResourceItem): string {
  return item.source_labels[0] ?? item.item_id;
}

export function ResourceKnowledgeBindingPage({
  runtime,
  resources,
  onRefreshResources,
  getItemDisplayName = (_resource, item) => fallbackItemLabel(item),
  getItemsForDisplay = (resource) => resource.items,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  resources: readonly Resource[];
  onRefreshResources?: () => Promise<void>;
  getItemDisplayName?: (resource: Resource, item: ResourceItem) => string;
  getItemsForDisplay?: (resource: Resource) => readonly ResourceItem[];
}>) {
  const [catalog, setCatalog] = useState<ClassificationCatalog | null>(null);
  const [bindings, setBindings] = useState<ReadonlyMap<string, string>>(
    () => new Map(),
  );
  const [busy, setBusy] = useState<"load" | string | null>("load");
  const [refreshingResources, setRefreshingResources] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(async (): Promise<void> => {
    setBusy("load");
    setError(null);
    try {
      const [definitions, bindingResult] = await Promise.all([
        runtime.loadStage3SliceClassificationCatalog(),
        runtime.listStage3SliceClassificationBindings(),
      ]);
      setCatalog(definitions);
      setBindings(
        new Map(
          bindingResult.bindings.map((binding) => [
            `${binding.entry_id}\0${binding.item_id}`,
            binding.classification_id,
          ]),
        ),
      );
    } catch (cause) {
      setError(runtimeErrorText(cause, "数据库切片分类绑定读取失败"));
    } finally {
      setBusy(null);
    }
  }, [runtime]);

  useEffect(() => {
    void load();
  }, [load]);

  async function updateBinding(
    resource: Resource,
    item: ResourceItem,
    classificationId: string | null,
  ): Promise<void> {
    const key = `${resource.entry_id}\0${item.item_id}`;
    setBusy(key);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.setStage3SliceClassification({
        entry_id: resource.entry_id,
        item_id: item.item_id,
        classification_id: classificationId,
      });
      setBindings(
        new Map(
          result.bindings.map((binding) => [
            `${binding.entry_id}\0${binding.item_id}`,
            binding.classification_id,
          ]),
        ),
      );
      setNotice("数据库切片分类绑定已保存");
    } catch (cause) {
      setError(runtimeErrorText(cause, "数据库切片分类绑定保存失败"));
    } finally {
      setBusy(null);
    }
  }

  async function refreshResources(): Promise<void> {
    if (onRefreshResources === undefined || refreshingResources) return;
    setRefreshingResources(true);
    try {
      await onRefreshResources();
    } finally {
      setRefreshingResources(false);
    }
  }

  const rows = useMemo(
    () =>
      resources.flatMap((resource) =>
        getItemsForDisplay(resource).map((item) => ({ resource, item })),
      ),
    [getItemsForDisplay, resources],
  );

  return (
    <section
      className="resource-knowledge-binding-page"
      aria-label="数据库切片分类绑定"
    >
      <header className="resource-knowledge-binding-page__header">
        <div>
          <h2>资源项切片分类绑定</h2>
          <span>{rows.length} 个资源项 · 分类由数据库索引流程读取</span>
        </div>
        <div className="resource-knowledge-binding-page__actions">
          <button
            type="button"
            title="刷新分类绑定"
            aria-label="刷新分类绑定"
            disabled={busy !== null}
            onClick={() => void load()}
            {...effectAttributes("press_feedback")}
          >
            {busy === "load" ? (
              <LoaderCircle
                className="resource-knowledge-binding-page__spin"
                size={15}
              />
            ) : (
              <RefreshCw size={15} aria-hidden="true" />
            )}
          </button>
          {onRefreshResources === undefined ? null : (
            <button
              type="button"
              title="刷新本地资源目录"
              aria-label="刷新本地资源目录"
              disabled={refreshingResources}
              onClick={() => void refreshResources()}
              {...effectAttributes("press_feedback")}
            >
              {refreshingResources ? (
                <LoaderCircle
                  className="resource-knowledge-binding-page__spin"
                  size={15}
                />
              ) : (
                <RefreshCw size={15} aria-hidden="true" />
              )}
            </button>
          )}
        </div>
      </header>
      {error === null ? null : (
        <p
          className="resource-knowledge-binding-page__message is-error"
          role="alert"
        >
          {error}
        </p>
      )}
      {notice === null ? null : (
        <p className="resource-knowledge-binding-page__message" role="status">
          {notice}
        </p>
      )}
      {catalog === null && busy === "load" ? (
        <p className="resource-knowledge-binding-page__empty">
          正在读取数据库切片分类
        </p>
      ) : null}
      {catalog !== null && catalog.definitions.length === 0 ? (
        <p className="resource-knowledge-binding-page__empty">
          尚未建立可绑定的数据库切片分类
        </p>
      ) : null}
      <div className="resource-knowledge-binding-page__table-wrap">
        <table aria-label="资源项数据库切片分类绑定表">
          <thead>
            <tr>
              <th>资源包</th>
              <th>资源项</th>
              <th>资源项标识</th>
              <th>切片分类</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(({ resource, item }) => {
              const key = `${resource.entry_id}\0${item.item_id}`;
              const label = getItemDisplayName(resource, item);
              return (
                <tr key={key}>
                  <td>{resource.package_name}</td>
                  <th scope="row">
                    <strong>{label}</strong>
                  </th>
                  <td>
                    <code>{item.item_id}</code>
                  </td>
                  <td>
                    <select
                      value={bindings.get(key) ?? ""}
                      disabled={
                        busy !== null ||
                        catalog === null ||
                        catalog.definitions.length === 0
                      }
                      aria-label={`资源项 ${label} 的数据库切片分类`}
                      onChange={(event) =>
                        void updateBinding(
                          resource,
                          item,
                          event.currentTarget.value === ""
                            ? null
                            : event.currentTarget.value,
                        )
                      }
                    >
                      <option value="">未分配</option>
                      {catalog?.definitions.map((definition) => (
                        <option
                          key={definition.classification_id}
                          value={definition.classification_id}
                        >
                          {definition.display_name}
                        </option>
                      ))}
                    </select>
                  </td>
                </tr>
              );
            })}
            {rows.length === 0 ? (
              <tr>
                <td
                  colSpan={4}
                  className="resource-knowledge-binding-page__empty"
                >
                  当前没有可绑定的本地资源项
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
    </section>
  );
}
