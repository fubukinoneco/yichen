import { clone, uid, type ElementData } from "./contracts.js";

export type SemanticNodeKind =
  | "text"
  | "slot"
  | "arrow"
  | "line"
  | "brace"
  | "bracket"
  | "rect"
  | "ellipse"
  | "image"
  | "source";
export type SemanticAssist =
  | "free"
  | "stack"
  | "branch"
  | "tree"
  | "timeline"
  | "compare";
export interface SemanticNode {
  id: string;
  kind: SemanticNodeKind;
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  z: number;
  text?: string;
  definition?: string;
  sourceIndices?: number[];
  imageUrl?: string;
  groupId?: string;
  assistRole?: string;
  direction?: "right" | "down" | "left" | "up";
  side?: "left" | "right";
  style?: {
    color?: string;
    fill?: string;
    stroke?: string;
    strokeWidth?: number;
    fontSize?: number;
    bold?: boolean;
    italic?: boolean;
    align?: "left" | "center" | "right";
  };
}
export type SemanticRulePart =
  | { kind: "text"; value: string }
  | { kind: "ref"; nodeId: string };
export interface SemanticConstruction {
  version: 1;
  width: number;
  height: number;
  assist?: SemanticAssist;
  nodes: SemanticNode[];
  rule: { version: 1; parts: SemanticRulePart[] };
}
export interface SemanticDiagnostic {
  code: "invalid" | "missing-reference" | "source" | "cycle" | "unsupported";
  message: string;
  nodeId?: string;
}
export interface SemanticCompilation {
  output: string;
  diagnostics: SemanticDiagnostic[];
}
export type ObjectFieldPathPart =
  | string
  | number
  | { nodeId: string }
  | { slotId: string };
export interface SemanticEditableRegion {
  path: ObjectFieldPathPart[];
  label: string;
  text: string;
  x: number;
  y: number;
  width: number;
  height: number;
  z: number;
}

const kinds = new Set<SemanticNodeKind>([
  "text",
  "slot",
  "arrow",
  "line",
  "brace",
  "bracket",
  "rect",
  "ellipse",
  "image",
  "source",
]);
const isRecord = (value: unknown): value is Record<string, unknown> =>
  Boolean(value) && typeof value === "object" && !Array.isArray(value);
const validId = (value: unknown): value is string =>
  typeof value === "string" && /^[A-Za-z][A-Za-z0-9_.:-]{0,119}$/.test(value);
const finite = (value: unknown, min: number, max: number): value is number =>
  typeof value === "number" &&
  Number.isFinite(value) &&
  value >= min &&
  value <= max;
const shortText = (value: unknown, max = 100_000): value is string =>
  typeof value === "string" && value.length <= max;
const paint = (value: unknown): boolean =>
  value === undefined ||
  value === "transparent" ||
  (typeof value === "string" && /^#[\da-f]{3}(?:[\da-f]{3})?$/i.test(value));
function fail(message: string): never {
  throw new Error(`语义构造无效：${message}`);
}

export function assertSemanticConstruction(
  value: unknown,
  children?: ElementData[],
): asserts value is SemanticConstruction {
  if (!isRecord(value) || value.version !== 1) fail("不支持的构造版本");
  if (!finite(value.width, 40, 4096) || !finite(value.height, 24, 8192))
    fail("外接框尺寸超出范围");
  if (
    value.assist !== undefined &&
    !["free", "stack", "branch", "tree", "timeline", "compare"].includes(
      String(value.assist),
    )
  )
    fail("辅助布局无效");
  if (!Array.isArray(value.nodes) || value.nodes.length > 200)
    fail("构件数量超出范围");
  const ids = new Set<string>();
  const owned = new Set<number>();
  for (const item of value.nodes) {
    if (!isRecord(item) || !validId(item.id) || ids.has(item.id))
      fail("构件标识缺失或重复");
    ids.add(item.id);
    if (!kinds.has(item.kind as SemanticNodeKind) || !shortText(item.name, 200))
      fail("构件类型或名称无效");
    if (
      !finite(item.x, 0, 4096) ||
      !finite(item.y, 0, 8192) ||
      !finite(item.width, 1, 4096) ||
      !finite(item.height, 1, 8192) ||
      !finite(item.z, -100_000, 100_000)
    )
      fail("构件坐标或尺寸无效");
    if (
      item.x + item.width > value.width + 0.01 ||
      item.y + item.height > value.height + 0.01
    )
      fail("构件越出外接框");
    if (
      (item.text !== undefined && !shortText(item.text)) ||
      (item.definition !== undefined && !shortText(item.definition))
    )
      fail("构件文字过长");
    if (item.groupId !== undefined && !validId(item.groupId))
      fail("局部组合标识无效");
    if (item.assistRole !== undefined && !shortText(item.assistRole, 300))
      fail("辅助构件标记无效");
    if (
      item.direction !== undefined &&
      !["right", "down", "left", "up"].includes(String(item.direction))
    )
      fail("箭头方向无效");
    if (
      item.side !== undefined &&
      !["left", "right"].includes(String(item.side))
    )
      fail("括号方向无效");
    if (
      item.imageUrl !== undefined &&
      (!shortText(item.imageUrl, 15_000_000) ||
        !/^data:image\/(?:png|jpe?g|webp);base64,[a-z\d+/=\s]+$/i.test(
          item.imageUrl,
        ))
    )
      fail("图片必须为内嵌 PNG、JPEG 或 WebP 图像");
    if (item.style !== undefined) {
      if (
        !isRecord(item.style) ||
        !paint(item.style.color) ||
        !paint(item.style.fill) ||
        !paint(item.style.stroke)
      )
        fail("构件颜色无效");
      if (
        (item.style.strokeWidth !== undefined &&
          !finite(item.style.strokeWidth, 0.25, 20)) ||
        (item.style.fontSize !== undefined &&
          !finite(item.style.fontSize, 8, 120))
      )
        fail("构件样式尺寸无效");
      if (
        (item.style.bold !== undefined &&
          typeof item.style.bold !== "boolean") ||
        (item.style.italic !== undefined &&
          typeof item.style.italic !== "boolean")
      )
        fail("构件字体样式无效");
      if (
        item.style.align !== undefined &&
        !["left", "center", "right"].includes(String(item.style.align))
      )
        fail("构件对齐无效");
    }
    if (item.kind === "source") {
      if (!Array.isArray(item.sourceIndices) || !item.sourceIndices.length)
        fail("源构件没有内容");
      for (const index of item.sourceIndices) {
        if (
          !Number.isInteger(index) ||
          index < 0 ||
          (children && index >= children.length) ||
          owned.has(index)
        )
          fail("原内容引用无效或被重复拥有");
        owned.add(index);
      }
    } else if (item.sourceIndices !== undefined)
      fail("只有源构件可以拥有原内容");
  }
  if (children && owned.size !== children.length)
    fail("存在未显示的原内容；请先恢复或显式删除对应构件");
  if (
    !isRecord(value.rule) ||
    value.rule.version !== 1 ||
    !Array.isArray(value.rule.parts) ||
    value.rule.parts.length > 2000
  )
    fail("输出规则无效");
  for (const part of value.rule.parts) {
    if (
      !isRecord(part) ||
      (part.kind === "text" && !shortText(part.value)) ||
      (part.kind === "ref" && !validId(part.nodeId)) ||
      (part.kind !== "text" && part.kind !== "ref")
    )
      fail("输出规则项无效");
  }
}

export function ruleFromText(text: string): SemanticConstruction["rule"] {
  const parts: SemanticRulePart[] = [];
  const pattern = /\{\{([A-Za-z][A-Za-z0-9_.:-]{0,119})\}\}/g;
  let cursor = 0;
  for (const match of text.matchAll(pattern)) {
    if (match.index! > cursor)
      parts.push({ kind: "text", value: text.slice(cursor, match.index) });
    parts.push({ kind: "ref", nodeId: match[1]! });
    cursor = match.index! + match[0].length;
  }
  if (cursor < text.length || !parts.length)
    parts.push({ kind: "text", value: text.slice(cursor) });
  return { version: 1, parts };
}

export function ruleToText(rule: SemanticConstruction["rule"]): string {
  return rule.parts
    .map((part) => (part.kind === "text" ? part.value : `{{${part.nodeId}}}`))
    .join("");
}

function plainText(
  elements: ElementData[],
  seen: Set<object>,
  diagnostics: SemanticDiagnostic[],
  depth: number,
): string {
  if (depth > 32) {
    diagnostics.push({ code: "cycle", message: "嵌套深度超过 32 层" });
    return "";
  }
  return elements
    .map((element) => {
      if (seen.has(element)) {
        diagnostics.push({ code: "cycle", message: "检测到循环嵌套" });
        return "";
      }
      seen.add(element);
      let output: string;
      const control = element.control as { value?: unknown } | undefined;
      const ext = element.extension as
        | {
            kind?: string;
            version?: number;
            output?: string;
            fallbackText?: string;
            definition?: string;
            symbol?: string;
            construction?: unknown;
            children?: ElementData[];
            slots?: { text: string }[];
          }
        | undefined;
      if (Array.isArray(control?.value))
        output = plainText(
          control.value as ElementData[],
          seen,
          diagnostics,
          depth + 1,
        );
      else if (control?.value === null) output = "";
      else if (ext?.kind === "yichen.semantic" && ext.version === 1) {
        if (
          ext.construction &&
          (ext.construction as { version?: unknown }).version === 1
        ) {
          const nested = compileInner(
            ext.construction,
            ext.children || [],
            seen,
            depth + 1,
          );
          output = nested.output;
          diagnostics.push(...nested.diagnostics);
        } else
          output = ext.construction
            ? (ext.fallbackText ?? ext.output ?? "")
            : ext.output || "";
      } else if (
        ext?.kind === "yichen.ink" &&
        ext.version === 1 &&
        Array.isArray(ext.slots)
      )
        output = ext.slots.map((slot) => slot.text).join("\n");
      else if (ext?.kind === "yichen.symbol" && ext.version === 1)
        output = ext.definition || ext.symbol || "";
      else if (Array.isArray(element.trList))
        output = (element.trList as { tdList: { value: ElementData[] }[] }[])
          .map((row) =>
            row.tdList
              .map((cell) =>
                plainText(cell.value, seen, diagnostics, depth + 1),
              )
              .join("\t"),
          )
          .join("\n");
      else if (Array.isArray(element.valueList))
        output = plainText(
          element.valueList as ElementData[],
          seen,
          diagnostics,
          depth + 1,
        );
      else if (element.type === "image")
        output = typeof element.hint === "string" ? element.hint : "";
      else if (element.type === "pageBreak") output = "\n";
      else output = element.value.replace(/\u200b/g, "");
      seen.delete(element);
      return output;
    })
    .join("");
}

function compileInner(
  value: unknown,
  children: ElementData[],
  seen: Set<object>,
  depth: number,
): SemanticCompilation {
  const diagnostics: SemanticDiagnostic[] = [];
  try {
    assertSemanticConstruction(value, children);
  } catch (error) {
    return {
      output: "",
      diagnostics: [
        {
          code: "invalid",
          message: error instanceof Error ? error.message : String(error),
        },
      ],
    };
  }
  const values = new Map<string, string>();
  for (const node of value.nodes) {
    let text = node.text || "";
    if (node.kind === "source")
      text = plainText(
        node.sourceIndices!.map((index) => children[index]!),
        seen,
        diagnostics,
        depth + 1,
      );
    else if (!["text", "slot"].includes(node.kind))
      text = node.definition || "";
    values.set(node.id, text);
  }
  const output = value.rule.parts
    .map((part) => {
      if (part.kind === "text") return part.value;
      if (!values.has(part.nodeId)) {
        diagnostics.push({
          code: "missing-reference",
          nodeId: part.nodeId,
          message: `输出规则引用的构件已不存在：${part.nodeId}`,
        });
        return "";
      }
      return values.get(part.nodeId)!;
    })
    .join("");
  return { output, diagnostics };
}

export function compileSemanticConstruction(
  construction: unknown,
  children: ElementData[] = [],
): SemanticCompilation {
  return compileInner(construction, children, new Set(), 0);
}

export function nodeOutput(
  node: SemanticNode,
  children: ElementData[],
): string {
  if (node.kind === "source")
    return plainText(
      node.sourceIndices!.map((index) => children[index]!),
      new Set(),
      [],
      0,
    );
  return ["text", "slot"].includes(node.kind)
    ? node.text || ""
    : node.definition || "";
}

export function createSemanticNode(
  kind: SemanticNodeKind,
  index = 0,
): SemanticNode {
  const names: Record<SemanticNodeKind, string> = {
    text: "文字",
    slot: "文字槽位",
    arrow: "箭头",
    line: "直线",
    brace: "大括号",
    bracket: "中括号",
    rect: "矩形",
    ellipse: "圆形",
    image: "图片槽位",
    source: "原内容",
  };
  const height =
    kind === "line"
      ? 16
      : kind === "arrow"
        ? 30
        : kind === "brace" || kind === "bracket"
          ? 120
          : kind === "image"
            ? 120
            : 60;
  const width =
    kind === "brace" || kind === "bracket" ? 28 : kind === "image" ? 180 : 160;
  return {
    id: uid("node"),
    kind,
    name: names[kind],
    x: 20 + (index % 3) * 24,
    y: 20 + (index % 4) * 24,
    width,
    height,
    z: index,
    ...(["text", "slot"].includes(kind)
      ? { text: kind === "slot" ? "" : "文字" }
      : { definition: "" }),
  };
}

function isTextRun(element: ElementData): boolean {
  const ext = element.extension as { kind?: string } | undefined;
  return (
    !ext &&
    !element.control &&
    !element.valueList &&
    !element.trList &&
    (!element.type ||
      ["text", "superscript", "subscript"].includes(element.type))
  );
}

export function constructionFromLegacy(
  data: {
    layout: string;
    labels: string[];
    output: string;
    children: ElementData[];
  },
  width = 480,
): SemanticConstruction {
  const nodes: SemanticNode[] = [];
  if (data.children.length) {
    for (let index = 0; index < data.children.length; index++) {
      const first = data.children[index]!;
      const indices = [index];
      if (isTextRun(first))
        while (
          index + 1 < data.children.length &&
          isTextRun(data.children[index + 1]!)
        )
          indices.push(++index);
      const node = createSemanticNode("source", nodes.length);
      node.name =
        (first.extension as { title?: string } | undefined)?.title ||
        (first.type === "image"
          ? "原始图片"
          : first.type === "table"
            ? "原始表格"
            : "原始文字");
      node.sourceIndices = indices;
      node.width =
        first.type === "image"
          ? Math.min(width - 32, Number(first.width) || 220)
          : Math.max(60, width - 64);
      node.height =
        first.type === "image"
          ? Math.max(
              24,
              (node.width * (Number(first.height) || 120)) /
                (Number(first.width) || 220),
            )
          : Math.max(
              52,
              Math.ceil(
                nodeOutput(node, data.children).length /
                  Math.max(4, (width - 64) / 16),
              ) *
                25 +
                14,
            );
      nodes.push(node);
    }
  } else
    for (const label of data.labels) {
      const node = createSemanticNode("text", nodes.length);
      node.text = label;
      node.width = Math.max(60, width - 64);
      node.height = Math.max(
        48,
        Math.ceil(label.length / Math.max(4, node.width / 16)) * 24 + 14,
      );
      nodes.push(node);
    }
  const construction: SemanticConstruction = {
    version: 1,
    width: Math.max(120, Math.min(4096, width)),
    height: 200,
    nodes,
    rule: { version: 1, parts: [{ kind: "text", value: data.output }] },
  };
  return applySemanticLayout(
    construction,
    data.layout === "chain"
      ? "timeline"
      : data.layout === "branch"
        ? "branch"
        : data.layout === "compare"
          ? "compare"
          : "stack",
    data.children,
  );
}

export function mechanicalRule(
  nodes: SemanticNode[],
): SemanticConstruction["rule"] {
  const parts: SemanticRulePart[] = [];
  nodes
    .filter(
      (node) =>
        node.kind === "source" ||
        ["text", "slot"].includes(node.kind) ||
        Boolean(node.definition),
    )
    .forEach((node, index) => {
      if (index) parts.push({ kind: "text", value: "\n" });
      parts.push({ kind: "ref", nodeId: node.id });
    });
  return { version: 1, parts };
}

function textHeight(text: string, width: number, size = 16): number {
  return wrappedLines(text, width, size).length * size * 1.5 + 12;
}

function growNodeText(
  node: SemanticNode,
  children?: ElementData[],
): SemanticNode {
  let text: string | undefined;
  let size = node.style?.fontSize || 16;
  const horizontalPadding =
    node.kind === "rect" || node.kind === "ellipse"
      ? 14
      : node.kind === "text" || node.kind === "slot"
        ? 8
        : 12;
  if (["text", "slot", "rect", "ellipse"].includes(node.kind))
    text = node.text || "";
  else if (node.kind === "source" && children) {
    const source = node.sourceIndices!.map((index) => children[index]!);
    if (
      !source.some(
        (element) => element.type === "image" || element.type === "table",
      )
    ) {
      text = nodeOutput(node, children);
      size = Math.max(
        size,
        ...source.map((element) => Math.min(120, Number(element.size) || 16)),
      );
    }
  }
  return text === undefined
    ? node
    : {
        ...node,
        height: Math.min(
          8192 - node.y - 12,
          Math.max(
            node.height,
            textHeight(text, node.width - horizontalPadding, size),
          ),
        ),
      };
}

export function fitConstruction(
  construction: SemanticConstruction,
  children?: ElementData[],
): SemanticConstruction {
  const nodes = construction.nodes.map((node) => growNodeText(node, children));
  return {
    ...construction,
    nodes,
    width: Math.min(
      4096,
      Math.max(
        construction.width,
        40,
        ...nodes.map((node) => node.x + node.width + 12),
      ),
    ),
    height: Math.min(
      8192,
      Math.max(24, ...nodes.map((node) => node.y + node.height + 12)),
    ),
  };
}

export function resizeSemanticSelection(
  source: SemanticConstruction,
  ids: string[],
  dx: number,
  dy: number,
  keepAspect = false,
): SemanticConstruction {
  const construction = clone(source),
    selected = construction.nodes.filter((node) => ids.includes(node.id));
  if (!selected.length) return construction;
  const left = Math.min(...selected.map((node) => node.x)),
    top = Math.min(...selected.map((node) => node.y));
  const width = Math.max(...selected.map((node) => node.x + node.width)) - left,
    height = Math.max(...selected.map((node) => node.y + node.height)) - top;
  const maxX = (4096 - left - 12) / width,
    maxY = (8192 - top - 12) / height;
  let sx = Math.min(maxX, Math.max(0.1, (width + dx) / width)),
    sy = Math.min(maxY, Math.max(0.1, (height + dy) / height));
  if (keepAspect) sx = sy = Math.min(maxX, maxY, Math.max(sx, sy));
  for (const node of selected) {
    node.x = left + (node.x - left) * sx;
    node.y = top + (node.y - top) * sy;
    node.width = Math.max(1, node.width * sx);
    node.height = Math.max(1, node.height * sy);
    if (["text", "slot", "rect", "ellipse"].includes(node.kind))
      node.style = {
        ...node.style,
        fontSize: Math.max(
          8,
          Math.min(120, (node.style?.fontSize || 16) * Math.min(sx, sy)),
        ),
      };
  }
  construction.assist = "free";
  return fitConstruction(construction);
}

export function applySemanticLayout(
  source: SemanticConstruction,
  layout: SemanticAssist,
  children?: ElementData[],
): SemanticConstruction {
  const construction = clone(source);
  construction.assist = layout;
  if (layout === "free") return construction;
  const priorAssist = construction.nodes.filter((node) =>
    node.id.startsWith("assist_"),
  );
  const assisted = (
    role: string,
    node: Omit<SemanticNode, "id">,
  ): SemanticNode => {
    const previous = priorAssist.find((item) => item.assistRole === role);
    const next: SemanticNode = {
      ...node,
      id: previous?.id || uid("assist"),
      assistRole: role,
    };
    if (previous) {
      next.name = previous.name;
      if (previous.definition !== undefined)
        next.definition = previous.definition;
      if (previous.text !== undefined) next.text = previous.text;
      if (previous.style !== undefined) next.style = previous.style;
      if (previous.groupId !== undefined) next.groupId = previous.groupId;
    }
    return next;
  };
  const original = construction.nodes.filter(
    (node) => !node.id.startsWith("assist_"),
  );
  construction.nodes = original;
  const content = original.filter(
    (node) => !["arrow", "line", "brace", "bracket"].includes(node.kind),
  );
  const width = construction.width;
  let cursor = 16;
  content.forEach((node, index) => {
    if (layout === "compare") {
      node.width = Math.max(40, (width - 56) / 2);
      node.x = 16 + (index % 2) * (width / 2);
      node.y = 16 + Math.floor(index / 2) * 110;
      node.height = Math.max(60, growNodeText(node, children).height);
    } else if (
      (layout === "branch" || layout === "tree") &&
      content.length > 1
    ) {
      if (!index) {
        node.x = 12;
        node.y = 24;
        node.width = Math.max(40, width * 0.28 - 12);
      } else {
        node.x = Math.round(width * 0.4);
        node.y = cursor;
        node.width = Math.max(40, width * 0.6 - 16);
        node.height = growNodeText(node, children).height;
        cursor += node.height + 18;
      }
    } else {
      node.x = layout === "timeline" ? 46 : 16;
      node.y = cursor;
      node.width = Math.max(40, width - node.x - 16);
      node.height = growNodeText(node, children).height;
      cursor += node.height + (layout === "timeline" ? 30 : 16);
    }
  });
  if ((layout === "branch" || layout === "tree") && content.length > 1) {
    const top = content[1]!.y,
      bottom = Math.max(
        ...content.slice(1).map((node) => node.y + node.height),
      );
    content[0]!.y = Math.max(16, (top + bottom - content[0]!.height) / 2);
    construction.nodes.unshift(
      assisted(`${layout}:root`, {
        kind: layout === "branch" ? "brace" : "line",
        name: layout === "branch" ? "分支大括号" : "树形连线",
        x: Math.round(width * 0.32),
        y: top,
        width: 24,
        height: bottom - top,
        z: -1,
        definition: "",
        direction: "down",
      }),
    );
    if (layout === "tree")
      for (const node of content.slice(1))
        construction.nodes.unshift(
          assisted(`tree:branch:${node.id}`, {
            kind: "line",
            name: "树形分支",
            x: Math.round(width * 0.32),
            y: node.y + node.height / 2,
            width: Math.round(width * 0.08),
            height: 1,
            z: -1,
            definition: "",
          }),
        );
  }
  if (layout === "timeline" && content.length > 1)
    for (let i = 0; i < content.length - 1; i++)
      construction.nodes.push(
        assisted(`timeline:${content[i]!.id}:${content[i + 1]!.id}`, {
          kind: "arrow",
          name: "时间连线",
          x: 18,
          y: content[i]!.y + content[i]!.height - 4,
          width: 16,
          height: 40,
          z: -1,
          direction: "down",
          definition: "",
        }),
      );
  if (layout === "compare")
    construction.nodes.unshift(
      assisted("compare:divider", {
        kind: "line",
        name: "对照分隔线",
        x: Math.round(width / 2),
        y: 12,
        width: 1,
        height:
          Math.max(60, ...content.map((node) => node.y + node.height)) - 4,
        z: -1,
        direction: "down",
        definition: "",
      }),
    );
  if (layout === "compare") {
    let rowY = 16;
    for (let index = 0; index < content.length; index += 2) {
      const row = content.slice(index, index + 2);
      for (const node of row) node.y = rowY;
      rowY += Math.max(...row.map((node) => node.height)) + 18;
    }
  }
  return fitConstruction(construction, children);
}

const xml = (text: string) =>
  text.replace(
    /[<>&"']/g,
    (char) =>
      ({
        "<": "&lt;",
        ">": "&gt;",
        "&": "&amp;",
        '"': "&quot;",
        "'": "&apos;",
      })[char]!,
  );
function wrappedLines(text: string, width: number, size: number): string[] {
  const lines: string[] = [];
  let line = "";
  let used = 0;
  // Height and SVG must use the same wrapping, including Latin/CJK mixtures.
  // Otherwise an apparently fitting field can silently lose its final SVG row.
  for (const character of Array.from(text)) {
    if (character === "\n") {
      lines.push(line);
      line = "";
      used = 0;
      continue;
    }
    const advance = character.charCodeAt(0) <= 0xff ? size * 0.56 : size;
    if (used + advance > Math.max(size, width)) {
      lines.push(line);
      line = "";
      used = 0;
    }
    line += character;
    used += advance;
  }
  lines.push(line);
  return lines;
}
function svgWords(
  text: string,
  x: number,
  y: number,
  width: number,
  height: number,
  style: SemanticNode["style"] = {},
): string {
  const size = style.fontSize || 16,
    line = size * 1.5;
  const lines = wrappedLines(text, width, size).slice(
    0,
    Math.max(1, Math.floor(height / line)),
  );
  const anchor =
    style.align === "center"
      ? "middle"
      : style.align === "right"
        ? "end"
        : "start";
  const at =
    style.align === "center"
      ? x + width / 2
      : style.align === "right"
        ? x + width
        : x;
  return `<text x="${at}" y="${y + size}" xml:space="preserve" fill="${xml(style.color || "#253b33")}" font-size="${size}" font-family="Microsoft YaHei, sans-serif" font-weight="${style.bold ? "700" : "400"}" font-style="${style.italic ? "italic" : "normal"}" text-anchor="${anchor}">${lines.map((value, index) => `<tspan x="${at}" dy="${index ? line : 0}">${xml(value)}</tspan>`).join("")}</text>`;
}
function flattenedSource(
  elements: ElementData[],
  inherited: Partial<ElementData> = {},
): ElementData[] {
  return elements.flatMap((element) => {
    const control = element.control as { value?: ElementData[] } | undefined;
    if (control?.value === null) return [];
    const style = {
      font: element.font ?? inherited.font,
      size: element.size ?? inherited.size,
      color: element.color ?? inherited.color,
      bold: element.bold ?? inherited.bold,
      italic: element.italic ?? inherited.italic,
      underline: element.underline ?? inherited.underline,
      strikeout: element.strikeout ?? inherited.strikeout,
    };
    if (Array.isArray(control?.value))
      return flattenedSource(control.value, style);
    if (Array.isArray(element.valueList))
      return flattenedSource(element.valueList as ElementData[], style);
    return [{ ...element, ...style }];
  });
}

interface RegionFrame {
  x: number;
  y: number;
  width: number;
  height: number;
}
function mapRegion(
  region: SemanticEditableRegion,
  frame: RegionFrame,
  logicalWidth: number,
  logicalHeight: number,
): SemanticEditableRegion {
  const sx = frame.width / logicalWidth,
    sy = frame.height / logicalHeight;
  return {
    ...region,
    x: frame.x + region.x * sx,
    y: frame.y + region.y * sy,
    width: region.width * sx,
    height: region.height * sy,
  };
}
function sourceRegions(
  elements: { element: ElementData; path: ObjectFieldPathPart[] }[],
  frame: RegionFrame,
  depth: number,
): SemanticEditableRegion[] {
  if (depth > 32) return [];
  const flat: { element: ElementData; path: ObjectFieldPathPart[] }[] = [];
  const unwrap = (
    element: ElementData,
    path: ObjectFieldPathPart[],
    inherited: Partial<ElementData> = {},
  ) => {
    const control = element.control as
      | { value?: ElementData[]; hide?: boolean }
      | undefined;
    if (element.hide || control?.hide || control?.value === null) return;
    const style = {
      size: element.size ?? inherited.size,
      font: element.font ?? inherited.font,
      bold: element.bold ?? inherited.bold,
      italic: element.italic ?? inherited.italic,
      color: element.color ?? inherited.color,
    };
    const extension = element.extension as
      | { kind?: string; version?: number }
      | undefined;
    if (
      extension &&
      !(
        extension.version === 1 &&
        ["yichen.semantic", "yichen.ink"].includes(extension.kind || "")
      )
    ) {
      flat.push({ element: { ...element, ...style }, path });
      return;
    }
    if (Array.isArray(control?.value)) {
      control.value.forEach((child, index) => {
        unwrap(child, [...path, "control", "value", index], style);
      });
      return;
    }
    if (Array.isArray(element.valueList)) {
      (element.valueList as ElementData[]).forEach((child, index) => {
        unwrap(child, [...path, "valueList", index], style);
      });
      return;
    }
    flat.push({ element: { ...element, ...style }, path });
  };
  for (const item of elements) unwrap(item.element, item.path);
  if (flat.length === 1) {
    const { element, path } = flat[0]!;
    const ext = element.extension as
      | {
          kind?: string;
          version?: number;
          construction?: SemanticConstruction;
          children?: ElementData[];
          slots?: {
            id: string;
            label: string;
            text: string;
            x: number;
            y: number;
            width: number;
            height: number;
          }[];
          width?: number;
          height?: number;
        }
      | undefined;
    if (
      ext?.kind === "yichen.semantic" &&
      ext.version === 1 &&
      ext.construction?.version === 1
    ) {
      const logicalWidth = ext.construction.width,
        logicalHeight = ext.construction.height;
      const scale = Math.min(
        frame.width / logicalWidth,
        frame.height / logicalHeight,
      );
      const inner = {
        x: frame.x + (frame.width - logicalWidth * scale) / 2,
        y: frame.y + (frame.height - logicalHeight * scale) / 2,
        width: logicalWidth * scale,
        height: logicalHeight * scale,
      };
      return semanticEditableRegions(
        ext.construction,
        ext.children || [],
        depth + 1,
      ).map((region) => ({
        ...mapRegion(region, inner, logicalWidth, logicalHeight),
        path: [...path, "extension", ...region.path],
      }));
    }
    if (
      ext?.kind === "yichen.ink" &&
      ext.version === 1 &&
      Array.isArray(ext.slots) &&
      ext.width &&
      ext.height
    ) {
      const scale = Math.min(
          frame.width / ext.width,
          frame.height / ext.height,
        ),
        left = frame.x + (frame.width - ext.width * scale) / 2,
        top = frame.y + (frame.height - ext.height * scale) / 2;
      return ext.slots.map((slot, index) => ({
        path: [...path, "extension", "slots", { slotId: slot.id }, "text"],
        label: slot.label,
        text: slot.text,
        x: left + slot.x * scale,
        y: top + slot.y * scale,
        width: slot.width * scale,
        height: slot.height * scale,
        z: index,
      }));
    }
    if (Array.isArray(element.trList)) {
      const rows = element.trList as { tdList: { value: ElementData[] }[] }[],
        rh = frame.height / Math.max(1, rows.length);
      return rows.flatMap((row, r) =>
        row.tdList.flatMap((cell, c) => {
          const cw = frame.width / Math.max(1, row.tdList.length);
          return sourceRegions(
            cell.value.map((child, index) => ({
              element: child,
              path: [...path, "trList", r, "tdList", c, "value", index],
            })),
            {
              x: frame.x + c * cw + 4,
              y: frame.y + r * rh + 3,
              width: Math.max(1, cw - 8),
              height: Math.max(1, rh - 6),
            },
            depth + 1,
          );
        }),
      );
    }
    if (element.type === "image" || ext) return [];
  }
  if (
    flat.some(
      (item) =>
        item.element.type === "image" || Array.isArray(item.element.trList),
    )
  ) {
    const weights = flat.map(({ element }) =>
      element.type === "image"
        ? Math.max(24, Number(element.height) || 80)
        : Array.isArray(element.trList)
          ? Math.max(36, element.trList.length * 36)
          : textHeight(element.value, frame.width, Number(element.size) || 16),
    );
    const total = weights.reduce((a, b) => a + b, 0) || 1;
    let top = frame.y;
    return flat.flatMap((item, index) => {
      const h = (frame.height * weights[index]!) / total;
      const regions = sourceRegions(
        [item],
        { x: frame.x, y: top, width: frame.width, height: h },
        depth + 1,
      );
      top += h;
      return regions;
    });
  }
  let x = 0,
    y = 0,
    rowHeight = 24;
  const fields: SemanticEditableRegion[] = [];
  for (const { element, path } of flat) {
    if (
      element.extension ||
      !["text", "superscript", "subscript", ""].includes(element.type || "")
    )
      continue;
    const size = Math.max(8, Math.min(120, Number(element.size) || 16));
    const startX = x,
      startY = y;
    let minX = x,
      maxX = x,
      maxY = y + size * 1.5;
    for (const character of Array.from(element.value.replace(/\u200b/g, ""))) {
      if (character === "\n") {
        x = 0;
        y += rowHeight;
        rowHeight = size * 1.5;
        minX = 0;
        maxY = Math.max(maxY, y + rowHeight);
        continue;
      }
      const advance = character.charCodeAt(0) <= 0xff ? size * 0.56 : size;
      if (x + advance > Math.max(size, frame.width)) {
        x = 0;
        y += rowHeight;
        rowHeight = size * 1.5;
        minX = 0;
      }
      rowHeight = Math.max(rowHeight, size * 1.5);
      x += advance;
      maxX = Math.max(maxX, x);
      maxY = Math.max(maxY, y + rowHeight);
    }
    const fieldWidth = Math.max(
      24,
      Math.min(
        frame.width - minX,
        Math.max(maxX - minX, Math.min(48, frame.width - startX)),
      ),
    );
    fields.push({
      path: [...path, "value"],
      label: `原文字 ${fields.length + 1}`,
      text: element.value.replace(/\u200b/g, ""),
      x: frame.x + minX,
      y: frame.y + startY,
      width: fieldWidth,
      height: Math.max(20, maxY - startY + 3),
      z: fields.length,
    });
  }
  return fields;
}

export function semanticEditableRegions(
  construction: SemanticConstruction,
  children: ElementData[] = [],
  depth = 0,
): SemanticEditableRegion[] {
  if (construction.version !== 1 || depth > 32) return [];
  return construction.nodes.flatMap((node) => {
    const base: ObjectFieldPathPart[] = [
      "construction",
      "nodes",
      { nodeId: node.id },
    ];
    if (
      ["text", "slot"].includes(node.kind) ||
      (["rect", "ellipse"].includes(node.kind) && node.text !== undefined) ||
      (node.kind === "image" && !node.imageUrl && node.text !== undefined)
    ) {
      const pad = node.kind === "rect" || node.kind === "ellipse" ? 7 : 4;
      return [
        {
          path: [...base, "text"],
          label: node.name,
          text: node.text || "",
          x: node.x + pad,
          y: node.y + 3,
          width: Math.max(1, node.width - pad * 2),
          height: Math.max(1, node.height - 6),
          z: node.z,
        },
      ];
    }
    if (node.kind !== "source") return [];
    return sourceRegions(
      node.sourceIndices!.map((index) => ({
        element: children[index]!,
        path: ["children", index],
      })),
      { x: node.x, y: node.y, width: node.width, height: node.height },
      depth + 1,
    ).map((region) => ({ ...region, z: node.z + region.z * 0.0001 }));
  });
}

function inputUnderlines(regions: SemanticEditableRegion[]): string {
  return regions
    .map(
      (field) =>
        `<line x1="${field.x}" y1="${field.y + field.height - 1}" x2="${field.x + field.width}" y2="${field.y + field.height - 1}" stroke="#6f8d7e" stroke-width="1"/>`,
    )
    .join("");
}
export function semanticNodeUnderlineSvg(
  node: SemanticNode,
  children: ElementData[] = [],
): string {
  return inputUnderlines(
    semanticEditableRegions(
      {
        version: 1,
        width: node.width,
        height: node.height,
        nodes: [{ ...node, x: 0, y: 0 }],
        rule: { version: 1, parts: [] },
      },
      children,
    ),
  );
}
function styledSourceSvg(elements: ElementData[], width: number): string {
  let x = 0,
    y = 0,
    rowHeight = 24,
    markup = "";
  for (const element of elements) {
    const size = Math.max(8, Math.min(120, Number(element.size) || 16));
    const color =
      typeof element.color === "string" && paint(element.color)
        ? element.color
        : "#253b33";
    const font =
      typeof element.font === "string"
        ? element.font
        : "Microsoft YaHei, sans-serif";
    const decoration = [
      element.underline ? "underline" : "",
      element.strikeout ? "line-through" : "",
    ]
      .filter(Boolean)
      .join(" ");
    let chunk = "",
      startX = x;
    const flush = () => {
      if (!chunk) return;
      markup += `<text x="${startX}" y="${y + size}" xml:space="preserve" fill="${xml(color)}" font-family="${xml(font)}" font-size="${size}" font-weight="${element.bold ? "700" : "400"}" font-style="${element.italic ? "italic" : "normal"}"${decoration ? ` text-decoration="${decoration}"` : ""}>${xml(chunk)}</text>`;
      chunk = "";
    };
    for (const char of Array.from(element.value.replace(/\u200b/g, ""))) {
      if (char === "\n") {
        flush();
        x = 0;
        y += rowHeight;
        rowHeight = size * 1.5;
        startX = 0;
        continue;
      }
      const advance = char.charCodeAt(0) <= 0xff ? size * 0.56 : size;
      if (x + advance > Math.max(size, width)) {
        flush();
        x = 0;
        y += rowHeight;
        rowHeight = size * 1.5;
        startX = 0;
      }
      if (!chunk) startX = x;
      rowHeight = Math.max(rowHeight, size * 1.5);
      chunk += char;
      x += advance;
    }
    flush();
  }
  return markup;
}
function sourceSvg(
  source: ElementData[],
  width: number,
  height: number,
): string {
  const elements = flattenedSource(source);
  if (elements.length === 1 && elements[0]!.type === "image")
    return `<image href="${xml(elements[0]!.value)}" x="0" y="0" width="${width}" height="${height}" preserveAspectRatio="xMidYMid meet"/>`;
  if (elements.length === 1 && Array.isArray(elements[0]!.trList)) {
    const rows = elements[0]!.trList as {
      tdList: { value: ElementData[] }[];
    }[];
    const rowHeight = height / Math.max(1, rows.length);
    return rows
      .map((row, y) =>
        row.tdList
          .map((cell, x) => {
            const cellWidth = width / Math.max(1, row.tdList.length);
            return (
              `<rect x="${x * cellWidth}" y="${y * rowHeight}" width="${cellWidth}" height="${rowHeight}" fill="transparent" stroke="#a8b8af" stroke-width="1"/>` +
              `<g transform="translate(${x * cellWidth + 4} ${y * rowHeight + 3})">${sourceSvg(cell.value, cellWidth - 8, rowHeight - 6)}</g>`
            );
          })
          .join(""),
      )
      .join("");
  }
  if (
    elements.every(
      (element) => element.type !== "image" && !Array.isArray(element.trList),
    )
  )
    return styledSourceSvg(elements, width);
  const weights = elements.map((element) =>
    element.type === "image"
      ? Math.max(24, Number(element.height) || 80)
      : Array.isArray(element.trList)
        ? Math.max(36, element.trList.length * 36)
        : textHeight(element.value, width, Number(element.size) || 16),
  );
  const total = weights.reduce((a, b) => a + b, 0) || 1;
  let top = 0;
  return elements
    .map((element, index) => {
      const partHeight = (height * weights[index]!) / total;
      const part = `<g transform="translate(0 ${top})">${sourceSvg([element], width, partHeight)}</g>`;
      top += partHeight;
      return part;
    })
    .join("");
}

export function semanticNodeSvg(
  node: SemanticNode,
  children: ElementData[] = [],
): string {
  const { width: w, height: h } = node;
  const stroke = node.style?.stroke || "#467969",
    sw = node.style?.strokeWidth || 1.5,
    fill = node.style?.fill || "transparent";
  const fields = () => semanticNodeUnderlineSvg(node, children);
  if (node.kind === "source")
    return (
      sourceSvg(
        node.sourceIndices!.map((index) => children[index]!),
        w,
        h,
      ) + fields()
    );
  if (node.kind === "text" || node.kind === "slot")
    return svgWords(node.text || "", 4, 3, w - 8, h - 6, node.style) + fields();
  if (node.kind === "image")
    return node.imageUrl
      ? `<image href="${xml(node.imageUrl)}" x="0" y="0" width="${w}" height="${h}" preserveAspectRatio="xMidYMid meet"/>`
      : `<rect x="1" y="1" width="${w - 2}" height="${h - 2}" fill="transparent" stroke="#8a9e93" stroke-width="1" stroke-dasharray="4 3"/>${svgWords(node.text || "", 6, 6, w - 12, h - 12, node.style)}${fields()}`;
  if (node.kind === "rect" || node.kind === "ellipse") {
    const shape =
      node.kind === "rect"
        ? `<rect x="${sw / 2}" y="${sw / 2}" width="${w - sw}" height="${h - sw}" rx="2"`
        : `<ellipse cx="${w / 2}" cy="${h / 2}" rx="${(w - sw) / 2}" ry="${(h - sw) / 2}"`;
    return `${shape} fill="${xml(fill)}" stroke="${xml(stroke)}" stroke-width="${sw}"/>${svgWords(node.text || "", 7, 6, w - 14, h - 12, node.style)}${fields()}`;
  }
  let path = "";
  if (node.kind === "brace") {
    const sign = node.side === "right" ? -1 : 1,
      start = node.side === "right" ? 2 : w - 2,
      mid = node.side === "right" ? w - 2 : 2;
    path = `M ${start} 1 Q ${start - sign * w * 0.4} 1 ${start - sign * w * 0.4} ${h * 0.2} L ${start - sign * w * 0.4} ${h * 0.35} Q ${start - sign * w * 0.4} ${h / 2} ${mid} ${h / 2} Q ${start - sign * w * 0.4} ${h / 2} ${start - sign * w * 0.4} ${h * 0.65} L ${start - sign * w * 0.4} ${h * 0.8} Q ${start - sign * w * 0.4} ${h - 1} ${start} ${h - 1}`;
  } else if (node.kind === "bracket")
    path =
      node.side === "right"
        ? `M 2 1 H ${w - 2} V ${h - 1} H 2`
        : `M ${w - 2} 1 H 2 V ${h - 1} H ${w - 2}`;
  else {
    const vertical =
      node.direction === "down" || node.direction === "up" || w <= 2;
    const reverse = node.direction === "left" || node.direction === "up";
    const x1 = vertical ? w / 2 : 2,
      y1 = vertical ? 2 : h / 2,
      x2 = vertical ? w / 2 : w - 2,
      y2 = vertical ? h - 2 : h / 2;
    path = `M ${x1} ${y1} L ${x2} ${y2}`;
    if (node.kind === "arrow") {
      const tipx = reverse ? x1 : x2,
        tipy = reverse ? y1 : y2,
        sign = reverse ? -1 : 1;
      path += vertical
        ? ` M ${tipx - 5} ${tipy - sign * 7} L ${tipx} ${tipy} L ${tipx + 5} ${tipy - sign * 7}`
        : ` M ${tipx - sign * 7} ${tipy - 5} L ${tipx} ${tipy} L ${tipx - sign * 7} ${tipy + 5}`;
    }
  }
  return `<path d="${path}" stroke="${xml(stroke)}" stroke-width="${sw}" fill="none" stroke-linecap="round" stroke-linejoin="round"/>`;
}

export function constructionSvg(
  construction: SemanticConstruction,
  children: ElementData[] = [],
): string {
  const nodes = [...construction.nodes].sort((a, b) => a.z - b.z);
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${construction.width}" height="${construction.height}" viewBox="0 0 ${construction.width} ${construction.height}">${nodes.map((node) => `<g transform="translate(${node.x} ${node.y})">${semanticNodeSvg(node, children)}</g>`).join("")}</svg>`;
}
