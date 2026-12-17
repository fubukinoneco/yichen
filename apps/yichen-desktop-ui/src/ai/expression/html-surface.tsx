import { useLayoutEffect, useRef } from "react";
import type { HtmlEvent, HtmlFrame, HtmlNode } from "./html-protocol.js";

const policy = "default-src 'none'; style-src 'unsafe-inline'; img-src blob:; base-uri 'none'; form-action 'none'";
const srcDoc = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${policy}"><style>
html{color-scheme:light dark;overscroll-behavior:contain}
body{margin:0;padding:12px;font:14px/1.45 system-ui,sans-serif;overflow-wrap:anywhere}
*,*::before,*::after{box-sizing:border-box}
button,input,select,textarea{font:inherit;max-inline-size:100%}
canvas,svg{max-inline-size:100%;height:auto;vertical-align:middle}
canvas{display:inline-block}
</style></head><body></body></html>`;

const words = (value: string) => new Set(value.trim().split(/\s+/u));
const htmlTags = words(`
  a abbr article aside b bdi bdo blockquote br button canvas caption cite code col colgroup dd del details dfn div dl dt em
  fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 header hr i input kbd label legend li main mark meter nav
  ol optgroup option output p pre progress q rp rt ruby s samp section select small span strong sub summary sup
  table tbody td textarea tfoot th thead time tr u ul var wbr
`);
const svgTags = words("svg g path circle rect ellipse line polyline polygon text tspan title desc");
const svgNamespace = "http://www.w3.org/2000/svg";
const inputTypes = words("text search number range checkbox radio button submit reset hidden");
const buttonTypes = words("button submit reset");
const editing = words("input textarea select");
const whole = /^\d{1,5}$/u;
const decimal = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/iu;
const maxField = 4_096;
const maxCoordinate = 32_768;
const numberIn = (value: unknown, min = -maxCoordinate, max = maxCoordinate): value is number =>
  typeof value === "number" && Number.isFinite(value) && value >= min && value <= max;
const plain = (value: unknown): value is Record<string, unknown> => {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false;
  const proto: unknown = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
};

const cssProperties = words(`
  align-content align-items align-self alignment-baseline aspect-ratio background background-attachment background-clip
  background-color background-image background-origin background-position background-repeat background-size baseline-shift
  block-size border border-block border-block-color border-block-end border-block-start border-block-style border-block-width
  border-bottom border-bottom-color border-bottom-left-radius border-bottom-right-radius border-bottom-style border-bottom-width
  border-collapse border-color border-inline border-inline-color border-inline-end border-inline-start border-inline-style
  border-inline-width border-left border-left-color border-left-style border-left-width border-radius border-right
  border-right-color border-right-style border-right-width border-spacing border-style border-top border-top-color
  border-top-left-radius border-top-right-radius border-top-style border-top-width border-width bottom box-shadow box-sizing
  caption-side caret-color clear color color-scheme column-gap cursor direction display dominant-baseline empty-cells fill
  fill-opacity fill-rule flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap float font font-family
  font-size font-style font-variant font-weight gap grid grid-area grid-auto-columns grid-auto-flow grid-auto-rows grid-column
  grid-column-end grid-column-start grid-row grid-row-end grid-row-start grid-template grid-template-areas grid-template-columns
  grid-template-rows height hyphens inline-size inset inset-block inset-block-end inset-block-start inset-inline inset-inline-end
  inset-inline-start justify-content justify-items justify-self left letter-spacing line-height list-style-position list-style-type
  margin margin-block margin-block-end margin-block-start margin-bottom margin-inline margin-inline-end margin-inline-start
  margin-left margin-right margin-top max-block-size max-height max-inline-size max-width min-block-size min-height min-inline-size
  min-width object-fit object-position opacity order outline outline-color outline-offset outline-style outline-width overflow
  overflow-wrap overflow-x overflow-y padding padding-block padding-block-end padding-block-start padding-bottom padding-inline
  padding-inline-end padding-inline-start padding-left padding-right padding-top place-content place-items place-self pointer-events
  position resize right rotate row-gap scale stroke stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit
  stroke-opacity stroke-width table-layout text-align text-anchor text-decoration text-decoration-color text-decoration-line
  text-decoration-style text-indent text-orientation text-overflow text-shadow text-transform top touch-action transform
  transform-origin translate unicode-bidi user-select vertical-align visibility white-space width word-break word-spacing
  writing-mode z-index
`);
const cssFunctions = words(`
  rgb rgba hsl hsla hwb lab lch oklab oklch color color-mix calc min max clamp var
  linear-gradient radial-gradient conic-gradient translate translatex translatey rotate rotatex rotatey rotatez
  scale scalex scaley skew skewx skewy matrix repeat minmax fit-content
`);
const styleName = (name: string) => cssProperties.has(name) || /^--[\w-]{1,48}$/u.test(name);

function styleValue(name: string, value: string): boolean {
  if (!value || value.length > 512 || !/^[\p{L}\p{N}_\s%#.,+*/'"()-]+$/u.test(value)) return false;
  const functions = [...value.toLowerCase().matchAll(/([\w-]+)\(/gu)];
  if (functions.length > 12 || functions.some((match) => !cssFunctions.has(match[1] ?? ""))) return false;
  for (const match of value.matchAll(/"[^"]*"|'[^']*'|#[\w-]+|[a-z_][\w-]*|([+-]?(?:\d*\.\d+|\d+)(?:e[+-]?\d+)?)([a-z%]*)/giu)) {
    if (match[1] === undefined) continue;
    const unit = match[2]?.toLowerCase() ?? "";
    const bound = name.endsWith("shadow") ? 128 : /^(?:r?em|ex|ch|lh|rlh|cm|mm|in|pt|pc)$/u.test(unit) ? 256 : 4_096;
    if (!numberIn(Number(match[1]), -bound, bound)) return false;
  }
  if (/repeat\(\s*auto-(?:fill|fit)\b/iu.test(value) || [...value.matchAll(/repeat\(\s*(\d+)/giu)].some((match) => Number(match[1]) > 32)) return false;
  return true;
}

function declarations(style: CSSStyleDeclaration) {
  const safe: [string, string, string][] = [];
  for (let i = 0; i < style.length && i < 64; i++) {
    const name = style.item(i);
    const value = style.getPropertyValue(name).trim();
    if (styleName(name) && styleValue(name, value)) safe.push([name, value, style.getPropertyPriority(name)]);
  }
  return safe;
}

function sameStrings(left: readonly string[], right: readonly string[]) {
  return left.length === right.length && left.every((value, i) => right[i] === value);
}

const pseudos = words(`
  active checked disabled empty enabled first-child first-of-type focus focus-visible focus-within hover invalid is last-child
  last-of-type not nth-child nth-of-type only-child placeholder placeholder-shown root valid where
`);
function selectorAllowed(selector: string) {
  return selector.length <= 384 && /^[\p{L}\p{N}_\s.#*,+>~:=[\]()'"|$^-]+$/u.test(selector) &&
    (selector.match(/[[(:>~,+]/gu)?.length ?? 0) <= 16 &&
    [...selector.matchAll(/:+([a-z-]+)/giu)].every((match) => pseudos.has(match[1]?.toLowerCase() ?? ""));
}

function restrictedSheet(view: Window & typeof globalThis, raw: string[]) {
  // Constructed sheets are never adopted. They parse CSS without fetching @import or applying any rule.
  const sheet = new view.CSSStyleSheet();
  let remaining = 160;
  const copyRules = (rules: CSSRuleList, depth: number): string => {
    const output: string[] = [];
    for (const rule of rules) {
      if (--remaining < 0) break;
      if (rule.type === view.CSSRule.STYLE_RULE) {
        const { selectorText, style } = rule as CSSStyleRule;
        if (!selectorAllowed(selectorText)) continue;
        const filtered = declarations(style).map(([name, value, priority]) => `${name}:${value}${priority ? "!important" : ""};`).join("");
        if (filtered) output.push(`${selectorText}{${filtered}}`);
      } else if (rule.type === view.CSSRule.MEDIA_RULE && depth < 2) {
        const { conditionText, cssRules } = rule as CSSMediaRule;
        if (conditionText.length <= 160 && /^[a-z0-9\s:,().-]+$/iu.test(conditionText)) {
          const filtered = copyRules(cssRules, depth + 1);
          if (filtered) output.push(`@media ${conditionText}{${filtered}}`);
        }
      }
    }
    return output.join("\n");
  };
  return raw.map((source) => {
    sheet.replaceSync(source);
    return copyRules(sheet.cssRules, 0);
  }).join("\n");
}

const inputFlags = words("checked disabled readonly required");
const inputText = words("placeholder value");
const numberAttrs = words("min max step value low high optimum start");
const formFlags = words("disabled required");
const formTags = words("button input select textarea optgroup option fieldset");
const svgLength = words("x y x1 x2 y1 y2 cx cy r rx ry width height dx dy pathlength textlength");
const svgPaint = words(`
  fill fill-opacity fill-rule stroke stroke-width stroke-opacity stroke-linecap stroke-linejoin stroke-dasharray
  stroke-dashoffset stroke-miterlimit paint-order text-anchor dominant-baseline alignment-baseline font-size font-family
  font-weight font-style opacity transform vector-effect
`);
const svgCase: ReadonlyMap<string, string> = new Map([
  ["viewbox", "viewBox"], ["preserveaspectratio", "preserveAspectRatio"], ["pathlength", "pathLength"],
  ["textlength", "textLength"], ["lengthadjust", "lengthAdjust"],
]);

function svgNumbers(value: string, maximum: number, geometry: boolean) {
  if (!(geometry ? /^[MmLlHhVvCcSsQqTtAaZzEe\d\s.,+-]+$/u : /^[Ee\d\s.,+-]+$/u).test(value)) return false;
  const numbers = [...value.matchAll(/[+-]?(?:\d*\.\d+|\d+\.?\d*)(?:e[+-]?\d+)?/giu)];
  return numbers.length > 0 && numbers.length <= maximum && numbers.every((match) => numberIn(Number(match[0])));
}

function attrValue(tag: string, svg: boolean, key: string, value: string): string | undefined {
  if (key === "id" || key === "class" || key === "title" || key === "role" || /^(?:aria|data)-[a-z0-9_-]{1,48}$/u.test(key)) return value.slice(0, 512);
  if (key === "lang" && /^[a-z0-9-]{1,24}$/iu.test(value)) return value;
  if (key === "dir" && /^(ltr|rtl|auto)$/u.test(value)) return value;
  if (key === "tabindex" && (value === "0" || value === "-1")) return value;
  if (key === "hidden") return "";
  if (svg) {
    if (svgLength.has(key) && /^[-+]?(?:\d*\.\d+|\d+)(?:px|%)?$/u.test(value) && numberIn(Number.parseFloat(value))) return value;
    if (key === "viewbox" && svgNumbers(value, 4, false)) return value;
    if (key === "d" && tag === "path" && svgNumbers(value, 512, true)) return value;
    if (key === "points" && (tag === "polygon" || tag === "polyline") && svgNumbers(value, 256, false)) return value;
    if (key === "preserveaspectratio" && /^(?:none|x(?:Min|Mid|Max)Y(?:Min|Mid|Max)(?: (?:meet|slice))?)$/u.test(value)) return value;
    if (key === "lengthadjust" && /^(?:spacing|spacingAndGlyphs)$/u.test(value)) return value;
    if (svgPaint.has(key) && styleValue(key, value)) return value;
    return undefined;
  }
  if ((tag === "label" || tag === "output") && key === "for") return value.slice(0, 512);
  if (tag === "input" && inputFlags.has(key)) return "";
  if ((tag === "textarea" || tag === "input") && inputText.has(key)) return value;
  if (tag === "textarea" && key === "readonly") return "";
  if (formTags.has(tag) && formFlags.has(key)) return "";
  if (tag === "input" && key === "type" && inputTypes.has(value.toLowerCase())) return value.toLowerCase();
  if (tag === "button" && key === "type" && buttonTypes.has(value.toLowerCase())) return value.toLowerCase();
  if (tag === "input" && key === "inputmode" && /^(?:none|text|decimal|numeric|search)$/u.test(value)) return value;
  if (tag === "option" && key === "selected" || tag === "details" && key === "open" || tag === "ol" && key === "reversed") return "";
  if ((tag === "option" || tag === "optgroup") && (key === "label" || key === "value")) return value;
  if (tag === "td" || tag === "th" || tag === "col" || tag === "colgroup") {
    if ((key === "colspan" || key === "rowspan" || key === "span") && whole.test(value) && numberIn(Number(value), 1, 64)) return value;
    if (tag === "th" && key === "scope" && /^(?:row|col|rowgroup|colgroup)$/u.test(value)) return value;
  }
  if (tag === "input" && (key === "minlength" || key === "maxlength") && whole.test(value) && Number(value) <= maxField) return value;
  if ((tag === "textarea" && (key === "rows" || key === "cols") || tag === "select" && key === "size") && whole.test(value) && numberIn(Number(value), 1, 100)) return value;
  if (tag === "input" || tag === "meter" || tag === "progress" || tag === "ol" || tag === "li") {
    if (numberAttrs.has(key) && decimal.test(value) && numberIn(Number(value))) return value;
    if (tag === "input" && key === "step" && value === "any") return value;
  }
  return undefined;
}

type CanvasCommand = NonNullable<Exclude<HtmlNode, string>["canvas"]>[number];
const composites = words(`
  source-over source-in source-out source-atop destination-over destination-in destination-out destination-atop
  lighter copy xor multiply screen overlay darken lighten color-dodge color-burn hard-light soft-light difference exclusion
  hue saturation color luminosity
`);
const canvasArities: ReadonlyMap<string, number> = new Map([
  ["reset", 0], ["resetTransform", 0], ["beginPath", 0], ["closePath", 0], ["stroke", 0], ["save", 0], ["restore", 0],
  ["fillRect", 4], ["strokeRect", 4], ["clearRect", 4], ["rect", 4], ["moveTo", 2], ["lineTo", 2], ["translate", 2],
  ["scale", 2], ["rotate", 1], ["setTransform", 6], ["transform", 6], ["quadraticCurveTo", 4], ["bezierCurveTo", 6],
]);
const paintMethods = words("fillRect strokeRect clearRect fillText strokeText fill stroke clip");
const pathMethods = words("closePath moveTo lineTo rect arc ellipse quadraticCurveTo bezierCurveTo arcTo roundRect");

function canvasSetting(key: unknown, value: unknown) {
  switch (key) {
    case "fillStyle": case "strokeStyle": case "shadowColor":
      return typeof value === "string" && value.length <= 128 && styleValue("color", value);
    case "lineWidth": case "miterLimit": return numberIn(value, 0.01, 96);
    case "lineDashOffset": return numberIn(value);
    case "shadowBlur": return numberIn(value, 0, 12);
    case "shadowOffsetX": case "shadowOffsetY": return numberIn(value, -64, 64);
    case "globalAlpha": return numberIn(value, 0, 1);
    case "globalCompositeOperation": return typeof value === "string" && composites.has(value);
    case "font":
      return typeof value === "string" && value.length <= 160 &&
        /^(?:(?:normal|italic|oblique|bold|[1-9]00)\s+)*\d{1,3}(?:\.\d{1,2})?px\s+[\p{L}\p{N} _,'"-]+$/u.test(value) &&
        numberIn(Number(/([\d.]+)px/u.exec(value)?.[1]), 1, 144);
    case "lineCap": return typeof value === "string" && /^(butt|round|square)$/u.test(value);
    case "lineJoin": return typeof value === "string" && /^(round|bevel|miter)$/u.test(value);
    case "textAlign": return typeof value === "string" && /^(left|right|center|start|end)$/u.test(value);
    case "textBaseline": return typeof value === "string" && /^(top|hanging|middle|alphabetic|ideographic|bottom)$/u.test(value);
    case "direction": return typeof value === "string" && /^(ltr|rtl|inherit)$/u.test(value);
    default: return false;
  }
}

function commandAllowed(name: string, args: unknown[]) {
  if (name === "set") return args.length === 2 && canvasSetting(args[0], args[1]);
  if (name === "fill" || name === "clip") return !args.length || args.length === 1 && (args[0] === "nonzero" || args[0] === "evenodd");
  if (name === "fillText" || name === "strokeText") {
    return (args.length === 3 || args.length === 4) && typeof args[0] === "string" && args[0].length <= 512 &&
      numberIn(args[1]) && numberIn(args[2]) && (args.length === 3 || numberIn(args[3], 0));
  }
  if (name === "setLineDash") return args.length <= 16 && args.every((arg) => numberIn(arg, 0));
  if (name === "arc" || name === "ellipse") {
    const required = name === "arc" ? 5 : 7;
    return (args.length === required || args.length === required + 1 && typeof args[required] === "boolean") &&
      args.slice(0, required).every((arg, index) => numberIn(arg, index === 2 || name === "ellipse" && index === 3 ? 0 : -maxCoordinate));
  }
  if (name === "arcTo") return args.length === 5 && args.every((arg, index) => numberIn(arg, index === 4 ? 0 : -maxCoordinate));
  if (name === "roundRect") return (args.length === 4 || args.length === 5) && args.every((arg, index) => numberIn(arg, index === 4 ? 0 : -maxCoordinate));
  if (name === "scale") return args.length === 2 && args.every((arg) => numberIn(arg, -64, 64));
  return canvasArities.get(name) === args.length && args.every((arg) => numberIn(arg));
}

type Budget = { nodes: number; text: number; canvases: number; pixels: number; commands: number; raster: number; paths: number };

function canvasProjection(value: unknown, pixels: number, budget: Budget): CanvasCommand[] {
  if (value === undefined) return [];
  if (!Array.isArray(value)) throw new Error("canvas shape");
  budget.commands += value.length;
  if (budget.commands > 8_192) throw new Error("canvas budget");
  let path = 0;
  let stack = 0;
  for (const item of value) {
    if (!Array.isArray(item) || item.length < 1 || item.length > 17) throw new Error("canvas command");
    const [command, ...args]: unknown[] = item;
    if (typeof command !== "string" || !commandAllowed(command, args)) throw new Error("canvas command");
    if (command === "reset" || command === "beginPath") path = 0;
    if (command === "reset") stack = 0;
    if (command === "save" && ++stack > 32) throw new Error("canvas stack");
    if (command === "restore" && stack) stack--;
    if (pathMethods.has(command) && ++path > 1_024) throw new Error("canvas path");
    if (paintMethods.has(command)) {
      budget.raster += pixels;
      if (command === "fill" || command === "stroke" || command === "clip") budget.paths += path;
      if (budget.raster > 128_000_000 || budget.paths > 32_768) throw new Error("canvas paint budget");
    }
    for (const arg of args) if (typeof arg === "string") budget.text += arg.length;
  }
  return value as CanvasCommand[];
}

type SurfaceNode = string | Readonly<{
  id: number;
  tag: string;
  svg: boolean;
  attrs: ReadonlyMap<string, string>;
  children: readonly SurfaceNode[];
  style?: string;
  value?: string;
  checked?: boolean;
  canvas?: CanvasCommand[];
}>;
type SurfaceElement = Exclude<SurfaceNode, string>;
const nodeKeys = words("id tag attrs children value checked canvas");
const dimension = (value: unknown, fallback: number, limit: number) => typeof value === "string" && whole.test(value)
  ? Math.max(1, Math.min(limit, Number(value))) : fallback;

function projectFrame(input: unknown) {
  if (!plain(input) || Object.keys(input).length !== 2 || !Array.isArray(input.styles) || input.styles.length > 16 || !plain(input.root) || input.root.tag !== "body") throw new Error("frame shape");
  const styleBytes = input.styles.reduce((sum: number, item: unknown) => {
    if (typeof item !== "string") throw new Error("style shape");
    return sum + item.length;
  }, 0);
  if (styleBytes > 24_576) throw new Error("style budget");
  const budget: Budget = { nodes: 0, text: styleBytes, canvases: 0, pixels: 0, commands: 0, raster: 0, paths: 0 };
  const seen = new Set<number>();

  function project(node: unknown, level: number, svgParent: boolean, visible: boolean): SurfaceNode | null {
    if (++budget.nodes > 1_200 || level > 32) throw new Error("tree budget");
    if (typeof node === "string") {
      budget.text += node.length;
      return visible ? node : null;
    }
    if (!plain(node) || !Object.keys(node).every((key) => nodeKeys.has(key)) || typeof node.id !== "number" ||
      !Number.isSafeInteger(node.id) || !numberIn(node.id, 0, 2 ** 31 - 1) || seen.has(node.id) || typeof node.tag !== "string" ||
      node.tag.length > 48 || !plain(node.attrs) || !Array.isArray(node.children) || node.children.length > 1_200) throw new Error("node shape");
    seen.add(node.id);
    const tag = node.tag.toLowerCase();
    const svg = svgParent || tag === "svg";
    const show = visible && (svg ? svgTags.has(tag) : level === 0 || htmlTags.has(tag));
    const pairs = Object.entries(node.attrs);
    if (pairs.length > 32) throw new Error("attribute budget");
    const attrs = new Map<string, string>();
    let style: string | undefined;
    for (const [name, value] of pairs) {
      if (typeof value !== "string" || name.length > 64 || value.length > maxField) throw new Error("attribute shape");
      budget.text += name.length + value.length;
      if (!show) continue;
      const key = name.toLowerCase();
      if (key === "style") {
        style = value;
        continue;
      }
      const allowed = attrValue(tag, svg, key, value);
      if (allowed !== undefined) attrs.set(svg ? (svgCase.get(key) ?? key) : key, allowed);
    }
    let canvas: CanvasCommand[] | undefined;
    if (tag === "canvas" && !svg) {
      const width = dimension(node.attrs.width, 300, 1_024);
      const height = dimension(node.attrs.height, 150, 768);
      const pixels = width * height;
      budget.canvases++;
      budget.pixels += pixels;
      if (budget.canvases > 8 || budget.pixels > 1_572_864) throw new Error("canvas pixels");
      attrs.set("width", String(width));
      attrs.set("height", String(height));
      canvas = canvasProjection(node.canvas, pixels, budget);
    } else if (node.canvas !== undefined) throw new Error("canvas attachment");

    if (node.value !== undefined) {
      if (typeof node.value !== "string" || node.value.length > maxField) throw new Error("value shape");
      budget.text += node.value.length;
    }
    if (node.checked !== undefined && typeof node.checked !== "boolean") throw new Error("checked shape");
    if (!svg && editing.has(tag)) attrs.set("autocomplete", "off");
    if (!svg && (tag === "input" || tag === "textarea")) {
      attrs.set("spellcheck", "false");
      attrs.set("autocorrect", "off");
      attrs.set("autocapitalize", "none");
    }
    if (tag === "input") {
      if (node.attrs.type !== undefined && !attrs.has("type")) attrs.set("disabled", "");
      const name = node.attrs.name;
      if (attrs.get("type") === "radio" && typeof name === "string" && name) attrs.set("name", `yc-radio-${name.slice(0, 128)}`);
      if (attrs.get("type") === "text" || attrs.get("type") === "search" || !attrs.has("type")) {
        if (!attrs.has("maxlength")) attrs.set("maxlength", String(maxField));
      }
    }
    if (tag === "form") attrs.set("autocomplete", "off");
    const children: SurfaceNode[] = [];
    for (const child of node.children) {
      const projected = project(child, level + 1, svg, show);
      if (projected !== null) children.push(projected);
    }
    if (!show) return null;
    return { id: node.id, tag, svg, attrs, children, ...(style === undefined ? {} : { style }),
      ...(typeof node.value === "string" && editing.has(tag) ? { value: node.value } : {}),
      ...(typeof node.checked === "boolean" && tag === "input" ? { checked: node.checked } : {}),
      ...(canvas === undefined ? {} : { canvas }) };
  }

  const root = project(input.root, 0, false, true);
  if (!root || typeof root === "string" || budget.text > 196_608) throw new Error("frame budget");
  return { root, styles: input.styles as string[] };
}

type LiveElement = { element: HTMLElement | SVGElement; spec: SurfaceElement };

function resetCanvas(canvas: HTMLCanvasElement) {
  // Setting a dimension resets the bitmap, path, and context state, even if its value stays the same.
  const width = canvas.width;
  canvas.width = width;
}

function paint(canvas: HTMLCanvasElement, commands: CanvasCommand[], previous: CanvasCommand[], resized: boolean) {
  let start = 0;
  if (!resized) {
    const prefix = previous.length <= commands.length && previous.every((command, i) => {
      const next = commands[i];
      return next && next.length === command.length && command.every((arg, j) => arg === next[j]);
    });
    if (prefix) start = previous.length;
    else resetCanvas(canvas);
  }
  if (start === commands.length) return resized || previous.length !== commands.length;
  const context = canvas.getContext("2d");
  if (!context) throw new Error("canvas unavailable");
  for (let i = start; i < commands.length; i++) {
    const command = commands[i];
    if (!command) continue;
    const [name, ...args] = command;
    switch (name) {
      case "reset": resetCanvas(canvas); break;
      case "set": Reflect.set(context, args[0] as string, args[1]); break;
      case "setLineDash": context.setLineDash(args as number[]); break;
      default: {
        // commandAllowed has already checked both the method and its scalar argument signature.
        const method: unknown = Reflect.get(context, name as string);
        if (typeof method !== "function") throw new Error("canvas method unavailable");
        Reflect.apply(method, context, args);
      }
    }
  }
  return true;
}

type CanvasImage = { image: HTMLImageElement; url: string; encoding: boolean };

function createSurface(doc: Document, emit: (event: HtmlEvent) => void, fail: () => void) {
  const view = doc.defaultView;
  if (!view || !doc.body || !doc.head) throw new Error("frame document unavailable");
  const constructors = view;
  const body = doc.body;
  const create = doc.createElement.bind(doc);
  const createSvg = doc.createElementNS.bind(doc);
  const text = doc.createTextNode.bind(doc);
  const sheet = create("style");
  doc.head.append(sheet);
  const scratch = create("span").style;
  const ids = new WeakMap<Element, number>();
  const bitmaps = new Map<HTMLCanvasElement, CanvasImage>();
  const pendingBitmaps = new Set<HTMLCanvasElement>();
  let encodings = 0;
  let elements = new Map<number, LiveElement>();
  let bodySpec: SurfaceElement | undefined;
  let previousStyles: string[] = [];
  let patching = false;
  const lastMove = new Map<string, number>();
  const subscriptions = new view.AbortController();
  const options = { capture: true, signal: subscriptions.signal };

  function dropBitmap(canvas: HTMLCanvasElement, bitmap: CanvasImage) {
    bitmaps.delete(canvas);
    pendingBitmaps.delete(canvas);
    if (bitmap.url) constructors.URL.revokeObjectURL(bitmap.url);
    bitmap.image.removeAttribute("src");
  }

  function publishBitmaps() {
    // This no-script document uses canvas fallback content. Only our own bounded raster gets a Blob URL.
    for (const canvas of pendingBitmaps) {
      if (encodings >= 2) break;
      const bitmap = bitmaps.get(canvas);
      if (!bitmap || bitmap.encoding) continue;
      encodings++;
      bitmap.encoding = true;
      pendingBitmaps.delete(canvas);
      canvas.toBlob((blob) => {
        encodings--;
        bitmap.encoding = false;
        if (bitmaps.get(canvas) === bitmap) {
          if (!blob) { fail(); return; }
          try {
            const next = constructors.URL.createObjectURL(blob);
            if (bitmap.url) constructors.URL.revokeObjectURL(bitmap.url);
            bitmap.url = next;
            bitmap.image.src = next;
          } catch { fail(); return; }
        }
        publishBitmaps();
      }, "image/png");
    }
  }

  for (const type of ["copy", "cut", "paste", "contextmenu", "auxclick", "dragstart", "dragenter", "dragover", "drop", "submit", "reset"]) {
    doc.addEventListener(type, (event) => { event.preventDefault(); event.stopPropagation(); }, options);
  }
  doc.addEventListener("beforeinput", (event) => {
    const { inputType } = event as InputEvent;
    if (/^(?:insertFrom(?:Paste|Drop|Yank)|insertReplacementText|deleteBy(?:Cut|Drag))/u.test(inputType)) event.preventDefault();
  }, options);

  const eventTypes = ["click", "dblclick", "input", "change", "keydown", "keyup", "focusin", "focusout", "pointerdown", "pointermove",
    "pointerup", "pointercancel", "mousedown", "mousemove", "mouseup"];
  for (const type of eventTypes) doc.addEventListener(type, (event) => {
    if (patching || !event.isTrusted) return;
    let target = event.target instanceof view.Element ? event.target : null;
    while (target && !ids.has(target)) target = target.parentElement;
    const id = target && ids.get(target);
    if (id === null || id === undefined || !target?.isConnected) return;
    const input = target instanceof view.HTMLInputElement ? target : null;
    if (input?.disabled || input?.type === "hidden") return;
    if (event.type === "click" && target.closest("summary") && !target.closest("button,input,select,textarea")) event.preventDefault();
    if (event.type === "keydown" && event instanceof view.KeyboardEvent && event.key === "Enter" && input?.form &&
      !buttonTypes.has(input.type) && !event.isComposing) event.preventDefault();

    const report: HtmlEvent = { id, type };
    if (event instanceof view.KeyboardEvent) {
      if (event.isComposing || (event.ctrlKey || event.metaKey || event.altKey) || event.key.length > 48) return;
      report.key = event.key;
    }
    if (event instanceof view.MouseEvent) {
      if (type.endsWith("move")) {
        if (event.timeStamp - (lastMove.get(type) ?? -Infinity) < 30) return;
        lastMove.set(type, event.timeStamp);
      }
      const canvas = target instanceof view.HTMLCanvasElement ? target : undefined;
      const graphic = canvas && bitmaps.get(canvas)?.image;
      const rect = (graphic || target).getBoundingClientRect();
      const x = event.clientX - rect.left;
      const y = event.clientY - rect.top;
      const scaledX = canvas && rect.width > 0 ? x * canvas.width / rect.width : x;
      const scaledY = canvas && rect.height > 0 ? y * canvas.height / rect.height : y;
      if (numberIn(scaledX) && numberIn(scaledY)) { report.x = scaledX; report.y = scaledY; }
      report.buttons = event.buttons & 31;
    }
    if (type === "input" || type === "change") {
      if (event instanceof view.InputEvent && /^(?:insertFrom(?:Paste|Drop|Yank)|insertReplacementText)/u.test(event.inputType)) return;
      const control = input ?? (target instanceof view.HTMLTextAreaElement || target instanceof view.HTMLSelectElement ? target : null);
      if (control) report.value = control.value.slice(0, maxField);
    }
    if (input && (input.type === "checkbox" || input.type === "radio") && (type === "click" || type === "input" || type === "change")) report.checked = input.checked;
    emit(report);
  }, options);

  function updateAttrs(element: HTMLElement | SVGElement, spec: SurfaceElement, old?: SurfaceElement) {
    for (const name of old?.attrs.keys() ?? []) if (!spec.attrs.has(name)) element.removeAttribute(name);
    for (const [name, value] of spec.attrs) if (old?.attrs.get(name) !== value) element.setAttribute(name, value);
    if (old?.style !== spec.style) {
      element.removeAttribute("style");
      if (spec.style) {
        scratch.cssText = spec.style;
        for (const [name, value, priority] of declarations(scratch)) element.style.setProperty(name, value, priority);
      }
    }
  }

  function update(raw: HtmlFrame) {
    const { root, styles } = projectFrame(raw);
    const styleText = sameStrings(previousStyles, styles) ? undefined : restrictedSheet(constructors, styles);
    const next = new Map<number, LiveElement>();
    const active = doc.hasFocus() ? doc.activeElement : null;
    patching = true;
    try {
      if (styleText !== undefined) sheet.textContent = styleText;
      previousStyles = styles;
      ids.set(body, root.id);
      updateAttrs(body, root, bodySpec);
      bodySpec = root;

      const children = (parent: HTMLElement | SVGElement, nodes: readonly SurfaceNode[]) => {
        let before = parent.firstChild;
        for (const spec of nodes) {
          if (typeof spec === "string") {
            if (before?.nodeType === constructors.Node.TEXT_NODE) {
              if (before.nodeValue !== spec) before.nodeValue = spec;
              before = before.nextSibling;
            } else parent.insertBefore(text(spec), before);
            continue;
          }
          const found = elements.get(spec.id);
          const reuse = found?.spec.tag === spec.tag && found.spec.svg === spec.svg ? found : undefined;
          const element = reuse?.element ?? (spec.svg ? createSvg(svgNamespace, spec.tag) as SVGElement : create(spec.tag));
          ids.set(element, spec.id);
          next.set(spec.id, { element, spec });
          if (element !== before) parent.insertBefore(element, before);
          updateAttrs(element, spec, reuse?.spec);
          if (!spec.canvas) children(element, spec.children);
          if (element instanceof constructors.HTMLInputElement && spec.checked !== undefined && element.checked !== spec.checked) element.checked = spec.checked;
          if ((element instanceof constructors.HTMLInputElement || element instanceof constructors.HTMLTextAreaElement || element instanceof constructors.HTMLSelectElement) &&
            spec.value !== undefined && element.value !== spec.value) {
            const editable = element instanceof constructors.HTMLSelectElement ? undefined : element;
            const selection = editable === active && editable?.selectionStart !== null
              ? [editable?.selectionStart, editable?.selectionEnd, editable?.selectionDirection] as const : undefined;
            element.value = spec.value;
            if (selection && selection[0] != null && selection[1] != null) editable?.setSelectionRange(selection[0], selection[1], selection[2] ?? undefined);
          }
          if (element instanceof constructors.HTMLCanvasElement && spec.canvas) {
            let bitmap = bitmaps.get(element);
            if (!bitmap) {
              const image = create("img");
              image.alt = "";
              image.draggable = false;
              image.style.cssText = "display:block!important;inline-size:100%!important;block-size:100%!important;pointer-events:none!important;user-select:none!important";
              image.addEventListener("error", () => {
                if (bitmaps.get(element)?.image === image && image.hasAttribute("src")) fail();
              }, { signal: subscriptions.signal });
              bitmap = { image, url: "", encoding: false };
              bitmaps.set(element, bitmap);
              element.append(image);
            }
            const resized = reuse?.spec.attrs.get("width") !== spec.attrs.get("width") ||
              reuse?.spec.attrs.get("height") !== spec.attrs.get("height");
            if (resized) {
              bitmap.image.setAttribute("width", String(element.width));
              bitmap.image.setAttribute("height", String(element.height));
            }
            if (paint(element, spec.canvas, reuse?.spec.canvas ?? [], resized)) pendingBitmaps.add(element);
          }
          before = element.nextSibling;
        }
        while (before) {
          const sibling = before.nextSibling;
          parent.removeChild(before);
          before = sibling;
        }
      };
      children(body, root.children);
      elements = next;
      for (const [canvas, bitmap] of bitmaps) if (!canvas.isConnected) dropBitmap(canvas, bitmap);
      publishBitmaps();
      if (active instanceof constructors.HTMLElement && active !== body && active.isConnected && doc.activeElement !== active) active.focus({ preventScroll: true });
    } finally {
      patching = false;
    }
  }

  return { doc, update, close: () => {
    subscriptions.abort();
    elements.clear();
    for (const [canvas, bitmap] of bitmaps) dropBitmap(canvas, bitmap);
    body.replaceChildren();
    for (const name of bodySpec?.attrs.keys() ?? []) body.removeAttribute(name);
    body.removeAttribute("style");
    sheet.remove();
  } };
}

export function HtmlSurface({ frame, onEvent, onError }: { frame: HtmlFrame; onEvent: (event: HtmlEvent) => void; onError: () => void }) {
  const iframe = useRef<HTMLIFrameElement>(null);
  const latest = useRef({ frame, onEvent, onError });
  const apply = useRef<((frame: HtmlFrame) => void) | null>(null);

  useLayoutEffect(() => {
    latest.current = { frame, onEvent, onError };
  }, [frame, onEvent, onError]);

  useLayoutEffect(() => {
    const host = iframe.current;
    if (!host) return;
    let failed = false;
    let surface: ReturnType<typeof createSurface> | undefined;
    let applied: HtmlFrame | undefined;
    let resize: ResizeObserver | undefined;
    const view = host.ownerDocument.defaultView;
    let pending = 0;
    const stopSizing = () => {
      resize?.disconnect();
      if (pending) view?.cancelAnimationFrame(pending);
    };
    const fail = () => {
      if (failed) return;
      failed = true;
      stopSizing();
      surface?.close();
      apply.current = null;
      latest.current.onError();
    };
    const attach = () => {
      if (failed) return;
      try {
        const doc = host.contentDocument;
        if (surface) {
          if (surface.doc !== doc) fail();
          return;
        }
        // Chromium can expose the srcdoc URL before its parser has created the head and body.
        if (doc?.URL !== "about:srcdoc" || doc.readyState === "loading" || !doc.body ||
          doc.head?.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute("content") !== policy) return;
        surface = createSurface(doc, (event) => latest.current.onEvent(event), fail);
        // Read only the projected document. Measuring the document element would
        // include the old viewport height and prevent a short app from shrinking.
        if (view?.ResizeObserver) {
          let measuredFrame: HtmlFrame | undefined;
          let width = 0;
          resize = new view.ResizeObserver(() => {
            if (pending || failed) return;
            pending = view.requestAnimationFrame(() => {
              pending = 0;
              if (!host.isConnected || !host.clientWidth || doc !== host.contentDocument) return;
              // Viewport-relative guest styles can react to our own height change.
              if (measuredFrame === applied && width === host.clientWidth) return;
              measuredFrame = applied;
              width = host.clientWidth;
              const body = doc.body;
              const height = Math.ceil(body.offsetTop + Math.max(body.offsetHeight, body.scrollHeight));
              if (height > 0 && host.style.blockSize !== height + "px") host.style.blockSize = height + "px";
            });
          });
          resize.observe(doc.body, { box: "border-box" });
        }
        apply.current = (next) => {
          if (next === applied) return;
          try { surface?.update(next); applied = next; } catch { fail(); }
        };
        apply.current(latest.current.frame);
      } catch {
        fail();
      }
    };
    host.addEventListener("load", attach);
    const watchdog = host.ownerDocument.defaultView?.setTimeout(() => { if (!surface) fail(); }, 4_000);
    attach();
    return () => {
      if (watchdog !== undefined) host.ownerDocument.defaultView?.clearTimeout(watchdog);
      host.removeEventListener("load", attach);
      stopSizing();
      surface?.close();
      apply.current = null;
    };
  }, []);

  useLayoutEffect(() => { apply.current?.(frame); }, [frame]);

  return <iframe ref={iframe} title={"\u4ea4\u4e92\u5e94\u7528"} sandbox="allow-same-origin" referrerPolicy="no-referrer" srcDoc={srcDoc}
    style={{ display: "block", inlineSize: "100%", maxInlineSize: "100%", minBlockSize: "3rem",
      maxBlockSize: "clamp(16rem, 55vh, 28rem)", border: 0 }} />;
}
