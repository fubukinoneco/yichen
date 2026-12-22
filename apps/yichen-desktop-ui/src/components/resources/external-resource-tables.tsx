import { ChevronRight, CircleAlert, RefreshCw, Search, X } from "lucide-react";
import { Fragment, useEffect, useMemo, useState } from "react";
import type { ExternalIndexV2Entry } from "../../../../../.tmp/yichen-contracts/index.js";
import {
  type ResourceManagerRuntimePort,
  resourceManagerRuntime,
} from "../../platform/resource-manager-runtime.js";
import {
  type ExternalComponentOpenPort,
  ExternalEntryCover,
  ExternalPageControls,
  entryDisplayName,
  entryKey,
  externalKnowledgeIndexStatus,
  externalSearchAutoExpandedContainers,
  sourceLabel,
  useExternalEntryPage,
} from "./external-index-view.js";
import {
  ExternalResourceDetailsProvider,
  ExternalResourceViewButton,
} from "./external-resource-details.js";
import {
  ResourceItemIcon,
  resourceItemIconDescriptor,
} from "./resource-item-icon.js";
import {
  type ResourceColumnDefinition,
  ResourceColumnPicker,
  useResourceColumns,
} from "./resource-table-columns.js";
import { ResourceTable } from "./resource-table.js";
import { useSearchExpansion } from "./search-expansion.js";
import "./external-resource-tables.css";

export const EXTERNAL_OVERVIEW_COLUMNS = [
  { id: "package", label: "包名", defaultVisible: true },
  { id: "icon", label: "资源图标", defaultVisible: true },
  { id: "name", label: "资源项名", defaultVisible: true },
  { id: "source", label: "来源", defaultVisible: true },
  { id: "description", label: "简介", defaultVisible: true },
  { id: "comments", label: "评论", defaultVisible: false },
  { id: "view", label: "查看", defaultVisible: true },
] as const satisfies readonly ResourceColumnDefinition[];

type Column =
  | (typeof EXTERNAL_OVERVIEW_COLUMNS)[number]["id"]
  | "select"
  | "database";
const projectionWidths: Record<Column, readonly [number, number]> = {
  package: [154, 86], icon: [78, 76], name: [174, 86], source: [108, 64],
  description: [200, 96], comments: [176, 76], view: [56, 48],
  select: [48, 44], database: [104, 72],
};
const DATABASE_COLUMNS: readonly ResourceColumnDefinition<Column>[] = [
  { id: "select", label: "选择", defaultVisible: true },
  { id: "package", label: "资源包", defaultVisible: true },
  { id: "name", label: "资源项", defaultVisible: true },
  { id: "source", label: "来源", defaultVisible: true },
  { id: "database", label: "数据库状态", defaultVisible: true },
  { id: "view", label: "查看", defaultVisible: true },
];

function Cell({
  entry,
  column,
  parent,
  onUnsupported,
}: Readonly<{
  entry: ExternalIndexV2Entry;
  column: Column;
  parent?: ExternalIndexV2Entry;
  onUnsupported: () => void;
}>) {
  switch (column) {
    case "package":
      return parent === undefined
        ? entry.role === "package"
          ? entryDisplayName(entry)
          : ""
        : entryDisplayName(parent);
    case "icon":
      return (
        <ExternalEntryCover
          entry={entry}
          size={28}
          fallback={
            entry.role === "item" ? (
              <ResourceItemIcon
                descriptor={resourceItemIconDescriptor(null)}
                size={28}
              />
            ) : undefined
          }
        />
      );
    case "name":
      return entry.role === "package" ? "" : entryDisplayName(entry);
    case "source":
      return sourceLabel(entry);
    case "description":
      return (
        <span
          className="external-projection__long-text"
          title={entry.effective_content.description ?? ""}
        >
          {entry.effective_content.description ?? ""}
        </span>
      );
    case "comments":
      return (
        <span
          className="external-projection__long-text"
          title={entry.effective_content.comments ?? ""}
        >
          {entry.effective_content.comments ?? ""}
        </span>
      );
    case "view":
      return <ExternalResourceViewButton entry={entry} />;
    case "select":
      return (
        <input
          type="checkbox"
          checked={false}
          aria-label={`选择 ${entryDisplayName(entry)}`}
          onChange={onUnsupported}
        />
      );
    case "database":
      return externalKnowledgeIndexStatus(entry);
  }
}

function ExternalPackageProjection({
  runtime,
  parent,
  columns,
  onUnsupported,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  parent: ExternalIndexV2Entry;
  columns: readonly ResourceColumnDefinition<Column>[];
  onUnsupported: () => void;
}>) {
  const page = useExternalEntryPage({
    runtime,
    moduleId: parent.module_id,
    remoteProvider: null,
    parentModuleResourceId: parent.module_resource_id,
  });
  return (
    <tr className="external-projection__items">
      <td colSpan={columns.length}>
        <div className="external-projection__items-heading">
          <strong>{entryDisplayName(parent)}</strong>
          <button
            type="button"
            title="刷新包内资源项"
            disabled={page.loading}
            onClick={page.reload}
          >
            <RefreshCw size={13} />
          </button>
        </div>
        {page.error !== null ? (
          <p role="alert">{page.error}</p>
        ) : page.loading ? (
          <p role="status">正在读取资源项</p>
        ) : page.entries.length === 0 ? (
          <p>该资源包没有独立资源项</p>
        ) : (
          <ul>
            {page.entries.map((entry) => (
              <li key={entryKey(entry)}>
                {columns.map((column) => (
                  <div
                    key={column.id}
                    className={`external-projection__member external-projection__member--${column.id}`}
                  >
                    <small>{column.label}</small>
                    <Cell
                      entry={entry}
                      parent={parent}
                      column={column.id}
                      onUnsupported={onUnsupported}
                    />
                  </div>
                ))}
              </li>
            ))}
          </ul>
        )}
        <ExternalPageControls
          pageNumber={page.pageNumber}
          entryCount={page.entries.length}
          totalCount={page.totalCount}
          hasPrevious={page.hasPrevious}
          hasNext={page.hasNext}
          loading={page.loading}
          error={page.error}
          onPrevious={page.previousPage}
          onNext={page.nextPage}
        />
      </td>
    </tr>
  );
}

function ExternalProjection({
  runtime,
  preferenceScope,
  database = false,
  onReadStatus,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  preferenceScope: string;
  database?: boolean;
  onReadStatus?: (status: ExternalResourceReadStatus) => void;
}>) {
  const page = useExternalEntryPage({
    runtime,
    moduleId: null,
    remoteProvider: null,
  });
  const [query, setQuery] = useState("");
  const [unsupported, setUnsupported] = useState(false);
  useEffect(() => {
    onReadStatus?.({
      readAtUnixMs: page.readAtUnixMs,
      error: page.error,
      sourceUpdatedAtUnixMs: page.sourceUpdatedAtUnixMs,
    });
  }, [onReadStatus, page.readAtUnixMs, page.error, page.sourceUpdatedAtUnixMs]);
  const columns = useResourceColumns(
    `yichen.resource.overview.external.v2:${preferenceScope}`,
    EXTERNAL_OVERVIEW_COLUMNS,
  );
  const visible: readonly ResourceColumnDefinition<Column>[] = database
    ? DATABASE_COLUMNS
    : columns.visible;
  const autoExpanded = useMemo(
    () =>
      new Set(
        externalSearchAutoExpandedContainers(page.entries, page.query).map(
          entryKey,
        ),
      ),
    [page.entries, page.query],
  );
  const expansion = useSearchExpansion<string>({ query: page.query });
  const degradedModules = page.moduleStatus.filter((status) => status.status !== "healthy");
  const pager = (
    <ExternalPageControls
      pageNumber={page.pageNumber}
      entryCount={page.entries.length}
      totalCount={page.totalCount}
      hasPrevious={page.hasPrevious}
      hasNext={page.hasNext}
      loading={page.loading}
      error={page.error}
      onPrevious={page.previousPage}
      onNext={page.nextPage}
    />
  );
  return (
    <section
      className={`external-projection${database ? " external-projection--database" : ""}`}
      aria-label={database ? "外部数据库索引控制表" : "外部资源索引表"}
    >
      <header className="external-projection__toolbar">
        {database ? <h3>外部资源索引表</h3> : <h2>外部资源索引表</h2>}
        <div className="external-projection__tools">
          <form
          onSubmit={(event) => {
            event.preventDefault();
            page.search(query);
          }}
        >
          <input
            aria-label="搜索外部资源"
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder="搜索资源"
          />
          <button type="submit" title="搜索">
            <Search size={14} aria-hidden="true" />
          </button>
          <button
            type="button"
            title="清除搜索"
            disabled={query === "" && page.query === ""}
            onClick={() => {
              setQuery("");
              page.search("");
            }}
          >
            <X size={14} aria-hidden="true" />
          </button>
          </form>
          {database ? (
            <button
              type="button"
              title="手动刷新外部资源表"
              disabled={page.loading}
              onClick={page.reload}
            >
              <RefreshCw size={14} aria-hidden="true" />
            </button>
          ) : (
            <ResourceColumnPicker
              columns={EXTERNAL_OVERVIEW_COLUMNS}
              selected={columns.selected}
              onChange={columns.setSelected}
              onReset={columns.reset}
            />
          )}
        </div>
      </header>
      {unsupported ? (
        <div className="external-projection__unsupported" role="alert">
          <span>当前无法索引外部资源</span>
          <button
            type="button"
            title="关闭提示"
            onClick={() => setUnsupported(false)}
          >
            <X size={14} />
          </button>
        </div>
      ) : null}
      {page.error === null ? null : (
        <p className="external-projection__error" role="alert"><CircleAlert size={14} aria-hidden="true" />{page.error}</p>
      )}
      {degradedModules.map((status) => (
        <p className="external-projection__error" role="alert" key={status.module_id}>
          <CircleAlert size={14} aria-hidden="true" />
          <span>{status.module_id}：{status.error_message ?? (status.status === "degraded" ? "部分记录不可用" : "子表未取得")}</span>
        </p>
      ))}
      {visible.length === 0 ? (
        <><p className="external-projection__empty">未选择显示字段</p>{pager}</>
      ) : (
        <ResourceTable
          label="外部资源表格"
          viewportClassName="external-projection__scroll"
          loading={page.loading}
          scrollKey={page.pageKey}
          columns={visible.map(({ id, label }, index) => {
            const [width, min] = projectionWidths[id];
            return { id, label, width, min: min + (index === 0 ? 30 : 0), className: `external-projection__cell--${id}` };
          })}
          pager={pager}
        >
            <tbody>
              {page.entries.length === 0 ? (
                <tr>
                  <td className="external-projection__empty" colSpan={visible.length}>
                    {page.loading ? "正在读取资源" : page.error !== null ? "未取得外部资源结果" :
                      degradedModules.length > 0 ? "可用来源中没有可显示的资源" : "没有符合条件的资源"}
                  </td>
                </tr>
              ) : (
                page.entries.map((entry) => {
                  const key = entryKey(entry);
                  const expandable =
                    entry.role === "package" &&
                    entry.parent_module_resource_id === null;
                  const expanded = expansion.isExpanded(
                    key,
                    autoExpanded.has(key),
                  );
                  return (
                    <Fragment key={key}>
                      <tr>
                        {visible.map((column, index) => (
                          <td
                            key={column.id}
                            className={`external-projection__cell--${column.id}`}
                          >
                            <div className="external-projection__cell">
                              {index === 0 && expandable ? (
                                <button
                                  type="button"
                                  className="external-projection__expand"
                                  aria-expanded={expanded}
                                  title={expanded ? "收起资源包" : "展开资源包"}
                                  aria-label={`${expanded ? "收起" : "展开"} ${entryDisplayName(entry)}`}
                                  onClick={() =>
                                    expansion.toggle(key, autoExpanded.has(key))
                                  }
                                >
                                  <ChevronRight
                                    size={14}
                                    className={
                                      expanded ? "is-expanded" : undefined
                                    }
                                  />
                                </button>
                              ) : null}
                              <Cell
                                entry={entry}
                                column={column.id}
                                onUnsupported={() => setUnsupported(true)}
                              />
                            </div>
                          </td>
                        ))}
                      </tr>
                      {expandable && expanded ? (
                        <ExternalPackageProjection
                          runtime={runtime}
                          parent={entry}
                          columns={visible}
                          onUnsupported={() => setUnsupported(true)}
                        />
                      ) : null}
                    </Fragment>
                  );
                })
              )}
            </tbody>
        </ResourceTable>
      )}
    </section>
  );
}

export type ExternalResourceReadStatus = Readonly<{
  readAtUnixMs: number | null;
  error: string | null;
  sourceUpdatedAtUnixMs: number | null;
}>;

type ExternalTableProps = Readonly<{
  runtime?: ResourceManagerRuntimePort;
  preferenceScope?: string;
  onOpenComponent?: ExternalComponentOpenPort;
  onReadStatus?: (status: ExternalResourceReadStatus) => void;
}>;

export function ExternalResourceOverviewTable({
  runtime = resourceManagerRuntime,
  preferenceScope = "default",
  onReadStatus,
}: ExternalTableProps) {
  return (
    <ExternalResourceDetailsProvider key={preferenceScope} runtime={runtime}>
      <ExternalProjection
        runtime={runtime}
        preferenceScope={preferenceScope}
        {...(onReadStatus === undefined ? {} : { onReadStatus })}
      />
    </ExternalResourceDetailsProvider>
  );
}

export function ExternalResourceDatabaseTable({
  runtime = resourceManagerRuntime,
}: ExternalTableProps) {
  return (
    <ExternalResourceDetailsProvider runtime={runtime}>
      <ExternalProjection
        runtime={runtime}
        preferenceScope="database"
        database
      />
    </ExternalResourceDetailsProvider>
  );
}
