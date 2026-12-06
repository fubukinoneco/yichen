import assert from "node:assert/strict";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const built = await build({ entryPoints: [fileURLToPath(new URL("./fixtures/views-browser.tsx", import.meta.url))],
  bundle: true, write: false, outfile: "fixture.js", format: "esm", platform: "browser", jsx: "automatic",
  define: { "process.env.NODE_ENV": '"production"' } });
const assets = new Map(built.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file.contents]));
const server = createServer((request, response) => {
  if (["/", "/conversation", "/forum"].includes(request.url)) {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end('<!doctype html><html lang="zh-CN"><head><meta name="viewport" content="width=device-width, initial-scale=1"><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>');
  } else if (assets.has(request.url?.slice(1))) {
    response.setHeader("Content-Type", request.url.endsWith(".css") ? "text/css" : "text/javascript");
    response.end(assets.get(request.url.slice(1)));
  } else response.writeHead(404).end();
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
try {
  browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_CHROMIUM_PATH ? { executablePath: process.env.YICHEN_CHROMIUM_PATH } : {}) });
  const page = await browser.newPage({ viewport: { width: 1000, height: 750 } });
  const errors = []; page.on("pageerror", (error) => errors.push(error.message));
  const address = `http://127.0.0.1:${server.address().port}`;
  await page.goto(`${address}/conversation`);
  await page.waitForFunction(() => window.thinViewTest?.messageRequests.length === 1);
  await page.getByRole("button", { name: "Synthetic group" }).click();
  assert.equal(await page.getByText("暂无消息。", { exact: true }).count(), 0);
  assert.equal(await page.getByText("正在读取消息", { exact: true }).count(), 1);
  await page.evaluate(() => window.thinViewTest.finishMessage("2".repeat(32), "Old public response must stay fenced"));
  await page.waitForFunction(() => window.thinViewTest.messageRequests.length === 2);
  assert.equal(await page.getByText("Old public response must stay fenced", { exact: true }).count(), 0);
  await page.evaluate(() => window.thinViewTest.finishMessage("3".repeat(32), "Latest group response"));
  await page.getByText("Latest group response", { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.thinViewTest.messageRequests), ["2".repeat(32), "3".repeat(32)]);
  console.log("PASS synthetic conversation view fences old history and performs one latest read after actual return");

  await page.goto(`${address}/forum`);
  await page.getByRole("button", { name: "Synthetic board" }).click();
  await page.getByRole("button", { name: /Synthetic topic/ }).click();
  await page.getByText("Synthetic initial post", { exact: true }).waitFor();
  await page.getByLabel("回复内容", { exact: true }).fill("First ordinary synthetic reply");
  await page.getByRole("button", { name: "回复", exact: true }).last().click();
  await page.waitForFunction(() => window.thinViewTest.postReads() === 2);
  await page.getByLabel("回复内容", { exact: true }).fill("Draft retained during reply refresh");
  assert.equal(await page.getByRole("button", { name: "发布主题", exact: true }).count(), 0);
  assert.equal(await page.getByRole("button", { name: "回复", exact: true }).last().isDisabled(), true);
  await page.evaluate(() => window.thinViewTest.finishPosts());
  await page.getByText("Synthetic initial post", { exact: true }).waitFor();
  assert.equal(await page.getByLabel("回复内容", { exact: true }).inputValue(), "Draft retained during reply refresh");
  await page.getByRole("button", { name: "回复", exact: true }).last().click();
  await page.waitForFunction(() => window.thinViewTest.writes.length === 2);
  assert.deepEqual(await page.evaluate(() => window.thinViewTest.writes.map((write) => [write.thread_id, write.body_text])), [
    ["4".repeat(32), "First ordinary synthetic reply"], ["4".repeat(32), "Draft retained during reply refresh"]]);
  assert.deepEqual(errors, []);
  console.log("PASS synthetic forum view retains exact thread intent and draft while projection refresh is pending");
  console.log("2/2 synthetic DOM contracts passed; no native broker, authenticated Host, screenshot/aesthetic or platform acceptance");
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
