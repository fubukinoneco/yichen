import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, ".tmp/explorer-workspaces-browser");
const evidence = resolve(root, process.env.YICHEN_EXPLORER_EVIDENCE_ROOT || ".tmp/task10-explorer-production");
const ref = value => value.toString(16).padStart(64, "0");
const browseCalls = (page, start = 0) => page.evaluate(start => window.explorerFixture.trace.slice(start)
  .filter(({ operation }) => /^(?:local_files_(?:roots|enter_root|list|view_(?:open|home|replace|navigate(?:_display)?|parent)))$/.test(operation)), start);

test("production file and logic organizers preserve real ports, selection, navigation and narrow-window layout", { timeout: 150_000 }, async () => {
  await mkdir(output, { recursive: true });
  await mkdir(evidence, { recursive: true });
  await build({ absWorkingDir: root, bundle: true, jsx: "automatic", format: "esm", platform: "browser",
    define: { "process.env.NODE_ENV": '"test"' }, external: ["/brand/*"], loader: { ".css": "css" },
    entryPoints: ["apps/yichen-desktop-ui/tests/browser/explorer-workspaces-harness.tsx"], outfile: resolve(output, "harness.js"),
    plugins: [{ name: "inline-css", setup(builder) {
      builder.onResolve({ filter: /\.css\?inline$/ }, async args => {
        const result = await builder.resolve(args.path.slice(0, -7), { resolveDir: args.resolveDir, kind: args.kind });
        return result.errors.length ? { errors: result.errors } : { path: result.path, namespace: "inline-css" };
      });
      builder.onLoad({ filter: /.*/, namespace: "inline-css" }, async args => ({ contents: `export default ${JSON.stringify(await readFile(args.path, "utf8"))}`, loader: "js" }));
    } }],
  });
  const server = createServer(async (request, response) => {
    try {
      const pathname = new URL(request.url, "http://fixture.invalid").pathname;
      if (pathname === "/") {
        response.setHeader("content-type", "text/html;charset=utf-8");
        response.end('<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (pathname === "/harness.js" || pathname === "/harness.css") {
        response.setHeader("content-type", pathname.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, pathname.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
  let browser, page;
  const errors = [], reports = [];
  const screenshot = name => page.screenshot({ path: resolve(evidence, `${name}.png`), fullPage: true });
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage();
    page.setDefaultTimeout(12_000);
    page.on("pageerror", error => errors.push(error.message));
    const url = `http://127.0.0.1:${server.address().port}`;
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
      await page.goto(`${url}/?page=files`);
      const nav = page.locator(".local-files__navigation");
      const drives = page.locator(".local-files__roots");
      const driveC = nav.getByRole("button", { name: "C:\\", exact: true });
      const driveD = nav.getByRole("button", { name: "D:\\", exact: true });
      const openNav = async () => { if (width === 390) await page.getByRole("button", { name: "位置导航", exact: true }).click(); };
      const showRoot = () => page.locator('.local-files__address-row button[aria-label="此电脑"]').click();
      const file = name => page.locator(".local-files__content").getByText(name, { exact: true });
      const homeC = drives.getByRole("button", { name: "C:\\", exact: true });
      await homeC.waitFor();
      assert.deepEqual((await browseCalls(page)).map(call => call.operation), ["local_files_view_open", "local_files_roots"]);
      await openNav();
      const rootDisclosure = await page.evaluate(() => window.explorerFixture.trace.length);
      await nav.getByRole("button", { name: "收起 此电脑", exact: true }).click();
      assert.equal(await driveC.count(), 0);
      assert.equal(await homeC.isVisible(), true);
      await nav.getByRole("button", { name: "展开 此电脑", exact: true }).click();
      assert.equal(await driveD.isVisible(), true);
      assert.deepEqual(await browseCalls(page, rootDisclosure), []);
      if (width === 390) await nav.getByRole("button", { name: "关闭位置导航", exact: true }).click();
      await homeC.click();
      await page.waitForFunction(() => document.querySelectorAll("tr[data-file-ref]").length === 13 && !document.querySelector(".local-files[aria-busy=true]"));
      const rows = page.locator("tr[data-file-ref]");
      assert.equal(await page.locator("input[type=checkbox]").count(), 0);
      const names = await rows.locator(".local-files__name").allTextContents();
      assert.ok(names.indexOf("file2.txt") < names.indexOf("file10.txt"));
      assert.ok((await rows.first().locator(".workspace-item-symbol").getAttribute("class")).includes("folder"));
      const beforeFilter = await page.evaluate(() => window.explorerFixture.trace.length);
      await page.getByRole("searchbox", { name: "筛选当前列表" }).fill("file");
      assert.equal(await rows.count(), 2);
      await page.locator("summary[aria-label=当前列表排序]").click();
      await page.getByLabel("当前列表排序依据").selectOption("size");
      await page.getByLabel("当前列表排序方向").selectOption("desc");
      await page.getByLabel("当前列表排序方向").press("Escape");
      assert.equal(await page.locator("details[open]").count(), 0);
      assert.deepEqual(await rows.locator(".local-files__name").allTextContents(), ["file10.txt", "file2.txt"]);
      const filterCalls = await page.evaluate(start => window.explorerFixture.trace.slice(start).map(value => value.operation), beforeFilter);
      assert.equal(filterCalls.some(value => ["local_files_list", "local_files_view_navigate", "local_files_view_home"].includes(value)), false);
      await page.getByRole("searchbox", { name: "筛选当前列表" }).fill("");
      const selected = page.locator(`tr[data-file-ref="${ref(20)}"]`);
      await selected.locator(".local-files__name").click();
      assert.equal(await rows.locator("xpath=self::*[@aria-selected='true']").count(), 1);
      await page.getByRole("button", { name: "重命名", exact: true }).click();
      assert.equal(await page.getByRole("textbox", { name: "名称", exact: true }).inputValue(), "项目说明.docx");
      await page.getByRole("textbox", { name: "名称", exact: true }).press("Escape");
      assert.equal(await page.locator(".local-files__name-editor").count(), 0);
      await page.getByRole("button", { name: "详情", exact: true }).click();
      assert.equal(await page.locator(".local-files__details h2").textContent(), "项目说明.docx");
      reports.push(await layout(page, "files", width));
      await screenshot(`files-${width}-list-details`);
      await page.getByRole("button", { name: "关闭详情", exact: true }).click();
      await page.getByRole("button", { name: "网格视图", exact: true }).click();
      await page.waitForSelector(".local-files[data-presentation=grid]");
      reports.push(await layout(page, "files", width));
      await screenshot(`files-${width}-grid`);
      await page.getByRole("button", { name: "列表视图", exact: true }).click();
      await openNav();
      assert.equal(await nav.locator('ul[aria-label="目录导航"] > li > ul > li > ul > li').count(), 3);
      assert.equal(await nav.getByRole("button", { name: "展开 D:\\", exact: true }).count(), 0);
      const driveDisclosure = await page.evaluate(() => window.explorerFixture.trace.length);
      await nav.getByRole("button", { name: "收起 C:\\", exact: true }).click();
      assert.equal(await nav.getByRole("button", { name: "创作资料", exact: true }).count(), 0);
      assert.equal(await file("项目说明.docx").isVisible(), true);
      await nav.getByRole("button", { name: "展开 C:\\", exact: true }).click();
      assert.deepEqual(await browseCalls(page, driveDisclosure), []);
      assert.equal(await nav.evaluate(element => element.scrollWidth <= element.clientWidth + 1), true);
      await screenshot(`files-${width}-tree`);
      const childStart = await page.evaluate(() => window.explorerFixture.trace.length);
      await nav.getByRole("button", { name: "创作资料", exact: true }).click();
      await file("子目录文稿.txt").waitFor();
      assert.equal(await drives.count(), 0);
      assert.deepEqual((await browseCalls(page, childStart)).map(call => call.operation), ["local_files_view_navigate_display", "local_files_list"]);
      await openNav();
      assert.equal(await nav.getByRole("button", { name: "创作资料", exact: true }).getAttribute("aria-current"), "location");
      await nav.getByRole("button", { name: "参考资料", exact: true }).click();
      await file("参考文稿.txt").waitFor();
      await openNav();
      const ancestorStart = await page.evaluate(() => window.explorerFixture.trace.length);
      await driveC.click();
      await file("项目说明.docx").waitFor();
      assert.deepEqual((await browseCalls(page, ancestorStart)).map(call => call.operation), ["local_files_view_parent", "local_files_view_parent", "local_files_list"]);

      const tableStart = await page.evaluate(() => window.explorerFixture.trace.length);
      await page.locator(".local-files__content").getByRole("button", { name: "归档", exact: true }).click();
      await file("归档文稿.txt").waitFor();
      assert.deepEqual((await browseCalls(page, tableStart)).map(call => call.operation), ["local_files_view_navigate_display", "local_files_list"]);
      await openNav();
      const switchDrive = await page.evaluate(() => ({ start: window.explorerFixture.trace.length,
        oldChoice: window.explorerFixture.session.controller.snapshot().navigationRoots.find(root => root.displayName === "D:\\")?.key }));
      await driveD.click();
      await file("D盘文稿.txt").waitFor();
      const driveCalls = await browseCalls(page, switchDrive.start);
      assert.deepEqual(driveCalls.map(call => call.operation), ["local_files_view_replace", "local_files_roots", "local_files_enter_root", "local_files_list"]);
      assert.notEqual(driveCalls[2].arguments.rootId, switchDrive.oldChoice);
      assert.equal(await drives.count(), 0);

      if (width === 1440) {
        await driveC.click();
        await file("项目说明.docx").waitFor();
        const failedChild = await page.evaluate(() => {
          window.explorerFixture.refuseNextChild("local_files.denied"); return window.explorerFixture.trace.length;
        });
        await nav.getByRole("button", { name: "创作资料", exact: true }).click();
        await page.getByRole("alert").filter({ hasText: "当前没有此文件或目录的权限" }).waitFor();
        assert.equal(await drives.count(), 0);
        assert.equal(await nav.getByRole("button", { name: "此电脑", exact: true }).getAttribute("aria-current"), null);
        assert.deepEqual((await browseCalls(page, failedChild)).map(call => call.operation), ["local_files_view_navigate_display"]);

        await showRoot(); await homeC.click(); await file("项目说明.docx").waitFor();
        const missingStart = await page.evaluate(() => { window.explorerFixture.rootAvailability("unavailable"); return window.explorerFixture.trace.length; });
        await driveD.click();
        await page.getByRole("alert").filter({ hasText: "文件服务暂时不可用" }).waitFor();
        assert.equal(await drives.count(), 0);
        assert.deepEqual((await browseCalls(page, missingStart)).map(call => call.operation), ["local_files_view_replace", "local_files_roots"]);
        await page.evaluate(() => window.explorerFixture.rootAvailability("unchecked"));
        await showRoot(); await homeC.click(); await file("项目说明.docx").waitFor();
        const raceStart = await page.evaluate(() => { window.explorerFixture.pauseNextRoots(); return window.explorerFixture.trace.length; });
        await driveD.click();
        await page.waitForFunction(start => window.explorerFixture.trace.slice(start).some(call => call.operation === "local_files_roots"), raceStart);
        await showRoot(); await homeC.waitFor();
        await page.evaluate(async () => { window.explorerFixture.releaseRoots(); await new Promise(resolve => setTimeout(resolve, 0)); });
        assert.equal(await homeC.isVisible(), true);
        assert.deepEqual((await browseCalls(page, raceStart)).map(call => call.operation),
          ["local_files_view_replace", "local_files_roots", "local_files_view_home", "local_files_roots"]);
      }
      if (width === 390) {
        assert.equal(await page.locator(".local-files__workspace").getAttribute("data-navigation-open"), "false");
        await page.getByRole("button", { name: "位置导航", exact: true }).click();
        await page.getByRole("button", { name: "关闭位置导航", exact: true }).click();
        assert.equal(await page.locator(".local-files__navigation").isVisible(), false);
      }
      const trace = await page.evaluate(() => window.explorerFixture.trace.map(value => value.operation));
      assert.equal(trace.some(value => /(?:execute|submit|mkdir|create_file|rename|delete|transfer|publish|grant)/.test(value)), false);

      await page.goto(`${url}/?page=logic`);
      await page.waitForSelector('.resource-logic__desktop-item[title="创作资料"]');
      await page.getByRole("button", { name: "新建逻辑文件夹", exact: true }).click();
      await page.getByRole("textbox", { name: /文件夹名称/ }).fill("本轮资料");
      await page.getByRole("dialog").getByRole("button", { name: "确认", exact: true }).click();
      await page.waitForSelector('.resource-logic__desktop-item[title="本轮资料"]');
      await page.locator('.resource-logic__desktop-item[title="本轮资料"]').click();
      await page.getByRole("button", { name: "重命名逻辑文件夹", exact: true }).click();
      await page.getByRole("textbox", { name: /文件夹名称/ }).fill("改名资料");
      await page.getByRole("dialog").getByRole("button", { name: "确认", exact: true }).click();
      await page.waitForSelector('.resource-logic__desktop-item[title="改名资料"]');
      assert.equal(await page.locator(".resource-logic__status [role=status]").textContent(), "逻辑文件夹已重命名");
      assert.equal(await page.locator(".resource-logic__feedback").count(), 0);
      assert.ok(await page.locator(".resource-logic__disclosure[aria-expanded] > svg").count() > 0);
      await page.locator('.resource-logic__desktop-item[title="创作资料"]').dblclick();
      await page.waitForSelector('.resource-logic__desktop-item[title="拍摄参考集"]');
      await page.locator('.resource-logic__desktop-item[title="拍摄参考集"]').click();
      assert.equal(await page.getByRole("button", { name: "移动资源包", exact: true }).count(), 1);
      assert.equal(await page.getByRole("button", { name: "移除逻辑文件夹关系", exact: true }).count(), 0);
      await page.getByRole("button", { name: "资源详情", exact: true }).click();
      assert.equal(await page.locator(".resource-logic__details h2").textContent(), "拍摄参考集");
      reports.push(await layout(page, "logic", width));
      await screenshot(`logic-${width}-list-details`);
      await page.getByRole("button", { name: "关闭资源详情", exact: true }).click();
      await page.getByRole("button", { name: "网格视图", exact: true }).click();
      reports.push(await layout(page, "logic", width));
      await screenshot(`logic-${width}-grid`);
      await page.locator('.resource-logic__desktop-item[title="拍摄参考集"]').dblclick();
      await page.waitForFunction(() => [...document.querySelectorAll(".resource-item-icon img")].some(image => image.complete && image.naturalWidth > 0));
      assert.equal(await page.getByRole("button", { name: "移动资源包", exact: true }).count(), 0);
      await screenshot(`logic-${width}-package-custom-preview`);
      await page.getByRole("button", { name: "返回上级目录", exact: true }).click();
      await page.getByRole("textbox", { name: "搜索资源逻辑目录", exact: true }).fill("拍摄参考集");
      await page.getByRole("textbox", { name: "搜索资源逻辑目录", exact: true }).press("Enter");
      await page.waitForFunction(() => document.querySelector(".resource-logic__folder-pane")?.textContent.includes("拍摄参考集"));
      if (width === 390) {
        assert.equal(await page.locator(".resource-logic__folder-pane").isVisible(), true);
        await screenshot("logic-390-search-navigation");
        await page.getByRole("button", { name: "关闭逻辑目录导航", exact: true }).click();
        assert.equal(await page.locator(".resource-logic__folder-pane").isVisible(), false);
      }
      const logicTrace = await page.evaluate(() => window.explorerFixture.trace);
      assert.deepEqual(logicTrace.filter(value => value.operation === "logic.create").map(value => value.arguments), [{ parent_folder_id: null, name: "本轮资料" }]);
      assert.equal(logicTrace.filter(value => value.operation === "logic.rename").length, 1);
      assert.equal(logicTrace.some(value => value.operation === "logic.move-package" || value.operation === "logic.delete"), false);
      assert.equal(await page.locator("[aria-label=资源逻辑管理] input[type=checkbox]").count(), 0);
    }
    assert.deepEqual(errors, []);
    await writeFile(resolve(evidence, "report.json"), JSON.stringify({ backend: "production-components-explicit-synthetic-ports-no-native-writes", reports, errors }, null, 2));
  } catch (error) {
    if (page) {
      await screenshot("failure");
      const state = await page.evaluate(() => ({ trace: window.explorerFixture?.trace, fileState: window.explorerFixture?.session.controller.snapshot() }));
      await writeFile(resolve(evidence, "failure.json"), JSON.stringify({ message: String(error), errors, state }, null, 2));
    }
    throw error;
  }
  finally { await browser?.close(); await new Promise(done => server.close(done)); }
});

async function layout(page, kind, width) {
  const result = await page.evaluate(({ kind, width }) => {
    const surface = document.querySelector(kind === "files" ? ".local-files" : ".resource-logic");
    const selector = kind === "files" ? ".local-files__toolbar > .local-files__tools > button, .local-files__toolbar summary" : ".resource-logic__command-row button";
    const clipped = [...surface.querySelectorAll(selector)].flatMap(element => {
      const bounds = element.getBoundingClientRect();
      if (!bounds.width || !bounds.height) return [];
      return bounds.left < -1 || bounds.right > width + 1 ? [{ title: element.getAttribute("aria-label") ?? element.title, left: bounds.left, right: bounds.right }] : [];
    });
    const sample = surface.querySelector(kind === "files" ? ".local-files__name [title]" : ".resource-logic__desktop-label, .resource-logic__package-item span");
    return { kind, width, documentOverflow: document.documentElement.scrollWidth > width, surfaceOverflow: surface.scrollWidth > surface.clientWidth + 1, clipped,
      fontFamily: getComputedStyle(surface).fontFamily, titleFontFamily: getComputedStyle(surface.querySelector("h1")).fontFamily,
      rowFontFamily: sample ? getComputedStyle(sample).fontFamily : null };
  }, { kind, width });
  const { fontFamily, titleFontFamily, rowFontFamily, ...bounds } = result;
  assert.deepEqual(bounds, { kind, width, documentOverflow: false, surfaceOverflow: false, clipped: [] });
  if (kind === "logic" && width <= 700) assert.equal(await page.locator(".resource-logic__location-row .resource-logic__desktop-up").evaluate(element => getComputedStyle(element).fontSize), "0px");
  const session = await page.context().newCDPSession(page);
  try {
    await session.send("DOM.enable"); await session.send("CSS.enable");
    const { root } = await session.send("DOM.getDocument");
    const { nodeId } = await session.send("DOM.querySelector", { nodeId: root.nodeId, selector: kind === "files" ? ".local-files h1" : ".resource-logic h1" });
    result.platformFonts = (await session.send("CSS.getPlatformFontsForNode", { nodeId })).fonts;
    const row = await session.send("DOM.querySelector", { nodeId: root.nodeId,
      selector: kind === "files" ? ".local-files__name [title], .local-files__tile-name" : ".resource-logic__desktop-label" });
    if (row.nodeId) result.rowPlatformFonts = (await session.send("CSS.getPlatformFontsForNode", { nodeId: row.nodeId })).fonts;
  } finally { await session.detach(); }
  return result;
}
