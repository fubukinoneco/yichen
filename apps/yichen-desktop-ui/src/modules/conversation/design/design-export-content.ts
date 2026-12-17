import type { MarkedToken, Token, Tokens } from "marked";
import type { ReactNode } from "react";
import type { DesignTextTone } from "../../../ai/conversation-design-color.js";
import { deliverySpec, isDesignTextColorToken, lexConversationMarkdown, mediaNarrativeRuns, type MediaNarrativeRun }
  from "../../../ai/conversation-markdown.js";
import { parseExpression } from "../../../ai/expression/document.js";
import { copyError } from "./design-export-errors.js";

export type CopyInline = Readonly<{
  text: string;
  bold?: boolean;
  italic?: boolean;
  strike?: boolean;
  code?: boolean;
  tone?: DesignTextTone;
  math?: Readonly<{ tex: string; display: boolean }>;
}>;
type Align = "left" | "center" | "right" | null;
export type CopyTable = Readonly<{
  kind: "table";
  header: readonly (readonly CopyInline[])[];
  rows: readonly (readonly (readonly CopyInline[])[])[];
  align: readonly Align[];
}>;
export type CopyChart = Readonly<{
  type: "bar" | "line" | "pie" | "scatter";
  xLabel: string;
  yLabel: string;
  rows: readonly Readonly<{ name: string; x: number; y: number }>[];
  colors: readonly string[];
}>;
export type CopyPicture = Readonly<{ data: string; width: number; height: number }>;
export type CopyMedia = Readonly<{
  kind: "media"; ref: string; side?: "left" | "right"; narrative?: readonly MediaNarrativeRun[]; caption?: string;
}>;
export type CopyDiagramKind = "function" | "drawing" | "tree" | "flow" | "network";
type CopyView = Readonly<{
  summary: string;
  data: CopyTable | null;
  chart: CopyChart | null;
  plot: (() => ReactNode) | null;
  showDataWithPlot: boolean;
  picture?: () => Promise<CopyPicture | null>;
}>;
export type CopyBlock = CopyTable | CopyMedia | Readonly<
  | { kind: "text"; heading: number; runs: readonly CopyInline[] }
  | { kind: "code"; text: string; language: string }
  | { kind: "list"; ordered: boolean; start: number; items: readonly (readonly CopyBlock[])[] }
  | { kind: "quote"; blocks: readonly CopyBlock[] }
  | { kind: "rule" }
  | { kind: "expression"; title: string; views: readonly CopyView[] }
>;

const textRun = (text: string): CopyInline => ({ text });
export const inlineText = (runs: readonly CopyInline[]) => runs.map(run => run.text).join("");

function inline(tokens: readonly Token[], style: Omit<CopyInline, "text"> = {}): CopyInline[] {
  return tokens.flatMap((value): CopyInline[] => {
    if (isDesignTextColorToken(value)) return [{ ...style, text: value.text, tone: value.tone }];
    if (value.type === "ycMath" && typeof value.text === "string" && typeof value.display === "boolean") {
      return [{ ...style, text: value.raw, math: { tex: value.text, display: value.display } }];
    }
    const token = value as MarkedToken;
    switch (token.type) {
      case "text": return token.tokens ? inline(token.tokens, style) : [{ ...style, text: token.text }];
      case "escape": return [{ ...style, text: token.text }];
      case "checkbox": return [{ ...style, text: token.checked ? "☑ " : "☐ " }];
      case "br": return [{ ...style, text: "\n" }];
      case "strong": return inline(token.tokens, { ...style, bold: true });
      case "em": return inline(token.tokens, { ...style, italic: true });
      case "del": return inline(token.tokens, { ...style, strike: true });
      case "codespan": return [{ ...style, text: token.text, code: true }];
      case "link": {
        const label = inline(token.tokens, style);
        // Keep the reference visible but do not link out of the offline copy.
        return inlineText(label) === token.href ? label : [...label, { ...style, text: ` (${token.href})` }];
      }
      default: return [{ ...style, text: token.raw }];
    }
  });
}

function plainTable(header: readonly string[], rows: readonly (readonly string[])[]): CopyTable {
  const cell = (value: string) => [textRun(value)];
  return { kind: "table", header: header.map(cell), rows: rows.map(row => row.map(cell)), align: [] };
}

type Entry = Readonly<Record<string, unknown>>;
type EntryCell = string | number | boolean | null;
const cellText = (value: EntryCell) => value === null ? "空值" : typeof value === "boolean" ? value ? "是" : "否" : String(value);

const valuePairs = (entry: Entry) => Array.isArray(entry.values)
  ? entry.values as readonly (readonly [string, number])[]
  : Object.entries(entry.values as Record<string, number>);
const chartPalette = new Map(Object.entries({
  teal: "#268377", red: "#BD6658", blue: "#507EB5", violet: "#8069AB", amber: "#A77534", green: "#587F52",
  rose: "#AE6382", slate: "#647783", indigo: "#5D65A0", gold: "#8B782B", jade: "#3C8568", plum: "#955C91",
}));
const namedColors = new Map(Object.entries({
  青: "teal", 青绿: "teal", 红: "red", 蓝: "blue", 紫: "violet", 橙: "amber", 绿: "green",
  粉: "rose", 灰: "slate", 靛: "indigo", 黄: "gold", 翠: "jade", 紫红: "plum",
}));

function expressionChart(entry: Entry): CopyChart | null {
  const type = entry.type;
  if (type !== "bar" && type !== "line" && type !== "pie" && type !== "scatter") return null;
  const rows = type === "scatter"
    ? (entry.points as readonly (readonly [number, number, string?])[])
      .map(([x, y, label], index) => ({ name: label ?? `点 ${index + 1}`, x, y }))
    : valuePairs(entry).map(([name, y], x) => ({ name, x, y }));
  const xLabel = typeof entry.xLabel === "string" ? entry.xLabel : type === "scatter" ? "x" : "名称";
  const yLabel = (typeof entry.yLabel === "string" ? entry.yLabel : type === "scatter" ? "y" : "数值")
    + (typeof entry.unit === "string" ? ` (${entry.unit})` : "");
  if (type === "line" || type === "scatter") {
    const color = typeof entry.color === "string" ? chartPalette.get(entry.color) : undefined;
    return { type, xLabel, yLabel, rows, colors: [color ?? chartPalette.get("teal")!] };
  }
  // Preserve explicitly named semantic colors. Other categories use a stable palette independent of data order.
  const overrides = typeof entry.colors === "object" && entry.colors !== null ? entry.colors as Entry : {};
  const names = [...new Set(rows.map(row => row.name))].sort();
  const colors = new Map<string, string>();
  for (const name of names) {
    const short = name.trim().toLowerCase().replace(/[组队类]$/u, "").replace(/色$/u, "");
    const color = (Object.hasOwn(overrides, name) && typeof overrides[name] === "string" ? chartPalette.get(overrides[name]) : undefined)
      ?? chartPalette.get(namedColors.get(short) ?? short);
    if (color) colors.set(name, color);
  }
  const reserved = new Set(colors.values());
  const palette = [...chartPalette.values()];
  const available = [...palette.filter(color => !reserved.has(color)), ...palette.filter(color => reserved.has(color))];
  let index = 0;
  for (const name of names) if (!colors.has(name)) colors.set(name, available[index++ % available.length]!);
  return { type, xLabel, yLabel, rows, colors: rows.map(row => colors.get(row.name)!) };
}

// The shared catalog has already accepted this entry. This projection only changes
// presentation, retaining all rows rather than the chart's abbreviated copy summary.
function expressionTable(entry: Entry, chart: CopyChart | null): CopyTable | null {
  if (chart) {
    return chart.type === "scatter"
      ? plainTable(["点", chart.xLabel, chart.yLabel], chart.rows.map(row => [row.name, String(row.x), String(row.y)]))
      : plainTable([chart.xLabel, chart.yLabel], chart.rows.map(row => [row.name, String(row.y)]));
  }
  switch (entry.type) {
    case "table": {
      if (entry.values === undefined) {
        return plainTable(entry.columns as readonly string[], (entry.rows as readonly (readonly EntryCell[])[]).map(row => row.map(cellText)));
      }
      const name = typeof entry.xLabel === "string" ? entry.xLabel : "名称";
      const valueLabel = (typeof entry.yLabel === "string" ? entry.yLabel : "数值")
        + (typeof entry.unit === "string" ? ` (${entry.unit})` : "");
      return plainTable([name, valueLabel], valuePairs(entry).map(([category, value]) => [category, String(value)]));
    }
    case "timeline":
      return plainTable(["时间", "事件", "说明"], (entry.items as readonly (readonly [string, string, string?])[])
        .map(([when, what, details]) => [when, what, details ?? ""]));
    case "columns": return plainTable(["项目", "内容"], entry.columns as readonly (readonly [string, string])[]);
    default: return null;
  }
}

type TreeSource = Readonly<{ label: string; detail?: string; children?: readonly TreeSource[] }>;
const drawingParts = {
  circle: ["圆", ["cx", "cy", "r"]], ellipse: ["椭圆", ["cx", "cy", "rx", "ry"]],
  rect: ["矩形", ["x", "y", "width", "height", "rx"]], line: ["线段", ["x1", "y1", "x2", "y2"]],
  polyline: ["折线", ["points"]], polygon: ["多边形", ["points"]], path: ["路径", ["commands"]],
  text: ["文本", ["x", "y", "size", "anchor", "text"]],
} as const;

// These rows project already accepted catalog data, including relationships that a
// flattened bitmap cannot disambiguate. They are also the no-canvas export.
function expressionDiagram(entry: Entry, summary: string): { type: CopyDiagramKind; table: CopyTable } | null {
  const type = entry.type;
  switch (type) {
    case "function": {
      const domain = entry.domain as readonly [number, number] | undefined;
      const range = entry.range as readonly [number, number] | undefined;
      return { type, table: plainTable(["函数参数", "内容"], [
        ["表达式", summary.split("，", 1)[0]!.replace(/^函数图：/u, "")],
        ["横轴绘制区间 x", domain ? `[${domain.join(", ")}]` : "[-5, 5]（默认）"],
        ["纵轴显示范围 y", range ? `[${range.join(", ")}]` : "根据有限样本自动缩放（未指定）"],
      ]) };
    }
    case "tree": {
      const rows: string[][] = [];
      function visit(nodes: readonly TreeSource[], parent: string) {
        nodes.forEach(({ label, detail, children }, index) => {
          const id = parent ? `${parent}.${index + 1}` : String(index + 1);
          rows.push([id, parent, label, detail ?? ""]);
          if (children) visit(children, id);
        });
      }
      visit(entry.nodes as readonly TreeSource[], "");
      return { type, table: plainTable(["编号", "父节点编号", "节点", "说明"], rows) };
    }
    case "flow":
    case "network": {
      const nodes = entry.nodes as readonly (readonly [string, string])[];
      const edges = entry.edges as readonly (readonly [string, string, string?])[];
      const names = new Map(nodes);
      const join = type === "flow" ? " → " : " ↔ ";
      return { type, table: plainTable(["类型", "标识 / 端点", "节点名称", "关系说明"], [
        ...nodes.map(([id, label]) => ["节点", id, label, ""]),
        ...edges.map(([from, to, label]) => [type === "flow" ? "有向关系" : "无向关系", from + join + to,
          names.get(from)! + join + names.get(to)!, label ?? ""]),
      ]) };
    }
    case "drawing": {
      const size = (entry.size ?? [400, 240]) as readonly [number, number];
      const parts = entry.elements as readonly (Entry & { type: keyof typeof drawingParts; motion?: Entry })[];
      const motion = parts.some(part => part.motion);
      const scalar = (value: unknown) => Array.isArray(value) ? JSON.stringify(value) : String(value);
      const fields = (source: Entry, keys: readonly string[]) => keys.flatMap(key => source[key] === undefined ? [] : [`${key}=${scalar(source[key])}`]);
      return { type, table: plainTable(["图元", "坐标、尺寸与内容", "颜色与样式"], [
        ["画布", `${size.join(" × ")}${motion ? `；动画 ${entry.duration ?? 2000} ms（图片仅保留起始帧）` : ""}`,
          typeof entry.description === "string" ? entry.description : ""],
        ...parts.flatMap((part, index) => {
          const [label, keys] = drawingParts[part.type];
          const open = part.type === "line" || part.type === "polyline" || part.type === "path";
          const fill = part.fill ?? (open ? "none" : part.type === "text" ? "ink" : "accent");
          const stroke = part.stroke ?? (open ? "ink" : "none");
          const geometry = part.type === "text" ? { size: 16, anchor: "start", ...part } : part;
          const rows = [[`${index + 1} ${label}`, fields(geometry, keys).join("；"),
            `填充=${fill}；描边=${stroke}；线宽=${part.strokeWidth ?? 2}；不透明度=${part.opacity ?? 1}`]];
          if (part.motion) rows.push([`${index + 1} 运动`, fields(part.motion, ["translate", "rotate", "origin", "start", "end"]).join("；"),
            part.motion.opacity === undefined ? "" : `目标不透明度=${part.motion.opacity}`]);
          return rows;
        }),
      ]) };
    }
    default: return null;
  }
}

// Only known data-only views are rendered into the offline document. In
// particular, app and HTML keep the validated preview, never an executable body.
const staticViewTypes = new Set(["bar", "line", "pie", "scatter", "function", "drawing", "timeline", "tree", "flow", "network", "columns"]);
const unavailableView = (summary: string): CopyBlock => ({
  kind: "expression", title: "", views: [{ summary, data: null, chart: null, plot: null, showDataWithPlot: false }],
});

function expression(source: string, complete: boolean): CopyBlock {
  let input: Entry | undefined;
  try { input = JSON.parse(source) as Entry; } catch { /* Malformed expressions keep the static fallback. */ }
  if (input?.type === "media") {
    const media = deliverySpec(source);
    if (!complete || !media?.ref.startsWith("att_")) throw copyError("invalidReference");
    const { text, ...placement } = media;
    return { kind: "media", ...placement, ...(text ? { narrative: mediaNarrativeRuns(text, true) } : {}) };
  }
  if (!complete) return unavailableView("此表达块没有可导出的完整预览，原始内容仍保留在设计文件及 Markdown 源文中。");
  const accepted = parseExpression(source);
  if (accepted === null || !input) {
    // Do not expose unrecognized expression JSON in the rendered exports.
    return unavailableView("此表达块未包含在呈现副本中，原始内容仍保留在设计文件及 Markdown 源文中。");
  }
  const entries: readonly Entry[] = input.type === "group"
    ? (input.views as readonly Entry[]).map(entry => ({ ...entry, values: input.values })) : [input];
  return {
    kind: "expression", title: accepted.title,
    views: accepted.views.map((view, index): CopyView => {
      const entry = entries[index]!;
      const type = String(entry.type);
      const chart = expressionChart(entry);
      const diagram = expressionDiagram(entry, view.summary);
      const plot = staticViewTypes.has(type) ? () => view.render({ allowRun: false }) : null;
      const explanation = type === "quiz" && typeof entry.answer === "number"
        ? [`答案：${(entry.options as readonly string[])[entry.answer]}`, String(entry.explanation ?? "")].filter(Boolean) : [];
      return {
        summary: [view.summary, ...explanation].join("\n"),
        data: diagram?.table ?? expressionTable(entry, chart),
        chart,
        plot,
        showDataWithPlot: chart !== null,
        ...(diagram && plot ? { picture: () => import("./design-export-diagram.js")
          .then(({ rasterizeCopyDiagram }) => rasterizeCopyDiagram(diagram.type, plot)).catch(() => null) } : {}),
      };
    }),
  };
}

function convert(tokens: readonly Token[], allowExpression: boolean, count = { expressions: 0 }): CopyBlock[] {
  const blocks: CopyBlock[] = [];
  let pending: CopyInline[] = [];
  const flush = () => {
    if (pending.length) blocks.push({ kind: "text", heading: 0, runs: pending });
    pending = [];
  };
  for (const value of tokens) {
    const token = value as MarkedToken;
    // Tight list bodies can be split into text and task checkbox tokens.
    if (token.type === "text" || token.type === "checkbox") {
      if (token.type === "text" && pending.length && !pending.at(-1)!.text.endsWith(" ")) pending.push(textRun("\n"));
      pending.push(...inline([token]));
      continue;
    }
    flush();
    switch (token.type) {
      case "space":
      case "def": break;
      case "paragraph": blocks.push({ kind: "text", heading: 0, runs: inline(token.tokens) }); break;
      case "heading": blocks.push({ kind: "text", heading: token.depth, runs: inline(token.tokens) }); break;
      case "blockquote": blocks.push({ kind: "quote", blocks: convert(token.tokens, false, count) }); break;
      case "list": blocks.push({ kind: "list", ordered: token.ordered, start: token.start === "" ? 1 : token.start,
        items: token.items.map(item => convert(item.tokens, false, count)) }); break;
      case "table": {
        const row = (cells: readonly Tokens.TableCell[]) => cells.map(cell => inline(cell.tokens));
        blocks.push({ kind: "table", header: row(token.header), rows: token.rows.map(row), align: token.align });
        break;
      }
      case "hr": blocks.push({ kind: "rule" }); break;
      case "code": {
        if (allowExpression && token.lang === "yc1" && /^```yc1[ \t]*\n/u.test(token.raw)) {
          blocks.push(expression(token.text, ++count.expressions <= 16 && /\n```[ \t]*\n*$/u.test(token.raw)));
        } else {
          blocks.push({ kind: "code", text: token.text, language: token.lang?.trim().split(/\s+/u, 1)[0] ?? "" });
        }
        break;
      }
      default: blocks.push({ kind: "text", heading: 0, runs: inline([token]) }); break;
    }
  }
  flush();
  return blocks;
}

export function readDesignCopyBody(source: string): readonly CopyBlock[] {
  return convert(lexConversationMarkdown(source.replace(/\r\n?/gu, "\n"), undefined, { math: true, designTextColors: true }), true);
}
