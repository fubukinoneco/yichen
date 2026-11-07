import assert from "node:assert/strict";
import { build } from "esbuild";
import { createServer } from "node:http";
import { mkdir, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const output = resolve(root, `.validation/inspiration-save-ui-20261026/browser-${process.argv.includes("--final") ? "a04" : process.argv.includes("--diagnose") ? "a03" : process.argv.includes("--confirm") ? "a02" : "a01"}`);
await mkdir(output, { recursive: true });
const fixture = String.raw`
import { createRoot } from "react-dom/client";
import { InspirationGeneratorView } from "./components/system/yichen.inspiration_generator/frontend/inspiration-generator-view.tsx";
import { InspirationGeneratorController } from "./components/system/yichen.inspiration_generator/frontend/controller.ts";
import { getCombinationExporter } from "./components/system/yichen.inspiration_generator/frontend/combination-export.ts";
import { cloneTemplate, emptyRichDocument } from "./components/system/yichen.inspiration_generator/frontend/model.ts";
import { DEFAULT_INSPIRATION_TEMPLATE } from "./components/system/yichen.inspiration_generator/frontend/template-model.ts";
import { exportSpreadsheetXlsx } from "./apps/yichen-desktop-ui/src/tools/spreadsheet-io/index.ts";
import "./apps/yichen-desktop-ui/src/design/tokens.css";
import "./components/system/yichen.inspiration_generator/frontend/inspiration-generator.css";
const template = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
template.name = "真实保存控件验收";
const values = Object.fromEntries(template.fields.map((field, index) => [field.field_id, "字段内容 " + index]));
const rows = template.row_axis.entries.slice(0, 2).map((entry, index) => ({ round_id: "round", round_index: 1,
  row_entry_id: entry.row_entry_id, candidate_revision: 1, values: { ...values }, combined_text: "有效组合 " + index + "\n全部字段已通过校验", status: "valid" }));
let source = { template, extra_prompt: emptyRichDocument(), rounds_input: 1, active_execution_ref: null, delivery_timing: null, reattach_required_asset_ids: [],
  session: { schema_version: "1", generation_session_id: "session", template, extra_prompt: emptyRichDocument(), target_rounds: 1, phase: "combine",
    stop_requested: false, cache_limit_reached: false, created_at: "2026-10-26T00:00:00.000Z", updated_at: "2026-10-26T00:00:00.000Z",
    rounds: [{ round_id: "round", round_index: 1, status: "accepted", attempts: [], attempt_history: [], rows, rejected_rows: [], candidate_revisions: {} }] } };
let mode = "saved", pending = null, revision = 1, marked = 0, workbookCalls = 0, workbenchCalls = 0;
const writes = [], notifications = [];
const workbench = Object.fromEntries(["taskSubmit", "taskGet", "taskCancel", "terminalReportPull", "terminalReportAck"].map(name => [name, async () => { workbenchCalls++; throw new Error("unexpected workbench"); }]));
const host = { workbench, ImagePreview: () => null, createRequestId: () => "fixture", selectPromptImages: async () => [], wait: async () => {},
  notify(message, level) { notifications.push({ message, level }); }, exporter: {
    async createXlsx(request) { workbookCalls++; return (await exportSpreadsheetXlsx(request)).bytes; },
    async saveAs(request) {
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
controller.getSnapshot = () => structuredClone(source);
controller.subscribe = listener => { listener(structuredClone(source)); return () => {}; };
const statePort = { getViewState: () => ({ draft: template, extra_prompt: emptyRichDocument(), rounds_input: 1, stage: "combine", template_library: [template], selected_template_id: template.template_id }),
  updateViewState() {}, getContentRevision: () => revision, markExported(expected) { if (expected === revision) marked++; } };
let root = createRoot(document.getElementById("root"));
const render = () => root.render(<InspirationGeneratorView host={host} controller={controller} initialTemplate={template} statePort={statePort} />);
render();
window.inspirationSaveVerification = { setMode(value) { mode = value; }, finish() { pending?.(); pending = null; },
  remount() { root.unmount(); root = createRoot(document.getElementById("root")); render(); },
  hide() { root.unmount(); },
  snapshot() { return { writes, marked, workbookCalls, workbenchCalls, notifications, export: getCombinationExporter(host.exporter).snapshot() }; } };
`;
const bundle = await build({ absWorkingDir: root, stdin: { contents: fixture, resolveDir: root, sourcefile: "inspiration-save-fixture.tsx", loader: "tsx" },
  outfile: resolve(output, "fixture.js"), bundle: true, write: false, format: "esm", platform: "browser", jsx: "automatic", target: "es2022", logLevel: "warning" });
const files = new Map(bundle.outputFiles.map(file => [file.path.split(/[\\/]/u).at(-1), file.contents]));
const server = createServer((request, response) => {
  if (request.url === "/") { response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end('<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><style>html,body,#root{height:100%;margin:0}body{background:var(--color-surface-content);color:var(--color-text-primary)}</style><div id="root"></div><script type="module" src="/fixture.js"></script>'); return; }
  const name = request.url?.slice(1);
  if (!files.has(name)) { response.writeHead(404).end(); return; }
  response.setHeader("Content-Type", name.endsWith(".css") ? "text/css" : "text/javascript"); response.end(files.get(name));
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT ?? "playwright");
const evidence = { date: new Date().toISOString(), scope: "Real Chrome component UI and existing XLSX writer, isolated save receipts; not native/App end-to-end", cases: [], errors: [] };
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
  await page.getByRole("textbox", { name: "保存文件名", exact: true }).fill("浏览器真实控件结果");
  await page.getByRole("checkbox", { name: "保存 XLSX", exact: true }).uncheck(); await save(); await settle();
  let state = await snapshot();
  assert.equal(state.writes.length, 1); assert.equal(state.writes[0].format, "txt"); assert.equal(state.writes[0].destination, "resource_data");
  assert.equal(state.workbookCalls, 0); assert.equal(state.marked, 1); assert.equal(state.export.receipts.length, 1);
  evidence.cases.push({ name: "explicit-txt-only-default-resource-directory", writes: state.writes });
  await page.evaluate(() => window.inspirationSaveVerification.setMode("partial"));
  await page.getByRole("checkbox", { name: "保存 XLSX", exact: true }).check(); await save(); await settle();
  state = await snapshot(); assert.equal(state.export.outcome.status, "partial"); assert.equal(state.marked, 1);
  assert.equal(state.export.receipts.length, 2); assert.equal(await page.locator(".ig-combined-item textarea").count(), 2);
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
  const beforeClose = state.writes.length; await page.evaluate(() => window.inspirationSaveVerification.hide());
  assert.equal((await snapshot()).writes.length, beforeClose); assert.equal((await snapshot()).workbenchCalls, 0);
  evidence.cases.push({ name: "cancel-and-unmount-do-not-save-or-call-workbench", writes: beforeClose });
  assert.deepEqual(evidence.errors, []); evidence.status = "passed";
} catch (error) { evidence.status = "failed"; evidence.failure = error.stack ?? String(error); throw error; }
finally {
  await writeFile(resolve(output, "browser-results.json"), JSON.stringify(evidence, null, 2) + "\n");
  await browser?.close(); await new Promise(done => server.close(done));
}
process.stdout.write(JSON.stringify({ status: evidence.status, cases: evidence.cases.length, errors: evidence.errors, output }) + "\n");
