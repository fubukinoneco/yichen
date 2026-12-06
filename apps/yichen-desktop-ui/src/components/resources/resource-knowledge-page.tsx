import { useCallback, useEffect, useMemo, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import type {
  ResourceManagerRuntimePort,
  ResourceStage3KnowledgeBatchStartResult,
} from "../../platform/resource-manager-runtime.js";
import type { ExternalComponentOpenPort } from "./external-index-view.js";
import { ResourceKnowledgeBindingPage } from "./resource-knowledge-binding-page.js";
import {
  ResourceKnowledgeControlPage,
  type ResourceKnowledgeLocalItemDisplayName,
  type ResourceKnowledgeLocalItemsForDisplay,
} from "./resource-knowledge-control-page.js";
import { ResourceKnowledgePipelinePage } from "./resource-knowledge-pipeline-page.js";
import { ResourceKnowledgeSearchPage } from "./resource-knowledge-search-page.js";
import {
  ResourceKnowledgeSlicePage,
  type ResourceKnowledgeSliceTarget,
} from "./resource-knowledge-slice-page.js";
import "./resource-knowledge-page.css";

export { RESOURCE_KNOWLEDGE_SEARCH_MODES } from "./resource-knowledge-search-page.js";

export type ResourceKnowledgeTarget = Readonly<{
  display_name: string;
  resource_id: number | null;
  source_key: string | null;
}>;

export type ResourceKnowledgeViewTarget = Readonly<{
  display_name: string;
  resource_id: number;
  entry_id: string;
  item_id: string;
}>;

export function resourceKnowledgeBatchStartNotice(
  mode: "index" | "reindex",
  result: ResourceStage3KnowledgeBatchStartResult,
): string {
  const targets = result.packages.flatMap(
    (resourcePackage) => resourcePackage.targets,
  );
  const queuedCount = targets.filter(
    (target) => target.disposition === "queued",
  ).length;
  if (queuedCount === 0) {
    return "没有需要处理的资源项";
  }

  return `${mode === "reindex" ? "数据库重建" : "数据库索引"}已受理：${queuedCount} 个资源项已进入任务队列。可在任务进度中查看运行状态（批次 ${result.batch_id}）。`;
}

type ResourceKnowledgeTab = "control" | "settings" | "slices" | "search";
type KnowledgeCatalog = Awaited<ReturnType<ResourceManagerRuntimePort["load"]>>;

function resourceItemDisplayName(
  item: KnowledgeCatalog["resources"][number]["items"][number],
): string {
  return (
    item.llm_semantics.name ??
    item.llm_semantics.names.chinese_names[0] ??
    item.llm_semantics.names.english_names[0] ??
    item.source_labels[0] ??
    item.item_id
  );
}

export function ResourceKnowledgePage({
  runtime,
  workspaceId,
  initialTarget = null,
  initialSettingsOpen = false,
  onViewResource,
  onOpenComponent,
  getLocalItemDisplayName,
  getLocalItemsForDisplay,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  workspaceId: string;
  initialTarget?: ResourceKnowledgeTarget | null;
  initialSettingsOpen?: boolean;
  onViewResource?: (target: ResourceKnowledgeViewTarget) => void;
  onOpenComponent?: ExternalComponentOpenPort;
  getLocalItemDisplayName?: ResourceKnowledgeLocalItemDisplayName;
  getLocalItemsForDisplay?: ResourceKnowledgeLocalItemsForDisplay;
}>) {
  const [tab, setTab] = useState<ResourceKnowledgeTab>(
    initialTarget !== null
      ? "search"
      : initialSettingsOpen
        ? "settings"
        : "control",
  );
  const [catalog, setCatalog] = useState<KnowledgeCatalog | null>(null);
  const [catalogError, setCatalogError] = useState<string | null>(null);

  const loadCatalog = useCallback(async (): Promise<void> => {
    setCatalogError(null);
    try {
      setCatalog(await runtime.load({}));
    } catch {
      setCatalogError("资源目录读取失败");
    }
  }, [runtime]);

  useEffect(() => {
    if (tab === "slices" || tab === "settings") void loadCatalog();
  }, [loadCatalog, tab]);

  const sliceTargets: readonly ResourceKnowledgeSliceTarget[] = useMemo(
    () =>
      catalog?.resources.flatMap((resource) => {
        const items = getLocalItemsForDisplay?.(resource) ?? resource.items;
        return items.map((item) => ({
          resource_id: resource.resource_id,
          item_id: item.item_id,
          display_name:
            getLocalItemDisplayName?.(resource, item) ??
            resourceItemDisplayName(item),
          package_name: resource.package_name,
        }));
      }) ?? [],
    [catalog?.resources, getLocalItemDisplayName, getLocalItemsForDisplay],
  );

  const tabs: ReadonlyArray<
    Readonly<{ id: ResourceKnowledgeTab; label: string }>
  > = [
    { id: "control", label: "索引控制" },
    { id: "settings", label: "索引设置" },
    { id: "slices", label: "数据库分片" },
    { id: "search", label: "检索测试" },
  ];

  return (
    <section className="resource-knowledge-workspace" aria-label="数据库管理">
      <nav
        className="resource-knowledge-workspace__tabs"
        aria-label="数据库子页面"
      >
        {tabs.map((item) => (
          <button
            key={item.id}
            type="button"
            aria-current={tab === item.id ? "page" : undefined}
            onClick={() => setTab(item.id)}
            {...effectAttributes("press_feedback")}
          >
            {item.label}
          </button>
        ))}
      </nav>
      {catalogError !== null && (tab === "slices" || tab === "settings") ? (
        <p className="resource-knowledge-workspace__error" role="alert">
          {catalogError}
        </p>
      ) : null}
      <div className="resource-knowledge-workspace__body">
        {tab === "control" ? (
          <ResourceKnowledgeControlPage
            runtime={runtime}
            workspaceId={workspaceId}
            {...(onViewResource === undefined ? {} : { onViewResource })}
            {...(onOpenComponent === undefined ? {} : { onOpenComponent })}
            {...(getLocalItemDisplayName === undefined
              ? {}
              : { getItemDisplayName: getLocalItemDisplayName })}
            {...(getLocalItemsForDisplay === undefined
              ? {}
              : { getItemsForDisplay: getLocalItemsForDisplay })}
          />
        ) : null}
        {tab === "settings" ? (
          <div className="resource-knowledge-settings-page">
            <ResourceKnowledgePipelinePage runtime={runtime} embedded />
            <ResourceKnowledgeBindingPage
              runtime={runtime}
              resources={catalog?.resources ?? []}
              onRefreshResources={loadCatalog}
              {...(getLocalItemDisplayName === undefined
                ? {}
                : { getItemDisplayName: getLocalItemDisplayName })}
              {...(getLocalItemsForDisplay === undefined
                ? {}
                : { getItemsForDisplay: getLocalItemsForDisplay })}
            />
          </div>
        ) : null}
        {tab === "slices" ? (
          <ResourceKnowledgeSlicePage
            workspaceId={workspaceId}
            targets={sliceTargets}
            initialTarget={null}
            loadPage={runtime.listKnowledgeSlicePage}
            onRefreshTargets={loadCatalog}
          />
        ) : null}
        {tab === "search" ? (
          <ResourceKnowledgeSearchPage
            runtime={runtime}
            workspaceId={workspaceId}
            initialTarget={initialTarget}
            {...(onViewResource === undefined ? {} : { onViewResource })}
          />
        ) : null}
      </div>
    </section>
  );
}
