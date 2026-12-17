import assert from "node:assert/strict";
import { build } from "esbuild";
import { createServer } from "node:http";
import { mkdir, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const output = resolve(process.env.YICHEN_ARTIFACT_EVIDENCE ?? resolve(root, ".validation/inspiration-studio"), "browser");
const previewIndex = process.argv.indexOf("--preview-out");
const previewPath = previewIndex < 0 ? null : resolve(process.argv[previewIndex + 1]);
await mkdir(output, { recursive: true });
const fixture = String.raw`
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import { InspirationGeneratorView } from "./components/system/yichen.inspiration_generator/frontend/inspiration-generator-view.tsx";
import { InspirationGeneratorController } from "./components/system/yichen.inspiration_generator/frontend/controller.ts";
import { getCombinationExporter } from "./components/system/yichen.inspiration_generator/frontend/combination-export.ts";
import { cloneTemplate, emptyRichDocument, inspirationContentFingerprint, sharedInspirationDraft } from "./components/system/yichen.inspiration_generator/frontend/model.ts";
import { DEFAULT_INSPIRATION_TEMPLATE } from "./components/system/yichen.inspiration_generator/frontend/template-model.ts";
import { exportSpreadsheetXlsx } from "./apps/yichen-desktop-ui/src/tools/spreadsheet-io/index.ts";
import "./apps/yichen-desktop-ui/src/design/tokens.css";
import "./components/system/yichen.inspiration_generator/frontend/inspiration-generator.css";
const preview = document.body.hasAttribute("data-preview");
const template = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
if (!preview) template.name = "真实保存控件验收";
const valueTexts = [
  ["林遥", "返乡接手旧书店的店员", "在月底前把店里的借书记录还给街坊", "一份记录牵涉到一位不愿被打扰的邻居", "把钥匙留给她的姨妈", "她发现今天的借书单里写着三十年前的日期"],
  ["陈舟", "在书店旁边修自行车的人", "找到自己父亲借走的最后一本书", "书里夹着他答应替人保守的秘密", "一直付租金却不露面的老顾客", "他推着一辆没人来认领的自行车进店问路"],
];
const rows = template.row_axis.entries.slice(0, 2).map((entry, index) => ({ round_id: "round", round_index: 1,
  row_entry_id: entry.row_entry_id, candidate_revision: index === 0 ? 3 : 1,
  values: Object.fromEntries(template.fields.map((field, fieldIndex) => [field.field_id, valueTexts[index][fieldIndex]])),
  combined_text: "【" + entry.label + "】" + valueTexts[index][0] + "\n" + template.fields.slice(1)
    .map((field, offset) => field.label + "：" + valueTexts[index][offset + 1]).join("\n"), status: "valid" }));
const rejectedRow = { ...rows[0], status: "rejected", candidate_revision: 2,
  values: { ...rows[0].values, character_name: "被否决的整轮候选" },
  rejection_reason: "整轮曾否决",
  rejected_history: [{ candidate_revision: 1, values: { ...rows[0].values, character_name: "被否决的单条候选" }, combined_text: "旧结果", reason: "单条曾否决" }] };
const source = { template, extra_prompt: emptyRichDocument(), rounds_input: 1, active_execution_ref: null, delivery_timing: null, reattach_required_asset_ids: [],
  session: { schema_version: "1", generation_session_id: "session", template, extra_prompt: emptyRichDocument(), target_rounds: 1, phase: "combine",
    stop_requested: false, cache_limit_reached: false, created_at: "2026-10-26T00:00:00.000Z", updated_at: "2026-10-26T00:00:00.000Z",
    rounds: [{ round_id: "round", round_index: 1, status: "accepted", attempts: [], attempt_history: [], rows, rejected_rows: [rejectedRow], candidate_revisions: {} }] } };
let mode = "saved", pending = null, revision = 1, marked = 0, workbookCalls = 0, workbenchCalls = 0;
const writes = [], notifications = [];
const workbench = Object.fromEntries(["taskSubmit", "taskGet", "taskCancel", "terminalReportPull", "terminalReportAck"].map(name => [name, async () => { workbenchCalls++; throw new Error("unexpected workbench"); }]));
const host = { workbench, ImagePreview: () => null, createRequestId: () => "fixture", selectPromptImages: async () => [], wait: async () => {},
  notify(message, level) { notifications.push({ message, level }); }, exporter: {
    async createXlsx(request) { workbookCalls++; return (await exportSpreadsheetXlsx(request)).bytes; },
    async saveAs(request) {
      if (preview) return { status: "failed", code: "write_failed" };
      writes.push({ format: request.extension, destination: request.destination, name: request.suggestedName, size: request.bytes.byteLength,
        text: request.extension === "txt" ? new TextDecoder().decode(request.bytes) : null });
      if (mode === "pending") return await new Promise(resolve => { pending = () => resolve({ status: "saved", displayName: "Data/资源数据/灵感/" + request.suggestedName }); });
      if (mode === "unknown") throw new Error("unconfirmed native fixture");
      if (mode === "cancelled") return { status: "cancelled" };
      if (mode === "partial" && request.extension === "xlsx") return { status: "failed", code: "write_failed" };
      return { status: "saved", displayName: request.destination === "resource_data" ? "Data/资源数据/灵感/" + request.suggestedName : request.suggestedName };
    }
  } };
const controller = new InspirationGeneratorController({ template, workbench, createRequestId: () => "fixture" });
controller.restore(source);
const draft = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
if (!preview) {
  // Collection storage order is not the recipe's explicit order.
  draft.fields.reverse();
  draft.row_axis.entries.reverse();
}
let viewState = { draft, extra_prompt: emptyRichDocument(), rounds_input: 1, stage: preview ? "setup" : "combine",
  template_library: [draft], selected_template_id: draft.template_id };
const statePort = { getViewState: () => structuredClone(viewState),
  updateViewState(next) {
    if (inspirationContentFingerprint(sharedInspirationDraft(viewState)) !== inspirationContentFingerprint(sharedInspirationDraft(next))) revision++;
    viewState = structuredClone(next);
  }, getContentRevision: () => revision, markExported(expected) { if (expected === revision) marked++; } };
let root = createRoot(document.getElementById("root"));
const render = () => root.render(<InspirationGeneratorView host={host} controller={controller} initialTemplate={template} statePort={statePort} />);
if (preview) {
  flushSync(render);
  document.querySelector(".ig-setup-nav button:last-child")?.click();
} else render();
window.inspirationSaveVerification = { setMode(value) { mode = value; }, finish() { pending?.(); pending = null; },
  remount() { root.unmount(); root = createRoot(document.getElementById("root")); render(); },
  hide() { root.unmount(); },
  snapshot() { return { writes, marked, workbookCalls, workbenchCalls, notifications, revision, export: getCombinationExporter(host.exporter).snapshot() }; } };
`;
const bundle = await build({ absWorkingDir: root, stdin: { contents: fixture, resolveDir: root, sourcefile: "inspiration-save-fixture.tsx", loader: "tsx" },
  outfile: resolve(output, "fixture.js"), bundle: true, write: false, format: "iife", platform: "browser", jsx: "automatic", target: "es2022", logLevel: "warning" });
const files = new Map(bundle.outputFiles.map(file => [file.path.split(/[\\/]/u).at(-1), file.contents]));
const htmlBase = '<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><title>灵感生成</title>';
const frameCss = "html,body{height:100%;margin:0}body{display:flex;flex-direction:column;background:var(--color-surface-content);color:var(--color-text-primary)}#root{flex:1;min-height:0}body>p{margin:0;padding:6px 14px;border-bottom:1px solid var(--color-warning-border);background:var(--color-surface-panel);color:var(--color-warning-text);font:12px/1.55 'Segoe UI',sans-serif}";
if (previewPath) {
  const css = Buffer.from(files.get("fixture.css")).toString("utf8");
  const js = Buffer.from(files.get("fixture.js")).toString("utf8").replace(/<\/script/giu, "<\\/script");
  await writeFile(previewPath, htmlBase + "<style>" + frameCss + css + "</style>" +
    '<body data-preview><p>生产界面预览 · 示例数据，不调用工作台或写入文件</p><div id="root"></div><script>' +
    js + "</script></body></html>");
}
const server = createServer((request, response) => {
  if (request.url === "/") { response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(htmlBase + '<link rel="stylesheet" href="/fixture.css"><style>' + frameCss +
      '</style><body><div id="root"></div><script defer src="/fixture.js"></script></body></html>'); return; }
  const name = request.url?.slice(1);
  if (!files.has(name)) { response.writeHead(404).end(); return; }
  response.setHeader("Content-Type", name.endsWith(".css") ? "text/css" : "text/javascript"); response.end(files.get(name));
});
const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT ?? "playwright");
await new Promise(done => server.listen(0, "127.0.0.1", done));
const evidence = { date: new Date().toISOString(), scope: "Production component UI and XLSX writer in Chromium with synthetic owner/Workbench/file ports; no native/App end-to-end", cases: [], errors: [] };
let browser;
try {
  browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH });
  const page = await browser.newPage({ viewport: { width: 1366, height: 900 } });
  page.on("pageerror", error => evidence.errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  await page.waitForSelector('input[aria-label="保存文件名"]');
  const snapshot = () => page.evaluate(() => window.inspirationSaveVerification.snapshot());
  const save = () => page.getByRole("button", { name: "保存所选格式", exact: true }).click();
  const settle = () => page.waitForFunction(() => !window.inspirationSaveVerification.snapshot().export.busy && window.inspirationSaveVerification.snapshot().export.outcome);
  const layout = async name => {
    const bounds = await page.locator(".ig-save-controls").evaluate(element => ({
      documentFits: document.documentElement.scrollWidth <= innerWidth + 1,
      controlsFit: element.scrollWidth <= element.clientWidth + 1,
      input: element.querySelector("input").getBoundingClientRect().width,
      receiptText: element.querySelector('[aria-label="已保存文件回执"]')?.textContent ?? null,
      width: element.clientWidth, scrollWidth: element.scrollWidth,
      overflowing: [...element.querySelectorAll("*")].filter(child => child.getBoundingClientRect().right > element.getBoundingClientRect().right + 1)
        .map(child => ({ tag: child.tagName, className: child.className, text: child.textContent?.slice(0, 100), width: child.getBoundingClientRect().width })),
    }));
    await page.screenshot({ path: resolve(output, `inspiration-save-${name}-20261026.png`), fullPage: true });
    evidence.cases.push({ name, bounds });
    assert.equal(bounds.documentFits, true); assert.equal(bounds.controlsFit, true); assert.ok(bounds.input >= 160);
  };
  assert.equal(await page.getByRole("checkbox", { name: "保存 TXT", exact: true }).isChecked(), true);
  assert.equal(await page.getByRole("checkbox", { name: "保存 XLSX", exact: true }).isChecked(), true);
  assert.equal(await page.getByRole("combobox", { name: "保存位置", exact: true }).inputValue(), "resource_data");
  const outputRow = page.getByRole("combobox", { name: "当前组合", exact: true });
  assert.equal(await outputRow.locator("option").count(), 2);
  await outputRow.selectOption({ label: "第 1 轮 · 搭档" });
  assert.match(await page.getByRole("textbox", { name: /搭档.*组合结果/u }).inputValue(), /陈舟/u);
  await page.getByRole("textbox", { name: "保存文件名", exact: true }).fill("浏览器真实控件结果");
  await page.getByRole("checkbox", { name: "保存 XLSX", exact: true }).uncheck(); await save(); await settle();
  let state = await snapshot();
  assert.equal(state.writes.length, 1); assert.equal(state.writes[0].format, "txt"); assert.equal(state.writes[0].destination, "resource_data");
  assert.match(state.writes[0].text, /林遥/u);
  assert.match(state.writes[0].text, /陈舟/u);
  assert.doesNotMatch(state.writes[0].text, /被否决/u);
  assert.equal(state.workbookCalls, 0); assert.equal(state.marked, 1); assert.equal(state.export.receipts.length, 1);
  evidence.cases.push({ name: "explicit-txt-only-default-resource-directory", writes: state.writes });
  await page.evaluate(() => window.inspirationSaveVerification.setMode("partial"));
  await page.getByRole("checkbox", { name: "保存 XLSX", exact: true }).check(); await save(); await settle();
  state = await snapshot(); assert.equal(state.export.outcome.status, "partial"); assert.equal(state.marked, 1);
  assert.equal(state.export.receipts.length, 2); assert.equal(await outputRow.locator("option").count(), 2);
  assert.match(await page.getByRole("textbox", { name: /搭档.*组合结果/u }).inputValue(), /陈舟/u);
  await layout("desktop-partial-receipts");
  await page.evaluate(() => window.inspirationSaveVerification.setMode("pending"));
  await page.getByRole("checkbox", { name: "保存 XLSX", exact: true }).uncheck(); await save();
  assert.equal(await page.getByRole("button", { name: "正在保存", exact: true }).isDisabled(), true);
  const pendingWrites = (await snapshot()).writes.length;
  await page.evaluate(() => { document.querySelector('button[aria-busy="true"]').click(); window.inspirationSaveVerification.remount(); });
  await page.waitForSelector('button[aria-busy="true"]');
  assert.equal(await page.getByRole("button", { name: "正在保存", exact: true }).isDisabled(), true);
  assert.equal((await snapshot()).writes.length, pendingWrites);
  await page.evaluate(() => window.inspirationSaveVerification.finish()); await settle();
  state = await snapshot(); assert.equal(state.writes.length, pendingWrites); assert.equal(state.export.receipts.length, 3);
  evidence.cases.push({ name: "singleflight-and-receipts-survive-view-remount", writes: pendingWrites });
  await page.evaluate(() => window.inspirationSaveVerification.setMode("unknown"));
  const beforeUnknown = await snapshot(); await save(); await settle();
  state = await snapshot(); assert.equal(state.export.outcome.status, "unconfirmed");
  assert.equal(state.writes.length, beforeUnknown.writes.length + 1); assert.equal(state.workbookCalls, beforeUnknown.workbookCalls);
  assert.equal(state.marked, beforeUnknown.marked);
  await page.setViewportSize({ width: 390, height: 760 }); await layout("narrow-unconfirmed-receipts");
  await page.evaluate(() => window.inspirationSaveVerification.setMode("saved"));
  await page.getByRole("checkbox", { name: "保存 TXT", exact: true }).uncheck();
  await page.getByRole("combobox", { name: "保存位置", exact: true }).selectOption("user_selected");
  await page.getByRole("textbox", { name: "保存文件名", exact: true }).fill("手选结果"); await save(); await settle();
  state = await snapshot(); assert.equal(state.writes.at(-1).format, "xlsx"); assert.equal(state.writes.at(-1).destination, "user_selected");
  assert.equal(state.export.receipts.at(-1).displayName, "手选结果.xlsx"); assert.ok(state.writes.at(-1).size > 1000);
  evidence.cases.push({ name: "explicit-xlsx-only-user-selected-destination", write: state.writes.at(-1) });
  await page.evaluate(() => window.inspirationSaveVerification.setMode("cancelled"));
  const beforeCancel = await snapshot(); await save(); await settle(); state = await snapshot();
  assert.equal(state.export.outcome.status, "cancelled"); assert.equal(state.marked, beforeCancel.marked);
  assert.equal(state.export.receipts.length, beforeCancel.export.receipts.length);
  await page.setViewportSize({ width: 1180, height: 780 });
  const setupTab = page.getByText("模板编排", { exact: true });
  const tableSection = page.getByRole("button", { name: "表格形式展示", exact: true });
  const table = page.getByRole("table", { name: "当前模板的行条目与列字段，内容待生成", exact: true });
  const readTable = async () => ({
    headers: await table.locator("thead th").evaluateAll((cells) => cells.map((cell) => cell.firstChild.textContent.trim())),
    rows: await table.getByRole("rowheader").allTextContents(),
    pending: await table.getByText("待生成", { exact: true }).count(),
  });
  await setupTab.click();
  await tableSection.click();
  assert.deepEqual(await page.getByRole("navigation", { name: "模板编排目录" }).getByRole("button").evaluateAll(
    (buttons) => buttons.map((button) => button.querySelector("span").textContent),
  ), ["任务设定", "行条目", "列字段", "组合规则", "表格形式展示"]);
  assert.deepEqual(await readTable(), {
    headers: ["人物类型", "姓名", "身份", "想做什么", "遇到的麻烦", "重要的人", "第一次出场"],
    rows: ["主角", "搭档", "对手", "关键配角"], pending: 24,
  });
  assert.equal((await snapshot()).revision, 1);
  const tableLayout = async (name, narrow) => {
    const bounds = await page.locator(".ig-shell").evaluate((shell) => {
      const nav = shell.querySelector(".ig-setup-nav");
      const region = shell.querySelector(".ig-template-table-scroll");
      const anchor = shell.querySelector(".ig-template-row-label");
      const footer = shell.querySelector(".ig-setup-footer");
      const before = anchor.getBoundingClientRect().left;
      region.scrollLeft = region.scrollWidth;
      const after = anchor.getBoundingClientRect().left;
      region.scrollLeft = 0;
      return {
        documentFits: document.documentElement.scrollWidth <= innerWidth,
        shellFits: shell.scrollWidth <= shell.clientWidth,
        navFits: nav.scrollWidth <= nav.clientWidth,
        footerFits: footer.scrollWidth <= footer.clientWidth,
        tableHorizontallyScrollable: region.scrollWidth > region.clientWidth + 1,
        tableLeftColumnStable: Math.abs(after - before) <= 1,
        footerDoesNotCoverTable: footer.getBoundingClientRect().top >= region.getBoundingClientRect().bottom,
      };
    });
    assert.equal(bounds.documentFits && bounds.shellFits && bounds.navFits && bounds.footerFits, true);
    assert.equal(bounds.footerDoesNotCoverTable, true);
    if (narrow) assert.equal(bounds.tableHorizontallyScrollable && bounds.tableLeftColumnStable, true);
    await page.screenshot({ path: resolve(output, `inspiration-template-table-${name}.png`) });
    evidence.cases.push({ name: `template-table-${name}`, bounds });
  };
  await tableLayout("wide", false);
  await page.setViewportSize({ width: 390, height: 760 });
  await tableLayout("narrow", true);
  await page.getByRole("button", { name: "行条目", exact: true }).click();
  await page.getByRole("button", { name: /^搭档/u }).click();
  await page.getByRole("textbox", { name: "条目名称", exact: true }).fill("草稿里的搭档");
  await page.getByRole("button", { name: "上移条目 草稿里的搭档", exact: true }).click();
  await page.getByRole("button", { name: "列字段", exact: true }).click();
  await page.getByRole("button", { name: /^身份/u }).click();
  await page.getByRole("button", { name: "上移字段 身份", exact: true }).click();
  await tableSection.click();
  const adjusted = await readTable();
  assert.deepEqual(adjusted.rows.slice(0, 2), ["草稿里的搭档", "主角"]);
  assert.deepEqual(adjusted.headers.slice(0, 3), ["人物类型", "身份", "姓名"]);
  await page.getByRole("button", { name: "组合规则", exact: true }).click();
  const pattern = page.getByRole("textbox", { name: "文本与占位符" });
  const original = await pattern.inputValue();
  await pattern.press("End");
  await pattern.press("Control+Home");
  await page.getByRole("button", { name: "插入 {姓名}", exact: true }).click();
  assert.equal(await pattern.inputValue(), "{姓名}" + original);
  await page.getByRole("button", { name: "插入 {人物类型}", exact: true }).click();
  assert.equal(await pattern.inputValue(), "{姓名}{人物类型}" + original);

  await page.getByRole("radio", { name: "模板编排", exact: true }).press("ArrowRight");
  assert.equal(await page.getByRole("radio", { name: "中间结果", exact: true }).isChecked(), true);
  assert.match(await page.getByRole("region", { name: "中间结果", exact: true }).textContent(), /冻结模板：真实保存控件验收/u);
  assert.equal(await page.getByRole("button", { name: /草稿里的搭档/u }).count(), 0);
  await page.getByRole("button", { name: /主角.*版本 3/u }).click();
  assert.equal(await page.getByText("林遥", { exact: true }).isVisible(), true);
  assert.equal(await page.getByRole("button", { name: "否决并重生", exact: true }).isEnabled(), true);
  assert.equal(await page.getByRole("button", { name: "否决本轮并重生", exact: true }).isEnabled(), true);
  await page.getByRole("button", { name: /主角.*版本 1.*单条历史/u }).click();
  assert.equal(await page.getByText("被否决的单条候选", { exact: true }).isVisible(), true);
  assert.equal(await page.getByText("单条曾否决", { exact: true }).isVisible(), true);
  assert.equal(await page.getByRole("button", { name: "否决并重生", exact: true }).count(), 0);
  await page.getByRole("button", { name: /主角.*版本 2.*整轮历史/u }).click();
  assert.equal(await page.getByText("被否决的整轮候选", { exact: true }).isVisible(), true);
  await page.screenshot({ path: resolve(output, "inspiration-result-history-narrow.png") });
  evidence.cases.push({ name: "draft-table-edits-do-not-rewrite-frozen-candidates-or-their-history", adjusted });

  await setupTab.click();
  await page.getByRole("button", { name: "新建模板", exact: true }).click();
  await tableSection.click();
  assert.equal(await page.getByText("还没有行条目和列字段。", { exact: true }).isVisible(), true);
  assert.equal(await table.count(), 0);
  evidence.cases.push({ name: "new-empty-template-has-no-invented-result-rows" });
  const beforeClose = state.writes.length; await page.evaluate(() => window.inspirationSaveVerification.hide());
  assert.equal((await snapshot()).writes.length, beforeClose); assert.equal((await snapshot()).workbenchCalls, 0);
  evidence.cases.push({ name: "cancel-and-unmount-do-not-save-or-call-workbench", writes: beforeClose });
  if (previewPath) {
    await page.setViewportSize({ width: 1180, height: 780 });
    await page.goto(pathToFileURL(previewPath).href);
    await table.waitFor();
    assert.equal((await readTable()).pending, 24);
  }
  assert.deepEqual(evidence.errors, []); evidence.status = "passed";
} catch (error) { evidence.status = "failed"; evidence.failure = error.stack ?? String(error); throw error; }
finally {
  await writeFile(resolve(output, "browser-results.json"), JSON.stringify(evidence, null, 2) + "\n");
  await browser?.close(); await new Promise(done => server.close(done));
}
process.stdout.write(JSON.stringify({ status: evidence.status, cases: evidence.cases.length, errors: evidence.errors, output, previewPath }) + "\n");
