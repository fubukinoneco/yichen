import { clone, uid, type ElementData, type FlowData } from "./contracts.js";
import {
  assertSemanticConstruction,
  compileSemanticConstruction,
  constructionSvg,
  type SemanticConstruction,
} from "./semantic-construction.js";
import { inkOf, inkText } from "./ink-object.js";

export type DiagramLayout = "branch" | "chain" | "compare" | "stack";
export interface SemanticObject {
  kind: "yichen.semantic";
  version: 1;
  objectId: string;
  title: string;
  layout: DiagramLayout;
  labels: string[];
  output: string;
  children: ElementData[];
  fallbackText: string;
  sourceTemplate?: string;
  construction?: SemanticConstruction;
}
export interface SymbolObject {
  kind: "yichen.symbol";
  version: 1;
  objectId: string;
  symbol: string;
  definition: string;
}
export interface LeafReference {
  kind: "yichen.leaf-reference";
  version: 1;
  leafId: string;
  anchorId: string;
  referenceId?: string;
}
export function semanticOf(element?: ElementData): SemanticObject | null {
  const ext = element?.extension as Partial<SemanticObject> | undefined;
  return ext?.kind === "yichen.semantic" && ext.version === 1
    ? (ext as SemanticObject)
    : null;
}
export function symbolOf(element?: ElementData): SymbolObject | null {
  const ext = element?.extension as Partial<SymbolObject> | undefined;
  return ext?.kind === "yichen.symbol" && ext.version === 1
    ? (ext as SymbolObject)
    : null;
}
export function leafOf(element?: ElementData): LeafReference | null {
  const ext = element?.extension as Partial<LeafReference> | undefined;
  return ext?.kind === "yichen.leaf-reference" && ext.version === 1
    ? (ext as LeafReference)
    : null;
}
export function leafIdFromUrl(url: unknown): string | null {
  if (typeof url !== "string") return null;
  const match = /^yichen-leaf:(?:\/\/)?([^\s/?#]+)$/.exec(url);
  if (!match) return null;
  try {
    return decodeURIComponent(match[1]!);
  } catch {
    return match[1]!;
  }
}
export const escapeXml = (text: string) =>
  text.replace(
    /[<>&"']/g,
    (c) =>
      ({
        "<": "&lt;",
        ">": "&gt;",
        "&": "&amp;",
        '"': "&quot;",
        "'": "&apos;",
      })[c]!,
  );
export const svgUrl = (svg: string) =>
  `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;

export function controlElements(
  element: ElementData,
): ElementData[] | undefined {
  const control = element.control as { value?: unknown } | null | undefined;
  if (control?.value === null) return [];
  return Array.isArray(control?.value)
    ? (control.value as ElementData[])
    : undefined;
}

export function elementText(elements: ElementData[], useOutput = true): string {
  return elements
    .map((el) => {
      const controlled = controlElements(el);
      if (controlled !== undefined) return elementText(controlled, useOutput);
      const semantic = semanticOf(el);
      if (semantic) {
        if (useOutput && semantic.construction) {
          const result = compileSemanticConstruction(
            semantic.construction,
            semantic.children,
          );
          return result.diagnostics.length
            ? semantic.fallbackText
            : result.output;
        }
        return useOutput
          ? semantic.output
          : elementText(semantic.children, false);
      }
      const symbol = symbolOf(el);
      if (symbol) return symbol.definition || symbol.symbol;
      const ink = inkOf(el);
      if (ink) return inkText(ink);
      if (leafOf(el))
        return Array.isArray(el.valueList)
          ? elementText(el.valueList as ElementData[], useOutput)
          : el.value;
      if (Array.isArray(el.trList))
        return (el.trList as { tdList: { value: ElementData[] }[] }[])
          .map((row) =>
            row.tdList
              .map((cell) => elementText(cell.value, useOutput))
              .join("\t"),
          )
          .join("\n");
      if (Array.isArray(el.valueList))
        return elementText(el.valueList as ElementData[], useOutput);
      if (el.type === "image")
        return typeof el.hint === "string" ? el.hint : "";
      if (el.type === "pageBreak") return "\n";
      return el.value.replace(/\u200b/g, "");
    })
    .join("");
}

// Adjacent styled text runs are one original text source, not one item per glyph.
export function mechanicalOutput(elements: ElementData[]): string {
  const items: string[] = [];
  let pending = "";
  const flush = () => {
    if (pending !== "") {
      items.push(pending);
      pending = "";
    }
  };
  const consume = (source: ElementData[]) => {
    for (const el of source) {
      const controlled = controlElements(el);
      if (controlled !== undefined) {
        consume(controlled);
        continue;
      }
      if (
        semanticOf(el) ||
        symbolOf(el) ||
        el.type === "image" ||
        el.type === "table"
      ) {
        flush();
        items.push(elementText([el]));
      } else pending += elementText([el]);
    }
  };
  consume(elements);
  flush();
  return items.join("\n");
}

function textLines(text: string, max = 18): string[] {
  const lines: string[] = [];
  for (const part of text.split("\n")) {
    const chars = Array.from(part);
    if (!chars.length) lines.push("");
    for (let i = 0; i < chars.length; i += max)
      lines.push(chars.slice(i, i + max).join(""));
  }
  return lines;
}
function svgText(text: string, x: number, y: number, width: number): string {
  const lines = textLines(text, Math.max(4, Math.floor(width / 15)));
  return `<text x="${x}" y="${y}" fill="#23352f" font-size="15" font-family="Microsoft YaHei, sans-serif">${lines.map((line, i) => `<tspan x="${x}" dy="${i ? 23 : 0}">${escapeXml(line)}</tspan>`).join("")}</text>`;
}

export function diagramImage(
  data: SemanticObject,
  width = 360,
): { url: string; width: number; height: number } {
  if (data.construction) {
    assertSemanticConstruction(data.construction, data.children);
    const size = Math.max(40, Math.min(4096, width));
    return {
      url: svgUrl(constructionSvg(data.construction, data.children)),
      width: size,
      height: (data.construction.height * size) / data.construction.width,
    };
  }
  const labels = data.labels.length ? data.labels : [""];
  let height = 100;
  let parts = "";
  if (data.layout === "branch" && labels.length > 1) {
    const right = labels.slice(1);
    const rowHeights = right.map((s) =>
      Math.max(
        48,
        textLines(s, Math.floor((width * 0.55) / 15)).length * 23 + 20,
      ),
    );
    height = Math.max(100, rowHeights.reduce((a, b) => a + b, 0) + 20);
    parts += svgText(labels[0]!, 8, height / 2, width * 0.3);
    parts += `<path d="M ${width * 0.36} 15 L ${width * 0.33} 15 L ${width * 0.33} ${height - 15} L ${width * 0.36} ${height - 15} M ${width * 0.27} ${height / 2} L ${width * 0.33} ${height / 2}" fill="none" stroke="#598a7b" stroke-width="1.6"/>`;
    let y = 30;
    right.forEach((s, i) => {
      parts += svgText(s, width * 0.4, y, width * 0.57);
      y += rowHeights[i]!;
    });
  } else if (data.layout === "chain") {
    const rowHeights = labels.map((s) =>
      Math.max(
        46,
        textLines(s, Math.floor((width - 48) / 15)).length * 23 + 16,
      ),
    );
    height = rowHeights.reduce((a, b) => a + b, 0) + 20;
    let y = 30;
    labels.forEach((s, i) => {
      parts += svgText(s, 28, y, width - 45);
      if (i < labels.length - 1) {
        const p = y + rowHeights[i]! - 22;
        parts += `<path d="M 15 ${p - 12} v 18 m -4 -5 l 4 5 4 -5" stroke="#598a7b" fill="none" stroke-width="1.5"/>`;
      }
      y += rowHeights[i]!;
    });
  } else if (data.layout === "compare") {
    height = Math.max(
      ...labels.map(
        (s) => textLines(s, Math.floor((width / 2 - 24) / 15)).length * 23 + 40,
      ),
      90,
    );
    parts += `<path d="M ${width / 2} 8 V ${height - 8}" stroke="#a7bbb3" stroke-width="1"/>`;
    labels.slice(0, 2).forEach((s, i) => {
      parts += svgText(s, 12 + (i * width) / 2, 30, width / 2 - 24);
    });
    if (labels.length > 2) {
      height += labels.slice(2).length * 40;
      labels.slice(2).forEach((s, i) => {
        parts += svgText(
          s,
          12,
          height - (labels.length - 2 - i) * 40 + 20,
          width - 24,
        );
      });
    }
  } else {
    const lines = labels.flatMap((s) =>
      textLines(s, Math.floor((width - 24) / 15)),
    );
    height = Math.max(54, lines.length * 25 + 24);
    lines.forEach((s, i) => {
      parts += svgText(s, 12, 28 + i * 25, width - 24);
    });
  }
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">${parts}</svg>`;
  return { url: svgUrl(svg), width, height };
}

export function makeSemantic(options: {
  title?: string;
  layout?: DiagramLayout;
  labels?: string[];
  output?: string;
  children?: ElementData[];
  width?: number;
  block?: boolean;
  id?: string;
  sourceTemplate?: string;
  construction?: SemanticConstruction;
}): ElementData {
  const children = clone(options.children ?? []);
  const labels =
    options.labels ??
    (children.length ? [elementText(children)] : ["主题", "第一项", "第二项"]);
  const compiled = options.construction
    ? compileSemanticConstruction(options.construction, children)
    : null;
  if (compiled?.diagnostics.length)
    throw new Error(
      compiled.diagnostics.map((issue) => issue.message).join("\n"),
    );
  const output =
    compiled?.output ??
    options.output ??
    (children.length ? mechanicalOutput(children) : labels.join("\n"));
  const id = options.id ?? uid("semantic");
  const extension: SemanticObject = {
    kind: "yichen.semantic",
    version: 1,
    objectId: id,
    title: options.title || "语义块",
    layout: options.layout || "branch",
    labels,
    output,
    children,
    fallbackText: output,
  };
  if (options.sourceTemplate) extension.sourceTemplate = options.sourceTemplate;
  if (options.construction)
    extension.construction = clone(options.construction);
  const image = diagramImage(extension, options.width ?? 320);
  return {
    id,
    type: "image",
    value: image.url,
    width: image.width,
    height: image.height,
    imgDisplay: options.block ? "block" : "inline",
    extension,
    hint: output,
  };
}
export function makeSymbol(
  symbol: string,
  definition = "",
  id = uid("symbol"),
): ElementData {
  const extension: SymbolObject = {
    kind: "yichen.symbol",
    version: 1,
    objectId: id,
    symbol,
    definition,
  };
  const url = svgUrl(
    `<svg xmlns="http://www.w3.org/2000/svg" width="52" height="44"><text x="26" y="32" text-anchor="middle" font-family="Segoe UI Symbol,serif" font-size="32" fill="#253b33">${escapeXml(symbol)}</text></svg>`,
  );
  return {
    id,
    type: "image",
    value: url,
    width: 52,
    height: 44,
    imgDisplay: "inline",
    extension,
    hint: definition || symbol,
  };
}
export function makeLeafAnchor(
  leafId: string,
  anchorId: string,
  title: string,
  referenceId?: string,
): ElementData {
  return {
    id: anchorId,
    type: "hyperlink",
    value: "",
    url: `yichen-leaf:${leafId}`,
    valueList: [{ value: `〔${title}〕`, color: "#317f83", size: 13 }],
    extension: {
      kind: "yichen.leaf-reference",
      version: 1,
      leafId,
      anchorId,
      ...(referenceId ? { referenceId } : {}),
    } satisfies LeafReference,
  };
}
export function walkElements(
  elements: ElementData[],
  visitor: (element: ElementData) => void,
  options: { includeSemanticChildren?: boolean } = {},
): void {
  for (const element of elements) {
    visitor(element);
    if (Array.isArray(element.valueList))
      walkElements(element.valueList as ElementData[], visitor, options);
    const controlled = controlElements(element);
    if (controlled) walkElements(controlled, visitor, options);
    if (Array.isArray(element.trList))
      for (const row of element.trList as {
        tdList: { value: ElementData[] }[];
      }[])
        for (const cell of row.tdList)
          walkElements(cell.value, visitor, options);
    const semantic = options.includeSemanticChildren
      ? semanticOf(element)
      : null;
    if (semantic) walkElements(semantic.children, visitor, options);
  }
}

export function hasLeafReferences(flow: FlowData): boolean {
  let found = false;
  for (const elements of [flow.header, flow.main, flow.footer])
    walkElements(
      elements,
      (element) => {
        if (
          leafOf(element) ||
          (typeof element.url === "string" &&
            element.url.startsWith("yichen-leaf:"))
        )
          found = true;
      },
      { includeSemanticChildren: true },
    );
  return found;
}

export function duplicateObject(source: ElementData): ElementData {
  const result = clone(source);
  const visit = (el: ElementData) => {
    if (el.id) el.id = uid("object");
    const known = semanticOf(el) || symbolOf(el) || inkOf(el);
    if (known) {
      el.id ||= uid("object");
      known.objectId = el.id;
    }
    const ink = inkOf(el);
    if (ink) {
      for (const stroke of ink.strokes) stroke.id = uid("stroke");
      for (const slot of ink.slots) slot.id = uid("slot");
    }
  };
  walkElements([result], visit, { includeSemanticChildren: true });
  return result;
}
