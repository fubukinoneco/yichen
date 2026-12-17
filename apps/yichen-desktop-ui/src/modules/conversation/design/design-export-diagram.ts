import type { ReactNode } from "react";
import type { CopyDiagramKind, CopyPicture } from "./design-export-content.js";

type Paint = (ctx: CanvasRenderingContext2D) => void | Promise<void>;
type Frame = Readonly<{ width: number; height: number; paint: Paint }>;
const namespace = "http://www.w3.org/2000/svg";
const paper = "#f7f9fa";
const paperRgba = [247, 249, 250, 255];
const ink = "#202a29";
const secondary = "#4b5b5a";
const teal = "#27776e";
const maxSide = 1600;
const maxPngBytes = 8 * 1024 * 1024;
const fontFace = '"Microsoft YaHei", system-ui, sans-serif';
const themePaint = new Map([["var(--color-accent-border)", teal], ["var(--color-text-primary)", ink], ["var(--color-text-secondary)", secondary]]);
const geometry = new Map<string, readonly string[]>([
  ["g", ["opacity"]], ["circle", ["cx", "cy", "r"]], ["ellipse", ["cx", "cy", "rx", "ry"]],
  ["rect", ["x", "y", "width", "height", "rx"]], ["line", ["x1", "y1", "x2", "y2"]],
  ["polyline", ["points"]], ["polygon", ["points"]], ["path", ["d"]], ["text", ["x", "y", "font-size", "text-anchor"]],
]);
const svgNamespace = (node: Element) => node.namespaceURI === null || node.namespaceURI === namespace;

function validGeometry(name: string, value: string) {
  if (name === "text-anchor") return value === "start" || value === "middle" || value === "end";
  return value.length <= 24_000 && (name === "d" ? /^[MLQCZ0-9eE+. -]+$/u : /^[0-9eE+., -]+$/u).test(value);
}

// Copy geometry from the catalog's own static render, not from source markup.
// Nothing executable, reference-bearing or styled by the model is serialized.
function svgImage(doc: Document, source: Element, kind: Exclude<CopyDiagramKind, "tree">, width: number, height: number) {
  const output = doc.createElementNS(namespace, "svg");
  output.setAttribute("width", String(width));
  output.setAttribute("height", String(height));
  const viewBox = source.getAttribute("viewBox");
  if (viewBox && validGeometry("viewBox", viewBox)) output.setAttribute("viewBox", viewBox);
  if (kind === "function") output.setAttribute("preserveAspectRatio", "none");
  if (kind === "flow") {
    // The graph layout already supplies the path and direction. The arrow is a
    // fixed local marker, not a URL copied from the rendered document.
    const defs = doc.createElementNS(namespace, "defs");
    const marker = doc.createElementNS(namespace, "marker");
    const tip = doc.createElementNS(namespace, "path");
    for (const [key, value] of Object.entries({ id: "tip", viewBox: "0 0 8 8", refX: "7", refY: "4",
      markerWidth: "7", markerHeight: "7", orient: "auto" })) marker.setAttribute(key, value);
    tip.setAttribute("d", "M 0 0 L 8 4 L 0 8 Z");
    tip.setAttribute("fill", "#607d76");
    marker.append(tip);
    defs.append(marker);
    output.append(defs);
  }
  let remaining = 640;
  function copy(element: Element, depth: number): SVGElement {
    const tag = element.localName;
    const attrs = geometry.get(tag);
    if (--remaining < 0 || depth > 5 || !svgNamespace(element) || !attrs) throw new Error("Unsupported plot geometry");
    const node = doc.createElementNS(namespace, tag);
    for (const attr of attrs) {
      const value = element.getAttribute(attr);
      if (value === null) continue;
      if (!validGeometry(attr, value)) throw new Error("Unsupported plot attribute");
      node.setAttribute(attr, value);
    }
    if (kind === "drawing") {
      for (const attr of ["fill", "stroke"]) {
        const value = element.getAttribute(attr);
        if (value === null) continue;
        const paint = themePaint.get(value) ?? value;
        if (paint !== "none" && !/^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/iu.test(paint)) throw new Error("Unsupported plot paint");
        node.setAttribute(attr, paint);
      }
      const strokeWidth = element.getAttribute("stroke-width");
      if (strokeWidth && validGeometry("stroke-width", strokeWidth)) node.setAttribute("stroke-width", strokeWidth);
    } else if (kind === "function") {
      const curve = element.classList.contains("yc-expression-visual__curve");
      if (tag === "path" || tag === "line") {
        const axis = element.classList.contains("yc-expression-visual__axis") || element.classList.contains("yc-expression-visual__cursor");
        node.setAttribute("fill", "none");
        node.setAttribute("stroke", curve ? teal : axis ? "#839991" : "#d5dfdb");
        node.setAttribute("stroke-width", curve ? "2.25" : "1");
        node.setAttribute("vector-effect", "non-scaling-stroke");
      } else if (tag === "circle") node.setAttribute("fill", teal);
    } else {
      if (tag !== "path") throw new Error("Unsupported graph edge");
      node.setAttribute("fill", "none");
      node.setAttribute("stroke", "#607d76");
      node.setAttribute("stroke-width", "1.5");
      if (kind === "flow") node.setAttribute("marker-end", "url(#tip)");
    }
    if (tag === "text") {
      if (element.children.length) throw new Error("Unsupported plot text");
      node.textContent = element.textContent;
      node.setAttribute("font-family", fontFace);
    } else {
      for (const child of element.children) node.append(copy(child, depth + 1));
    }
    return node;
  }
  for (const element of source.children) {
    if (kind === "flow" && svgNamespace(element) && element.localName === "defs") continue;
    output.append(copy(element, 1));
  }
  const markup = new XMLSerializer().serializeToString(output);
  const image = new Image();
  image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(new TextDecoder().decode(new TextEncoder().encode(markup)))}`;
  return image;
}

function sizeOf(svg: Element) {
  const width = Number(svg.getAttribute("width"));
  const height = Number(svg.getAttribute("height"));
  return width > 0 && height > 0 && Number.isFinite(width) && Number.isFinite(height) ? { width, height } : null;
}

// Read the generated layout dimensions as CSS data, without attaching styles.
function layoutStyle(doc: Document) {
  const style = doc.createElement("span").style;
  return (node: Element) => {
    style.cssText = node.getAttribute("style") ?? "";
    return style;
  };
}

function measureLines(ctx: CanvasRenderingContext2D, value: string, width: number, limit: number) {
  const lines: string[] = [];
  let line = "";
  for (const letter of value.trim()) {
    if (line && ctx.measureText(line + letter).width > width) {
      if (lines.length + 1 === limit) {
        const prefix = Array.from(line);
        while (prefix.length && ctx.measureText(`${prefix.join("")}…`).width > width) prefix.pop();
        return [...lines, `${prefix.join("")}…`];
      }
      lines.push(line.trimEnd());
      line = "";
    }
    line += letter;
  }
  if (line) lines.push(line.trimEnd());
  return lines;
}

function functionFrame(doc: Document, root: Element): Frame | null {
  const svg = root.querySelector('div[data-visual="function"] svg[data-expression-plot]');
  if (!svg || !svgNamespace(svg)) return null;
  const width = 636;
  const height = 330;
  const plot = { x: 68, y: 46, width: 540, height: 236 };
  const formula = root.querySelector(".yc-expression-visual__formula")?.textContent ?? "";
  const readStyle = layoutStyle(doc);
  const labels = (axis: "x" | "y") => [...root.querySelectorAll<HTMLElement>(`.yc-expression-visual__${axis}-ticks [data-plot-label]`)]
    .flatMap(label => {
      const style = readStyle(label);
      const value = axis === "x" ? style.left : style.top;
      const at = parseFloat(value) / 100;
      return value.endsWith("%") && at >= 0 && at <= 1 ? [{ at, text: label.textContent ?? "" }] : [];
    });
  return { width, height, paint: async ctx => {
    const image = svgImage(doc, svg, "function", plot.width, plot.height);
    await image.decode();
    ctx.fillStyle = "white";
    ctx.fillRect(plot.x, plot.y, plot.width, plot.height);
    ctx.drawImage(image, plot.x, plot.y);
    ctx.font = `600 15px ${fontFace}`;
    ctx.fillStyle = ink;
    ctx.textBaseline = "middle";
    ctx.fillText(formula, plot.x, 20, plot.width);
    ctx.font = `12px ${fontFace}`;
    ctx.fillStyle = secondary;
    ctx.fillText("y", 14, plot.y - 11);
    ctx.fillText("x", width - 18, plot.y + plot.height + 21);
    ctx.textAlign = "right";
    for (const label of labels("y")) ctx.fillText(label.text, plot.x - 8, plot.y + plot.height * label.at, 49);
    ctx.textAlign = "center";
    for (const label of labels("x")) ctx.fillText(label.text, plot.x + plot.width * label.at, plot.y + plot.height + 16, 53);
  } };
}

function graphFrame(doc: Document, root: Element, kind: "flow" | "network"): Frame | null {
  const plane = root.querySelector(".yc-widget__plane");
  const svg = plane?.querySelector("svg");
  const size = svg && svgNamespace(svg) ? sizeOf(svg) : null;
  if (!plane || !svg || !size) return null;
  const readStyle = layoutStyle(doc);
  const nodes = [...plane.querySelectorAll<HTMLElement>(".yc-widget__node")].map(node => {
    const { left, top, inlineSize, blockSize } = readStyle(node);
    const [x, y, width, height] = [left, top, inlineSize, blockSize].map(value => value.endsWith("px") ? parseFloat(value) : NaN);
    return { x: x!, y: y!, width: width!, height: height!, text: node.textContent ?? "" };
  });
  if (!nodes.length || nodes.some(({ x, y, width, height }) => ![x, y, width, height].every(Number.isFinite)
    || x < 0 || y < 0 || width <= 0 || height <= 0 || x + width > size.width + 1 || y + height > size.height + 1)) return null;
  const pad = 12;
  return { width: size.width + 2 * pad, height: size.height + 2 * pad, paint: async ctx => {
    const image = svgImage(doc, svg, kind, size.width, size.height);
    await image.decode();
    ctx.translate(pad, pad);
    ctx.drawImage(image, 0, 0);
    ctx.font = `14px ${fontFace}`;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    for (const { x, y, width, height, text } of nodes) {
      ctx.fillStyle = "#e8f0ed";
      ctx.strokeStyle = "#91aaa2";
      ctx.fillRect(x, y, width, height);
      ctx.strokeRect(x, y, width, height);
      ctx.fillStyle = ink;
      const lines = measureLines(ctx, text, width - 16, Math.max(1, Math.floor((height - 8) / 17)));
      lines.forEach((line, index) => ctx.fillText(line, x + width / 2, y + height / 2 + (index - (lines.length - 1) / 2) * 17, width - 16));
    }
  } };
}

function treeFrame(root: Element): Frame | null {
  const tree = root.querySelector(".yc-widget__tree");
  if (!tree) return null;
  const width = 560;
  const rows: { x: number; y: number; parent: number | null; label: string; detail: string }[] = [];
  let bottom = 26;
  function visit(list: Element, depth: number, parent: number | null) {
    for (const entry of list.children) {
      const label = entry.firstElementChild?.textContent ?? "";
      const detail = entry.querySelector(":scope > .yc-widget__muted")?.textContent ?? "";
      const index = rows.length;
      rows.push({ x: 26 + depth * 24, y: bottom, parent, label, detail });
      bottom += detail ? 47 : 29;
      const children = entry.querySelector(":scope > ul");
      if (children) visit(children, depth + 1, index);
    }
  }
  visit(tree, 0, null);
  if (!rows.length || bottom > 1000) return null;
  return { width, height: bottom, paint: ctx => {
    ctx.textBaseline = "middle";
    ctx.strokeStyle = "#91aaa2";
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    for (const { x, y, parent } of rows) {
      if (parent === null) continue;
      const start = rows[parent]!;
      ctx.moveTo(start.x, start.y);
      ctx.lineTo(start.x, y);
      ctx.lineTo(x, y);
    }
    ctx.stroke();
    for (const { x, y, label, detail } of rows) {
      ctx.fillStyle = teal;
      ctx.beginPath();
      ctx.arc(x, y, 4, 0, 2 * Math.PI);
      ctx.fill();
      ctx.fillStyle = ink;
      ctx.font = `600 15px ${fontFace}`;
      const room = width - x - 26;
      ctx.fillText(measureLines(ctx, label, room, 1)[0] ?? "", x + 12, y);
      if (detail) {
        ctx.fillStyle = secondary;
        ctx.font = `13px ${fontFace}`;
        ctx.fillText(measureLines(ctx, detail, room, 1)[0] ?? "", x + 12, y + 17);
      }
    }
  } };
}

function drawingFrame(doc: Document, root: Element): Frame | null {
  const svg = root.querySelector('div[data-visual="drawing"] svg[data-expression-plot]');
  const size = svg && svgNamespace(svg) ? sizeOf(svg) : null;
  if (!svg || !size) return null;
  return { ...size, paint: async ctx => {
    const image = svgImage(doc, svg, "drawing", size.width, size.height);
    await image.decode();
    ctx.drawImage(image, 0, 0, size.width, size.height);
  } };
}

export async function rasterizeCopyDiagram(kind: CopyDiagramKind, render: () => ReactNode): Promise<CopyPicture | null> {
  const doc = globalThis.document;
  if (!doc?.defaultView) return null;
  try {
    const { renderToStaticMarkup } = await import("react-dom/server.browser");
    // Treat the known renderer's static markup as XML data. No HTML/CSS is mounted
    // and the app's CSP need not allow the renderer's inline layout styles.
    const markup = renderToStaticMarkup(render());
    const root = new DOMParser().parseFromString(`<diagram>${markup}</diagram>`, "application/xml").documentElement;
    if (root.localName !== "diagram") return null;
    const frame = kind === "tree" ? treeFrame(root) : kind === "drawing" ? drawingFrame(doc, root)
      : kind === "function" ? functionFrame(doc, root) : graphFrame(doc, root, kind);
    if (!frame) return null;
    const scale = Math.min(2, maxSide / Math.max(frame.width, frame.height));
    const canvas = doc.createElement("canvas");
    canvas.width = Math.max(1, Math.round(frame.width * scale));
    canvas.height = Math.max(1, Math.round(frame.height * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    ctx.fillStyle = paper;
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.scale(canvas.width / frame.width, canvas.height / frame.height);
    await frame.paint(ctx);
    if (kind === "drawing") {
      const { data } = ctx.getImageData(0, 0, canvas.width, canvas.height);
      // An initial frame can legitimately be invisible (off-canvas or fully transparent).
      if (!data.some((channel, index) => channel !== paperRgba[index & 3])) return null;
    }
    const data = canvas.toDataURL("image/png");
    const prefix = "data:image/png;base64,";
    return data.startsWith(prefix) && (data.length - prefix.length) * 0.75 <= maxPngBytes
      ? { data, width: canvas.width, height: canvas.height } : null;
  } catch {
    // Rasterization is optional; Office still gets all of the editable rows.
    return null;
  }
}
