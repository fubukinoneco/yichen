import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { basename, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const scratch = resolve(process.env.YICHEN_ARTIFACT_OUTPUT ?? resolve(root, ".tmp/conversation-copy-browser"));
const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
const copyName = /复制/u;

async function captureCopy(button, expected, page, results, name) {
  const before = await page.evaluate(() => window.copyProbe.writes.length);
  if (await button.count() === 0) return false;
  const label = await button.getAttribute("aria-label") ?? await button.textContent();
  const title = await button.getAttribute("title");
  const svg = button.locator("svg").first();
  const icon = await svg.count() === 0 ? null : await svg.getAttribute("class");
  await button.click();
  await page.waitForFunction((n) => window.copyProbe.writes.length > n, before);
  const written = await page.evaluate((n) => window.copyProbe.writes.slice(n), before);
  assert.deepEqual(written, [expected], name);
  results[name] = { label, title, icon, exact: true, chars: written[0].length,
    ...(written[0].length > 250 ? { prefix: written[0].slice(0, 18), tail: written[0].slice(-15) } : { value: written[0] }) };
  return true;
}

async function denyCopy(button, error, page) {
  const before = await page.evaluate(() => window.copyProbe.writes);
  await page.evaluate(() => { window.copyProbe.deny = true; });
  await button.click();
  await error.waitFor();
  assert.deepEqual(await page.evaluate(() => window.copyProbe.writes), before, "a denied clipboard write must not substitute another value");
  assert.deepEqual(await page.evaluate(() => window.copyProbe.fallbacks), []);
  await page.evaluate(() => { window.copyProbe.deny = false; });
}

async function workbench(page, url, results) {
  await page.goto(url + "/workbench#conversation-copy");
  const directory = page.getByText("切换会话", { exact: true });
  await directory.click();
  await page.getByRole("button", { name: "引用来源", exact: true }).click();
  await directory.click();
  const messages = page.getByLabel("会话消息", { exact: true });
  const row = (text) => messages.locator("article").filter({ hasText: text });
  const user = row("用户原文探针");
  await user.waitFor();
  const fixture = await page.evaluate(() => window.codexFixture.copyTexts);
  assert.notEqual(fixture.firstRequest, fixture.secondRequest);
  results.request_ids = [fixture.firstRequest, fixture.secondRequest];
  const userAction = user.getByRole("button", { name: "复制消息", exact: true });
  assert.ok(await captureCopy(userAction, fixture.user, page, results, "user"));
  const final = row("最终正文探针");
  assert.ok(await captureCopy(final.getByRole("button", { name: "复制总结", exact: true }),
    fixture.finalFirst + "\n\n" + fixture.finalLast, page, results, "grouped_final"));
  assert.ok(await captureCopy(final.getByRole("button", { name: "复制代码", exact: true }),
    "console.log('原码');", page, results, "code_only"));

  const approval = messages.getByRole("region", { name: "操作审批", exact: true });
  await approval.waitFor();
  await approval.getByText("操作详情", { exact: true }).click();
  const failure = messages.locator(".interactive-turn-activity[data-error=true]");
  await failure.filter({ hasText: "模型响应无法使用" }).waitFor();
  const streaming = row("正在生成的探针正文");
  await streaming.waitFor();
  for (const [name, container] of [["approval", approval], ["failure", failure], ["unfinished_message", streaming]]) {
    assert.equal(await container.getByRole("button", { name: copyName }).count(), 0, name);
    results[name] = { visible: true, copyButton: false };
  }
  assert.equal(await messages.getByRole("button", { name: "复制请求编号", exact: true }).count(), 0);
  await denyCopy(userAction, user.getByRole("alert").filter({ hasText: "无法写入剪贴板。" }), page);
  results.denied = { writeRejected: true, previousValueRetained: true };

  const history = row("历史正文探针");
  const partial = row("阶段答复探针");
  await history.waitFor();
  await partial.waitFor();
  results.historyVisible = true;
  const historyCopied = await captureCopy(history.getByRole("button", { name: "复制消息", exact: true }), fixture.history, page, results, "history");
  const partialCopied = await captureCopy(partial.getByRole("button", { name: "复制消息", exact: true }), fixture.partial, page, results, "partial");
  results.historyCopyButton = historyCopied;
  results.partialCopyButton = partialCopied;

  await directory.click();
  const target = page.getByRole("button", { name: "同名验证会话", exact: true }).nth(1);
  await target.click({ button: "right" });
  const hex = (n) => n.toString(16).padStart(32, "0");
  assert.ok(await captureCopy(page.getByRole("menuitem", { name: "复制对话 ID（链接）", exact: true }),
    "yichen://wb/" + Buffer.from(hex(7), "hex").toString("base64url") + "." + "A".repeat(16), page, results, "link"));
  assert.equal(await page.evaluate(() => window.codexFixture.calls.filter((call) => /turn_start|approval_resolve/u.test(call.name)).length), 0);
  assert.ok(historyCopied && partialCopied, "visible completed assistant text outside grouped summaries requires a message-copy action");
}

async function native(page, url, results) {
  const panel = page.locator(".ai-conversation");
  const entry = (id) => panel.locator(`[data-message-id="${id}"]`);
  const number = (container) => container.getByRole("button", { name: "复制请求编号", exact: true });
  const text = (container) => container.getByRole("button", { name: "复制消息正文", exact: true });
  await page.goto(url + "/native");
  await number(entry("user")).waitFor();
  const fixture = await page.evaluate(() => window.nativeCopyFixture);
  assert.notEqual(fixture.ids.user, fixture.ids.model);
  assert.ok(await captureCopy(number(entry("user")), fixture.ids.user, page, results, "user_request_id"));
  assert.ok(await captureCopy(number(entry("model")), fixture.ids.model, page, results, "model_request_id"));
  const userCopied = await captureCopy(text(entry("user")), fixture.userText, page, results, "user_body");
  const modelCopied = await captureCopy(text(entry("model")), fixture.modelText, page, results, "model_body");
  results.userBodyButton = userCopied;
  results.modelBodyButton = modelCopied;
  if (userCopied && modelCopied) {
    const ordered = await entry("user").getByRole("button", { name: copyName }).evaluateAll((buttons) =>
      buttons.map((button) => button.getAttribute("aria-label")));
    assert.deepEqual(ordered, ["复制消息正文", "复制请求编号"]);
    assert.notEqual(results.user_body.icon, results.user_request_id.icon);
    await denyCopy(text(entry("user")), entry("user").getByRole("alert"), page);
    results.denied = { writeRejected: true, previousValueRetained: true };
  }
  for (const id of ["process", "system"]) assert.equal(await entry(id).getByRole("button", { name: copyName }).count(), 0);

  const back = page.getByRole("button", { name: "返回会话列表" });
  const singlePane = await back.isVisible();
  if (singlePane) await back.click();
  await page.getByRole("button", { name: "显示已关闭会话" }).click();
  if (singlePane) await page.getByRole("button", { name: "隔离北辰会话", exact: true }).click();
  assert.equal(await page.getByRole("textbox", { name: "对话输入" }).count(), 0);
  assert.ok(await captureCopy(number(entry("user")), fixture.ids.user, page, results, "readonly_request_id"));
  const closedCopied = await captureCopy(text(entry("user")), fixture.userText, page, results, "readonly_body");
  results.readonlyBodyButton = closedCopied;

  await page.goto(url + "/native?scenario=running");
  await number(entry("running")).waitFor();
  const runningCopied = await captureCopy(text(entry("running")), fixture.runningText, page, results, "current_visible_body");
  results.runningBodyButton = runningCopied;

  await page.goto(url + "/native?scenario=failed");
  const errorActions = panel.locator(".ai-conversation-error + span");
  await number(errorActions).waitFor();
  assert.equal(await text(errorActions).count(), 0, "a reverted send has no message body to copy from its error control");
  assert.ok(await captureCopy(number(errorActions), fixture.ids.failure, page, results, "failed_submission_request_id"));
  assert.ok(userCopied && modelCopied && closedCopied && runningCopied, "ordinary native messages must offer text as well as a separate request-number action");
}

test("native Beichen and Workbench copy controls target visible content, not request metadata", { timeout: 90_000 }, async (t) => {
  const options = await createBuildOptions(scratch, { production: true, splitting: false });
  const result = await build({ ...options, outdir: scratch, entryNames: "[name]", minify: false, write: false,
    entryPoints: {
      workbench: "apps/yichen-desktop-ui/tests/fixtures/interactive-codex-browser.tsx",
      native: "apps/yichen-desktop-ui/tests/fixtures/native-conversation-copy-browser.tsx",
    } });
  const assets = new Map(result.outputFiles.map((file) => ["/" + basename(file.path), file.contents]));
  assets.set("/desktop-v2.css", await readFile(resolve(root, "apps/yichen-desktop-ui/src/design/desktop-v2.css")));
  const server = createServer((request, response) => {
    const path = new URL(request.url, "http://fixture.invalid").pathname;
    const asset = assets.get(path);
    if (asset !== undefined) {
      response.setHeader("Content-Type", path.endsWith(".css") ? "text/css" : "text/javascript");
      response.end(asset);
    } else if (path === "/workbench" || path === "/native") {
      response.setHeader("Content-Type", "text/html; charset=utf-8");
      response.end(`<!doctype html><html lang="zh-CN"><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/desktop-v2.css"><link rel="stylesheet" href="${path}.css"></head><body style="margin:0"><div id="root"></div><script type="module" src="${path}.js"></script></body></html>`);
    } else response.writeHead(404).end();
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const url = `http://127.0.0.1:${server.address().port}`;
  const report = { testSurface: "headless Chromium, production React, synthetic Tauri replies", clipboard: "writeText argument capture only; no system clipboard/IPC fallback", results: {} };
  let browser;
  try {
    browser = await chromium.launch({ headless: true,
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    report.browser = browser.version();
    for (const [layout, viewport] of [["desktop", { width: 1240, height: 860 }], ["narrow", { width: 390, height: 844 }]]) {
      for (const [name, run] of [["Workbench", workbench], ["native Beichen", native]]) await t.test(`${name} on ${layout}`, async () => {
        const results = report.results[`${name} ${layout}`] = {};
        const page = await browser.newPage({ viewport });
        const errors = [], external = [];
        page.setDefaultTimeout(7_500);
        page.on("pageerror", (error) => errors.push(error.message));
        await page.route("**/*", (route) => {
          if (new URL(route.request().url()).origin === url) return route.continue();
          external.push(route.request().url());
          return route.abort();
        });
        await page.addInitScript(() => {
          const probe = window.copyProbe = { writes: [], deny: false, fallbacks: [] };
          Object.defineProperty(navigator, "clipboard", { configurable: true, value: { async writeText(value) {
            if (probe.deny) throw new DOMException("Synthetic clipboard denial", "NotAllowedError");
            probe.writes.push(value);
          } } });
          Object.defineProperty(document, "execCommand", { value: (command) => { probe.fallbacks.push(command); return false; } });
        });
        try { await run(page, url, results); }
        catch (error) { results.failure = String(error); throw error; }
        finally {
          results.errors = errors;
          results.external = external;
          const fallbacks = await page.evaluate(() => window.copyProbe?.fallbacks ?? []);
          await page.close();
          assert.deepEqual({ errors, external, fallbacks }, { errors: [], external: [], fallbacks: [] });
        }
      });
    }
  } finally {
    await browser?.close();
    await new Promise((done) => server.close(done));
    if (evidence) {
      await mkdir(evidence, { recursive: true });
      await writeFile(resolve(evidence, "conversation-copy-browser.json"), JSON.stringify(report, null, 2));
    }
  }
});
