import React, { useEffect, useId, useMemo, useState } from "react";
import {
  AlignCenter,
  AlignJustify,
  AlignLeft,
  AlignRight,
  ArrowDownToLine,
  ArrowLeft,
  Baseline,
  Bold,
  BookOpen,
  Braces,
  ChevronRight,
  ClipboardCheck,
  Columns3,
  Eraser,
  Eye,
  FileInput,
  FilePlus2,
  FileText,
  FolderOpen,
  Highlighter,
  ImagePlus,
  Italic,
  LayoutTemplate,
  List,
  ListOrdered,
  ListTree,
  Maximize2,
  Merge,
  MessageSquareText,
  Minus,
  Paintbrush,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Plus,
  Redo2,
  Rows3,
  Search,
  Settings2,
  Shapes,
  Split,
  Strikethrough,
  Table2,
  TextCursorInput,
  Trash2,
  Underline,
  Undo2,
  X,
  AlertCircle,
  RefreshCw,
  ChevronUp,
  ChevronDown,
  Download,
  Save,
  Upload,
  NotebookPen,
  FileJson,
  Infinity as InfinityIcon,
} from "lucide-react";
import {
  paperSizes,
  type EditorStatus,
  type ElementData,
  type NotebookDocument,
  type LeafDocument,
  type PageSpec,
  type PageTemplate,
} from "../../tools/document-core/contracts.js";
import {
  controlElements,
  elementText,
} from "../../tools/document-core/objects.js";
import { leafReferences } from "../../tools/document-core/leaf-annotations.js";
import "./workspace-chrome.css";
import type { OfficeSummary } from "./office-record.js";
import type { OfficeDocumentKind } from "../../tools/office/index.js";
import { WorkspaceItemIcon } from "../../components/workspace-item-icon.js";

type IconComponent = React.ComponentType<{
  size?: number;
  strokeWidth?: number;
  className?: string;
}>;

interface RibbonCommandProps {
  icon: IconComponent;
  label: string;
  tooltip?: string;
  onClick: () => void;
  active?: boolean;
  disabled?: boolean;
  text?: string;
  large?: boolean;
  className?: string;
}

function RibbonCommand({
  icon: Icon,
  label,
  tooltip,
  onClick,
  active,
  disabled,
  text,
  large,
  className = "",
}: RibbonCommandProps) {
  return (
    <button
      type="button"
      className={`ribbon-command ${text ? "ribbon-command-text" : ""} ${large ? "ribbon-command-large" : ""} ${active ? "is-active" : ""} ${className}`}
      title={tooltip ?? label}
      aria-label={label}
      aria-pressed={active}
      disabled={disabled}
      onMouseDown={(event) => event.preventDefault()}
      onClick={onClick}
    >
      <Icon size={large ? 23 : 16} strokeWidth={1.8} />
      {text && <span>{text}</span>}
    </button>
  );
}

function RibbonGroup({
  label,
  children,
  className = "",
}: {
  label: string;
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <fieldset className={`ribbon-group ${className}`} aria-label={label}>
      <div className="ribbon-group-controls">{children}</div>
      <span className="ribbon-group-caption">{label}</span>
    </fieldset>
  );
}

function tabKey<T extends string>(
  event: React.KeyboardEvent<HTMLButtonElement>,
  current: T,
  tabs: readonly T[],
  setTab: (tab: T) => void,
) {
  const index = tabs.indexOf(current);
  let next = index;
  const vertical = event.currentTarget.parentElement?.getAttribute("aria-orientation") === "vertical";
  if (event.key === "ArrowRight" || (vertical && event.key === "ArrowDown")) next = (index + 1) % tabs.length;
  else if (event.key === "ArrowLeft" || (vertical && event.key === "ArrowUp"))
    next = (index - 1 + tabs.length) % tabs.length;
  else if (event.key === "Home") next = 0;
  else if (event.key === "End") next = tabs.length - 1;
  else return;
  event.preventDefault();
  const nextTab = tabs[next];
  if (nextTab === undefined) return;
  setTab(nextTab);
  event.currentTarget.parentElement
    ?.querySelectorAll<HTMLButtonElement>('[role="tab"]')
    [next]?.focus();
}

function colorValue(
  value: string | null | undefined,
  fallback: string,
): string {
  if (value && /^#[\da-f]{6}$/i.test(value)) return value;
  if (value && /^#[\da-f]{3}$/i.test(value))
    return `#${value
      .slice(1)
      .split("")
      .map((part) => part + part)
      .join("")}`;
  return fallback;
}

function RibbonColor({
  label,
  value,
  fallback,
  icon: Icon,
  onChange,
}: {
  label: string;
  value?: string | null;
  fallback: string;
  icon: IconComponent;
  onChange: (value: string | null) => void;
}) {
  const color = colorValue(value, fallback);
  return (
    <div className="ribbon-color">
      <label
        className="ribbon-color-picker"
        title={label}
        style={{ "--ribbon-color": color } as React.CSSProperties}
      >
        <Icon size={16} strokeWidth={1.8} />
        <span className="ribbon-color-mark" />
        <input
          type="color"
          aria-label={label}
          title={label}
          value={color}
          onChange={(event) => onChange(event.target.value)}
        />
      </label>
      <RibbonCommand
        icon={X}
        label={`清除${label}`}
        onClick={() => onChange(null)}
        className="ribbon-color-clear"
      />
    </div>
  );
}

export interface DocumentRibbonProps {
  status: EditorStatus;
  canEdit: boolean;
  reason: string;
  canUndo: boolean;
  canRedo: boolean;
  moduleEnabled: boolean;
  page: PageSpec;
  onFormat: (action: string, value?: unknown) => void;
  onUndo: () => void;
  onRedo: () => void;
  onInsert: (
    kind:
      | "table"
      | "image"
      | "symbol"
      | "semantic"
      | "leaf"
      | "ink"
      | "page-break",
  ) => void;
  onPageChange: (patch: Partial<PageSpec>) => void;
  onPageSettings: () => void;
  onSaveTemplate: () => void;
  showFind: boolean;
  onToggleFind: () => void;
  sidebar: boolean;
  inspector: boolean;
  onToggleSidebar: () => void;
  onToggleInspector: () => void;
  reading: boolean;
  onReadingChange: (reading: boolean) => void;
  zoom: number;
  onZoom: (value: number) => void;
  onFit: () => void;
  onFitWidth: () => void;
  collapsed: boolean;
  onCollapsedChange: (collapsed: boolean) => void;
  onProperties: () => void;
  onAnnotate: () => void;
  onInspect: () => void;
  onLibrary?: () => void;
  onAppendPage?: () => void;
  appendPageTitle?: string;
}

const ribbonTabs = ["start", "insert", "layout", "view"] as const;
const ribbonTabLabels: Record<(typeof ribbonTabs)[number], string> = {
  start: "开始",
  insert: "插入",
  layout: "布局",
  view: "视图",
};
const fonts = [
  ["Microsoft YaHei", "微软雅黑"],
  ["SimSun", "宋体"],
  ["KaiTi", "楷体"],
  ["Arial", "Arial"],
  ["Georgia", "Georgia"],
  ["Times New Roman", "Times New Roman"],
] as const;
const headingLabels: Record<string, string> = {
  first: "标题 1",
  second: "标题 2",
  third: "标题 3",
  fourth: "标题 4",
  fifth: "标题 5",
  sixth: "标题 6",
};

export function DocumentRibbon(props: DocumentRibbonProps) {
  const {
    status,
    canEdit,
    reason,
    canUndo,
    canRedo,
    moduleEnabled,
    page,
    onFormat,
    onUndo,
    onRedo,
    onInsert,
    onPageChange,
    onPageSettings,
    onSaveTemplate,
    showFind,
    onToggleFind,
    sidebar,
    inspector,
    onToggleSidebar,
    onToggleInspector,
    reading,
    onReadingChange,
    zoom,
    onZoom,
    onFit,
    onFitWidth,
    collapsed,
    onCollapsedChange,
    onProperties,
    onAnnotate,
    onInspect,
  } = props;
  const [tab, setTab] = useState<(typeof ribbonTabs)[number]>("start");
  const id = useId();
  const font = status.font || "Microsoft YaHei";
  const size = status.size || 16;
  const heading = status.heading || "";
  const spacing = status.rowSpacing || 1.35;
  const sizes = [
    ...new Set([10, 12, 14, 16, 18, 20, 24, 28, 32, 40, 48, size]),
  ].sort((a, b) => a - b);
  const spacings = [...new Set([1, 1.15, 1.35, 1.5, 2, spacing])].sort(
    (a, b) => a - b,
  );
  const editTitle = !canEdit ? reason || "当前文档只读" : undefined;
  const tableDisabled = !status.inTable;
  const tableLabel = (label: string) =>
    tableDisabled ? `${label}（未定位到表格）` : label;

  return (
    <section className="document-ribbon" aria-label="文档功能区">
      <div className="ribbon-tabs-row">
        {props.onLibrary && <button className="ribbon-file-command" type="button" onClick={props.onLibrary}>文件</button>}
        <div className="ribbon-tabs" role="tablist" aria-label="功能区选项卡">
          {ribbonTabs.map((item) => (
            <button
              type="button"
              role="tab"
              key={item}
              id={`${id}-tab-${item}`}
              aria-controls={`${id}-panel`}
              aria-selected={tab === item}
              tabIndex={tab === item ? 0 : -1}
              className={tab === item ? "is-active" : ""}
              title={ribbonTabLabels[item]}
              onKeyDown={(event) =>
                tabKey(event, item, ribbonTabs, (next) => {
                  setTab(next);
                  onCollapsedChange(false);
                })
              }
              onClick={() => {
                setTab(item);
                onCollapsedChange(false);
              }}
            >
              {ribbonTabLabels[item]}
            </button>
          ))}
        </div>
        <div className="ribbon-tabs-actions">
          {!canEdit && (
            <span className="ribbon-readonly" title={editTitle}>
              <Eye size={13} />
              <span>{reading ? "阅读" : "只读"}</span>
            </span>
          )}
          <RibbonCommand
            icon={sidebar ? PanelLeftClose : PanelLeftOpen}
            label="切换导航窗格"
            active={sidebar}
            onClick={onToggleSidebar}
          />
          <RibbonCommand
            icon={inspector ? PanelRightClose : PanelRightOpen}
            label="切换记录窗格"
            active={inspector}
            onClick={onToggleInspector}
          />
          <RibbonCommand
            icon={Search}
            label="查找与替换"
            active={showFind}
            onClick={onToggleFind}
          />
          <RibbonCommand
            icon={Settings2}
            label="文档属性"
            onClick={onProperties}
          />
          <button
            type="button"
            className="ribbon-command"
            title={collapsed ? "展开功能区" : "收起功能区"}
            aria-label={collapsed ? "展开功能区" : "收起功能区"}
            aria-expanded={!collapsed}
            aria-controls={`${id}-panel`}
            onClick={() => onCollapsedChange(!collapsed)}
          >
            {collapsed ? <ChevronDown size={17} /> : <ChevronUp size={17} />}
          </button>
        </div>
      </div>
      <div
        className="ribbon-tabpanel"
        hidden={collapsed}
        role="tabpanel"
        id={`${id}-panel`}
        aria-labelledby={`${id}-tab-${tab}`}
      >
        {tab === "start" && (
          <fieldset
            className="ribbon-edit-fieldset"
            disabled={!canEdit}
            title={editTitle}
            aria-label="文本编辑命令"
          >
            <RibbonGroup label="历史" className="ribbon-history-group">
              <div className="ribbon-stack">
                <RibbonCommand
                  icon={Undo2}
                  label="撤销"
                  text="撤销"
                  onClick={onUndo}
                  disabled={!canUndo}
                />
                <RibbonCommand
                  icon={Redo2}
                  label="重做"
                  text="重做"
                  onClick={onRedo}
                  disabled={!canRedo}
                />
              </div>
            </RibbonGroup>
            <RibbonGroup label="字体" className="ribbon-font-group">
              <div className="ribbon-stack">
                <div className="ribbon-control-row">
                  <select
                    className="ribbon-font-select"
                    aria-label="字体"
                    title="字体"
                    value={font}
                    onChange={(event) => onFormat("font", event.target.value)}
                  >
                    {!fonts.some(([value]) => value === font) && (
                      <option value={font}>{font}</option>
                    )}
                    {fonts.map(([value, label]) => (
                      <option key={value} value={value}>
                        {label}
                      </option>
                    ))}
                  </select>
                  <select
                    className="ribbon-size-select"
                    aria-label="字号"
                    title="字号"
                    value={size}
                    onChange={(event) =>
                      onFormat("size", Number(event.target.value))
                    }
                  >
                    {sizes.map((value) => (
                      <option key={value} value={value}>
                        {value}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="ribbon-control-row ribbon-font-actions">
                  <RibbonCommand
                    icon={Bold}
                    label="粗体"
                    active={!!status.bold}
                    onClick={() => onFormat("bold")}
                  />
                  <RibbonCommand
                    icon={Italic}
                    label="斜体"
                    active={!!status.italic}
                    onClick={() => onFormat("italic")}
                  />
                  <RibbonCommand
                    icon={Underline}
                    label="下划线"
                    active={!!status.underline}
                    onClick={() => onFormat("underline")}
                  />
                  <RibbonCommand
                    icon={Strikethrough}
                    label="删除线"
                    active={!!status.strikeout}
                    onClick={() => onFormat("strikeout")}
                  />
                  <RibbonColor
                    label="文字颜色"
                    value={status.color ?? null}
                    fallback="#273831"
                    icon={Baseline}
                    onChange={(value) => onFormat("color", value)}
                  />
                  <RibbonColor
                    label="高亮颜色"
                    value={status.highlight ?? null}
                    fallback="#f2e5a2"
                    icon={Highlighter}
                    onChange={(value) => onFormat("highlight", value)}
                  />
                  <RibbonCommand
                    icon={Eraser}
                    label="清除格式"
                    onClick={() => onFormat("clearFormat")}
                  />
                </div>
              </div>
            </RibbonGroup>
            <RibbonGroup label="段落" className="ribbon-paragraph-group">
              <div className="ribbon-stack">
                <div className="ribbon-control-row">
                  <select
                    className="ribbon-heading-select"
                    aria-label="段落样式"
                    title="段落样式"
                    value={heading}
                    onChange={(event) =>
                      onFormat("heading", event.target.value || null)
                    }
                  >
                    <option value="">正文</option>
                    {heading && !headingLabels[heading] && (
                      <option value={heading}>{heading}</option>
                    )}
                    {Object.entries(headingLabels).map(([value, label]) => (
                      <option key={value} value={value}>
                        {label}
                      </option>
                    ))}
                  </select>
                  <select
                    className="ribbon-spacing-select"
                    aria-label="行距"
                    title="行距"
                    value={spacing}
                    onChange={(event) =>
                      onFormat("rowSpacing", Number(event.target.value))
                    }
                  >
                    {spacings.map((value) => (
                      <option key={value} value={value}>
                        {value === 1
                          ? "单倍行距"
                          : value === 2
                            ? "双倍行距"
                            : `${value} 倍`}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="ribbon-control-row">
                  <RibbonCommand
                    icon={AlignLeft}
                    label="左对齐"
                    active={!status.align || status.align === "left"}
                    onClick={() => onFormat("align", "left")}
                  />
                  <RibbonCommand
                    icon={AlignCenter}
                    label="居中对齐"
                    active={status.align === "center"}
                    onClick={() => onFormat("align", "center")}
                  />
                  <RibbonCommand
                    icon={AlignRight}
                    label="右对齐"
                    active={status.align === "right"}
                    onClick={() => onFormat("align", "right")}
                  />
                  <RibbonCommand
                    icon={AlignJustify}
                    label="两端对齐"
                    active={
                      status.align === "justify" || status.align === "alignment"
                    }
                    onClick={() => onFormat("align", "justify")}
                  />
                  <span className="ribbon-control-divider" />
                  <RibbonCommand
                    icon={List}
                    label="项目符号"
                    active={status.listType === "ul"}
                    onClick={() =>
                      onFormat("list", status.listType === "ul" ? null : "ul")
                    }
                  />
                  <RibbonCommand
                    icon={ListOrdered}
                    label="编号列表"
                    active={status.listType === "ol"}
                    onClick={() =>
                      onFormat("list", status.listType === "ol" ? null : "ol")
                    }
                  />
                </div>
              </div>
            </RibbonGroup>
          </fieldset>
        )}
        {tab === "insert" && (
          <fieldset
            className="ribbon-edit-fieldset"
            disabled={!canEdit}
            title={editTitle}
            aria-label="插入命令"
          >
            <RibbonGroup label="内容">
              <div className="ribbon-control-row">
                <RibbonCommand
                  icon={Table2}
                  label="插入表格"
                  text="表格"
                  large
                  onClick={() => onInsert("table")}
                />
                <RibbonCommand
                  icon={ImagePlus}
                  label="插入图片"
                  text="图片"
                  large
                  onClick={() => onInsert("image")}
                />
                <RibbonCommand
                  icon={Braces}
                  label="插入符号"
                  text="符号"
                  large
                  onClick={() => onInsert("symbol")}
                />
                <RibbonCommand
                  icon={NotebookPen}
                  label="为当前位置添加注释活页本"
                  text="注释活页本"
                  large
                  onClick={onAnnotate}
                />
              </div>
            </RibbonGroup>
            <RibbonGroup label="对象">
              <div className="ribbon-control-row">
                <RibbonCommand
                  icon={Shapes}
                  label={
                    moduleEnabled ? "插入语义块" : "插入语义块（模块已关闭）"
                  }
                  text="语义块"
                  large
                  disabled={!moduleEnabled}
                  onClick={() => onInsert("semantic")}
                />
                <RibbonCommand
                  icon={MessageSquareText}
                  label="添加注释活页本"
                  text="活页本"
                  large
                  onClick={() => onInsert("leaf")}
                />
                <RibbonCommand
                  icon={Paintbrush}
                  label="插入手写图"
                  text="手写图"
                  large
                  onClick={() => onInsert("ink")}
                />
              </div>
            </RibbonGroup>
            <RibbonGroup label="页面">
              <div className="ribbon-control-row">
              {props.onAppendPage && <RibbonCommand icon={FilePlus2} label="新增下一页" text="下一页" large
                tooltip={props.appendPageTitle ?? "新增下一页"} onClick={props.onAppendPage} />}
              <RibbonCommand
                icon={ArrowDownToLine}
                label="插入分页符"
                text="分页符"
                large
                onClick={() => onInsert("page-break")}
              />
              </div>
            </RibbonGroup>
            <RibbonGroup label="表格工具" className="ribbon-table-group">
              <div className="ribbon-table-actions">
                <RibbonCommand
                  icon={Rows3}
                  label={tableLabel("在下方插入行")}
                  text="加行"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-row-add")}
                />
                <RibbonCommand
                  icon={Columns3}
                  label={tableLabel("在右侧插入列")}
                  text="加列"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-col-add")}
                />
                <RibbonCommand
                  icon={Merge}
                  label={tableLabel("合并单元格")}
                  text="合并"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-merge")}
                />
                <RibbonCommand
                  icon={Trash2}
                  label={tableLabel("删除表格")}
                  text="删表"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-delete")}
                />
                <RibbonCommand
                  icon={Rows3}
                  label={tableLabel("删除当前行")}
                  text="删行"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-row-delete")}
                />
                <RibbonCommand
                  icon={Columns3}
                  label={tableLabel("删除当前列")}
                  text="删列"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-col-delete")}
                />
                <RibbonCommand
                  icon={Split}
                  label={tableLabel("取消合并单元格")}
                  text="拆分"
                  disabled={tableDisabled}
                  onClick={() => onFormat("table-unmerge")}
                />
              </div>
            </RibbonGroup>
          </fieldset>
        )}
        {tab === "layout" && (
          <fieldset
            className="ribbon-edit-fieldset"
            disabled={!canEdit}
            title={editTitle}
            aria-label="页面布局命令"
          >
            <RibbonGroup label="纸张">
              <label className="ribbon-labeled-select">
                <span>尺寸</span>
                <select
                  aria-label="纸张尺寸"
                  title="纸张尺寸"
                  value={page.paper}
                  onChange={(event) =>
                    onPageChange({
                      paper: event.target.value as PageSpec["paper"],
                    })
                  }
                >
                  {Object.keys(paperSizes).map((value) => (
                    <option key={value} value={value}>
                      {value}
                    </option>
                  ))}
                </select>
              </label>
            </RibbonGroup>
            <RibbonGroup label="方向">
              <div className="ribbon-control-row">
                <RibbonCommand
                  icon={FileText}
                  label="纵向纸张"
                  text="纵向"
                  large
                  active={!page.landscape}
                  onClick={() => onPageChange({ landscape: false })}
                />
                <RibbonCommand
                  icon={FileText}
                  label="横向纸张"
                  text="横向"
                  large
                  active={page.landscape}
                  className="ribbon-landscape-command"
                  onClick={() => onPageChange({ landscape: true })}
                />
              </div>
            </RibbonGroup>
            <RibbonGroup label="页边距">
              <div className="ribbon-control-row ribbon-page-settings">
                <RibbonCommand
                  icon={Settings2}
                  label="页面设置"
                  text="页面设置"
                  large
                  onClick={onPageSettings}
                />
                <dl
                  className="ribbon-margin-summary"
                  aria-label="页边距，单位毫米"
                >
                  {["上", "右", "下", "左"].map((label, index) => (
                    <React.Fragment key={label}>
                      <dt>{label}</dt>
                      <dd>
                        {page.margins[index]}
                        <span> mm</span>
                      </dd>
                    </React.Fragment>
                  ))}
                </dl>
              </div>
            </RibbonGroup>
            <RibbonGroup label="页面模板">
              <RibbonCommand
                icon={LayoutTemplate}
                label="设置重复模板页组"
                text="模板页组"
                large
                onClick={onSaveTemplate}
              />
            </RibbonGroup>
          </fieldset>
        )}
        {tab === "view" && (
          <div className="ribbon-view-controls">
            <RibbonGroup label="文档视图">
              <div className="ribbon-control-row">
                <RibbonCommand
                  icon={TextCursorInput}
                  label="编辑视图"
                  text="编辑"
                  large
                  active={!reading}
                  onClick={() => onReadingChange(false)}
                />
                <RibbonCommand
                  icon={BookOpen}
                  label="阅读视图"
                  text="阅读"
                  large
                  active={reading}
                  onClick={() => onReadingChange(true)}
                />
                <RibbonCommand
                  icon={FileJson}
                  label="查看真实 JSON 与自然语言"
                  text="真实内容"
                  large
                  onClick={onInspect}
                />
              </div>
            </RibbonGroup>
            <RibbonGroup label="窗格">
              <div className="ribbon-control-row">
                <RibbonCommand
                  icon={sidebar ? PanelLeftClose : PanelLeftOpen}
                  label={sidebar ? "收起文档导航" : "展开文档导航"}
                  text="文档导航"
                  large
                  active={sidebar}
                  onClick={onToggleSidebar}
                />
                <RibbonCommand
                  icon={inspector ? PanelRightClose : PanelRightOpen}
                  label={inspector ? "收起日志与注释" : "展开日志与注释"}
                  text="日志与注释"
                  large
                  active={inspector}
                  onClick={onToggleInspector}
                />
              </div>
            </RibbonGroup>
            <RibbonGroup label="缩放" className="ribbon-zoom-group">
              <div className="ribbon-stack">
                <div className="ribbon-control-row ribbon-zoom-row">
                  <RibbonCommand
                    icon={Minus}
                    label="缩小纸张"
                    disabled={zoom <= 0.3}
                    onClick={() =>
                      onZoom(
                        Math.max(0.3, Math.round((zoom - 0.1) * 100) / 100),
                      )
                    }
                  />
                  <input
                    type="range"
                    aria-label="文档缩放"
                    title="文档缩放"
                    min="0.3"
                    max="1.5"
                    step="0.05"
                    value={Math.max(0.3, Math.min(1.5, zoom))}
                    onChange={(event) => onZoom(Number(event.target.value))}
                  />
                  <RibbonCommand
                    icon={Plus}
                    label="放大纸张"
                    disabled={zoom >= 1.5}
                    onClick={() =>
                      onZoom(
                        Math.min(1.5, Math.round((zoom + 0.1) * 100) / 100),
                      )
                    }
                  />
                  <output>{Math.round(zoom * 100)}%</output>
                </div>
                <div className="ribbon-control-row">
                  <RibbonCommand
                    icon={Maximize2}
                    label="适合整页"
                    text="整页"
                    onClick={onFit}
                  />
                  <RibbonCommand
                    icon={Columns3}
                    label="适合页面宽度"
                    text="宽度"
                    onClick={onFitWidth}
                  />
                </div>
              </div>
            </RibbonGroup>
          </div>
        )}
      </div>
    </section>
  );
}

export interface DocumentNavigationProps {
  title: string;
  activeFlowTitle: string;
  flowId: string;
  outline: Array<{ id: string; title: string; level: number }>;
  leaves: LeafDocument[];
  anchorIds: Set<string>;
  canEdit: boolean;
  onHeading: (id: string) => void;
  onFlow: (id: string) => void;
  onAddLeaf: () => void;
  onDeleteLeaf?: (id: string) => void;
  onClose: () => void;
}

const navigationTabs = ["outline", "leaves"] as const;

export function DocumentNavigation({
  title,
  flowId,
  outline,
  leaves,
  canEdit,
  onHeading,
  onFlow,
  onAddLeaf,
  onDeleteLeaf,
  onClose,
}: DocumentNavigationProps) {
  const [tab, setTab] = useState<(typeof navigationTabs)[number]>("outline");
  const [selectedHeading, setSelectedHeading] = useState<{
    flowId: string;
    id: string;
  } | null>(null);
  const id = useId();
  const availableTabs =
    flowId === "main" ? navigationTabs : (["leaves"] as const);
  const activeTab = flowId === "main" ? tab : "leaves";
  useEffect(() => {
    setSelectedHeading((selected) =>
      selected?.flowId === flowId ? selected : null,
    );
  }, [flowId]);

  return (
    <aside className="document-navigation" aria-label="当前文档导航">
      <header className="nav-heading">
        <FileText size={17} />
        <h2 title={title}>{title}</h2>
        <button
          type="button"
          className="nav-icon-button"
          title="收起文档导航"
          aria-label="收起文档导航"
          onClick={onClose}
        >
          <PanelLeftClose size={16} />
        </button>
      </header>
      <button
        type="button"
        className={`nav-main-document ${flowId === "main" ? "is-active" : ""}`}
        title="打开主文档"
        aria-current={flowId === "main" ? "page" : undefined}
        onClick={() => onFlow("main")}
      >
        <BookOpen size={16} />
        <span>主文档</span>
        <ChevronRight size={14} />
      </button>
      <div className="nav-tabs" role="tablist" aria-label="当前文档结构">
        {availableTabs.map((item) => (
          <button
            type="button"
            key={item}
            role="tab"
            id={`${id}-tab-${item}`}
            aria-selected={activeTab === item}
            aria-controls={`${id}-panel`}
            tabIndex={activeTab === item ? 0 : -1}
            className={activeTab === item ? "is-active" : ""}
            title={item === "outline" ? "文档目录" : "活页本"}
            onKeyDown={(event) => tabKey(event, item, availableTabs, setTab)}
            onClick={() => setTab(item)}
          >
            {item === "outline" ? (
              <ListTree size={14} />
            ) : (
              <BookOpen size={14} />
            )}
            <span>{item === "outline" ? "目录" : "活页本"}</span>
            <small>{item === "outline" ? outline.length : leaves.length}</small>
          </button>
        ))}
      </div>
      <div
        className="nav-panel"
        role="tabpanel"
        id={`${id}-panel`}
        aria-labelledby={`${id}-tab-${activeTab}`}
      >
        {activeTab === "outline" ? (
          <>
            <div className="nav-current-flow">正文目录</div>
            {outline.length ? (
              <ol className="nav-outline">
                {outline.map((heading) => (
                  <li
                    key={heading.id}
                    className={
                      heading.level === 1 ? "nav-outline-top-level" : undefined
                    }
                    style={
                      {
                        "--nav-depth": Math.min(
                          5,
                          Math.max(0, heading.level - 1),
                        ),
                      } as React.CSSProperties
                    }
                  >
                    <button
                      type="button"
                      title={heading.title || "未命名标题"}
                      className={
                        selectedHeading?.id === heading.id ? "is-active" : ""
                      }
                      aria-current={
                        selectedHeading?.id === heading.id
                          ? "location"
                          : undefined
                      }
                      onClick={() => {
                        setSelectedHeading({ flowId, id: heading.id });
                        onHeading(heading.id);
                      }}
                    >
                      <span className="nav-heading-level">{heading.level}</span>
                      <span>{heading.title || "未命名标题"}</span>
                    </button>
                  </li>
                ))}
              </ol>
            ) : (
              <div className="nav-empty">
                <ListTree size={25} />
                <p>暂无标题</p>
                {leaves.length ? (
                  <button
                    type="button"
                    className="nav-text-button"
                    onClick={() => setTab("leaves")}
                  >
                    <BookOpen size={14} />
                    查看活页本
                  </button>
                ) : (
                  <button
                    type="button"
                    className="nav-text-button"
                    disabled={!canEdit}
                    title={canEdit ? "新建活页本" : "当前文档只读"}
                    onClick={onAddLeaf}
                  >
                    <Plus size={14} />
                    新建活页本
                  </button>
                )}
              </div>
            )}
          </>
        ) : (
          <>
            <div className="nav-current-flow">{leaves.length} 本活页本</div>
            {leaves.length ? (
              <ul className="nav-leaf-books">
                {leaves.map((leaf) => {
                  const references = leafReferences(leaf),
                    type = leaf.kind === "canvas" ? "独立画布" : "标准页";
                  const referenceLabel = references.length
                    ? `${references.length} 处引用`
                    : "未引用";
                  const LeafIcon =
                    leaf.kind === "canvas" ? InfinityIcon : BookOpen;
                  return (
                    <li key={leaf.id}>
                      <button
                        type="button"
                        className={`nav-leaf-open ${flowId === leaf.id ? "is-active" : ""}`}
                        title={`${leaf.title}\n${type} · ${referenceLabel}`}
                        aria-current={flowId === leaf.id ? "page" : undefined}
                        onClick={() => onFlow(leaf.id)}
                      >
                        <LeafIcon size={15} />
                        <span className="nav-leaf-copy">
                          <strong>{leaf.title}</strong>
                          <small>
                            {type} · {referenceLabel}
                          </small>
                        </span>
                      </button>
                      {onDeleteLeaf && (
                        <button
                          type="button"
                          className="nav-icon-button nav-leaf-delete"
                          disabled={!canEdit}
                          title={
                            canEdit
                              ? `删除活页本「${leaf.title}」`
                              : "当前文档只读"
                          }
                          aria-label={`删除活页本「${leaf.title}」`}
                          onClick={() => {
                            if (canEdit) onDeleteLeaf(leaf.id);
                          }}
                        >
                          <Trash2 size={14} />
                        </button>
                      )}
                    </li>
                  );
                })}
              </ul>
            ) : (
              <div className="nav-empty">
                <BookOpen size={25} />
                <p>暂无活页本</p>
                <button
                  type="button"
                  className="nav-text-button"
                  disabled={!canEdit}
                  title={canEdit ? "新建活页本" : "当前文档只读"}
                  onClick={onAddLeaf}
                >
                  <Plus size={14} />
                  新建活页本
                </button>
              </div>
            )}
          </>
        )}
      </div>
      <footer className="nav-footer">
        <button
          type="button"
          className="nav-add-leaf"
          disabled={!canEdit}
          title={canEdit ? "新建活页本" : "当前文档只读"}
          onClick={onAddLeaf}
        >
          <Plus size={15} />
          <span>新建活页本</span>
        </button>
      </footer>
    </aside>
  );
}

export interface LibrarySurfaceProps {
  className?: string;
  officeRecovery?: React.ReactNode;
  notice?: React.ReactNode;
  loading?: boolean;
  docs: NotebookDocument[];
  officeDocs?: OfficeSummary[];
  onNewOffice?: (kind: OfficeDocumentKind) => void;
  activeId?: string;
  templates: PageTemplate[];
  templateWarnings: string[];
  templatesLoading: boolean;
  onRetryTemplates: () => void;
  onOpenDoc: (id: string) => void;
  onNew: (templateId?: string) => void;
  onImportFile?: (() => void) | undefined;
  onOpenSnapshot: () => void;
  onOpenOriginalSource: () => void;
  openingOriginalSource: boolean;
  onSettings?: () => void;
  settingsLabel?: string;
  onReviewFormats?: () => void;
  reviewLabel?: string;
  onDeleteTemplate?: (id: string) => void;
  onSaveTemplate?: () => void;
  onReturn?: () => void;
  currentDocument?: Pick<NotebookDocument, "title">;
  canSaveTemplate?: boolean;
  currentSourceLabel?: string;
  currentFlowTitle?: string;
  saveLabel?: string;
  onProperties?: () => void;
  onExport?: () => void;
  onSave?: () => void;
  canSave?: boolean;
}

function LibraryCommand({
  icon: Icon,
  label,
  onClick,
  primary = false,
  disabled = false,
}: {
  icon: IconComponent;
  label: string;
  onClick?: (() => void) | undefined;
  primary?: boolean;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      className={`library-surface-command ${primary ? "is-primary" : ""}`}
      title={label}
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
    >
      <Icon size={16} strokeWidth={1.8} />
      <span>{label}</span>
    </button>
  );
}

function formatDate(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime())
    ? "日期未知"
    : new Intl.DateTimeFormat("zh-CN", {
        year: "numeric",
        month: "2-digit",
        day: "2-digit",
      }).format(date);
}

function dateNumber(value: string): number {
  const time = Date.parse(value);
  return Number.isNaN(time) ? 0 : time;
}

const previewObjectKeys = new WeakMap<object, number>();
let nextPreviewObjectKey = 0;

function previewObjectKey(value: object): number {
  const existing = previewObjectKeys.get(value);
  if (existing !== undefined) return existing;
  const key = nextPreviewObjectKey++;
  previewObjectKeys.set(value, key);
  return key;
}

function previewElements(
  elements: ElementData[],
  budget: { remaining: number },
  depth = 0,
): React.ReactNode[] {
  if (depth > 8) return [];
  const result: React.ReactNode[] = [];
  for (
    let index = 0;
    index < elements.length && budget.remaining > 0;
    index++
  ) {
    const element = elements[index];
    if (!element) continue;
    budget.remaining--;
    const key = element.id ?? previewObjectKey(element);
    const control = controlElements(element);
    if (control) {
      result.push(
        <React.Fragment key={key}>
          {previewElements(control, budget, depth + 1)}
        </React.Fragment>,
      );
    } else if (element.type === "image") {
      result.push(
        <img
          key={key}
          src={element.value}
          alt={String(element.hint || "模板图片")}
          loading="lazy"
          className={
            element.imgDisplay === "block" ? "library-preview-block-image" : ""
          }
        />,
      );
    } else if (Array.isArray(element.trList)) {
      const rows = element.trList as Array<{
        tdList: Array<{ value: ElementData[] }>;
      }>;
      result.push(
        <span className="library-preview-table" key={key}>
          <table>
            <tbody>
              {rows.slice(0, 5).map((row) => (
                <tr key={previewObjectKey(row)}>
                  {row.tdList.slice(0, 5).map((cell) => (
                    <td key={previewObjectKey(cell)}>
                      {previewElements(cell.value, budget, depth + 1)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </span>,
      );
    } else if (Array.isArray(element.valueList)) {
      result.push(
        <React.Fragment key={key}>
          {previewElements(
            element.valueList as ElementData[],
            budget,
            depth + 1,
          )}
        </React.Fragment>,
      );
    } else if (element.type === "pageBreak") {
      result.push(<span className="library-preview-page-break" key={key} />);
    } else {
      const heading =
        typeof element.level === "string" && !!headingLabels[element.level];
      const text = elementText([element]);
      if (!text) continue;
      result.push(
        <span
          key={key}
          className={
            heading || element.type === "title"
              ? "library-preview-heading"
              : undefined
          }
          style={{
            fontSize: Math.max(
              7,
              Math.min(
                18,
                (Number(element.size) || (heading ? 22 : 16)) * 0.53,
              ),
            ),
            fontWeight: element.bold || heading ? 650 : undefined,
            fontStyle: element.italic ? "italic" : undefined,
            textDecoration:
              [
                element.underline ? "underline" : "",
                element.strikeout ? "line-through" : "",
              ]
                .filter(Boolean)
                .join(" ") || undefined,
            color:
              typeof element.color === "string" &&
              /^#[\da-f]{3,8}$/i.test(element.color)
                ? element.color
                : undefined,
          }}
        >
          {text.slice(0, 700)}
        </span>,
      );
    }
  }
  return result;
}

function TemplatePreview({ template }: { template: PageTemplate }) {
  const dimensions = paperSizes[template.page.paper];
  const [width, height] = template.page.landscape
    ? [dimensions[1], dimensions[0]]
    : dimensions;
  const hasContent = [
    ...template.content.header,
    ...template.content.main,
    ...template.content.footer,
  ].some(
    (element) =>
      element.type === "image" ||
      element.type === "table" ||
      elementText([element]).trim(),
  );
  return (
    <figure
      className="library-template-preview"
      aria-label={`${template.name}内容预览`}
    >
      <div
        className="library-preview-sheet"
        style={{ aspectRatio: `${width} / ${height}` }}
      >
        <div className="library-preview-header">
          {previewElements(template.content.header, { remaining: 20 })}
        </div>
        <div className="library-preview-content">
          {hasContent ? (
            previewElements(template.content.main, { remaining: 100 })
          ) : (
            <span className="library-preview-blank">空白内容</span>
          )}
        </div>
        <div className="library-preview-footer">
          {previewElements(template.content.footer, { remaining: 20 })}
        </div>
      </div>
    </figure>
  );
}

const libraryTabs = ["documents", "templates", "sources"] as const;

export function LibrarySurface({
  className = "",
  officeRecovery,
  notice,
  loading = false,
  docs,
  officeDocs = [],
  onNewOffice,
  activeId,
  templates,
  templateWarnings,
  templatesLoading,
  onRetryTemplates,
  onOpenDoc,
  onNew,
  onImportFile,
  onOpenSnapshot,
  onOpenOriginalSource,
  openingOriginalSource,
  onSettings,
  settingsLabel = "设置",
  onReviewFormats,
  reviewLabel = "格式兼容审查",
  onDeleteTemplate,
  onSaveTemplate,
  onReturn,
  currentDocument,
  canSaveTemplate = true,
  currentSourceLabel,
  currentFlowTitle,
  saveLabel,
  onProperties,
  onExport,
  onSave,
  canSave,
}: LibrarySurfaceProps) {
  const [tab, setTab] = useState<(typeof libraryTabs)[number]>("documents");
  const [query, setQuery] = useState("");
  const [templateQuery, setTemplateQuery] = useState("");
  const [sort, setSort] = useState("updated-desc");
  const warningCounts = new Map<string, number>();
  const warningItems = templateWarnings.map((message) => {
    const occurrence = warningCounts.get(message) ?? 0;
    warningCounts.set(message, occurrence + 1);
    return { key: JSON.stringify([message, occurrence]), message };
  });
  const id = useId();
  const filteredDocs = useMemo(() => {
    const needle = query.trim().toLocaleLowerCase();
    return [...docs, ...officeDocs]
      .filter((doc) => doc.title.toLocaleLowerCase().includes(needle))
      .sort((a, b) =>
        sort === "title"
          ? a.title.localeCompare(b.title, "zh-CN")
          : (sort === "updated-asc" ? 1 : -1) *
              (dateNumber(a.updatedAt) - dateNumber(b.updatedAt)) ||
            a.title.localeCompare(b.title, "zh-CN"),
      );
  }, [docs, officeDocs, query, sort]);
  const filteredTemplates = useMemo(
    () =>
      templates
        .filter((template) =>
          template.name
            .toLocaleLowerCase()
            .includes(templateQuery.trim().toLocaleLowerCase()),
        )
        .sort((a, b) => dateNumber(b.createdAt) - dateNumber(a.createdAt)),
    [templates, templateQuery],
  );
  const fileCommands = <div className="library-surface-actions" role="group" aria-label="文档库命令">
    {onImportFile && <LibraryCommand icon={FileInput} label="导入文件" disabled={loading || openingOriginalSource} onClick={onImportFile} />}
    <LibraryCommand icon={Upload} label="导入原生文档副本" disabled={loading} onClick={onOpenSnapshot} />
    <LibraryCommand icon={FolderOpen} label="打开原文件" disabled={loading || openingOriginalSource} onClick={onOpenOriginalSource} />
  </div>;
  const currentControls = currentDocument && <details className="library-current-document" aria-label="当前文档控制">
    <summary><FileText size={17} /><strong>{currentDocument.title}</strong><span>{saveLabel}</span><ChevronDown size={14} /></summary>
    <div className="library-current-commands">
      <small>{[currentSourceLabel, currentFlowTitle].filter(Boolean).join(" · ")}</small>
      {onSave && <LibraryCommand icon={Save} label="保存文档" disabled={!canSave} onClick={onSave} />}
      {onProperties && <LibraryCommand icon={Settings2} label="文档属性" onClick={onProperties} />}
      {onExport && <LibraryCommand icon={Download} label="导出文档" onClick={onExport} />}
    </div>
  </details>;

  return (
    <section className={`library-surface ${className}`} aria-label="文档库">
      <aside className="library-rail" aria-label="文档库导航">
        <div className="library-surface-tabs" role="tablist" aria-label="文档库内容" aria-orientation="vertical">
          {libraryTabs.map((item) => (
            <button type="button" role="tab" key={item} id={`${id}-tab-${item}`} aria-controls={`${id}-panel`}
              aria-selected={tab === item} tabIndex={tab === item ? 0 : -1} className={tab === item ? "is-active" : ""}
              onKeyDown={(event) => tabKey(event, item, libraryTabs, setTab)} onClick={() => setTab(item)}>
              <WorkspaceItemIcon kind={item === "documents" ? "document" : item === "templates" ? "canvas" : "folder"} size={21} />
              <span>{item === "documents" ? "文档" : item === "templates" ? "模板" : "来源"}</span>
              {item !== "sources" && <small>{item === "documents" ? docs.length + officeDocs.length : templates.length}</small>}
              {item === "templates" && templateWarnings.length > 0 && <AlertCircle size={13} className="library-tab-warning" aria-label="模板加载存在问题" />}
            </button>
          ))}
        </div>
        <div className="library-rail-tools">
          {onSettings && <LibraryCommand icon={Settings2} label={settingsLabel} onClick={onSettings} />}
          {onReviewFormats && <LibraryCommand icon={ClipboardCheck} label={reviewLabel} onClick={onReviewFormats} />}
        </div>
      </aside>
      <div className="library-content">
      {officeRecovery}
      {notice}
      <header className="library-surface-header">
        <div>
          <h1>{tab === "documents" ? "文档" : tab === "templates" ? "模板" : "来源"}</h1>
          {tab === "documents" && <span className="library-surface-count">{docs.length + officeDocs.length} 份文档</span>}
        </div>
        {onReturn && <LibraryCommand
          icon={ArrowLeft}
          label="返回当前文档"
          onClick={onReturn}
        />}
      </header>
      <fieldset className="library-create-strip" aria-label="新建文档" disabled={loading}>
        <button type="button" aria-label="新建分页文档" onClick={() => onNew()}><WorkspaceItemIcon kind="document" size={32} /><span>新建分页文档</span><Plus size={16} /></button>
        <button type="button" aria-label="新建无限画布" onClick={() => onNew("official.infinite-canvas")}><WorkspaceItemIcon kind="canvas" size={32} /><span>新建无限画布</span><Plus size={16} /></button>
        {onNewOffice && <>
          <button type="button" aria-label="新建工作簿" onClick={() => onNewOffice("workbook")}><WorkspaceItemIcon kind="workbook" size={32} /><span>新建工作簿</span><Plus size={16} /></button>
          <button type="button" aria-label="新建演示文稿" onClick={() => onNewOffice("deck")}><WorkspaceItemIcon kind="presentation" size={32} /><span>新建演示</span><Plus size={16} /></button>
        </>}
      </fieldset>
      {tab !== "documents" && fileCommands}
      <div
        className="library-surface-panel"
        role="tabpanel"
        id={`${id}-panel`}
        aria-labelledby={`${id}-tab-${tab}`}
      >
        {loading ? <p role="status">正在打开本机文档库…</p> : tab === "documents" ? (
          <>
            <div className="library-surface-filter">
              <label className="library-surface-search">
                <Search size={16} />
                <input
                  type="search"
                  aria-label="搜索文档"
                  title="搜索文档"
                  placeholder="搜索文档"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                {query && (
                  <button
                    type="button"
                    title="清空文档搜索"
                    aria-label="清空文档搜索"
                    onClick={() => setQuery("")}
                  >
                    <X size={14} />
                  </button>
                )}
              </label>
              <label className="library-surface-sort">
                <span>排序</span>
                <select
                  aria-label="文档排序"
                  title="文档排序"
                  value={sort}
                  onChange={(event) => setSort(event.target.value)}
                >
                  <option value="updated-desc">最近更新</option>
                  <option value="updated-asc">最早更新</option>
                  <option value="title">名称</option>
                </select>
              </label>
              {fileCommands}
            </div>
            {filteredDocs.length ? (
              <div className="library-documents">
                <div className="library-document-columns" aria-hidden="true">
                  <span>名称</span>
                  <span>页面 / 类型</span>
                  <span>活页本</span>
                  <span>更新时间</span>
                  <span />
                </div>
                <ul>
                  {filteredDocs.map((doc) => {
                    const native = "page" in doc ? doc : null;
                    return (
                    <li key={doc.id}>
                      <button
                        type="button"
                        className={`library-document-row ${doc.id === activeId ? "is-current" : ""}`}
                        title={`打开 ${doc.title}`}
                        onClick={() => onOpenDoc(doc.id)}
                      >
                        <span className="library-document-title">
                          <WorkspaceItemIcon kind={doc.kind === "workbook" ? "workbook" : doc.kind === "deck" ? "presentation" : doc.kind === "canvas" ? "canvas" : "document"} size={25} />
                          <span>
                            <strong>{doc.title}</strong>
                            <small>
                              {doc.id === activeId
                                ? "当前原生文档"
                                : `原生文档 · 修订 ${doc.revision}`}
                            </small>
                          </span>
                        </span>
                        <span className="library-document-page">
                          {native ? native.kind === "canvas" ? "无限画布" : native.page.paper : doc.kind === "workbook" ? "工作簿" : "演示文稿"}
                          <small>
                            {native?.kind === "canvas"
                              ? "独立画布模板"
                              : native ? native.page.landscape
                                ? "横向"
                                : "纵向" : ".ycoffice"}
                          </small>
                        </span>
                        <span className="library-document-leaves">
                          {native ? native.leaves.length : "不适用"}
                          {native && <span className="library-mobile-unit"> 本活页本</span>}
                        </span>
                        <time
                          className="library-document-date"
                          dateTime={doc.updatedAt}
                        >
                          {formatDate(doc.updatedAt)}
                        </time>
                        <ChevronRight size={16} />
                      </button>
                    </li>
                  ); })}
                </ul>
              </div>
            ) : (
              <div className="library-surface-empty">
                <FileText size={32} strokeWidth={1.4} />
                <h2>{query ? "没有匹配的文档" : "暂无文档"}</h2>
                {query ? (
                  <LibraryCommand
                    icon={X}
                    label="清空搜索"
                    onClick={() => setQuery("")}
                  />
                ) : (
                  <LibraryCommand
                    icon={FilePlus2}
                    label="新建空白文档"
                    primary
                    onClick={() => onNew()}
                  />
                )}
              </div>
            )}
          </>
        ) : tab === "templates" ? (
          <>
            <div className="library-surface-filter">
              <label className="library-surface-search">
                <Search size={16} />
                <input
                  type="search"
                  aria-label="搜索内容模板"
                  title="搜索内容模板"
                  placeholder="搜索内容模板"
                  value={templateQuery}
                  onChange={(event) => setTemplateQuery(event.target.value)}
                />
                {templateQuery && (
                  <button
                    type="button"
                    title="清空模板搜索"
                    aria-label="清空模板搜索"
                    onClick={() => setTemplateQuery("")}
                  >
                    <X size={14} />
                  </button>
                )}
              </label>
              <LibraryCommand
                icon={LayoutTemplate}
                label="设置重复模板页组"
                disabled={!canSaveTemplate || !onSaveTemplate}
                onClick={onSaveTemplate}
              />
            </div>
            {templateWarnings.length > 0 && (
              <details className="library-template-warnings">
                <summary>
                  <AlertCircle size={15} />
                  <span>模板加载异常</span>
                  <small>{templateWarnings.length} 项</small>
                  <ChevronRight size={14} className="library-warning-chevron" />
                </summary>
                <ul>
                  {warningItems.map((warning) => (
                    <li key={warning.key}>{warning.message}</li>
                  ))}
                </ul>
                <LibraryCommand
                  icon={RefreshCw}
                  label="重新读取模板"
                  disabled={templatesLoading}
                  onClick={onRetryTemplates}
                />
              </details>
            )}
            {templatesLoading && <p role="status">正在读取内容模板…</p>}
            {filteredTemplates.length ? (
              <div className="library-template-grid">
                {filteredTemplates.map((template) => (
                  <article className="library-template" key={template.id}>
                    <TemplatePreview template={template} />
                    <div className="library-template-copy">
                      <h2 title={template.name}>{template.name}</h2>
                      <div className="library-template-meta">
                        <span>
                          {template.unit
                            ? `${template.unit.pages.length} 页/组 · `
                            : "旧内容模板 · "}
                          {template.page.paper} ·{" "}
                          {template.page.landscape ? "横向" : "纵向"}
                        </span>
                        <time dateTime={template.createdAt}>
                          {formatDate(template.createdAt)}
                        </time>
                      </div>
                    </div>
                    <footer className="library-template-actions">
                      <LibraryCommand
                        icon={FilePlus2}
                        label="使用模板"
                        onClick={() => onNew(template.id)}
                      />
                      {onDeleteTemplate && <button
                        type="button"
                        className="library-template-delete"
                        title={`删除模板 ${template.name}`}
                        aria-label={`删除模板 ${template.name}`}
                        onClick={() => onDeleteTemplate(template.id)}
                      >
                        <Trash2 size={16} />
                      </button>}
                    </footer>
                  </article>
                ))}
              </div>
            ) : (
              !templatesLoading && (
                <div className="library-surface-empty">
                  <LayoutTemplate size={32} strokeWidth={1.4} />
                  <h2>
                    {templateQuery ? "没有匹配的内容模板" : "暂无内容模板"}
                  </h2>
                  {templateQuery ? (
                    <LibraryCommand
                      icon={X}
                      label="清空搜索"
                      onClick={() => setTemplateQuery("")}
                    />
                  ) : (
                    <LibraryCommand
                      icon={LayoutTemplate}
                      label="设置重复模板页组"
                      onClick={onSaveTemplate}
                      disabled={!canSaveTemplate || !onSaveTemplate}
                    />
                  )}
                </div>
              )
            )}
          </>
        ) : (
          <section
            className="notebook-library-sources"
            aria-label="原文件与工件"
          >
            <h2>原文件最近会话</h2>
            <p>
              当前未启用独立的最近文件记录。
            </p>
            <h2>提取文本与字段</h2>
            <p>
              此原生文档没有绑定提取工件。提取文本、字段来源和原文件会话不会互相冒充；源内容不可用时不回退成空白可写文档。
            </p>
          </section>
        )}
      </div>
      {currentControls}
      </div>
    </section>
  );
}
