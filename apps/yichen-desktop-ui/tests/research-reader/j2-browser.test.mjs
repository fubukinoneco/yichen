import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const output = resolve(root, ".validation/education-j2-20261026/browser");

test("J2 real author UI keeps explicit scope and Q02 interactions in one owner across desktop, narrow and full-page projections", { timeout: 150_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: { harness: "apps/yichen-desktop-ui/tests/research-reader/browser-harness.tsx" },
    bundle: true, splitting: true, jsx: "automatic", format: "esm", platform: "browser", outdir: output, chunkNames: "chunks/[name]-[hash]", logLevel: "warning" });
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://127.0.0.1").pathname;
      if (path === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#app{width:100%;height:100%;margin:0}body{font-family:"Microsoft YaHei",sans-serif;background:var(--color-surface-content);color:var(--color-text-primary)}#app{overflow:hidden}</style></head><body><div id="app"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (/^\/(?:chunks\/)?[a-zA-Z0-9_-]+\.(?:js|css)$/u.test(path)) {
        response.setHeader("content-type", path.endsWith(".css") ? "text/css" : "text/javascript"); response.end(await readFile(resolve(output, path.slice(1))));
      } else response.writeHead(404).end();
    } catch (cause) { response.writeHead(500).end(String(cause)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  let browser, page;
  const errors = [], requests = [];
  const layouts = [];
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage({ viewport: { width: 1280, height: 900 } }); page.setDefaultTimeout(10_000);
    page.on("pageerror", error => errors.push(error.message)); page.on("request", request => requests.push(request.url()));
    const origin = `http://127.0.0.1:${server.address().port}`; await page.goto(origin);
    await page.getByRole("button", { name: "选择研读原文", exact: true }).click();
    const task = page.getByRole("region", { name: "研究任务草稿", exact: true }); await task.waitFor();
    await task.getByRole("textbox", { name: "读者层次", exact: true }).fill("非空的J2读者画像");
    await task.getByRole("button", { name: "添加已有知识", exact: true }).click();
    await task.getByRole("textbox", { name: "已有知识 1", exact: true }).fill("基础代数");
    await task.getByRole("button", { name: "添加已有知识", exact: true }).click();
    await task.getByRole("textbox", { name: "已有知识 2", exact: true }).fill("图表阅读");
    await task.getByRole("checkbox", { name: "总纲选中本节", exact: true }).check();
    await task.getByRole("checkbox", { name: "详细选中本节", exact: true }).check();
    assert.equal(await task.getByRole("checkbox", { name: "source-block-2 允许缺口", exact: true }).isDisabled(), true);
    await task.getByRole("checkbox", { name: "source-block-2 详细", exact: true }).uncheck();
    const taskSnapshot = await page.evaluate(() => globalThis.researchReaderHarness.snapshot().taskDraft);
    assert.deepEqual(taskSnapshot.priorKnowledge, ["基础代数", "图表阅读"]);
    assert.deepEqual(taskSnapshot.scope.overviewBlockIds, ["source-block-1", "source-block-2"]); assert.deepEqual(taskSnapshot.scope.detailBlockIds, ["source-block-1"]); assert.deepEqual(taskSnapshot.scope.allowedGapBlockIds, []);
    assert.equal(await task.getByRole("button", { name: "提交研究任务", exact: true }).isDisabled(), true);
    await task.locator(".rr-scope-selector").scrollIntoViewIfNeeded(); await page.screenshot({ path: resolve(output, "task-scope-desktop.png") });
    await page.setViewportSize({ width: 390, height: 844 }); await task.locator(".rr-scope-selector").scrollIntoViewIfNeeded(); await page.screenshot({ path: resolve(output, "task-scope-narrow.png") });
    layouts.push(await layout(page, "task-narrow")); await page.setViewportSize({ width: 1280, height: 900 });
    await page.evaluate(() => globalThis.researchReaderHarness.selectPackage()); await page.getByRole("button", { name: "导入阅读包", exact: true }).click();
    await page.getByRole("navigation", { name: "研究阅读视图" }).getByRole("button", { name: "随读提问", exact: true }).click();
    await page.getByRole("textbox", { name: "问题", exact: true }).fill("保留这个带明确选区和深度的问题");
    await page.getByRole("combobox", { name: "解释深度", exact: true }).selectOption("rigorous");
    await page.getByRole("checkbox", { name: "附带当前位置、选择与练习记录", exact: true }).uncheck();
    await page.getByRole("checkbox", { name: "课件补充", exact: true }).check();
    await page.locator(".rr-question-spans > summary").click(); await page.locator(".rr-span-options input").first().check();
    assert.equal(await page.getByRole("button", { name: "提交问题", exact: true }).isDisabled(), true);
    const beforeAnswer = await page.evaluate(() => globalThis.researchReaderHarness.snapshot());
    await page.evaluate(() => globalThis.researchReaderHarness.injectFixtureAnswer());
    const answer = page.getByRole("region", { name: "问题回答", exact: true }); await answer.waitFor();
    assert.ok(await answer.getByText("合成回答：这项观察只在所附材料的条件内成立。", { exact: true }).isVisible());
    await answer.locator(".rr-cite").first().click(); await answer.getByRole("region", { name: "回答证据", exact: true }).waitFor();
    await answer.getByRole("button", { name: "互动旁支", exact: true }).click();
    await answer.getByRole("button", { name: /核对前提/u }).click();
    assert.ok(await answer.getByText("合成回答：核对前提条件", { exact: true }).last().isVisible());
    assert.deepEqual(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().session), beforeAnswer.session);
    await answer.getByRole("button", { name: "补充课件", exact: true }).click();
    await answer.getByRole("button", { name: "展开回答下一步", exact: true }).click();
    assert.ok(await answer.getByText("补充课件必须保留观察的适用条件。", { exact: true }).isVisible());
    await answer.getByText("回答课件讲者备注", { exact: true }).click();
    assert.ok(await answer.getByText("合成讲者备注：先核对来源，再讨论推广。", { exact: true }).isVisible());
    await answer.locator(".rr-answer-player").scrollIntoViewIfNeeded(); await page.screenshot({ path: resolve(output, "answer-courseware-desktop.png") });
    await page.evaluate(() => globalThis.researchReaderHarness.transfer("full_page"));
    await page.getByRole("region", { name: "回答补充课件", exact: true }).waitFor();
    assert.equal((await page.evaluate(() => globalThis.researchReaderHarness.snapshot().answerPresentation)).kind, "courseware");
    await page.screenshot({ path: resolve(output, "answer-full-page.png") });
    await page.evaluate(() => globalThis.researchReaderHarness.transfer("window"));
    await page.evaluate(() => globalThis.researchReaderHarness.flush()); await page.reload();
    await page.getByRole("region", { name: "问题回答", exact: true }).waitFor();
    const restored = await page.evaluate(() => globalThis.researchReaderHarness.snapshot());
    assert.deepEqual(restored.taskDraft, taskSnapshot); assert.equal(restored.questionOptions.depth, "rigorous"); assert.equal(restored.questionOptions.includeCurrentContext, false); assert.equal(restored.questionOptions.selectedSpanRefs.length, 1);
    assert.equal(restored.questions.length, 1); assert.equal(restored.answerPresentation.kind, "courseware"); assert.equal(restored.answerPresentation.session.slideStep, 1);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("textbox", { name: "问题", exact: true }).scrollIntoViewIfNeeded(); await page.screenshot({ path: resolve(output, "question-options-narrow.png") }); layouts.push(await layout(page, "question-narrow"));
    await page.getByRole("region", { name: "问题回答", exact: true }).getByRole("button", { name: "互动旁支", exact: true }).click();
    await page.getByRole("region", { name: "回答互动旁支", exact: true }).scrollIntoViewIfNeeded(); await page.screenshot({ path: resolve(output, "answer-branch-narrow.png") }); layouts.push(await layout(page, "answer-narrow"));
    await page.evaluate(() => globalThis.researchReaderHarness.selectNewerPackage()); await page.getByRole("button", { name: "导入阅读包 JSON", exact: true }).click();
    await page.getByRole("navigation", { name: "研究阅读视图" }).getByRole("button", { name: "随读提问", exact: true }).click();
    const stale = page.getByRole("region", { name: "问题回答", exact: true }); await stale.waitFor(); assert.ok(await stale.getByText("基线与当前修订不同", { exact: true }).isVisible());
    assert.equal(await stale.getByRole("button", { name: "互动旁支", exact: true }).isDisabled(), true);
    await page.evaluate(() => globalThis.researchReaderHarness.switchInstance("reader-j2-b")); await page.getByRole("button", { name: "导入阅读包", exact: true }).waitFor();
    assert.deepEqual(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().questions), []);
    await page.evaluate(() => globalThis.researchReaderHarness.switchInstance("reader-browser-a")); await page.getByRole("navigation", { name: "研究阅读视图" }).waitFor();
    assert.equal((await page.evaluate(() => globalThis.researchReaderHarness.snapshot().questions)).length, 1);
    const metrics = await page.evaluate(() => globalThis.researchReaderHarness.metrics());
    assert.equal(metrics.activeWorkers, 0); assert.deepEqual(metrics.calls.filter(command => /llm|workbench|beichen/u.test(command)), []); assert.deepEqual(errors, []);
    assert.deepEqual(requests.filter(url => url !== "data:," && new URL(url).origin !== origin), []);
    await writeFile(resolve(output, "metrics.json"), JSON.stringify({ nativeBackend: "isolated-tauri-mock", answerInput: "typed-test-fixture-only", generationAvailable: false, questionAvailable: false, taskScope: taskSnapshot.scope, questions: restored.questions.length, layouts, ...metrics }, null, 2));
  } catch (cause) {
    if (page) { await writeFile(resolve(output, "failure.json"), JSON.stringify({ failure: String(cause), errors, snapshot: await page.evaluate(() => globalThis.researchReaderHarness?.snapshot()), html: await page.content() }, null, 2)); await page.screenshot({ path: resolve(output, "failure.png") }); }
    throw cause;
  } finally { await browser?.close(); await new Promise(done => server.close(done)); }
});

async function layout(page, name) {
  const result = await page.evaluate(() => {
    const root = document.querySelector(".research-reader-component"); const main = document.querySelector(".rr-main");
    const badButtons = [...root.querySelectorAll("button")].filter(button => button.getClientRects().length && button.scrollWidth > button.clientWidth + 1).map(button => button.textContent);
    return { root: root.clientWidth, scroll: root.scrollWidth, main: main.clientWidth, mainScroll: main.scrollWidth, body: document.body.scrollWidth, badButtons };
  });
  assert.ok(result.scroll <= result.root + 1); assert.ok(result.mainScroll <= result.main + 1); assert.ok(result.body <= 391); assert.deepEqual(result.badButtons, []);
  return { name, ...result };
}
