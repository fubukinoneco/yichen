import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, type ReactNode } from "react";
import { ConversationExpression } from "../src/ai/expression/document.js";
import { savePlot } from "../src/ai/expression/save-plot.js";
import { visualEntries } from "../src/ai/expression/visual.js";

const entry = (type: string) => visualEntries.find((candidate) => candidate.type === type)!;
function accepted(type: string, input: Record<string, unknown>) {
  const result = entry(type).parse({ type, ...input });
  assert.ok(result, `valid ${type} spec`);
  return result;
}

function chartView(type: string, input: Record<string, unknown>) {
  return <ConversationExpression source={JSON.stringify({ type, ...input })} scope={{ identity: "fixture", streaming: false }} index={1} fallback={null} />;
}

function requireNode<T extends Element>(scope: ParentNode, selector: string): T {
  const node = scope.querySelector<T>(selector);
  assert.ok(node, selector);
  return node;
}

async function mount(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const view: NonNullable<Document["defaultView"]> = dom.window;
  const document = view.document;
  const frames = new Map<number, FrameRequestCallback>();
  const observers = new Set<(entries: { isIntersecting: boolean }[]) => void>();
  let nextFrame = 0;
  view.requestAnimationFrame = (callback) => { frames.set(++nextFrame, callback); return nextFrame; };
  view.cancelAnimationFrame = (id) => { frames.delete(id); };
  class Observer {
    constructor(readonly notify: (entries: { isIntersecting: boolean }[]) => void) { }
    observe() { observers.add(this.notify); }
    disconnect() { observers.delete(this.notify); }
  }
  const globals = { window: view, document, Element: view.Element, IntersectionObserver: Observer, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { value, configurable: true });
  const { createRoot } = await import("react-dom/client");
  const container = requireNode<HTMLDivElement>(document, "#root");
  const root = createRoot(container);
  t.after(async () => {
    await act(async () => root.unmount());
    view.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  return {
    view, container, frames, observers,
    render: (node: ReactNode) => act(async () => root.render(node)),
    click: (selector: string) => act(async () => requireNode<HTMLButtonElement>(container, selector).click()),
    key: (element: Element, key: string) => act(async () => { element.dispatchEvent(new view.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })); }),
    choose: async (name: string) => {
      const chart = requireNode<HTMLElement>(container, ".yc-expression-visual");
      await act(async () => { chart.dispatchEvent(new view.KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true, cancelable: true })); });
      const command = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((item) => item.textContent === name);
      assert.ok(command, name);
      await act(async () => command.click());
    },
    change: (selector: string, value: string) => act(async () => {
      const field = requireNode<HTMLInputElement>(container, selector);
      Object.getOwnPropertyDescriptor(view.HTMLInputElement.prototype, "value")!.set!.call(field, value);
      field.dispatchEvent(new view.Event("input", { bubbles: true }));
    }),
    step: (now: number) => act(async () => {
      const old = [...frames.values()];
      frames.clear();
      for (const run of old) run(now);
    }),
    visible: (isIntersecting: boolean) => act(async () => { for (const notify of observers) notify([{ isIntersecting }]); }),
  };
}

test("declared visual examples are valid and numeric / primitive schemas fail closed locally", () => {
  assert.deepEqual(visualEntries.map(({ type }) => type), ["bar", "line", "pie", "scatter", "function", "drawing"]);
  for (const item of visualEntries) assert.ok(item.parse(item.example), item.type);
  const dot = { type: "circle", cx: 30, cy: 40, r: 8 };
  const invalid: Array<[string, Record<string, unknown>]> = [
    ["bar", { values: { a: Infinity } }], ["bar", { values: { a: "5" } }], ["bar", { values: { a: 2e12 } }],
    ["line", { values: Array.from({ length: 97 }, (_, index) => [String(index), index]) }],
    ["pie", { values: { a: -1, b: 10 } }], ["pie", { values: { a: 0 } }],
    ["scatter", { points: [[1, 2, {}]] }], ["scatter", { points: [[1, 2, "a", 4]] }],
    ["function", { expression: "x * 2" }], ["function", { expression: ["constructor", "x"] }],
    ["function", { expression: ["sin", "x", 2] }], ["function", { expression: "x", domain: [3, -3] }],
    ["function", { expression: "x", range: [0, 0] }],
    ["drawing", { elements: [{ type: "image", href: "https://validation.invalid/image" }] }],
    ["drawing", { elements: [{ ...dot, fill: "url(https://validation.invalid/image)" }] }],
    ["drawing", { elements: [{ ...dot, fill: "#000\n" }] }],
    ["drawing", { elements: [{ ...dot, onClick: "hostCommand()" }] }],
    ["drawing", { elements: [{ type: "path", commands: [["M", 20, 30], ["A", 8, 9]] }] }],
    ["drawing", { elements: [dot], duration: 30_001 }], ["drawing", { elements: [dot], size: [32, 512] }],
    ["drawing", { elements: Array.from({ length: 17 }, () => ({ ...dot, motion: { translate: [10, 0] } })) }],
  ];
  let deep: unknown = "x";
  for (let index = 0; index < 14; index++) deep = ["neg", deep];
  invalid.push(["function", { expression: deep }]);
  for (const [type, data] of invalid) assert.equal(entry(type).parse({ type, ...data }), null, `${type}: ${JSON.stringify(data)}`);
});

test("data charts keep exact ordered values when filtering, reading by keyboard, and switching to a table", async (t) => {
  const { container, view, render, choose, change, key } = await mount(t);
  const input = { values: [["乙", -2], ["甲", 5], ["丙", 0]], unit: "分" };
  assert.match(accepted("bar", input).summary, /乙：-2 分；甲：5 分；丙：0 分/u);
  await render(chartView("bar", input));
  assert.equal(container.querySelector("button, input, .yc-expression-visual__count"), null);
  const first = requireNode<SVGGElement>(container, '[data-mark="0"]');
  const second = requireNode<SVGGElement>(container, '[data-mark="1"]');
  assert.deepEqual([...container.querySelectorAll(".yc-expression-visual__values > span")].map((node) => [node.textContent, node.getAttribute("data-below")]),
    [["-2", "true"], ["5", "false"], ["0", "false"]]);
  assert.equal(first.getAttribute("tabindex"), "0");
  assert.equal(second.getAttribute("tabindex"), "-1");
  await act(async () => first.focus());
  await key(first, "ArrowRight");
  assert.equal(view.document.activeElement, second);
  await key(second, "Enter");
  assert.equal(requireNode(container, "output").textContent, "甲：5 分");
  assert.equal(second.getAttribute("aria-pressed"), "true");
  await choose("查看数据表");
  assert.equal(container.querySelector("svg[data-expression-plot]"), null);
  assert.deepEqual([...container.querySelectorAll("tbody th")].map((node) => node.textContent), ["乙", "甲", "丙"]);
  assert.equal(requireNode(container, 'tr[data-row-selected="true"] th').textContent, "甲");
  await choose("筛选数据");
  const search = requireNode(container, 'input[type="search"]');
  assert.equal(view.document.activeElement, search);
  await change('input[type="search"]', "乙");
  assert.deepEqual([...container.querySelectorAll("tbody td")].map((node) => node.textContent), ["-2"]);
  await choose("返回图表");
  assert.deepEqual([...container.querySelectorAll("[data-mark]")].map((node) => node.getAttribute("data-mark")), ["0"]);
  await change('input[type="search"]', "不存在");
  assert.match(container.textContent ?? "", /无匹配数据/u);
  await key(search, "Escape");
  assert.equal(container.querySelector('input[type="search"]'), null);
  assert.equal(container.querySelectorAll("[data-mark]").length, 3);
  assert.equal(view.document.activeElement, requireNode(container, ".yc-expression-visual"));
});

test("categorical paint stays tied to labels across reorder, filter and table, ignoring arbitrary CSS", async (t) => {
  const { container, render, choose, change } = await mount(t);
  const values = [["青组", 6], ["红组", 5], ["蓝组", 7], ["基线", 8], ["原型", 12], ["复核", 13]];
  const colors = JSON.parse('{"基线":"jade","青组":"url(https://validation.invalid/color)","原型":"#000","复核":"__proto__"}');
  const paints = () => Object.fromEntries([...container.querySelectorAll<SVGGElement>("[data-mark]")].map((node) =>
    [node.getAttribute("aria-label")!.split("：")[0], node.dataset.tone]));
  await render(chartView("bar", { values, colors }));
  const initial = paints();
  assert.deepEqual(initial, { 青组: "teal", 红组: "red", 蓝组: "blue", 基线: "jade", 原型: "violet", 复核: "amber" });
  assert.doesNotMatch(container.innerHTML, /validation\.invalid|__proto__|#000/u);
  assert.equal(container.querySelector(".yc-expression-visual__values"), null, "a dense chart omits direct values");
  await choose("筛选数据");
  await change('input[type="search"]', "蓝组");
  assert.deepEqual(paints(), { 蓝组: "blue" });
  assert.deepEqual([...container.querySelectorAll(".yc-expression-visual__x-ticks span")].map((node) => node.textContent), ["蓝组"]);
  await choose("查看数据表");
  assert.equal(requireNode<HTMLElement>(container, "tbody th span").style.getPropertyValue("--yc-chart-tone"), "var(--yc-chart-blue)");
  await render(null);
  await render(chartView("bar", { values: [...values].reverse(), colors }));
  assert.deepEqual(paints(), initial);
  assert.equal(requireNode(container, '[data-mark="0"]').getAttribute("aria-label"), "复核：13");
});

test("line gaps and pie proportions are not fabricated by filtering, and scatter exposes both coordinates", async (t) => {
  const { container, render, choose, change } = await mount(t);
  await render(chartView("line", { values: [["Keep first", 2], ["Ignore", -1], ["Keep last", 4]], color: "indigo" }));
  assert.match(requireNode(container, "[data-expression-plot] path").getAttribute("d")!, /L/u);
  assert.deepEqual([...container.querySelectorAll<SVGGElement>("[data-mark]")].map((node) => node.dataset.tone), ["indigo", "indigo", "indigo"]);
  await choose("筛选数据");
  await change('input[type="search"]', "keep");
  assert.doesNotMatch(requireNode(container, "[data-expression-plot] path").getAttribute("d")!, /L/u);
  await render(null);
  await render(chartView("pie", { values: { 甲: 4, 乙: 6, 丙: 0 } }));
  const angle = requireNode(container, '[data-mark="1"] path').getAttribute("d");
  const tone = requireNode<SVGGElement>(container, '[data-mark="1"]').dataset.tone;
  await choose("筛选数据");
  await change('input[type="search"]', "乙");
  assert.equal(requireNode(container, '[data-mark="1"] path').getAttribute("d"), angle);
  assert.match(requireNode(container, "ol").textContent ?? "", /乙60%/u);
  assert.equal(requireNode<HTMLElement>(container, "[data-plot-swatch]").style.getPropertyValue("--yc-chart-tone"), `var(--yc-chart-${tone})`);
  await render(null);
  await render(chartView("scatter", { points: [[2, 4.125, "点 A"]], xLabel: "距离", yLabel: "时间" }));
  await choose("查看数据表");
  assert.deepEqual([...container.querySelectorAll("thead th")].map((node) => node.textContent), ["点", "距离", "时间"]);
  assert.deepEqual([...container.querySelectorAll("tbody td")].map((node) => node.textContent), ["2", "4.125"]);
});

test("function samples and local x cursor use the same bounded evaluator, with no false line through 1/x at zero", async (t) => {
  const { container, render, change } = await mount(t);
  await render(accepted("function", { expression: ["/", 1, "x"], domain: [-3, 3], range: [-4, 4] }).render());
  const path = requireNode(container, "[data-expression-plot] path").getAttribute("d")!;
  assert.equal(path.match(/M/g)?.length, 2);
  assert.doesNotMatch(path, /Infinity|NaN/u);
  assert.match(requireNode(container, "output").textContent ?? "", /x = 0；y = 无有限值/u);
  await change('input[type="range"]', "2.5");
  assert.match(requireNode(container, "output").textContent ?? "", /x = 2.5；y = 0.4/u);
  await change('input[type="range"]', "0.05");
  assert.match(requireNode(container, "output").textContent ?? "", /y = 20（超出纵轴范围）/u);
});

test("drawing text remains literal and animation is manual, suspendable, resettable and cleaned on close", async (t) => {
  const { container, render, click, frames, step, visible, observers } = await mount(t);
  const drawing = accepted("drawing", { duration: 1_000, size: [240, 140], elements: [
    { type: "circle", cx: 40, cy: 60, r: 16, motion: { translate: [160, 0] } },
    { type: "text", x: 10, y: 119, text: "<script>字面文本</script>" },
    { type: "path", commands: [["M", 30, 80], ["Q", 130, 82, 210, 80]] },
  ] });
  await render(drawing.render());
  const group = requireNode(container, "[data-expression-plot] > g");
  assert.equal(container.querySelector("script, foreignObject, image, [href]"), null);
  assert.equal(requireNode(container, "[data-expression-plot] text").textContent, "<script>字面文本</script>");
  assert.equal(frames.size, 0);
  await click('button[aria-label="播放"]');
  await step(100);
  await step(350);
  assert.match(group.getAttribute("transform") ?? "", /translate\(40 0\)/u);
  await visible(false);
  assert.equal(frames.size, 0);
  await visible(true);
  await step(2_000);
  assert.match(group.getAttribute("transform") ?? "", /translate\(40 0\)/u);
  await step(2_250);
  assert.match(group.getAttribute("transform") ?? "", /translate\(80 0\)/u);
  await click('button[aria-label="暂停"]');
  assert.equal(frames.size, 0);
  await click('button[aria-label="复位"]');
  assert.equal(group.hasAttribute("transform"), false);
  await click('button[aria-label="播放"]');
  await render(null);
  assert.equal(frames.size, 0);
  assert.equal(observers.size, 0);
});

test("PNG export snapshots only the marked chart, resolves themed paint and legend, and requires a native save receipt", async (t) => {
  const { container, view, render } = await mount(t);
  await render(accepted("pie", { values: { 甲: 1, 乙: 3 } }).render());
  const svg = requireNode<SVGSVGElement>(container, "svg[data-expression-plot]");
  const frame = requireNode<HTMLElement>(container, "[data-plot-frame]");
  const owner = requireNode<HTMLElement>(container, ".yc-expression-visual");
  const plotPath = requireNode<SVGPathElement>(svg, "path");
  plotPath.style.fill = "rgb(101, 30, 128)";
  plotPath.setAttribute("onload", "forbidden()");
  owner.style.setProperty("--color-surface-content", "#16222b");
  frame.getBoundingClientRect = () => new view.DOMRect(10, 20, 400, 180);
  svg.getBoundingClientRect = () => new view.DOMRect(10, 20, 180, 180);
  for (const label of frame.querySelectorAll<HTMLElement>("[data-plot-label]")) label.getBoundingClientRect = () => new view.DOMRect(200, 40, 48, 22);

  let markup = "";
  const liveLabel = requireNode(frame, "li > span:nth-child(2)");
  Object.defineProperty(view, "Image", { configurable: true, value: class {
    src = "";
    async decode() {
      markup = decodeURIComponent(this.src.split(",").slice(1).join(","));
      liveLabel.textContent = "解码期间变化";
    }
  } });
  const backgrounds: string[] = [];
  const labels: string[] = [];
  const pixels = [137, 80, 78, 71, 13, 10, 26, 10];
  const context = {
    fillStyle: "", setTransform: () => {}, drawImage: () => {},
    fillRect() { backgrounds.push(this.fillStyle); },
    fillText(text: string) { labels.push(text); },
    measureText(text: string) { return { width: 7 * text.length }; },
  };
  Object.defineProperty(view.HTMLCanvasElement.prototype, "getContext", { configurable: true, value: () => context });
  view.HTMLCanvasElement.prototype.toBlob = (callback: BlobCallback) => callback(new Blob([new Uint8Array(pixels)], { type: "image/png" }));
  let requested = 0;
  let status = "saved";
  let size = pixels.length;
  mockIPC((command, args) => {
    requested++;
    assert.equal(command, "system_file_picker_save_file");
    const { request } = args as { request: { command: string; command_id: string; protocol_version: unknown; trace: unknown; payload: unknown } };
    assert.equal(request.command, "system_file_picker.save_file");
    assert.deepEqual(request.payload, { component_scope: null, file: { suggested_name: "会话图形.png", format: "png", mime_type: "image/png", bytes: pixels } });
    return { ...request, outcome: { status: "succeeded", data: { status, size_bytes: size } } };
  });
  try {
    await savePlot(svg);
    assert.doesNotMatch(markup, /onload|forbidden|<foreignObject|href=/u);
    assert.match(markup, /fill: rgb\(101, 30, 128\)/u);
    assert.equal(backgrounds[0], "#16222b");
    assert.deepEqual(labels, ["1", "甲", "25%", "2", "乙", "75%"]);
    assert.equal(liveLabel.textContent, "解码期间变化");
    assert.equal(requested, 1);
    status = "cancelled";
    await savePlot(svg);
    assert.equal(requested, 2);
    status = "saved";
    size++;
    await assert.rejects(savePlot(svg), /未能确认图像已保存/u);
    assert.equal(requested, 3);
    svg.append(view.document.createElementNS(svg.namespaceURI, "foreignObject"));
    await assert.rejects(savePlot(svg), /不支持的图元/u);
    assert.equal(requested, 3);
    svg.remove();
    await assert.rejects(savePlot(svg), /可见图形/u);
    assert.equal(requested, 3);
  } finally { clearMocks(); }
});
