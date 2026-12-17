import { saveSystemFile } from "../../tools/system-file-picker.js";

const namespace = "http://www.w3.org/2000/svg";
const selector = "svg[data-expression-plot]";
const maxSide = 2_048;
const maxPngBytes = 8 * 1024 * 1024;
type View = NonNullable<Document["defaultView"]>;

const attributes = new Map<string, readonly string[]>([
  ["svg", ["viewBox", "preserveAspectRatio"]], ["g", ["transform"]],
  ["circle", ["cx", "cy", "r"]], ["ellipse", ["cx", "cy", "rx", "ry"]], ["rect", ["x", "y", "width", "height", "rx"]],
  ["line", ["x1", "y1", "x2", "y2"]], ["polyline", ["points"]], ["polygon", ["points"]], ["path", ["d"]], ["text", ["x", "y"]],
]);

const appearance = ["fill", "fill-opacity", "stroke", "stroke-width", "stroke-dasharray", "stroke-linejoin", "vector-effect", "opacity",
  "font-family", "font-size", "font-weight", "dominant-baseline", "text-anchor", "paint-order"] as const;
const transparent = /^(?:transparent|rgba\(0,\s*0,\s*0,\s*0\))$/i;
const inlineStyle = (value: string) => value.length <= 512 && !/url\s*\(|var\s*\(|[{};]/i.test(value);

function snapshot(view: View, svg: SVGSVGElement, width: number, height: number): string {
  let remaining = 640;
  const copy = (source: Element, depth: number): SVGElement => {
    const supported = attributes.get(source.localName);
    if (--remaining < 0 || depth > 5 || source.namespaceURI !== namespace || !supported || (depth > 0 && source.localName === "svg")) {
      throw new Error("图像包含不支持的图元");
    }
    const target = svg.ownerDocument.createElementNS(namespace, source.localName);
    for (const name of supported) {
      const value = source.getAttribute(name);
      if (value === null) continue;
      if (value.length > 24_000) throw new Error("图像超出导出范围");
      target.setAttribute(name, value);
    }
    const computed = view.getComputedStyle(source);
    for (const name of appearance) {
      const value = computed.getPropertyValue(name) || source.getAttribute(name);
      if (value && inlineStyle(value)) target.style.setProperty(name, value);
    }
    if (source.localName === "text") {
      if (source.children.length) throw new Error("图像包含不支持的文本结构");
      target.textContent = source.textContent;
    } else {
      for (const child of source.children) {
        if (child.namespaceURI === namespace && child.localName === "title") continue;
        target.append(copy(child, depth + 1));
      }
    }
    return target;
  };
  const picture = copy(svg, 0);
  picture.setAttribute("width", String(width));
  picture.setAttribute("height", String(height));
  return new view.XMLSerializer().serializeToString(picture);
}

function linesThatFit(context: CanvasRenderingContext2D, text: string, width: number, limit: number): string[] {
  const pending = Array.from(text);
  const lines: string[] = [];
  let line = "";
  for (const letter of pending) {
    if (line && context.measureText(line + letter).width > width) {
      if (lines.length + 1 >= limit) {
        const prefix = Array.from(line);
        while (prefix.length && context.measureText(`${prefix.join("")}…`).width > width) prefix.pop();
        return [...lines, `${prefix.join("")}…`];
      }
      lines.push(line.trimEnd());
      line = "";
    }
    line += letter;
  }
  return [...lines, line.trimEnd()];
}

function snapshotLabels(view: View, frame: Element, bounds: DOMRect, foreground: string) {
  // Capture the labels with the SVG, before decoding can yield to a filter or layout change.
  const labels = [];
  for (const label of frame.querySelectorAll<HTMLElement>("[data-plot-label]")) {
    const text = label.textContent?.trim() ?? "";
    const box = label.getBoundingClientRect();
    if (!text || !finiteBox(box)) continue;
    const computed = view.getComputedStyle(label);
    if (computed.visibility === "hidden" || computed.display === "none") continue;
    const size = parseFloat(computed.fontSize) || 12;
    const lineHeight = parseFloat(computed.lineHeight) || size * 1.25;
    const swatch = label.hasAttribute("data-plot-swatch");
    const align: CanvasTextAlign = swatch || computed.textAlign === "center" ? "center" :
      computed.textAlign === "right" || computed.textAlign === "end" ? "right" : "left";
    labels.push({ text, x: box.left - bounds.left, y: box.top - bounds.top, width: box.width, height: box.height,
      lineHeight, align, swatch, background: swatch ? computed.backgroundColor : "",
      color: inlineStyle(computed.color) && computed.color ? computed.color : foreground,
      font: `${computed.fontWeight || "400"} ${size}px ${computed.fontFamily || "system-ui, sans-serif"}`,
      limit: computed.whiteSpace === "nowrap" || swatch ? 1 : Math.max(1, Math.round(box.height / lineHeight)),
    });
  }
  return labels;
}

function paintLabels(context: CanvasRenderingContext2D, labels: ReturnType<typeof snapshotLabels>, pad: number) {
  for (const label of labels) {
    const { text, width, height, lineHeight, align, swatch, background, color, font, limit } = label;
    const x = label.x + pad;
    const y = label.y + pad;
    if (background) { context.fillStyle = background; context.fillRect(x, y, width, height); }
    context.fillStyle = color;
    context.font = font;
    context.textAlign = align;
    context.textBaseline = "middle";
    const left = x + (align === "center" ? width / 2 : align === "right" ? width : 0);
    linesThatFit(context, text, width, limit).forEach((line, index) => {
      context.fillText(line, left, y + (swatch ? height / 2 : lineHeight * (index + 0.5)), width);
    });
  }
}

function finiteBox(box: DOMRect): boolean {
  return [box.left, box.top, box.width, box.height].every(Number.isFinite) && box.width > 0 && box.height > 0;
}

export async function savePlot(svg: SVGSVGElement): Promise<void> {
  const document = svg.ownerDocument;
  const view = document.defaultView;
  const owner = svg.closest(".yc-expression-visual");
  const frame = svg.closest("[data-plot-frame]") ?? svg;
  if (!view || !svg.isConnected || !owner || !owner.contains(frame) || owner.querySelector(selector) !== svg || svg.namespaceURI !== namespace) {
    throw new Error("仅可保存当前会话中的可见图形");
  }
  const bounds = frame.getBoundingClientRect();
  const plot = svg.getBoundingClientRect();
  if (!finiteBox(bounds) || !finiteBox(plot) || view.getComputedStyle(svg).visibility === "hidden") throw new Error("图形当前不可见");
  const markup = snapshot(view, svg, plot.width, plot.height);
  const pad = 8;
  const width = bounds.width + 2 * pad;
  const height = bounds.height + 2 * pad;
  const ratio = Math.min(2, maxSide / Math.max(width, height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(width * ratio));
  canvas.height = Math.max(1, Math.round(height * ratio));
  const context = canvas.getContext("2d");
  if (!context) throw new Error("无法生成图像");
  context.setTransform(ratio, 0, 0, ratio, 0, 0);
  const theme = view.getComputedStyle(owner);
  const content = theme.getPropertyValue("--color-surface-content").trim();
  const foreground = theme.color || "#223038";
  const labels = snapshotLabels(view, frame, bounds, foreground);
  const backgrounds = [content && inlineStyle(content) ? content : "#f7f9fa"];
  const layers: string[] = [];
  // Outer labels inherit the visible message or expanded surface, not the plot's own theme background.
  for (let layer: Element | null = frame, depth = 0; layer !== null && depth < 24; layer = layer.parentElement, depth++) {
    const color = view.getComputedStyle(layer).backgroundColor;
    if (color && inlineStyle(color) && !transparent.test(color)) layers.push(color);
  }
  backgrounds.push(...layers.reverse());
  for (const color of backgrounds) { context.fillStyle = color; context.fillRect(0, 0, width, height); }
  const x = plot.left - bounds.left + pad;
  const y = plot.top - bounds.top + pad;
  const plotBackground = view.getComputedStyle(svg).backgroundColor;
  if (plotBackground && inlineStyle(plotBackground) && !transparent.test(plotBackground)) {
    context.fillStyle = plotBackground;
    context.fillRect(x, y, plot.width, plot.height);
  }

  const image = new view.Image();
  image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(new TextDecoder().decode(new TextEncoder().encode(markup)))}`;
  await image.decode();
  context.drawImage(image, x, y, plot.width, plot.height);
  paintLabels(context, labels, pad);
  const png = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (!png || png.type !== "image/png" || png.size === 0 || png.size > maxPngBytes) throw new Error("无法生成有效的 PNG 图像");
  const bytes = new Uint8Array(await png.arrayBuffer());
  const result = await saveSystemFile({ suggested_name: "会话图形.png", format: "png", mime_type: "image/png", bytes: Array.from(bytes) });
  if (result.status !== "cancelled" && (result.status !== "saved" || result.size_bytes !== bytes.length)) throw new Error("未能确认图像已保存");
}
