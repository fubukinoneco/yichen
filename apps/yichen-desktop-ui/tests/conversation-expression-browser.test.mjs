import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";

const block = (value) => ["```yc1", JSON.stringify(value), "```"].join("\n");
const after = "这些表达都留在正文中，后续说明仍可继续阅读。";
const titles = ["小组平均得分", "各科目标分", "复习进度", "练习量占比", "目标合计", "接近律间距", "抛物线取样", "点沿路径移动"];
const prompt = "把小组得分、复习目标和示意图放在同一条回复里。";
const answer = [
  "## 小组练习复盘",
  "三组采用同一评分标准。蓝组平均分最高，青组居中。",
  block({ type: "bar", title: titles[0], values: [["青组", 72], ["红组", 58], ["蓝组", 86]], unit: "分" }),
  "## 三科复习目标",
  "先看分数，再检查调整后的合计。不同科目的满分并不相同。",
  block({ type: "bar", title: titles[1], values: { 政治: 75, 英语: 55, 教育学综合311: 240 }, unit: "分" }),
  block({ type: "line", title: titles[2], values: { 周一: 61, 周二: 74, 周三: 70, 周四: 88 }, unit: "%", color: "indigo" }),
  block({ type: "pie", title: titles[3], values: { 青组: 12, 红组: 8, 蓝组: 20 }, unit: "件" }),
  block({ type: "sum", title: titles[4], inputs: [["政治", 75, 0, 100], ["英语", 55, 0, 100], ["教育学综合", 240, 0, 300]], target: 370, unit: "分" }),
  "## 改变点的分组与图形位置",
  block({ type: "experiment", title: titles[5], inputs: [["row", "行距", 20, 12, 64, 1], ["col", "列距", 52, 12, 64, 1]],
    views: [{ type: "dots", rows: 4, columns: 5, rowGap: ["var", "row"], columnGap: ["var", "col"] }] }),
  String.raw`函数公式 \(y=x^2+1\) 与下面的有界函数图使用相同的数学关系。`,
  block({ type: "function", title: titles[6], expression: ["+", ["^", "x", 2], 1], domain: [-3, 3] }),
  block({ type: "drawing", title: titles[7], size: [360, 180], duration: 1800, elements: [
    { type: "line", x1: 45, y1: 100, x2: 315, y2: 100, stroke: "muted" },
    { type: "circle", cx: 60, cy: 90, r: 18, fill: "blue", motion: { translate: [240, 0] } },
    { type: "text", x: 180, y: 145, anchor: "middle", size: 21, text: "静态图注" },
  ] }),
  String.raw`\[\sum_{i=1}^{3}a_i=370\]`,
  after,
].join("\n\n");

const fixture = `
  import { createRoot } from "react-dom/client";
  import { mockIPC } from "@tauri-apps/api/mocks";
  import "./apps/yichen-desktop-ui/src/design/tokens.css";
  import "./apps/yichen-desktop-ui/src/styles.css";
  import "./apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css";
  import "./apps/yichen-desktop-ui/src/modules/conversation/interactive-conversation.css";
  import { initialAiFloatingState } from "./apps/yichen-desktop-ui/src/ai/ai-floating-state.js";
  import { AiConversationSurface } from "./apps/yichen-desktop-ui/src/ui/ai-floating-layer.js";
  import { InteractiveMessages } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-messages.js";
  import { interactiveCompletedRounds } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-rounds.js";
  import { interactiveTurnKey } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-transcript.js";
  import { applyColorTheme, resolveColorScheme } from "./apps/yichen-desktop-ui/src/design/color-themes.js";
  import { defaultVisualPreferences } from "./apps/yichen-desktop-ui/src/design/visual-preferences.js";
  import { useVisualPreferenceStyle } from "./apps/yichen-desktop-ui/src/design/visual-preference-style.js";
  const qa = window.expressionQa = { reads: [], saves: [] };
  mockIPC((command, args) => {
    qa.reads.push(command);
    if (command === "beichen_visible_text_subscribe" && host === "beichen" && args.workspaceId === workspaceId && args.sessionId === sessionId) return null;
    if (command !== "system_file_picker_save_file") throw new Error("Unexpected fixture IPC: " + command);
    const request = args.request;
    qa.saves.push(request);
    return { ...request, outcome: { status: "succeeded", data: { status: "saved", size_bytes: request.payload.file.bytes.length } } };
  });
  const url = new URL(location.href);
  const theme = url.searchParams.get("theme");
  const host = url.searchParams.get("host");
  const preferences = applyColorTheme(defaultVisualPreferences, theme);
  const text = ${JSON.stringify(answer)}, prompt = ${JSON.stringify(prompt)};
  const workspaceId = "a".repeat(32), sessionId = "b".repeat(32), requestId = "fixture";
  const archive = (role, body) => ({ id: requestId + ":" + role, requestId, role,
    nativePublicBody: role === "assistant", attachments: [], blocks: [{ kind: "text", text: body }], createdAtUnixMs: 1 });
  const native = { ...initialAiFloatingState, open: true, conversationView: "conversation", historyScope: "chart-fixture-owner",
    assistantName: "北辰", activeSessionId: sessionId, messages: [archive("user", prompt), archive("assistant", text)] };
  const activityContext = { projection: { schema_version: 1, surface: { kind: "full_page", surface_id: "conversation", title: "会话" },
    workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] };
  const noop = async () => {};
  function Beichen() {
    return <AiConversationSurface state={native} activityContext={activityContext} dispatch={() => {}}
      nativeSessionVerified visibleConversationContext={{ workspaceId, ownership: undefined }} richMediaEnabled={false}
      onSend={noop} onVoiceCaptured={noop} onRespondInteraction={noop} onLoadOlderMessages={noop}
      onRefreshAppearance={noop} onCancel={noop} onPickAttachments={noop} onDropPaths={noop}
      onRemoveAttachment={noop} onSaveAttachment={noop} />;
  }
  const turn = { turn_id: "4".repeat(32), turn_epoch: "e".repeat(32) };
  const row = (n, body, role) => {
    const id = String(n).repeat(32);
    return { kind: "message", key: "message/" + id, message: { ...turn, message_id: id, role, text: body, complete: true,
      nextPart: 1, attachmentIds: [], ...(role === "assistant" ? { item_id: id, channel: "final_answer" } : {}) } };
  };
  const rows = [row(1, prompt, "user"), row(2, text, "assistant")];
  const turns = new Map([[interactiveTurnKey(turn), { ...turn, state: "completed", code: null, final_item_id: "2".repeat(32) }]]);
  function Workbench() {
    return <InteractiveMessages rows={rows} turns={turns} rounds={interactiveCompletedRounds(rows, turns)}
      expressionScope={"chart-fixture-owner/" + workspaceId + "/" + sessionId} />;
  }
  function App() {
    const style = useVisualPreferenceStyle(preferences, null);
    return <main className="ui-next desktop-ui-v2" data-color-scheme={resolveColorScheme(preferences)} data-color-theme={theme} style={style}>
      {host === "beichen" ? <Beichen /> : <Workbench />}
    </main>;
  }
  createRoot(document.getElementById("root")).render(<App />);
`;

const html = `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><link rel="stylesheet" href="/desktop-v2.css">
<style>/* Use the production message surfaces, not the desktop shell's 640px minimum. */
main.ui-next { min-inline-size:0; height:100vh; overflow:auto; margin-inline:auto; padding:12px 16px; max-inline-size:920px; background:var(--color-surface-content); }</style>
</head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>`;

const stage = "https://expression-fixture.invalid";
const exact = { exact: true };
const choose = async (page, target, name, keyboard = false) => {
  if (keyboard) await target.press("Shift+F10");
  else await target.click({ button: "right" });
  await page.getByRole("menu", { name: "图表与互动", ...exact }).getByRole("menuitem", { name, ...exact }).click();
};

async function pixelCounts(page, bytes, colors) {
  return page.evaluate(async ({ base64, colors }) => {
    const blob = new Blob([Uint8Array.from(atob(base64), (character) => character.charCodeAt(0))], { type: "image/png" });
    const bitmap = await createImageBitmap(blob);
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    const expected = colors.map((color) => {
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      return context.getImageData(0, 0, 1, 1).data;
    });
    context.drawImage(bitmap, 0, 0);
    const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
    const counts = colors.map(() => 0);
    for (let i = 0; i < data.length; i += 4) {
      if (data[i + 3] !== 255) continue;
      expected.forEach((pixel, index) => {
        if (Math.abs(data[i] - pixel[0]) <= 2 && Math.abs(data[i + 1] - pixel[1]) <= 2 && Math.abs(data[i + 2] - pixel[2]) <= 2) counts[index]++;
      });
    }
    bitmap.close();
    return colors.map((color, index) => ({ width: canvas.width, height: canvas.height, matchingPixels: counts[index], color }));
  }, { base64: Buffer.from(bytes).toString("base64"), colors });
}

const pixelCount = async (page, bytes, color) => (await pixelCounts(page, bytes, [color]))[0];

async function layout(page) {
  return page.evaluate(() => {
    const markdown = document.querySelector(".conversation-markdown:has(.yc-expression)");
    const body = markdown.getBoundingClientRect();
    const outOfBounds = [...markdown.querySelectorAll(".yc-expression, .yc-expression__view, [data-expression-plot], .yc-expression-visual__values > span, .yc-widget__field, math")].flatMap((item) => {
      const rect = item.getBoundingClientRect();
      if (rect.left >= body.left - 1 && rect.right <= body.right + 1) return [];
      return [{ name: item.getAttribute("aria-label") || item.getAttribute("class"), left: rect.left, right: rect.right }];
    });
    const scrollingViews = [...markdown.querySelectorAll(".yc-expression__view")].map((view) => view.scrollWidth - view.clientWidth);
    const axisOverlap = [...markdown.querySelectorAll(".yc-expression-visual__x-ticks")].flatMap((ticks) => {
      const nodes = [...ticks.children];
      return nodes.flatMap((node, index) => {
        const next = nodes[index + 1];
        const overlap = next ? node.getBoundingClientRect().right - next.getBoundingClientRect().left : 0;
        return overlap > 1 ? [{ between: [node.textContent, next.textContent], overlap }] : [];
      });
    });
    return { viewport: innerWidth, message: body.width, documentWidth: document.documentElement.scrollWidth, outOfBounds, scrollingViews, axisOverlap };
  });
}

async function contrast(page, samples) {
  return page.evaluate((samples) => {
    const probe = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    const bytes = (color) => {
      probe.clearRect(0, 0, 1, 1);
      probe.fillStyle = "transparent";
      probe.fillStyle = color;
      probe.fillRect(0, 0, 1, 1);
      return Array.from(probe.getImageData(0, 0, 1, 1).data);
    };
    const mix = (top, bottom) => top.slice(0, 3).map((value, channel) => value * top[3] / 255 + bottom[channel] * (1 - top[3] / 255));
    const luma = (color) => color.map((channel) => channel / 255).map((channel) => channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4)
      .reduce((value, channel, index) => value + channel * [0.2126, 0.7152, 0.0722][index], 0);
    return samples.map(({ name, selector, paint = "color", minimum = 4.5 }) => {
      const item = document.querySelector(selector);
      if (!item) throw new Error("Missing contrast sample: " + name);
      const ancestry = [];
      for (let ancestor = item; ancestor; ancestor = ancestor.parentElement) {
        const color = bytes(getComputedStyle(ancestor).backgroundColor);
        ancestry.push(color);
        if (color[3] === 255) break;
      }
      const background = ancestry.reverse().reduce((base, layer) => mix(layer, base), [255, 255, 255]);
      const foregroundCss = getComputedStyle(item).getPropertyValue(paint);
      const foreground = mix(bytes(foregroundCss), background);
      const values = [luma(foreground), luma(background)].sort((first, second) => second - first);
      return { name, foreground: foregroundCss, background: background.map(Math.round), minimum, ratio: Number(((values[0] + 0.05) / (values[1] + 0.05)).toFixed(2)) };
    });
  }, samples);
}

async function verify(page, evidence, name, result) {
  const expression = (label) => page.getByRole("group", { name: label, ...exact });
  const [bar, defaults, line, pie, sum, experiment, fn, drawing] = titles.map(expression);
  const barRoot = bar.getByRole("group", { name: "柱状图选项", ...exact });
  const barPlot = bar.locator("[data-expression-plot]");
  const tail = page.getByText(after, exact);
  await tail.waitFor();
  await page.waitForFunction(() => document.querySelectorAll(".yc-math math").length === 2);
  assert.deepEqual(await page.locator(".yc-expression").evaluateAll((views) => views.map((view) => view.getAttribute("aria-label"))),
    titles);
  assert.equal(await tail.evaluate((node) => Boolean([...document.querySelectorAll(".yc-expression")].at(-1).compareDocumentPosition(node) & Node.DOCUMENT_POSITION_FOLLOWING)), true);
  result.layout = await layout(page);
  assert.ok(result.layout.documentWidth <= result.layout.viewport + 1, "document has no horizontal scroll");
  assert.deepEqual(result.layout.outOfBounds, [], "expressions and math need to fit the message");
  assert.ok(result.layout.scrollingViews.every((overflow) => overflow <= 1), "no default expression is horizontally clipped");
  assert.deepEqual(result.layout.axisOverlap, [], "axis labels stay separate");
  result.contrast = await contrast(page, [
    { name: "axis label", selector: ".yc-expression-visual__x-ticks span" },
    { name: "direct bar value", selector: ".yc-expression-visual__values span" },
    { name: "function formula", selector: ".yc-expression-visual__formula" },
    { name: "function value", selector: '[data-visual="function"] output' },
    { name: "sum input", selector: '.yc-widget--sum input[type="number"]' },
    { name: "sum reset icon", selector: ".yc-widget--sum .yc-widget__icon", minimum: 3 },
    { name: "experiment thumb value", selector: ".yc-widget__slider-value" },
    { name: "experiment dots", selector: ".yc-widget__dots circle", paint: "fill", minimum: 3 },
  ]);

  const paints = (view) => view.locator("[data-plot-mark]").evaluateAll((marks) => marks.map((mark) => ({ tone: mark.parentElement.dataset.tone, paint: getComputedStyle(mark).fill })));
  const bars = result.bars = await paints(barPlot);
  assert.deepEqual(bars.map(({ tone }) => tone), ["teal", "red", "blue"]);
  assert.equal(new Set(bars.map(({ paint }) => paint)).size, 3, "named groups use three visibly different paints");
  assert.equal(new Set((await paints(defaults)).map(({ paint }) => paint)).size, 3, "old charts without color options are not monochrome");
  const lineColors = new Set((await paints(line)).map(({ paint }) => paint));
  assert.deepEqual([...lineColors], [await line.locator(".yc-expression-visual__curve").evaluate((node) => getComputedStyle(node).stroke)],
    "the curve and its points share one series color");
  const pieSwatches = (view) => view.locator("[data-plot-swatch]").evaluateAll((items) => items.map((item) => getComputedStyle(item).backgroundColor));
  assert.deepEqual(await pieSwatches(pie), bars.map(({ paint }) => paint), "legend keys match the same categories in both charts");
  assert.deepEqual(await paints(pie), bars, "pie and bars reuse category tones");
  assert.deepEqual(await bar.locator(".yc-expression-visual__values span").allTextContents(), ["72", "58", "86"]);
  assert.equal(await bar.locator("button, input, .yc-expression-visual__count").count(), 0, "idle chart has no toolbar or status strip");
  const frame = bar.locator("[data-plot-frame]");
  const chartPaper = await frame.evaluate((node) => getComputedStyle(node).backgroundColor);
  assert.ok(bars.every(({ paint }) => paint !== chartPaper), "bars differ from the plot surface");
  await bar.scrollIntoViewIfNeeded();
  await page.mouse.move(2, 2);
  await page.screenshot({ path: resolve(evidence, `${name}-context.png`) });
  const barImage = await bar.screenshot({ path: resolve(evidence, `${name}.png`) });
  result.barPixels = await pixelCounts(page, barImage, bars.map(({ paint }) => paint));
  assert.ok(result.barPixels.every(({ matchingPixels }) => matchingPixels > 150), "all three category colors are painted, not just declared");

  const red = bar.getByRole("button", { name: "红组：58 分", ...exact });
  const redShape = red.locator("[data-plot-mark]");
  const initialHeight = (await bar.boundingBox()).height;
  await redShape.hover();
  assert.equal(await bar.locator("output").textContent(), "红组：58 分");
  assert.equal(await red.locator(".yc-expression-visual__bar-band").evaluate((node) => getComputedStyle(node).opacity), "0.09");
  await redShape.click();
  await page.mouse.move(2, 2);
  assert.equal(await red.getAttribute("aria-pressed"), "true");
  assert.equal((await bar.boundingBox()).height, initialHeight, "preview and selection do not move neighboring text");
  await bar.screenshot({ path: resolve(evidence, `${name}-selected.png`) });

  await choose(page, barPlot, "放大");
  result.zoom = await bar.boundingBox();
  const { width, height } = page.viewportSize();
  assert.ok(result.zoom && result.zoom.x >= 0 && result.zoom.y >= 0 && result.zoom.width > result.layout.message &&
    result.zoom.x + result.zoom.width <= width + 1 && result.zoom.y + result.zoom.height <= height + 1, "expanded chart fits the viewport");
  result.contrast.push(...await contrast(page, [
    { name: "expanded heading", selector: '[data-expanded="true"] .yc-expression__title' },
    { name: "expanded close icon", selector: '[data-expanded="true"] button[aria-label="缩小"]', minimum: 3 },
  ]));
  await page.screenshot({ path: resolve(evidence, `${name}-expanded.png`) });
  await page.keyboard.press("Escape");
  assert.equal(await bar.getAttribute("data-expanded"), "false");

  await choose(page, barPlot, "查看数据表");
  assert.equal(await bar.locator('tr[data-row-selected="true"] th').textContent(), "红组");
  await choose(page, barRoot, "筛选数据", true);
  const search = bar.getByRole("searchbox", { name: "筛选数据" });
  assert.equal(await search.evaluate((node) => document.activeElement === node), true);
  await search.fill("蓝组");
  assert.deepEqual(await bar.locator("tbody td").allTextContents(), ["86"]);
  assert.equal(await bar.locator("tbody th .yc-expression-visual__key-dot").evaluate((node) => getComputedStyle(node).backgroundColor), bars[2].paint);
  await choose(page, barRoot, "返回图表", true);
  assert.deepEqual(await paints(bar), [bars[2]], "filtered chart keeps the assigned color");
  await search.press("Escape");
  assert.equal(await search.count(), 0);
  assert.deepEqual(await paints(bar), bars);

  const pieRoot = pie.getByRole("group", { name: "饼图选项", ...exact });
  await choose(page, pieRoot, "筛选数据", true);
  await pie.getByRole("searchbox", { name: "筛选数据" }).fill("红组");
  assert.deepEqual(await pieSwatches(pie), [bars[1].paint]);
  assert.equal(await pie.locator("ol li > :last-child").textContent(), "20%");
  await choose(page, pieRoot, "结束筛选", true);
  assert.equal(await pie.getByRole("searchbox", { name: "筛选数据" }).count(), 0);

  await sum.getByRole("spinbutton", { name: "英语", ...exact }).fill("60");
  result.adjustedSum = await sum.locator("output").textContent();
  assert.match(result.adjustedSum, /合计 375 分.*超出 5 分/u);
  await choose(page, sum, "放大", true);
  await page.keyboard.press("Escape");
  assert.equal(await sum.getByRole("spinbutton", { name: "英语", ...exact }).inputValue(), "60");

  const dot = experiment.locator(".yc-widget__dots circle").first();
  const dotBefore = await dot.getAttribute("cy");
  await experiment.getByRole("slider", { name: "行距", ...exact }).press("ArrowRight");
  result.dotY = [dotBefore, await dot.getAttribute("cy")];
  assert.notEqual(result.dotY[0], result.dotY[1]);
  const dots = experiment.locator(".yc-widget__dots svg");
  result.dotPixels = await pixelCount(page, await dots.screenshot(), await dot.evaluate((node) => getComputedStyle(node).fill));
  assert.ok(result.dotPixels.matchingPixels > 30, "experiment dots are actually painted");
  await fn.getByRole("slider", { name: "函数取样 x" }).press("End");
  result.functionValue = await fn.locator("output").textContent();
  assert.match(result.functionValue, /x = 3；y = 10/u);

  const drawingPlot = drawing.locator("[data-expression-plot]");
  const drawingPaint = await drawingPlot.locator("circle").evaluate((node) => getComputedStyle(node).fill);
  await drawing.getByRole("button", { name: "播放", ...exact }).click();
  const moving = drawingPlot.locator("g[transform]");
  await moving.waitFor({ state: "attached" });
  await drawing.getByRole("button", { name: "暂停", ...exact }).click();
  result.pausedFrame = await moving.getAttribute("transform");
  const screenshot = await drawingPlot.screenshot({ path: resolve(evidence, `${name}-paused.png`) });
  assert.equal(await moving.getAttribute("transform"), result.pausedFrame);
  result.drawingPixels = await pixelCount(page, screenshot, drawingPaint);
  assert.ok(result.drawingPixels.matchingPixels > 100, "drawing circle is actually painted");
  await drawing.getByRole("button", { name: "复位", ...exact }).click();
  assert.equal(await moving.count(), 0);

  const save = async (index, suffix) => {
    await choose(page, barPlot, "图片另存为…");
    await page.waitForFunction((size) => window.expressionQa.saves.length === size, index + 1);
    const request = await page.evaluate((i) => window.expressionQa.saves[i], index);
    assert.equal(request.command, "system_file_picker.save_file");
    assert.equal(request.payload.component_scope, null);
    assert.equal(request.payload.file.format, "png");
    const png = Buffer.from(request.payload.file.bytes);
    assert.deepEqual([...png.subarray(0, 8)], [137, 80, 78, 71, 13, 10, 26, 10]);
    await writeFile(resolve(evidence, `${name}-${suffix}.png`), png);
    return { bytes: png.length, pixels: await pixelCounts(page, png, [...bars.map(({ paint }) => paint), chartPaper]) };
  };
  result.export = await save(0, "exported");
  assert.ok(result.export.pixels.slice(0, 3).every(({ matchingPixels }) => matchingPixels > 150), "PNG preserves all category paints");
  assert.ok(result.export.pixels[3].matchingPixels > 400, "PNG uses the chart surface behind the labels");
  await choose(page, barRoot, "筛选数据", true);
  await search.fill("蓝组");
  result.filteredExport = await save(1, "filtered-exported");
  assert.deepEqual(result.filteredExport.pixels.slice(0, 2).map(({ matchingPixels }) => matchingPixels), [0, 0]);
  assert.ok(result.filteredExport.pixels[2].matchingPixels > 150, "filtered export preserves blue but not the excluded groups");
  assert.deepEqual(result.contrast.filter(({ ratio, minimum }) => ratio < minimum), [], "visible glyphs should pair with their actual backgrounds");
}

test("shared charts in both production message renderers, isolated in desktop and narrow Chromium", { timeout: 100_000 }, async (t) => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT;
  const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(scratch && evidence && basename(scratch) === "scratch" && basename(evidence) === "evidence" &&
    dirname(scratch) === dirname(evidence) && dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"),
  "Use python -B tools/dev/workspace_artifacts.py run -- node --test apps/yichen-desktop-ui/tests/conversation-expression-browser.test.mjs");
  const require = createRequire(import.meta.url);
  const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  const options = await createBuildOptions(scratch, { production: true, splitting: false, entryPointNames: [] });
  const output = await build({ ...options, stdin: { contents: fixture, sourcefile: "fixture.tsx", loader: "tsx", resolveDir: root },
    outfile: resolve(scratch, "fixture.js"), outdir: undefined, sourcemap: false, write: false, logLevel: "warning" });
  const assets = new Map(output.outputFiles.map((asset) => [`/${basename(asset.path)}`, asset.contents]));
  assets.set("/desktop-v2.css", await readFile(resolve(root, "apps/yichen-desktop-ui/src/design/desktop-v2.css")));
  const report = { surface: "Production AiConversationSurface and InteractiveMessages with synthetic conversation state and save IPC in headless Chromium; no installed desktop or provider", cases: {} };
  let browser;
  try {
    browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
      args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
    report.browser = browser.version();
    for (const [host, theme, viewport, name] of [
      ["beichen", "qionghua-white", { width: 1280, height: 860 }, "beichen-neutral"],
      ["workbench", "night", { width: 1180, height: 860 }, "workbench-night"],
      ["workbench", "cream-mint", { width: 360, height: 760 }, "workbench-narrow"],
    ]) {
      await t.test(name, async () => {
        const context = await browser.newContext({ viewport, colorScheme: theme === "night" ? "dark" : "light", serviceWorkers: "block", deviceScaleFactor: 1 });
        const result = report.cases[name] = { host, viewport, theme, errors: [], blocked: [] };
        await context.route("**/*", async (route) => {
          const url = new URL(route.request().url());
          if (url.origin === stage && url.pathname === "/") return route.fulfill({ contentType: "text/html; charset=utf-8", body: html,
            headers: { "Content-Security-Policy": "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'none'; worker-src 'none'" } });
          const asset = url.origin === stage ? assets.get(url.pathname) : undefined;
          if (asset) return route.fulfill({ body: Buffer.from(asset), contentType: url.pathname.endsWith(".css") ? "text/css" : "text/javascript" });
          result.blocked.push(url.href);
          return route.abort();
        });
        const page = await context.newPage();
        page.setDefaultTimeout(8_000);
        page.on("pageerror", (error) => result.errors.push(error.message));
        page.on("console", (entry) => { if (entry.type() === "error") result.errors.push(entry.text()); });
        try {
          await page.goto(`${stage}/?host=${host}&theme=${theme}`);
          await verify(page, evidence, name, result);
          result.ipc = await page.evaluate(() => window.expressionQa.reads);
          assert.deepEqual(result.ipc, [...(host === "beichen" ? ["beichen_visible_text_subscribe"] : []),
            "system_file_picker_save_file", "system_file_picker_save_file"]);
          assert.deepEqual({ errors: result.errors, blocked: result.blocked }, { errors: [], blocked: [] });
        } catch (error) {
          result.failure = String(error);
          await page.screenshot({ fullPage: true, path: resolve(evidence, `${name}-failure.png`), timeout: 2_500 }).catch(() => {});
          throw error;
        } finally { await context.close(); }
      });
    }
  } finally {
    await browser?.close();
    await writeFile(resolve(evidence, "conversation-expression-browser.json"), JSON.stringify(report, null, 2));
  }
});
