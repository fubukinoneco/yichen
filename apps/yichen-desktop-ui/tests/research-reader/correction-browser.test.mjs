import assert from "node:assert/strict";
import test from "node:test";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const output = resolve(root, ".validation/education-correction-ui-20261027-a02");

test("production renderer reads preserved candidates and history, then explicitly adopts and exports without calling a Task", { timeout: 150000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: { harness: "apps/yichen-desktop-ui/tests/research-reader/browser-harness.tsx" }, bundle: true, splitting: true,
    jsx: "automatic", format: "esm", platform: "browser", outdir: output, chunkNames: "chunks/[name]-[hash]", logLevel: "warning" });
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://127.0.0.1").pathname;
      if (path === "/") { response.setHeader("content-type", "text/html"); response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#app{width:100%;height:100%;margin:0}body{font-family:"Microsoft YaHei",sans-serif;background:var(--color-surface-content);color:var(--color-text-primary)}#app{overflow:hidden}</style></head><body><div id="app"></div><script type="module" src="/harness.js"></script></body></html>'); }
      else if (/^\/(?:chunks\/)?[a-zA-Z0-9_-]+\.(?:js|css)$/u.test(path)) { response.setHeader("content-type", path.endsWith("css") ? "text/css" : "text/javascript"); response.end(await readFile(resolve(output, path.slice(1)))); }
      else response.writeHead(404).end();
    } catch (cause) { response.writeHead(500).end(String(cause)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const { chromium } = await import(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT ? pathToFileURL(resolve(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT, "index.mjs")).href : "playwright");
  const errors = [], requests = [], layouts = [];
  let browser, page;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage({ viewport: { width: 1280, height: 800 } }); page.setDefaultTimeout(10000);
    page.on("pageerror", error => errors.push(error.message)); page.on("request", request => requests.push(request.url()));
    const origin = `http://127.0.0.1:${server.address().port}`;
    await page.goto(origin); await page.getByRole("button", { name: "导入阅读包", exact: true }).waitFor();
    await page.evaluate(() => globalThis.researchReaderHarness.selectPackage()); await page.getByRole("button", { name: "导入阅读包", exact: true }).click();
    await page.getByRole("navigation", { name: "研究阅读视图" }).waitFor();
    await page.evaluate(() => globalThis.researchReaderHarness.seedCorrection());
    await page.getByRole("main", { name: "随读提问", exact: true }).waitFor();
    await page.evaluate(() => globalThis.researchReaderHarness.seedPendingTasks());
    await page.reload(); await page.getByRole("main", { name: "随读提问", exact: true }).waitFor();
    const answer = page.getByRole("region", { name: "问题回答", exact: true });
    await answer.getByText("任务已中断，交付未确认；已保存的回答内容仍保留。", { exact: true }).waitFor();
    await answer.locator(".rr-answer-correction > summary").click();
    assert.equal(await answer.getByRole("button", { name: "采纳候选", exact: true }).isDisabled(), true);
    await answer.getByRole("button", { name: "核实候选内容", exact: true }).click();
    await answer.getByText("候选内容已核实", { exact: false }).waitFor();
    await answer.locator(".rr-correction-changes details > summary").first().click();
    assert.ok((await answer.locator(".rr-correction-diff").last().innerText()).includes("UI合成纠错后的材料范围说明"));
    await answer.getByRole("button", { name: "导出独立纠错候选包", exact: true }).click();
    await page.locator(".rr-export-location").waitFor();
    assert.equal(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().packageRevision), 1);
    const taskHistory = page.getByRole("region", { name: "任务与历史记录", exact: true });
    await taskHistory.getByRole("button", { name: "归档可结清任务记录", exact: true }).click();
    await taskHistory.getByText("已归档 2 条记录。", { exact: true }).waitFor();
    await taskHistory.getByRole("button", { name: "打开最新历史页", exact: true }).click();
    await taskHistory.getByText("历史页 1 · 2 条", { exact: true }).waitFor();
    await taskHistory.locator(".rr-task-history-list > li > details > summary").first().click();
    for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport); await taskHistory.scrollIntoViewIfNeeded();
      await page.screenshot({ path: resolve(output, `history-${viewport.width}.png`) });
      const layout = await page.evaluate(() => { const element = document.querySelector(".research-reader-component"), panel = document.querySelector(".rr-task-history"); return { width: element.clientWidth,
        scrollWidth: element.scrollWidth, bodyWidth: document.body.scrollWidth, panelWidth: panel.clientWidth, panelScrollWidth: panel.scrollWidth }; });
      assert.ok(layout.scrollWidth <= layout.width + 1); assert.ok(layout.bodyWidth <= viewport.width + 1); assert.ok(layout.panelScrollWidth <= layout.panelWidth + 1); layouts.push({ viewport, ...layout });
    }
    await taskHistory.getByRole("button", { name: "显示当前任务记录", exact: true }).click();
    await answer.scrollIntoViewIfNeeded();
    await page.screenshot({ path: resolve(output, "correction-390.png") });
    await answer.getByRole("checkbox", { name: /确认切换到候选修订/u }).check();
    await answer.getByRole("button", { name: "采纳候选", exact: true }).click();
    await page.waitForFunction(() => globalThis.researchReaderHarness.snapshot().packageRevision === 2 && !globalThis.researchReaderHarness.snapshot().busy);
    await page.getByRole("navigation", { name: "研究阅读视图" }).getByRole("button", { name: "随读提问", exact: true }).click();
    await page.getByText("基线与当前修订不同", { exact: true }).waitFor();
    await page.waitForFunction(() => globalThis.researchReaderHarness.snapshot().storageState === "saved");
    const state = await page.evaluate(() => globalThis.researchReaderHarness.snapshot()), metrics = await page.evaluate(() => globalThis.researchReaderHarness.metrics());
    assert.equal(state.storageState, "saved"); assert.equal(state.taskOwner.history.sequence, 1); assert.equal(state.taskOwner.entries.length, 1);
    assert.equal(metrics.calls.some(command => /llm|workbench|beichen/u.test(command)), false); assert.equal(metrics.resourcePaths.length, 1);
    assert.deepEqual(errors, []); assert.deepEqual(requests.filter(url => url !== "data:," && new URL(url).origin !== origin), []);
    await writeFile(resolve(output, "evidence.json"), JSON.stringify({ browser: await browser.version(), layouts, metrics, state: { packageRevision: state.packageRevision, storageState: state.storageState,
      mainEntries: state.taskOwner.entries.length, historyPages: state.taskOwner.history.sequence, candidateReferenceVersion: state.questions[0].correctionReference.version }, nativeBackend: "isolated test IPC; no native receipt, AI or Task acceptance is claimed" }, null, 2));
  } catch (cause) {
    if (page) { await writeFile(resolve(output, "failure.json"), JSON.stringify({ errors, html: await page.content(), state: await page.evaluate(() => globalThis.researchReaderHarness?.snapshot()).catch(() => null) }, null, 2)); await page.screenshot({ path: resolve(output, "failure.png") }); }
    throw cause;
  } finally { await browser?.close(); await new Promise(done => server.close(done)); }
});
