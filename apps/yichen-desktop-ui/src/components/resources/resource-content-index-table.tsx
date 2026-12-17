import type { ReactNode } from "react";
import { ResourceTable, type ResourceTableColumn } from "./resource-table.js";

export const resourceIndexColumns = [
  { id: "name", label: "资源名", className: "resource-content__name", width: 172, min: 100 },
  { id: "names", label: "规范命名", className: "resource-content-index__names", width: 148, min: 72 },
  { id: "kind", label: "分类", className: "resource-content__kind", width: 132, min: 64 },
  { id: "credits", label: "责任者", className: "resource-content__credits", width: 120, min: 62 },
  { id: "tags", label: "标签", className: "resource-content__tag-column", width: 120, min: 64 },
  {
    id: "references", label: "资料数", className: "resource-content__number", width: 74, min: 59,
    title: "已保存到本地的短评、文章等资料引用数，不是网上检索结果总数。",
  },
  { id: "notes", label: "备注", className: "resource-content__intro", width: 168, min: 68 },
] as const satisfies readonly ResourceTableColumn[];

type View = "catalog" | "review";

const views = {
  catalog: { label: "本地资源索引", selection: ["选择资源包", "选择资源项"], actionWidth: 86 },
  review: { label: "待审资源", selection: ["选择待审项"], actionWidth: 56 },
};

export function ResourceIndexTable({
  view,
  checks,
  children,
  pager,
  scrollKey,
  loading,
  extraPrompt = false,
}: Readonly<{
  view: View;
  checks: readonly ReactNode[];
  children: ReactNode;
  pager: ReactNode;
  scrollKey: string;
  loading: boolean;
  extraPrompt?: boolean;
}>) {
  const config = views[view];
  const actionWidth = config.actionWidth + (view === "catalog" && extraPrompt ? 30 : 0);
  return (
    <ResourceTable
      label={`${config.label}表格`}
      aria-label={config.label}
      loading={loading}
      viewportClassName="resource-content__scroll resource-content-index__scroll"
      className={`resource-content__table resource-content__table--${view} resource-content-index__table`}
      widthPreference={`yichen.resource-content.index-column-widths.v1.${view}`}
      scrollKey={scrollKey}
      pager={pager}
      columns={[
        ...config.selection.map((label, index) => ({
          id: `check-${index}`, label, width: 34, min: 32,
          className: "resource-content__check", heading: checks[index],
        })),
        ...resourceIndexColumns,
        { id: "actions", label: "操作", width: actionWidth, min: actionWidth, className: "resource-content__actions" },
      ]}
    >
      {children}
    </ResourceTable>
  );
}
