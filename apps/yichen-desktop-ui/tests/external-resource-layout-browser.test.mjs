import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_ARTIFACT_OUTPUT ?? ".tmp/external-resource-layout-browser");
const evidence = resolve(root, process.env.YICHEN_ARTIFACT_EVIDENCE ?? output);

test("formal resource tables retain full pages, bounded covers and usable narrow controls", { timeout: 120_000 }, async () => {
  await mkdir(output, { recursive: true });
  await mkdir(evidence, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/tests/browser/external-resource-layout-harness.tsx"],
    bundle: true, format: "esm", platform: "browser", outfile: resolve(output, "harness.js"), logLevel: "warning", loader: { ".woff2": "file", ".woff": "file" } });
  const server = createServer(async (request, response) => {
    try {
      const pathname = new URL(request.url, "http://127.0.0.1").pathname;
      if (pathname === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"></head><body style="margin:0;font-family:system-ui"><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (/^\/[A-Za-z0-9_-]+\.(?:js|css|woff2?)$/u.test(pathname)) {
        response.setHeader("content-type", pathname.endsWith(".js") ? "text/javascript" : pathname.endsWith(".css") ? "text/css" : "font/woff2");
        response.end(await readFile(resolve(output, pathname.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  let browser;
  try {
    const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
    const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    const page = await browser.newPage();
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    const largePng = await page.evaluate(() => {
      const canvas = document.createElement("canvas"); canvas.width = 2048; canvas.height = 2048;
      const context = canvas.getContext("2d"); context.fillStyle = "#367d80"; context.fillRect(0, 0, 2048, 2048);
      context.fillStyle = "#d94e67"; context.fillRect(512, 512, 1024, 1024);
      return canvas.toDataURL("image/png").split(",")[1];
    });
    await page.route("http://yichen-cover.localhost/**", route => route.fulfill({ status: 200, contentType: "image/png", body: Buffer.from(largePng, "base64") }));
    const results = [];
    for (const viewport of [{ width: 1366, height: 900 }, { width: 900, height: 650 }]) {
      await page.setViewportSize(viewport);
      for (const view of ["index", "overview", "database", "packages"]) {
        await page.goto(`http://127.0.0.1:${server.address().port}/?view=${view}`);
        if (view === "packages") {
          await page.getByRole("button", { name: "外部资源子模块", exact: true }).click();
          await page.locator(".external-panel__package-row").last().waitFor();
        }
        await page.getByText("Layout fixture 100", { exact: true }).waitFor();
        const scroller = page.locator(view === "index" || view === "packages" ? ".external-index__body" : ".resource-manager__overview");
        const metrics = await scroller.evaluate(element => ({ height: element.clientHeight, extent: element.scrollHeight,
          innerVerticalScrollers: [...element.querySelectorAll("*")].filter(child => {
            const style = getComputedStyle(child);
            return ["auto", "scroll"].includes(style.overflowY) && child.scrollHeight > child.clientHeight + 2;
          }).map(child => child.className) }));
        assert.ok(metrics.extent > metrics.height * 2, `${view}: the full page must remain tall`);
        assert.deepEqual(metrics.innerVerticalScrollers, [], `${view}: no compressed inner vertical table`);
        await scroller.evaluate(element => { element.scrollTop = element.scrollHeight; });
        const last = await page.getByText("Layout fixture 100", { exact: true }).boundingBox();
        assert.ok(last && last.y >= 0 && last.y + last.height <= viewport.height, `${view}: row 100 reachable by page scroll`);
        await page.screenshot({ path: resolve(evidence, `${view}-${viewport.width}-bottom.png`) });
        await scroller.evaluate(element => { element.scrollTop = 0; });
        if (view === "overview" || view === "packages") {
          await page.waitForFunction(() => [...document.images].some(image => image.naturalWidth === 2048));
          const before = await page.locator("img").first().boundingBox();
          assert.ok(before && before.width <= 64 && before.height <= 64, `${view}: declared cover bound`);
          if (view === "packages") {
            await page.locator(".external-panel__package-cover").first().dblclick();
            await page.waitForFunction(() => globalThis.externalResourceLayoutMetrics.uses === 1);
            const after = await page.locator("img").first().boundingBox();
            assert.equal(after.width, before.width);
            assert.equal(after.height, before.height);
          }
        }
        const calls = await page.evaluate(() => globalThis.externalResourceLayoutMetrics);
        assert.equal(calls.reads.filter(request => request.after_module_resource_id !== null).length, 0, "scrolling does not load beyond the explicit page");
        assert.ok(calls.reads.every(request => request.limit === 100));
        if (view !== "packages") assert.equal(calls.reads.length, 1);
        assert.deepEqual(calls.unexpectedCommands, []);
        results.push({ view, viewport, ...metrics, reads: calls.reads.length, useCalls: calls.uses });
      }
    }
    const viewport = { width: 390, height: 720 };
    await page.setViewportSize(viewport);
    for (const [view, selector] of [
      ["index", ".external-all__table-wrap"],
      ["overview", ".external-projection__scroll"],
      ["local", ".resource-overview-table__scroll"],
    ]) {
      await page.goto(`http://127.0.0.1:${server.address().port}/?view=${view}`);
      if (view === "local") await page.getByRole("rowheader", { name: /本地项甲/u }).waitFor();
      else await page.getByText("Layout fixture 100", { exact: true }).waitFor();
      const horizontal = await page.locator(selector).evaluate(element => {
        const box = element.getBoundingClientRect();
        const tools = document.querySelector(".external-all__toolbar, .external-projection__tools, .resource-overview-table__tools")?.getBoundingClientRect();
        element.scrollLeft = 60;
        const result = { client: element.clientWidth, scroll: element.scrollWidth, travel: element.scrollLeft,
          document: document.documentElement.scrollWidth, left: box.left, right: box.right, toolsRight: tools?.right };
        element.scrollLeft = 0;
        return result;
      });
      assert.ok(horizontal.scroll > horizontal.client && horizontal.travel > 0, `${view}: usable horizontal table scroll`);
      assert.ok(horizontal.left >= 0 && horizontal.right <= viewport.width, `${view}: table viewport stays in the app`);
      assert.ok(horizontal.toolsRight <= viewport.width && horizontal.document <= viewport.width, `${view}: toolbar and page stay in the app`);
      if (view === "local") {
        const name = await page.getByRole("rowheader", { name: /本地项甲/u }).boundingBox();
        assert.ok(name && name.x + 68 <= horizontal.right, "the first item name is readable without horizontal scrolling");
      }
      await page.screenshot({ path: resolve(evidence, `${view}-${viewport.width}-top.png`) });
      if (view === "local") {
        const search = page.getByRole("textbox", { name: "搜索本地资源信息表" });
        assert.equal(await page.getByText("虚拟工作文档 / 样例", { exact: true }).count(), 2);
        assert.equal(await page.getByText("虚拟未取得", { exact: true }).count(), 1);
        assert.equal(await page.getByText("磁盘未取得", { exact: true }).count(), 1);
        assert.equal(await page.getByText("磁盘C:\\resources\\actual", { exact: true }).count(), 2);
        await search.fill("本地项乙");
        await search.press("Enter");
        assert.equal(await page.locator("tbody tr").count(), 1);
        assert.equal(await page.getByRole("rowheader", { name: "本地资源甲" }).getAttribute("rowspan"), "1");
        await page.getByRole("button", { name: "查看 本地项乙" }).click();
        assert.deepEqual(await page.evaluate(() => globalThis.externalResourceLayoutMetrics.localViews), [
          { entryId: "entry-a", resourceId: 1, itemId: "item-b" },
        ]);
        await page.getByRole("button", { name: "取消搜索" }).click();
        await page.locator(".resource-column-picker summary").click();
        await page.getByRole("checkbox", { name: "最后修改时间" }).uncheck();
        assert.equal(await page.getByRole("columnheader", { name: "最后修改时间" }).count(), 0);
        await page.getByRole("button", { name: "恢复默认" }).click();
        assert.equal(await page.getByRole("columnheader", { name: "最后修改时间" }).count(), 1);
      } else if (view === "index") {
        assert.equal(await page.getByText("fixture-1", { exact: true }).count(), 1);
        assert.equal(await page.getByText("本地编组", { exact: true }).count(), 1);
        assert.equal(await page.getByText("未取得来源标识", { exact: true }).count(), 1);
        assert.ok(await page.locator("time[datetime]").count() > 0);
        const search = page.getByRole("textbox", { name: "搜索全部外部资源" });
        await search.fill("fixture-failure");
        await search.press("Enter");
        await page.getByText("第 1 页 · 未取得结果", { exact: true }).waitFor();
        assert.equal(await page.getByText(/本页 0 项|共 0 项/u).count(), 0);
      }
      results.push({ view, viewport, horizontal });
    }
    assert.deepEqual(errors, []);
    await writeFile(resolve(evidence, "external-resource-layout.json"), JSON.stringify({ results, errors, backend: "synthetic-readonly-runtime; use-prepare returns unsupported" }, null, 2));
  } finally {
    await browser?.close();
    await new Promise(done => server.close(done));
  }
});
