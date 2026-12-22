import { Eye, Search, X } from "lucide-react";
import { useMemo, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import type { LocalResourceRowTone } from "./local-resource-catalog-presentation.js";
import { contentSearchKey } from "./resource-content-index-model.js";
import {
  ResourceItemIcon,
  type ResourceItemIconDescriptor,
} from "./resource-item-icon.js";
import {
  parseResourceColumns,
  type ResourceColumnDefinition,
  ResourceColumnPicker,
  useResourceColumns,
} from "./resource-table-columns.js";
import { ResourceTable } from "./resource-table.js";

export const LOCAL_RESOURCE_OVERVIEW_COLUMNS = [
  { id: "package", label: "资源包", defaultVisible: true },
  { id: "containment", label: "逻辑属", defaultVisible: true },
  { id: "icon", label: "资源项图标", defaultVisible: true },
  { id: "name", label: "资源项名称", defaultVisible: true },
  { id: "responsible", label: "责任者", defaultVisible: true },
  { id: "summary", label: "简介", defaultVisible: true },
  { id: "tags", label: "标签", defaultVisible: true },
  {
    id: "modified",
    label: "最后修改时间",
    defaultVisible: true,
    legacyIds: ["version"],
  },
  { id: "view", label: "查看", defaultVisible: true },
  ...(
    [
      ["category", "分类"],
      ["catalogNames", "规范命名"],
      ["materials", "资料数"],
      ["notes", "备注"],
      ["encyclopedia", "百科"],
      ["comment", "评论旧预览"],
      ["academicAssessment", "学术评价旧预览"],
      ["originalTitle", "原名"],
      ["translatedTitles", "多语言译名"],
      ["aliases", "简称、旧称"],
      ["releaseTime", "发行、出版或公开时间"],
      ["publicIdentifiers", "公开标识"],
      ["size", "大小"],
      ["formats", "格式"],
      ["source", "来源名称"],
      ["boundary", "边界类型"],
      ["imageSpec", "图像参数"],
      ["audioSpec", "音频参数"],
      ["videoSpec", "视频参数"],
      ["documentSpec", "文档参数"],
      ["archiveSpec", "压缩包参数"],
      ["softwareSpec", "软件参数"],
      ["diskLocation", "资源包目录"],
      ["indexingNote", "补充要求"],
    ] as const
  ).map(([id, label]) => ({ id, label, defaultVisible: false })),
] as const satisfies readonly ResourceColumnDefinition[];

export type LocalResourceOverviewColumn =
  (typeof LOCAL_RESOURCE_OVERVIEW_COLUMNS)[number]["id"];

export const LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS =
  parseResourceColumns(null, LOCAL_RESOURCE_OVERVIEW_COLUMNS);

export type LocalResourceOverviewRow = Readonly<{
  entryId: string;
  resourceId: number;
  itemId: string | null;
  iconDescriptor: ResourceItemIconDescriptor | null;
  name: string;
  catalogTitle: string;
  responsible: string;
  summary: string;
  tags: readonly string[];
  catalogNames: string;
  materials: number | null;
  notes: string;
  encyclopedia: string;
  comment: string;
  academicAssessment: string;
  originalTitle: string;
  translatedTitles: string;
  aliases: string;
  category: string;
  releaseTime: string;
  publicIdentifiers: string;
  size: string;
  diskFolder: string | null;
  modified: string;
  formats: string;
  source: string;
  boundary: string;
  imageSpec: string;
  audioSpec: string;
  videoSpec: string;
  documentSpec: string;
  archiveSpec: string;
  softwareSpec: string;
  diskLocation: string;
  indexingNote: string;
  statusLabel: string;
  tone: LocalResourceRowTone;
}>;

export type LocalResourceOverviewPackage = Readonly<{
  entryId: string;
  packageName: string;
  logicalFolder: string | null;
  rows: readonly LocalResourceOverviewRow[];
}>;

export function parseLocalResourceOverviewColumns(
  raw: string | null,
): LocalResourceOverviewColumn[] {
  return [...parseResourceColumns(raw, LOCAL_RESOURCE_OVERVIEW_COLUMNS)];
}

function cellValue(value: string): string {
  return value === "—" ? "" : value.trim();
}

const longColumns = new Set<LocalResourceOverviewColumn>([
  "summary", "catalogNames", "notes", "encyclopedia", "comment",
  "academicAssessment", "translatedTitles", "publicIdentifiers", "indexingNote",
]);

const overviewWidths: Partial<Record<LocalResourceOverviewColumn, readonly [number, number]>> = {
  package: [136, 76],
  containment: [144, 82],
  icon: [86, 86],
  name: [172, 94],
  responsible: [92, 60],
  summary: [196, 94],
  tags: [108, 62],
  modified: [126, 78],
  view: [52, 46],
  materials: [64, 52],
};

export function LocalResourceOverviewTable({
  packages,
  preferenceScope,
  loading,
  error,
  indexWarning,
  runtime,
  onView,
}: Readonly<{
  packages: readonly LocalResourceOverviewPackage[];
  preferenceScope: string;
  loading: boolean;
  error: string | null;
  indexWarning?: string | null;
  runtime?: ResourceManagerRuntimePort;
  onView: (
    target: Readonly<{
      entryId: string;
      resourceId: number;
      itemId: string | null;
    }>,
  ) => void;
}>) {
  const columnState = useResourceColumns(
    `yichen.resource-manager.overview.local-columns.v1.${preferenceScope}`,
    LOCAL_RESOURCE_OVERVIEW_COLUMNS,
  );
  const [searchDraft, setSearchDraft] = useState("");
  const [searchTerm, setSearchTerm] = useState("");
  const visibleColumns = columnState.visible;
  const showPackage = columnState.selected.includes("package");
  const visiblePackages = useMemo(() => {
    const keyword = contentSearchKey(searchTerm);
    if (keyword === "") return packages;
    const matches = (value: string) => contentSearchKey(value).includes(keyword);
    return packages.flatMap((group) => {
      if (matches(group.packageName) || matches(group.logicalFolder ?? ""))
        return [group];
      const rows = group.rows.filter((row) =>
        row.tags.some(matches) ||
        Object.values(row).some((value) => typeof value === "string" && matches(value)),
      );
      return rows.length === 0 ? [] : [{ ...group, rows }];
    });
  }, [packages, searchTerm]);
  const rowCount = visiblePackages.reduce(
    (count, group) => count + group.rows.length,
    0,
  );
  const showCounts = packages.length > 0 || (!loading && error === null);
  const page = useResourceTablePages(visiblePackages, {
    scope: searchTerm,
    countItems: (group) => group.rows.filter((row) => row.itemId !== null).length,
  });

  return (
    <section
      className="resource-overview-table"
      aria-labelledby="local-overview-title"
    >
      <header className="resource-overview-table__header">
        <div>
          <h2 id="local-overview-title">本地资源信息表</h2>
          {showCounts ? (
            <span>
              {error === null ? "" : "已有结果 · "}{visiblePackages.length} 个资源包 · {rowCount} 行
            </span>
          ) : null}
        </div>
        <div className="resource-overview-table__tools">
          <form
            className="resource-overview-table__search"
            onSubmit={(event) => {
              event.preventDefault();
              setSearchTerm(searchDraft.trim());
            }}
          >
            <input
              value={searchDraft}
              aria-label="搜索本地资源信息表"
              placeholder="搜索本地资源"
              onChange={(event) => setSearchDraft(event.currentTarget.value)}
            />
            <button
              type="submit"
              title="搜索"
              aria-label="搜索"
              {...effectAttributes("press_feedback")}
            >
              <Search size={14} aria-hidden="true" />
            </button>
            <button
              type="button"
              title="取消搜索"
              aria-label="取消搜索"
              disabled={searchDraft === "" && searchTerm === ""}
              onClick={() => {
                setSearchDraft("");
                setSearchTerm("");
              }}
              {...effectAttributes("press_feedback")}
            >
              <X size={14} aria-hidden="true" />
            </button>
          </form>
          <ResourceColumnPicker
            columns={LOCAL_RESOURCE_OVERVIEW_COLUMNS}
            selected={columnState.selected}
            onChange={columnState.setSelected}
            onReset={columnState.reset}
          />
        </div>
      </header>
      {error === null ? null : (
        <p className="resource-overview-table__error" role="alert">
          {error}
        </p>
      )}
      {!indexWarning ? null : (
        <p className="resource-overview-table__error" role="status">
          {indexWarning}
        </p>
      )}
      {visibleColumns.length === 0 ? (
        <div className="resource-overview-table__empty">
          未选择显示字段
        </div>
      ) : (
        <ResourceTable
          columns={visibleColumns.map(({ id, label }) => {
            const [width, min] = overviewWidths[id] ?? [112, 56];
            return { id, label, width, min };
          })}
          viewportClassName="resource-overview-table__scroll"
          label="本地资源信息表"
          loading={loading}
          scrollKey={page.pageKey}
          pager={<WorkListPager {...page.pager} label="本地资源信息表分页" loading={loading} />}
        >
            {visiblePackages.length === 0 ? (
              <tbody>
                <tr>
                  <td className="resource-overview-table__empty" colSpan={visibleColumns.length}>
                    {loading
                      ? "正在读取本地资源"
                      : error !== null
                        ? "未取得本地资源结果"
                      : searchTerm === ""
                        ? "暂无本地资源"
                        : "没有符合搜索条件的本地资源"}
                  </td>
                </tr>
              </tbody>
            ) : page.rows.map((group) => (
              <tbody className="resource-overview-table__group" key={group.entryId}>
                {group.rows.map((row, rowIndex) => {
                  const name = cellValue(row.name) || (showPackage ? "" : group.packageName);
                  const targetLabel = row.name || group.packageName;
                  return (
                    <tr
                      key={row.itemId ?? "package"}
                      title={row.statusLabel}
                      data-resource-level={row.itemId === null ? "package" : "item"}
                      data-parent-entry-id={row.entryId}
                    >
                      {visibleColumns.map(({ id }) => {
                        switch (id) {
                          case "package":
                            return rowIndex === 0 ? (
                              <th key={id} data-column={id} scope="rowgroup" rowSpan={group.rows.length}>
                                {group.packageName}
                              </th>
                            ) : null;
                          case "containment":
                            return (
                              <td key={id} data-column={id}>
                                <span className="resource-overview-table__location" title={row.diskFolder ?? undefined}>
                                  <small>磁盘</small>{row.diskFolder ?? <span className="resource-overview-table__muted">未取得</span>}
                                </span>
                                <span className="resource-overview-table__location resource-overview-table__muted" title={group.logicalFolder ?? undefined}>
                                  <small>虚拟</small>{group.logicalFolder ?? "未取得"}
                                </span>
                              </td>
                            );
                          case "icon":
                            return (
                              <td key={id} data-column={id}>
                                {row.iconDescriptor === null ? null : (
                                  <ResourceItemIcon
                                    descriptor={row.iconDescriptor}
                                    {...(runtime === undefined ? {} : { runtime })}
                                    entryId={row.entryId}
                                    itemId={row.itemId}
                                    size={24}
                                  />
                                )}
                              </td>
                            );
                          case "name":
                            return (
                              <th key={id} data-column={id} scope="row">
                                {name}
                                {row.catalogTitle === "" || contentSearchKey(row.catalogTitle) === contentSearchKey(name) ? null : (
                                  <small className="resource-overview-table__alternate">{row.catalogTitle}</small>
                                )}
                                {row.itemId === null ? null : (
                                  <small className="resource-overview-table__status" data-tone={row.tone}>{row.statusLabel}</small>
                                )}
                              </th>
                            );
                          case "view":
                            return (
                              <td key={id} data-column={id} className="resource-overview-table__view">
                                <button
                                  type="button"
                                  title={`查看 ${targetLabel}`}
                                  aria-label={`查看 ${targetLabel}`}
                                  onClick={() => onView({ entryId: row.entryId, resourceId: row.resourceId, itemId: row.itemId })}
                                  {...effectAttributes("press_feedback")}
                                >
                                  <Eye size={16} aria-hidden="true" />
                                </button>
                              </td>
                            );
                          case "tags":
                            return (
                              <td key={id} data-column={id}>
                                {row.tags.length === 0 ? null : (
                                  <div className="resource-overview-table__tags" title={row.tags.join("、")}>
                                    {row.tags.slice(0, 4).map((tag) => <span key={tag}>{tag}</span>)}
                                    {row.tags.length > 4 ? <span aria-label={`另有 ${row.tags.length - 4} 个标签`}>+{row.tags.length - 4}</span> : null}
                                  </div>
                                )}
                              </td>
                            );
                          case "materials":
                            return <td key={id} data-column={id}>{row.materials}</td>;
                          default: {
                            const value = cellValue(row[id]);
                            return (
                              <td key={id} data-column={id}>
                                {longColumns.has(id) && value !== "" ? (
                                  <span className="resource-overview-table__excerpt" title={value}>{value}</span>
                                ) : value}
                              </td>
                            );
                          }
                        }
                      })}
                    </tr>
                  );
                })}
              </tbody>
            ))}
        </ResourceTable>
      )}
    </section>
  );
}
