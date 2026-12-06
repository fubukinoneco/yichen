import { Eye, Search, X } from "lucide-react";
import { useMemo, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import type { LocalResourceRowTone } from "./local-resource-catalog-presentation.js";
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

export type LocalResourceOverviewColumn =
  | "package"
  | "containment"
  | "icon"
  | "name"
  | "responsible"
  | "summary"
  | "tags"
  | "version"
  | "series"
  | "view"
  | "encyclopedia"
  | "comment"
  | "academicAssessment"
  | "originalTitle"
  | "translatedTitles"
  | "aliases"
  | "category"
  | "releaseTime"
  | "publicIdentifiers"
  | "size"
  | "modified"
  | "formats"
  | "source"
  | "boundary"
  | "imageSpec"
  | "audioSpec"
  | "videoSpec"
  | "documentSpec"
  | "archiveSpec"
  | "softwareSpec"
  | "diskLocation"
  | "indexingNote";

export const LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS: readonly LocalResourceOverviewColumn[] =
  [
    "package",
    "containment",
    "icon",
    "name",
    "responsible",
    "summary",
    "tags",
    "version",
    "series",
    "view",
  ];

export const LOCAL_RESOURCE_OVERVIEW_COLUMNS: ReadonlyArray<
  ResourceColumnDefinition<LocalResourceOverviewColumn>
> = [
  ...(
    [
      ["package", "资源包"],
      ["containment", "逻辑属"],
      ["icon", "资源项图标"],
      ["name", "资源项名称"],
      ["responsible", "责任主体"],
      ["summary", "简介"],
      ["tags", "标签"],
      ["version", "版本"],
      ["series", "所属系列"],
      ["view", "查看按钮"],
    ] as const
  ).map(([id, label]) => ({
    id: id as LocalResourceOverviewColumn,
    label,
    defaultVisible: true,
  })),
  ...(
    [
      ["category", "分类"],
      ["encyclopedia", "百科"],
      ["comment", "评论或相关文章"],
      ["academicAssessment", "学术评价"],
      ["originalTitle", "原名"],
      ["translatedTitles", "多语言译名"],
      ["aliases", "简称、旧称"],
      ["releaseTime", "发行、出版或公开时间"],
      ["publicIdentifiers", "公开标识"],
      ["size", "大小"],
      ["modified", "修改时间"],
      ["formats", "格式"],
      ["source", "来源名称"],
      ["boundary", "边界类型"],
      ["imageSpec", "图像参数"],
      ["audioSpec", "音频参数"],
      ["videoSpec", "视频参数"],
      ["documentSpec", "文档参数"],
      ["archiveSpec", "压缩包参数"],
      ["softwareSpec", "软件参数"],
      ["diskLocation", "磁盘位置"],
      ["indexingNote", "补充要求"],
    ] as const
  ).map(([id, label]) => ({
    id: id as LocalResourceOverviewColumn,
    label,
    defaultVisible: false,
  })),
];

export type LocalResourceOverviewRow = Readonly<{
  entryId: string;
  resourceId: number;
  itemId: string | null;
  packageName: string;
  containment: string;
  iconDescriptor: ResourceItemIconDescriptor | null;
  name: string;
  responsible: string;
  summary: string;
  tags: string;
  version: string;
  series: string;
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
  rows: readonly LocalResourceOverviewRow[];
}>;

export function parseLocalResourceOverviewColumns(
  raw: string | null,
): LocalResourceOverviewColumn[] {
  return [...parseResourceColumns(raw, LOCAL_RESOURCE_OVERVIEW_COLUMNS)];
}

function cellValue(value: string): string {
  return value.trim() === "" || value === "—" ? "" : value;
}

export function LocalResourceOverviewTable({
  packages,
  preferenceScope,
  loading,
  error,
  runtime,
  onView,
}: Readonly<{
  packages: readonly LocalResourceOverviewPackage[];
  preferenceScope: string;
  loading: boolean;
  error: string | null;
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
  const visibleColumns = columnState.selected;
  const visible = useMemo(() => new Set(visibleColumns), [visibleColumns]);
  const visiblePackages = useMemo(() => {
    const keyword = searchTerm.trim().toLocaleLowerCase();
    if (keyword === "") return packages;
    return packages.flatMap((group) => {
      if (group.packageName.toLocaleLowerCase().includes(keyword))
        return [group];
      const rows = group.rows.filter((row) =>
        Object.values(row).some(
          (value) =>
            typeof value === "string" &&
            value.toLocaleLowerCase().includes(keyword),
        ),
      );
      return rows.length === 0 ? [] : [{ ...group, rows }];
    });
  }, [packages, searchTerm]);
  const rowCount = visiblePackages.reduce(
    (count, group) => count + group.rows.length,
    0,
  );

  return (
    <section
      className="resource-overview-table"
      aria-labelledby="local-overview-title"
    >
      <header className="resource-overview-table__header">
        <div>
          <h2 id="local-overview-title">本地资源信息表</h2>
          <span>
            {packages.length} 个资源包 · {rowCount} 个显示行
          </span>
        </div>
        <div className="resource-overview-table__tools">
          <div className="resource-overview-table__search">
            <input
              value={searchDraft}
              aria-label="搜索本地资源信息表"
              placeholder="搜索本地资源"
              onChange={(event) => setSearchDraft(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") setSearchTerm(searchDraft.trim());
              }}
            />
            <button
              type="button"
              title="搜索"
              aria-label="搜索"
              onClick={() => setSearchTerm(searchDraft.trim())}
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
          </div>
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
      {visibleColumns.length === 0 ? (
        <div className="resource-overview-table__empty">
          当前未显示任何列，可从“列”菜单恢复或重新选择。
        </div>
      ) : (
        <div className="resource-overview-table__scroll">
          <table>
            <thead>
              <tr>
                {LOCAL_RESOURCE_OVERVIEW_COLUMNS.filter((column) =>
                  visible.has(column.id),
                ).map((column) => (
                  <th
                    key={column.id}
                    scope="col"
                    className={
                      column.id === "icon"
                        ? "resource-overview-table__icon"
                        : column.id === "view"
                          ? "resource-overview-table__view"
                          : undefined
                    }
                  >
                    {column.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {visiblePackages.length === 0 ? (
                <tr>
                  <td colSpan={visibleColumns.length}>
                    {loading
                      ? "正在读取本地资源"
                      : searchTerm === ""
                        ? "暂无本地资源"
                        : "没有符合搜索条件的本地资源"}
                  </td>
                </tr>
              ) : (
                visiblePackages.flatMap((group) =>
                  group.rows.map((row, rowIndex) => (
                    <tr
                      key={`${row.entryId}:${row.itemId ?? "package"}`}
                      className={`resource-manager__item-row--${row.tone}`}
                      title={row.statusLabel}
                      data-resource-level={
                        row.itemId === null ? "package" : "item"
                      }
                      data-parent-entry-id={row.entryId}
                    >
                      {visible.has("package") && rowIndex === 0 ? (
                        <th scope="rowgroup" rowSpan={group.rows.length}>
                          {group.packageName}
                        </th>
                      ) : null}
                      {visible.has("containment") ? (
                        <td>{cellValue(row.containment)}</td>
                      ) : null}
                      {visible.has("icon") ? (
                        <td className="resource-overview-table__icon">
                          {row.iconDescriptor === null ? (
                            <span aria-hidden="true" />
                          ) : (
                            <ResourceItemIcon
                              descriptor={row.iconDescriptor}
                              {...(runtime === undefined ? {} : { runtime })}
                              entryId={row.entryId}
                              itemId={row.itemId}
                              size={24}
                            />
                          )}
                        </td>
                      ) : null}
                      {visible.has("name") ? (
                        <th scope="row">{cellValue(row.name)}</th>
                      ) : null}
                      {visible.has("responsible") ? (
                        <td>{cellValue(row.responsible)}</td>
                      ) : null}
                      {visible.has("summary") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.summary)}
                        </td>
                      ) : null}
                      {visible.has("tags") ? (
                        <td>{cellValue(row.tags)}</td>
                      ) : null}
                      {visible.has("version") ? (
                        <td>{cellValue(row.version)}</td>
                      ) : null}
                      {visible.has("series") ? (
                        <td>{cellValue(row.series)}</td>
                      ) : null}
                      {visible.has("view") ? (
                        <td className="resource-overview-table__view">
                          <button
                            type="button"
                            title={`查看 ${row.name || group.packageName}`}
                            aria-label={`查看 ${row.name || group.packageName}`}
                            onClick={() =>
                              onView({
                                entryId: row.entryId,
                                resourceId: row.resourceId,
                                itemId: row.itemId,
                              })
                            }
                            {...effectAttributes("press_feedback")}
                          >
                            <Eye size={16} aria-hidden="true" />
                          </button>
                        </td>
                      ) : null}
                      {visible.has("category") ? (
                        <td>{cellValue(row.category)}</td>
                      ) : null}
                      {visible.has("encyclopedia") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.encyclopedia)}
                        </td>
                      ) : null}
                      {visible.has("comment") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.comment)}
                        </td>
                      ) : null}
                      {visible.has("academicAssessment") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.academicAssessment)}
                        </td>
                      ) : null}
                      {visible.has("originalTitle") ? (
                        <td>{cellValue(row.originalTitle)}</td>
                      ) : null}
                      {visible.has("translatedTitles") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.translatedTitles)}
                        </td>
                      ) : null}
                      {visible.has("aliases") ? (
                        <td>{cellValue(row.aliases)}</td>
                      ) : null}
                      {visible.has("releaseTime") ? (
                        <td>{cellValue(row.releaseTime)}</td>
                      ) : null}
                      {visible.has("publicIdentifiers") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.publicIdentifiers)}
                        </td>
                      ) : null}
                      {visible.has("size") ? (
                        <td>{cellValue(row.size)}</td>
                      ) : null}
                      {visible.has("modified") ? (
                        <td>{cellValue(row.modified)}</td>
                      ) : null}
                      {visible.has("formats") ? (
                        <td>{cellValue(row.formats)}</td>
                      ) : null}
                      {visible.has("source") ? (
                        <td>{cellValue(row.source)}</td>
                      ) : null}
                      {visible.has("boundary") ? (
                        <td>{cellValue(row.boundary)}</td>
                      ) : null}
                      {visible.has("imageSpec") ? (
                        <td>{cellValue(row.imageSpec)}</td>
                      ) : null}
                      {visible.has("audioSpec") ? (
                        <td>{cellValue(row.audioSpec)}</td>
                      ) : null}
                      {visible.has("videoSpec") ? (
                        <td>{cellValue(row.videoSpec)}</td>
                      ) : null}
                      {visible.has("documentSpec") ? (
                        <td>{cellValue(row.documentSpec)}</td>
                      ) : null}
                      {visible.has("archiveSpec") ? (
                        <td>{cellValue(row.archiveSpec)}</td>
                      ) : null}
                      {visible.has("softwareSpec") ? (
                        <td>{cellValue(row.softwareSpec)}</td>
                      ) : null}
                      {visible.has("diskLocation") ? (
                        <td className="resource-overview-table__path">
                          {cellValue(row.diskLocation)}
                        </td>
                      ) : null}
                      {visible.has("indexingNote") ? (
                        <td className="resource-overview-table__long">
                          {cellValue(row.indexingNote)}
                        </td>
                      ) : null}
                    </tr>
                  )),
                )
              )}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}
