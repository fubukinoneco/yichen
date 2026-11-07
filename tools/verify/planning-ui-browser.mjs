import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const manualReview = process.argv.includes("--manual-review");
const dateListsOnly = process.argv.includes("--date-lists");
assert.ok(!manualReview || !dateListsOnly, "manual-review and legacy date-list checks are separate branches");
const output = resolve(root, ".tmp/planning-ui-browser", ...(manualReview ? ["manual-review"] : []));
await mkdir(output, { recursive: true });
const options = await createBuildOptions(output, {
  production: true,
  splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [
    resolve(
      root,
      "apps/yichen-desktop-ui/tests/fixtures/planning-ui-browser.tsx",
    ),
  ],
  outdir: undefined,
  outfile: resolve(output, "fixture.js"),
  splitting: false,
  write: false,
  minify: false,
});
const files = new Map(
  result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]),
);
const server = createServer((request, response) => {
  const file = files.get(request.url?.slice(1));
  if (file) {
    response.setHeader(
      "Content-Type",
      file.path.endsWith(".css") ? "text/css" : "text/javascript",
    );
    response.end(file.contents);
  } else {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(
      '<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>',
    );
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
let page;
const errors = [];
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  page = await browser.newPage({ viewport: { width: 1180, height: 850 } });
  page.on("pageerror", (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const intervals = new Map();
    const originalSet = window.setInterval.bind(window);
    const originalClear = window.clearInterval.bind(window);
    window.setInterval = (callback, delay, ...args) => {
      const id = originalSet(callback, delay, ...args);
      intervals.set(id, { callback, delay, args });
      return id;
    };
    window.clearInterval = (id) => {
      intervals.delete(id);
      originalClear(id);
    };
    window.planningTimers = {
      count: () => intervals.size,
      tick: () => {
        for (const entry of intervals.values())
          if (typeof entry.callback === "function")
            entry.callback(...entry.args);
      },
    };
  });
  if (manualReview) {
    page.setDefaultTimeout(7000);
    page.setDefaultNavigationTimeout(15000);
    await page.addInitScript(() => {
      Date.now = () => Date.UTC(2026, 9, 11, 4);
      for (const scope of ["fixture:local:a", "fixture:local:b"])
        localStorage.removeItem(`yichen.planning.view:${scope}`);
    });
  }
  const url = `http://127.0.0.1:${server.address().port}`;
  const fit = async () => {
    assert.ok(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth + 1,
      ),
      "page must fit viewport",
    );
    const overflowing = await page.locator("button").evaluateAll((buttons) =>
      buttons
        .filter((button) => {
          const box = button.getBoundingClientRect();
          return (
            box.width > 0 &&
            box.height > 0 &&
            button.scrollWidth > button.clientWidth + 2
          );
        })
        .map(
          (button) => button.getAttribute("aria-label") ?? button.textContent,
        ),
    );
    assert.deepEqual(overflowing, [], "button contents must fit");
  };
  const shot = async (name) => {
    await fit();
    await page.screenshot({
      path: resolve(output, `${name}.png`),
      fullPage: true,
    });
  };
  const fresh = async (surface = "page") => {
    await page.goto(`${url}/?surface=${surface}${manualReview ? "&review=manual" : ""}`);
    await page.getByRole("heading", { name: "计划", exact: true }).waitFor();
  };
  const call = (protocol) =>
    page.evaluate(
      (protocol) =>
        window.planningTest.calls
          .filter((value) => value.protocol === protocol)
          .at(-1)?.payload,
      protocol,
    );
  const count = (protocol) =>
    page.evaluate(
      (protocol) => window.planningTest.counts[protocol] ?? 0,
      protocol,
    );
  const nav = (name) =>
    page
      .getByRole("navigation", { name: "计划视图", exact: true })
      .getByRole("button", { name, exact: true });
  const dialog = page.getByRole("dialog");

  if (manualReview) {
    const externalRequests = [];
    await page.route("**/*", async (route) => {
      if (new URL(route.request().url()).origin === url) await route.continue();
      else {
        externalRequests.push(route.request().url());
        await route.abort();
      }
    });
    const viewportOptions = [
      { name: "desktop", width: 1180, height: 850 },
      { name: "narrow", width: 420, height: 850 },
      { name: "compact", width: 600, height: 620 },
    ];
    const selectedViewport = process.argv.find((value) => value.startsWith("--viewport="))?.slice("--viewport=".length);
    const selectedScenario = process.argv.find((value) => value.startsWith("--scenario="))?.slice("--scenario=".length);
    const targeted = selectedViewport !== undefined || selectedScenario !== undefined;
    const reportPath = resolve(output, targeted ? `report-${selectedViewport ?? "all"}-${selectedScenario ?? "all"}.json` : "report.json");
    let activeViewport;
    let activeScenario;
    let screenshots;
    const reviewShot = async (suffix = "") => {
      const name = `${targeted ? "targeted-" : ""}${activeViewport.name}-${activeScenario}${suffix === "" ? "" : `-${suffix}`}`;
      await shot(name);
      screenshots.push(`${name}.png`);
    };
    const openFinance = async (section = "records") => {
      await page.evaluate((financeSection) => window.planningTest.open({ view: "finance", financeSection }), section);
      await page.getByRole("region", { name: section === "budgets" ? "预算列表" : section === "overview" ? "预算额度图表" : "收支列表", exact: true }).waitFor();
    };
    const taskDialog = page.getByRole("dialog", { name: "任务树编辑", exact: true });
    const treeNode = (title) => taskDialog.locator('li[role="treeitem"]').filter({ has: page.getByText(title, { exact: true }) });
    const checkModal = async (modal) => {
      const bounds = await modal.boundingBox();
      assert.ok(bounds !== null, "modal is visible");
      assert.ok(bounds.x >= 7 && bounds.y >= 7 && bounds.x + bounds.width <= activeViewport.width - 7 && bounds.y + bounds.height <= activeViewport.height - 7, "modal stays within its viewport");
      assert.ok(Math.abs(bounds.x + bounds.width / 2 - activeViewport.width / 2) <= 2 && Math.abs(bounds.y + bounds.height / 2 - activeViewport.height / 2) <= 2, "task dialog is centered, not an inline rail");
      await page.keyboard.press("Tab");
      assert.ok(await modal.evaluate((element) => element.contains(document.activeElement)), "native dialog keeps keyboard focus inside");
      return bounds;
    };
    const chartPixels = async (region) => {
      const canvas = region.locator("canvas");
      await canvas.waitFor();
      const pixels = await canvas.evaluate(async (node) => {
        await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
        const context = node.getContext("2d");
        if (context === null || node.width === 0 || node.height === 0) return { width: node.width, height: node.height, painted: 0, colored: 0 };
        const values = context.getImageData(0, 0, node.width, node.height).data;
        let painted = 0;
        let colored = 0;
        for (let index = 0; index < values.length; index += 4) {
          if (values[index + 3] === 0) continue;
          painted += 1;
          if (Math.max(values[index], values[index + 1], values[index + 2]) - Math.min(values[index], values[index + 1], values[index + 2]) > 25) colored += 1;
        }
        return { width: node.width, height: node.height, painted, colored };
      });
      assert.ok(pixels.width > 0 && pixels.height > 0 && pixels.painted > 60 && pixels.colored > 0, "chart canvas has nonblank financial geometry");
      assert.equal(await region.getByRole("alert").count(), 0, "chart does not fall back to its error state");
      return pixels;
    };
    const checkChartKinds = async (region) => {
      const before = await count("planning.finance.projection");
      const evidence = [];
      for (const name of ["饼图", "柱状图", "折线图"]) {
        const button = region.getByRole("button", { name, exact: true });
        await button.click();
        assert.equal(await button.getAttribute("aria-pressed"), "true");
        evidence.push({ kind: name, ...await chartPixels(region) });
        await reviewShot(name === "饼图" ? "pie" : name === "柱状图" ? "bar" : "line");
      }
      assert.equal(await count("planning.finance.projection"), before, "chart kind changes reuse the current complete projection");
      return evidence;
    };
    const mutationCallsSince = (index) => page.evaluate((start) => window.planningTest.calls.slice(start).filter((entry) => /\.(create|update|delete|complete|archive|restore|change|pause|stop)$/.test(entry.protocol)), index);
    const scenarios = [
      { id: "month", run: async () => {
        await fresh();
        assert.equal(await page.evaluate(() => window.planningTest.reviewMode), "manual-review");
        const calendar = page.getByRole("region", { name: "月日历", exact: true });
        await calendar.waitFor();
        const today = await page.evaluate(() => window.planningTest.today);
        assert.equal(today, "2026-10-11");
        const currentDay = calendar.getByRole("region", { name: today, exact: true });
        assert.ok((await currentDay.getAttribute("class")).includes("is-today"));
        assert.equal(await currentDay.locator(".planning-day-gregorian").textContent(), "2026/10/11 周日");
        assert.equal(await currentDay.locator("header").getByText(/^(今天|今日)$/).count(), 0, "today is highlighted without a title badge");
        const lunarSupported = await page.evaluate(() => {
          try { return new Intl.DateTimeFormat("zh-CN", { calendar: "chinese" }).resolvedOptions().calendar === "chinese"; }
          catch { return false; }
        });
        assert.equal(await currentDay.locator(".planning-day-lunar").count(), lunarSupported ? 1 : 0, "lunar text follows actual Intl calendar support");
        if (lunarSupported) {
          const gregorian = await currentDay.locator(".planning-day-gregorian").boundingBox();
          const lunar = await currentDay.locator(".planning-day-lunar").boundingBox();
          assert.ok(lunar.y >= gregorian.y + gregorian.height, "lunar text has its own second line");
        }
        const scroll = await page.locator(".planning-calendar-scroll").evaluate((element) => ({ width: element.clientWidth, content: element.scrollWidth, overflow: getComputedStyle(element).overflowX }));
        if (activeViewport.width < 650) assert.ok(scroll.content > scroll.width && ["auto", "scroll"].includes(scroll.overflow), "narrow month uses an intentional horizontal scroll surface");
        await reviewShot();
        return { today, lunarSupported, scroll };
      } },
      { id: "task-tree", run: async () => {
        await fresh();
        await page.evaluate(() => window.planningTest.open({ itemId: "fixture-leaf-a-2" }));
        await taskDialog.waitFor();
        const leaf = treeNode("阶段 A 待完成资料");
        await leaf.getByLabel("任务内容", { exact: true }).waitFor();
        assert.deepEqual(await taskDialog.locator('li[role="treeitem"]').evaluateAll((nodes) => nodes.map((node) => node.getAttribute("aria-level"))), ["1", "2", "3", "3", "2", "3", "3"], "complete top-root A/B hierarchy is retained, including collapsed rows");
        assert.equal(await treeNode("研究阶段 A").locator("details").getAttribute("open"), "");
        assert.equal(await treeNode("研究阶段 B").count(), 1);
        assert.equal(await leaf.getByLabel("预期截止日期", { exact: true }).getAttribute("type"), "date");
        assert.equal(await leaf.locator('input[type="datetime-local"]').count(), 0);
        const bounds = await checkModal(taskDialog);
        const otherBody = await treeNode("项目研究与资料整理任务").getByLabel("任务内容", { exact: true }).inputValue();
        await leaf.getByLabel("任务内容", { exact: true }).fill("保留的独立正文草稿");
        await leaf.getByLabel("任务备注", { exact: true }).fill("保留的独立备注草稿");
        await leaf.getByLabel("预期截止日期", { exact: true }).fill("2026-10-23");
        const branch = treeNode("研究阶段 A").locator(":scope > details > summary");
        await branch.click();
        await leaf.waitFor({ state: "hidden" });
        await branch.click();
        await leaf.getByLabel("任务内容", { exact: true }).waitFor();
        assert.equal(await leaf.getByLabel("任务内容", { exact: true }).inputValue(), "保留的独立正文草稿");
        assert.equal(await leaf.getByLabel("任务备注", { exact: true }).inputValue(), "保留的独立备注草稿");
        assert.equal(await leaf.getByLabel("预期截止日期", { exact: true }).inputValue(), "2026-10-23");
        assert.equal(await treeNode("项目研究与资料整理任务").getByLabel("任务内容", { exact: true }).inputValue(), otherBody, "editing one node does not rewrite its ancestor draft");
        await reviewShot("draft");
        await leaf.getByRole("button", { name: "保存", exact: true }).click();
        await page.waitForFunction(() => window.planningTest.records().find((item) => item.item_id === "fixture-leaf-a-2")?.revision === 2);
        const update = await call("planning.task.update");
        assert.equal(update.body, "保留的独立正文草稿");
        assert.equal(update.notes, "保留的独立备注草稿");
        assert.equal(update.task_date, "2026-10-23");
        assert.deepEqual(update.precondition, { target_type: "planning.item", target_id: "fixture-leaf-a-2", expected_revision: 1 });
        assert.equal(await taskDialog.count(), 1, "save stays in the same task-tree modal");
        await leaf.getByRole("button", { name: "子任务", exact: true }).click();
        const child = taskDialog.locator('li[role="treeitem"]').filter({ has: page.getByRole("button", { name: "取消新子任务", exact: true }) });
        await child.getByLabel("标题", { exact: true }).fill("同一弹窗的新子任务");
        await child.getByLabel("任务内容", { exact: true }).fill("新子任务独立正文");
        await child.getByLabel("任务备注", { exact: true }).fill("新子任务独立备注");
        await child.getByLabel("预期截止日期", { exact: true }).fill("");
        await child.getByRole("button", { name: "保存", exact: true }).click();
        await child.waitFor({ state: "hidden" });
        await taskDialog.getByText("同一弹窗的新子任务", { exact: true }).waitFor();
        const create = await call("planning.task.create");
        assert.equal(create.parent_task_id, "fixture-leaf-a-2");
        assert.equal(create.body, "新子任务独立正文");
        assert.equal(create.notes, "新子任务独立备注");
        assert.equal(create.task_date, null, "deadline remains optional");
        assert.equal(await taskDialog.locator('li[role="treeitem"]').count(), 8);
        await reviewShot("child");
        await leaf.getByLabel("任务内容", { exact: true }).fill("不能被新版本覆盖的输入");
        await page.evaluate(() => window.planningTest.replaceRecords(window.planningTest.records().map((item) => item.item_id === "fixture-leaf-a-2" ? { ...item, body: "后台新版本正文", revision: item.revision + 1 } : item)));
        await leaf.getByText("此任务有新版本，当前输入未被覆盖。", { exact: false }).waitFor();
        assert.equal(await leaf.getByLabel("任务内容", { exact: true }).inputValue(), "不能被新版本覆盖的输入");
        await leaf.getByRole("button", { name: "读取最新版本", exact: true }).click();
        await leaf.getByText("放弃此任务的未保存修改并读取最新版本？", { exact: true }).waitFor();
        await leaf.getByRole("button", { name: "取消", exact: true }).click();
        assert.equal(await leaf.getByLabel("任务内容", { exact: true }).inputValue(), "不能被新版本覆盖的输入");
        await leaf.getByRole("button", { name: "读取最新版本", exact: true }).click();
        await leaf.getByRole("button", { name: "确认", exact: true }).click();
        assert.equal(await leaf.getByLabel("任务内容", { exact: true }).inputValue(), "后台新版本正文");
        await leaf.getByLabel("任务备注", { exact: true }).fill("旧来源未提交备注");
        const saves = await count("planning.task.update");
        await page.evaluate(() => window.planningTest.switchScope());
        await taskDialog.waitFor({ state: "hidden" });
        await page.getByRole("button", { name: /新工作区 整理研究资料/ }).first().waitFor();
        assert.equal(await count("planning.task.update"), saves, "scope replacement does not submit the old draft");
        assert.equal(await page.getByText("旧来源未提交备注", { exact: true }).count(), 0);
        return { bounds, taskUpdate: update, childCreate: create, oldDraftSubmitted: false };
      } },
      { id: "navigation-sidebar", run: async () => {
        await fresh("sidebar");
        const sidebar = page.getByRole("region", { name: "计划", exact: true });
        await sidebar.getByRole("button", { name: "新任务", exact: true }).waitFor();
        assert.equal(await sidebar.getByLabel("快速任务标题").count(), 0);
        await reviewShot("sidebar");
        await sidebar.getByRole("button", { name: "新任务", exact: true }).click();
        await taskDialog.getByLabel("任务内容", { exact: true }).waitFor();
        assert.equal(await taskDialog.getByLabel("任务备注", { exact: true }).count(), 1);
        assert.equal(await count("planning.task.create"), 0, "sidebar task command opens the complete editor without a title-only write");
        await checkModal(taskDialog);
        await page.keyboard.press("Escape");
        await taskDialog.waitFor({ state: "hidden" });
        await fresh("sidebar");
        await sidebar.getByRole("button", { name: "新日程", exact: true }).click();
        const eventDialog = page.getByRole("dialog", { name: "新建日程", exact: true });
        await eventDialog.getByRole("group", { name: "时间安排", exact: true }).waitFor();
        assert.equal(await count("planning.event.create"), 0);
        await page.keyboard.press("Tab");
        assert.ok(await eventDialog.evaluate((element) => element.contains(document.activeElement)));
        await reviewShot("event");
        await page.keyboard.press("Escape");
        await eventDialog.waitFor({ state: "hidden" });
        await fresh("sidebar");
        await sidebar.getByRole("button", { name: "总览分析", exact: true }).click();
        await page.getByRole("region", { name: "预算额度图表", exact: true }).waitFor();
        assert.equal(await page.getByRole("button", { name: "总览分析", exact: true }).getAttribute("aria-pressed"), "true");
        assert.equal(await page.evaluate(() => window.planningTest.analysisMessages.length), 0, "analysis navigation alone does not send a message");
        await fresh("sidebar");
        await sidebar.getByRole("button", { name: "归档", exact: true }).click();
        await page.getByRole("region", { name: "归档", exact: true }).waitFor();
        await fresh();
        const newKind = page.getByLabel("新建类型", { exact: true });
        assert.equal(await newKind.inputValue(), "event");
        await newKind.selectOption("budget");
        await page.evaluate(() => window.planningTest.setSurface("page"));
        assert.equal(await newKind.inputValue(), "budget", "ordinary rerender retains manual creation selection");
        await nav("任务").click();
        assert.equal(await newKind.inputValue(), "task");
        await newKind.selectOption("event");
        await nav("任务").click();
        assert.equal(await newKind.inputValue(), "task", "explicit same-page navigation resets the contextual default");
        await nav("日历").click();
        assert.equal(await newKind.inputValue(), "event");
        await nav("收支").click();
        await page.getByRole("region", { name: "收支列表", exact: true }).waitFor();
        assert.equal(await newKind.inputValue(), "record");
        await page.getByRole("button", { name: "预算", exact: true }).click();
        assert.equal(await newKind.inputValue(), "budget");
        return { completeSidebarCreation: true, navigationDoesNotSendAnalysis: true, contextualDefaults: ["event", "task", "record", "budget"] };
      } },
      { id: "finance-records", run: async () => {
        await fresh();
        await openFinance();
        const rows = page.getByRole("region", { name: "收支列表", exact: true });
        const chart = page.getByRole("region", { name: "消费与收入图表", exact: true });
        assert.equal(await page.getByLabel("财务日期范围", { exact: true }).inputValue(), "month");
        const initial = await call("planning.finance.projection");
        assert.deepEqual(initial.filter.range, { start_date: "2026-10-01", end_date: "2026-11-01", time_zone: "Asia/Hong_Kong" });
        await rows.getByText("共 125 条", { exact: true }).waitFor();
        const totals = page.getByRole("region", { name: "筛选财务汇总", exact: true });
        assert.deepEqual(await totals.locator(".planning-currency-summary").evaluateAll((elements) => elements.map((element) => element.textContent)), ["CNY收入 200.00支出 125.00结余 75.00", "USD收入 300.00支出 17.50结余 282.50", "HKD收入 1000.00支出 888.88结余 111.12"], "decimal/currency display stays exact and separate");
        assert.ok((await rows.textContent()).includes("-CNY 125.00"));
        const listBounds = await rows.boundingBox();
        const chartBounds = await chart.boundingBox();
        if (activeViewport.width > 650) assert.ok(chartBounds.x >= listBounds.x + listBounds.width && Math.abs(chartBounds.y - listBounds.y) < 2, "wide finance puts the list left and chart right");
        else assert.ok(chartBounds.y >= listBounds.y + listBounds.height && Math.abs(chartBounds.x - listBounds.x) < 2, "compact finance stacks list before chart");
        const canvases = await checkChartKinds(chart);
        await chart.getByLabel("消费与收入图表币种", { exact: true }).selectOption("HKD");
        await chart.getByRole("img", { name: "消费与收入 · HKD", exact: true }).waitFor();
        await chartPixels(chart);
        await page.getByRole("button", { name: "下一页", exact: true }).click();
        await rows.getByText("第二页的交通费用", { exact: true }).waitFor();
        assert.equal((await call("planning.finance.projection")).records_page.cursor, "fixture-record-page-2");
        assert.ok((await rows.textContent()).includes("-USD 17.5000"), "page presets retain four-place decimal strings");
        assert.equal(await rows.getByText("共 125 条", { exact: true }).count(), 1, "visible-page changes do not reduce complete aggregate count");
        await page.getByRole("button", { name: "上一页", exact: true }).click();
        await rows.getByText("研究材料与设备配件的完整长标题", { exact: true }).waitFor();
        const filterStart = await page.evaluate(() => window.planningTest.calls.length);
        await page.getByLabel("财务日期范围", { exact: true }).selectOption("months");
        await page.getByLabel("开始月份", { exact: true }).fill("2026-09");
        await page.getByLabel("结束月份", { exact: true }).fill("2026-10");
        await page.waitForFunction(() => window.planningTest.calls.filter((entry) => entry.protocol === "planning.finance.projection").at(-1)?.payload.filter.range.start_date === "2026-09-01");
        assert.equal((await call("planning.finance.projection")).filter.range.end_date, "2026-11-01");
        await page.getByLabel("财务日期范围", { exact: true }).selectOption("year");
        await page.getByLabel("年份", { exact: true }).fill("2025");
        await page.waitForFunction(() => window.planningTest.calls.filter((entry) => entry.protocol === "planning.finance.projection").at(-1)?.payload.filter.range.start_date === "2025-01-01");
        assert.equal((await call("planning.finance.projection")).filter.range.end_date, "2026-01-01");
        await page.getByLabel("财务日期范围", { exact: true }).selectOption("custom");
        await page.getByLabel("财务开始日期", { exact: true }).fill("2026-10-03");
        await page.getByLabel("财务结束日期", { exact: true }).fill("2026-10-17");
        await page.getByLabel("财务归档范围", { exact: true }).selectOption("all");
        await page.getByLabel("收支方向筛选", { exact: true }).selectOption("expense");
        await page.getByLabel("有效币种筛选", { exact: true }).fill("hkd");
        await page.getByLabel("分类筛选", { exact: true }).fill("自定义研究标签");
        await page.getByLabel("搜索财务", { exact: true }).fill("材料检索");
        await page.getByLabel("最低金额", { exact: true }).fill("0.0001");
        await page.getByLabel("最高金额", { exact: true }).fill("999.9999");
        await page.waitForFunction(() => window.planningTest.calls.filter((entry) => entry.protocol === "planning.finance.projection").at(-1)?.payload.filter.max_amount === "999.9999");
        const filtered = await call("planning.finance.projection");
        assert.deepEqual(filtered.filter, { range: { start_date: "2026-10-03", end_date: "2026-10-18", time_zone: "Asia/Hong_Kong" }, archive: "all", direction: "expense", effective_currency: "HKD", category: "自定义研究标签", search: "材料检索", min_amount: "0.0001", max_amount: "999.9999" });
        assert.deepEqual(filtered.records_page, { cursor: null, limit: 50 });
        assert.deepEqual(filtered.budgets_page, { cursor: null, limit: 50 });
        const protocols = await page.evaluate((start) => window.planningTest.calls.slice(start).map((entry) => entry.protocol), filterStart);
        assert.ok(protocols.includes("planning.finance.projection"));
        assert.deepEqual(protocols.filter((protocol) => ["planning.finance.statistics", "planning.finance.records.list", "planning.finance.budgets.list"].includes(protocol)), [], "filter dimensions use one unified projection API, not independent aggregate/list requests");
        await rows.waitFor();
        await chartPixels(chart);
        await reviewShot("filters");
        return { initialRequest: initial, finalRequest: filtered, listBounds, chartBounds, canvases, sqlFilteringProved: false };
      } },
      { id: "finance-budgets", run: async () => {
        await fresh();
        await openFinance("budgets");
        const rows = page.getByRole("region", { name: "预算列表", exact: true });
        const ordinary = rows.getByRole("button", { name: /研究材料预算/ });
        assert.ok((await ordinary.textContent()).includes("完整周期剩余 CNY 375.00"));
        assert.ok((await ordinary.textContent()).includes("完整周期支出 125.00 / 额度 500.00"));
        assert.ok((await ordinary.textContent()).includes("当前筛选支出 75.00"));
        assert.ok((await rows.getByRole("button", { name: /侧栏超额预算/ }).textContent()).includes("完整周期超额 CNY -25.00"));
        const chart = page.getByRole("region", { name: "预算额度图表", exact: true });
        await chart.getByText("额度按预算分组，周期可能重叠，不代表可用余额。", { exact: true }).waitFor();
        const canvases = await checkChartKinds(chart);
        await page.getByRole("button", { name: "总览分析", exact: true }).click();
        await page.getByText("收支 125 条", { exact: true }).waitFor();
        await page.getByText("预算 2 项", { exact: true }).waitFor();
        assert.ok((await page.locator(".planning-finance-overview-summary").textContent()).includes("预算额度 CNY 600.00"));
        assert.equal(await page.getByRole("region", { name: "消费与收入图表", exact: true }).count(), 1);
        assert.equal(await page.getByRole("region", { name: "预算额度图表", exact: true }).count(), 1);
        assert.equal(await page.getByLabel("财务日期范围", { exact: true }).count(), 1, "overview charts share one filter");
        assert.equal(await page.getByRole("button", { name: /购买|采购/ }).count(), 0);
        const overviewCanvases = [await chartPixels(page.getByRole("region", { name: "消费与收入图表", exact: true })), await chartPixels(page.getByRole("region", { name: "预算额度图表", exact: true }))];
        await reviewShot("overview");
        return { completePeriodExpense: "125.00", filteredExpense: "75.00", allocations: "600.00", canvases, overviewCanvases, budgetArithmeticProved: false };
      } },
      { id: "analysis", run: async () => {
        await fresh();
        await openFinance();
        await page.getByRole("button", { name: "总览分析", exact: true }).click();
        const send = page.getByRole("button", { name: "研究消费计划情况", exact: true });
        await send.waitFor();
        assert.equal(await page.evaluate(() => window.planningTest.analysisMessages.length), 0, "reading, charting and analysis navigation never auto-send");
        await send.click();
        await page.getByText("已发送到个人助手对话", { exact: true }).waitFor();
        const messages = await page.evaluate(() => window.planningTest.analysisMessages);
        assert.equal(messages.length, 1);
        const snapshot = JSON.parse(messages[0].slice(messages[0].indexOf("{")));
        assert.equal(snapshot.snapshot_kind, "current_filtered_finance_overview");
        assert.equal(snapshot.record_count, 125);
        assert.equal(snapshot.budget_count, 2);
        assert.deepEqual(snapshot.filter, (await call("planning.finance.projection")).filter);
        assert.deepEqual(snapshot.totals.map((value) => value.currency), ["CNY", "USD", "HKD"]);
        assert.ok(snapshot.totals.every((value) => [value.income, value.expense, value.net].every((amount) => typeof amount === "string")));
        assert.equal(snapshot.categories.total_group_count, 3);
        assert.equal(snapshot.categories.omitted_group_count, 0);
        assert.equal(snapshot.days.total_group_count, 1);
        assert.equal(snapshot.visible_page.records, 2);
        assert.equal(snapshot.visible_page.records_has_more, true);
        assert.equal(snapshot.visible_page.raw_entries_included, false);
        assert.ok(snapshot.currency_basis.includes("separated by effective currency"));
        assert.ok(snapshot.budget_basis.includes("allocations only"));
        assert.ok(!messages[0].includes("财务完整备注") && !messages[0].includes("研究材料与设备配件的完整长标题"), "analysis snapshot excludes raw record bodies and notes");
        await page.evaluate(() => window.planningTest.setAnalysisAcceptance(false));
        await send.click();
        await page.getByText("个人助手当前忙碌、等待交互或不可用，请处理后重试。", { exact: true }).waitFor();
        assert.equal(await page.evaluate(() => window.planningTest.analysisMessages.length), 1, "fixture rejection cannot add a fake sent message");
        assert.equal(await page.getByText("已发送到个人助手对话", { exact: true }).count(), 0);
        assert.equal(await send.isEnabled(), true, "busy refusal leaves an explicit retry path");
        await send.focus();
        await reviewShot("rejected");
        return { snapshot, acceptedFixtureMessages: 1, rejectedFixtureMessagesAdded: 0, nativeModelAcceptanceProved: false };
      } },
      { id: "archive", run: async () => {
        await fresh();
        await page.evaluate(() => { window.planningTest.block("planning.recurrence.list"); window.planningTest.open({ view: "archive" }); });
        const archive = page.getByRole("region", { name: "归档", exact: true });
        await archive.getByText("正在读取历史…", { exact: true }).waitFor();
        assert.deepEqual(await archive.getByRole("group", { name: "归档类型", exact: true }).getByRole("button").allTextContents(), ["日程", "任务"]);
        await reviewShot("loading");
        await page.evaluate(() => window.planningTest.release("planning.recurrence.list"));
        await archive.getByText("历史重复讨论", { exact: true }).waitFor();
        await page.evaluate(() => window.planningTest.failNext("planning.recurrence.list", "planning.scope_denied"));
        const refresh = archive.getByRole("button", { name: "刷新归档", exact: true });
        await refresh.click();
        await archive.getByRole("alert").filter({ hasText: "planning.scope_denied" }).waitFor();
        await reviewShot("error");
        await refresh.focus();
        await page.keyboard.press("Enter");
        await archive.getByRole("alert").waitFor({ state: "hidden" });
        await archive.getByText("历史重复讨论", { exact: true }).waitFor();
        const recurrenceBefore = await page.evaluate(() => window.planningTest.recurrences());
        const callStart = await page.evaluate(() => window.planningTest.calls.length);
        await archive.getByRole("button", { name: "删除这次历史 历史重复讨论", exact: true }).click();
        const historyRow = archive.locator(".planning-archive-row").filter({ has: page.getByText("历史重复讨论", { exact: true }) });
        await historyRow.getByText("只删除这次发生的历史，不影响未来重复日程。此操作不可撤销。", { exact: true }).waitFor();
        assert.equal(await count("planning.occurrence.change"), 0, "opening delete confirmation is not a write");
        await reviewShot("occurrence-confirm");
        await historyRow.getByRole("button", { name: "删除", exact: true }).focus();
        await page.keyboard.press("Enter");
        await archive.getByText("历史重复讨论", { exact: true }).waitFor({ state: "hidden" });
        const occurrence = await call("planning.occurrence.change");
        assert.equal(occurrence.action, "delete");
        assert.equal(occurrence.series_id, "fixture-weekly-series");
        assert.equal(occurrence.occurrence_id, "fixture-history-1");
        assert.equal(occurrence.expected_revision, 1);
        assert.equal(occurrence.schedule, null);
        assert.deepEqual((await mutationCallsSince(callStart)).map((entry) => entry.protocol), ["planning.occurrence.change"], "history deletion invokes only the occurrence action");
        const recurrenceAfter = await page.evaluate(() => window.planningTest.recurrences());
        assert.deepEqual(recurrenceAfter.series, recurrenceBefore.series, "illustrative active series is not paused or rewritten");
        assert.deepEqual(recurrenceAfter.upcoming, recurrenceBefore.upcoming);
        await nav("日历").click();
        await page.getByRole("button", { name: /未来重复讨论（系列保留）/ }).first().waitFor();
        await reviewShot("future-retained");
        await nav("归档").click();
        await archive.getByRole("group", { name: "归档类型", exact: true }).getByRole("button", { name: "任务", exact: true }).click();
        const taskRow = archive.locator(".planning-archive-row").filter({ has: page.getByRole("button", { name: "删除归档 已归档研究任务", exact: true }) });
        await taskRow.getByRole("button", { name: "删除归档 已归档研究任务", exact: true }).click();
        await taskRow.getByText("删除这个任务及其整支子任务？此操作不可撤销。", { exact: true }).waitFor();
        assert.equal(await count("planning.item.delete"), 0);
        await reviewShot("task-confirm");
        await taskRow.getByRole("button", { name: "删除", exact: true }).click();
        await archive.getByText("已归档研究任务", { exact: true }).waitFor({ state: "hidden" });
        const deletion = await call("planning.item.delete");
        assert.deepEqual(deletion.precondition, { target_type: "planning.item", target_id: "fixture-archived-task", expected_revision: 1 });
        const remainingIds = await page.evaluate(() => window.planningTest.records().map((item) => item.item_id));
        assert.ok(!remainingIds.includes("fixture-archived-task") && !remainingIds.includes("fixture-archived-child"));
        assert.ok(remainingIds.includes("fixture-task") && remainingIds.includes("fixture-tree") && remainingIds.includes("fixture-future-event"), "the branch fixture leaves unrelated task/event presets intact");
        return { occurrenceDelete: occurrence, archivedBranchDelete: deletion, futureSeriesUnchanged: true, nativePersistenceOrAuthorizationProved: false };
      } },
    ];
    assert.ok(selectedScenario === undefined || scenarios.some((scenario) => scenario.id === selectedScenario), "unknown manual-review scenario");
    assert.ok(selectedViewport === undefined || viewportOptions.some((viewport) => viewport.name === selectedViewport), "unknown manual-review viewport");
    const results = [];
    for (const viewport of viewportOptions.filter((value) => selectedViewport === undefined || value.name === selectedViewport)) {
      activeViewport = viewport;
      await page.setViewportSize({ width: viewport.width, height: viewport.height });
      for (const scenario of scenarios.filter((value) => selectedScenario === undefined || value.id === selectedScenario)) {
        activeScenario = scenario.id;
        screenshots = [];
        const errorStart = errors.length;
        try {
          const evidence = await scenario.run();
          assert.deepEqual(errors.slice(errorStart), [], "scenario has no uncaught browser errors");
          results.push({ viewport, scenario: scenario.id, status: "passed", screenshots, evidence });
        } catch (error) {
          const name = `${targeted ? "targeted-" : ""}${viewport.name}-${scenario.id}-failure.png`;
          await page.screenshot({ path: resolve(output, name), fullPage: true }).catch(() => {});
          screenshots.push(name);
          results.push({ viewport, scenario: scenario.id, status: "failed", screenshots, error: error.stack ?? String(error), browserErrors: errors.slice(errorStart) });
        }
      }
    }
    const passed = results.every((value) => value.status === "passed") && errors.length === 0 && externalRequests.length === 0;
    await writeFile(reportPath, `${JSON.stringify({
      mode: "isolated-manual-review-fixture", passed, fixtureTime: "2026-10-11T04:00:00Z", results, browserErrors: errors, externalRequests,
      evidenceLimits: [
        "Protocol-shaped deterministic presets are UI consumer evidence, not SQL filtering, money arithmetic, dense native pagination, persistence, or authorization proof.",
        "Analysis records/rejects fixture callbacks only. Actual normal conversation routing and no-vision guards belong to source/pure tests; no model is invoked.",
        "No sealed App, real data, identity, QQ, microphone, package, or native runtime is opened or changed.",
        "Viewport, DOM, keyboard and canvas checks do not replace human visual acceptance, hardware touch testing, or all-open 5000-node performance evidence.",
        "Legacy default and --date-lists branches are retained, not asserted as acceptance of the frozen manual-review UI.",
      ],
    }, null, 2)}\n`);
    assert.equal(passed, true, `manual-review fixture failed: ${results.filter((value) => value.status === "failed").map((value) => `${value.viewport.name}/${value.scenario}`).join(", ")}; see ${reportPath}`);
  } else if (dateListsOnly) {
    await fresh();
    await nav("计划").click();
    const agenda = page.getByRole("region", { name: "日期计划", exact: true });
    await agenda.getByText("例行讨论", { exact: true }).waitFor();
    const dates = await page.evaluate(() => {
      const today = window.planningTest.today;
      const add = (date, days) => {
        const value = new Date(`${date}T12:00:00Z`);
        value.setUTCDate(value.getUTCDate() + days);
        return value.toISOString().slice(0, 10);
      };
      const range = window.planningTest.calls
        .filter((value) => value.protocol === "planning.calendar.list")
        .at(-1).payload.range;
      return {
        today,
        agendaEmpty:
          range.start_date === today ? add(today, 1) : range.start_date,
        futureTwo: add(today, 2),
        futureFour: add(today, 4),
      };
    });
    assert.equal(await agenda.locator(".planning-agenda-day").count(), 1);
    assert.equal(
      await agenda
        .getByRole("region", { name: `${dates.agendaEmpty} 计划`, exact: true })
        .count(),
      0,
      "date agenda must not render empty dates",
    );
    await page.evaluate(() => window.planningTest.replaceRecords([]));
    await page.waitForFunction(
      () => document.querySelectorAll(".planning-agenda-entry").length === 0,
    );
    assert.equal(
      await agenda.locator(".planning-agenda-day").count(),
      1,
      "finance-only dates remain",
    );
    await agenda.getByTitle("查看当天收支", { exact: true }).waitFor();
    await page.evaluate(() => {
      window.planningTest.setReadProjection("planning.finance.statistics", {
        range: {},
        totals: [],
        planned: [],
        days: [],
      });
      window.planningTest.notice();
    });
    await agenda.getByText("暂无安排", { exact: true }).waitFor();
    assert.equal(await agenda.locator(".planning-agenda-day").count(), 0);
    await shot("agenda-empty");
    const readCount = await count("planning.calendar.list");
    await page.evaluate((date) => {
      window.planningTest.replaceRecords([
        {
          item_id: "fixture-agenda-new-task",
          kind: "task",
          title: "新增后自动重现的日期任务",
          notes: "新增事项完整备注",
          schedule: null,
          task_status: "todo",
          parent_task_id: null,
          task_date: date,
          task_has_children: false,
          effectively_archived: false,
          created_at_unix_ms: 1,
          updated_at_unix_ms: 1,
          archived_at_unix_ms: null,
          completed_at_unix_ms: null,
          revision: 1,
        },
      ]);
    }, dates.agendaEmpty);
    await agenda
      .getByText("新增后自动重现的日期任务", { exact: true })
      .waitFor();
    assert.equal(await agenda.locator(".planning-agenda-day").count(), 1);
    assert.ok(
      (await count("planning.calendar.list")) > readCount,
      "changed subscription refreshes agenda",
    );
    await agenda.locator(".planning-agenda-title").click();
    await agenda.getByText("新增事项完整备注", { exact: true }).waitFor();
    await shot("agenda-desktop");
    await page.setViewportSize({ width: 390, height: 844 });
    await shot("agenda-narrow");

    await fresh("sidebar");
    const sidebar = page.getByRole("region", { name: "计划", exact: true });
    const future = sidebar.getByRole("region", {
      name: "未来计划",
      exact: true,
    });
    await future.getByText("未来研究讨论", { exact: true }).waitFor();
    assert.deepEqual(
      await sidebar
        .locator(":scope > .planning-sidebar-section")
        .evaluateAll((sections) =>
          sections.map((section) => section.getAttribute("aria-label")),
        ),
      ["今日计划", "任务", "预算", "未来计划"],
    );
    assert.equal(await sidebar.getByLabel("未来计划天数").inputValue(), "5");
    assert.equal(
      await future.locator(".planning-sidebar-future-day").count(),
      1,
      "only occupied dates are shown within five days",
    );
    assert.equal(
      await future.getByText("八天范围内讨论", { exact: true }).count(),
      0,
    );
    await sidebar.getByLabel("未来计划天数").fill("8");
    await future.getByText("八天范围内讨论", { exact: true }).waitFor();
    assert.equal(
      await future.locator(".planning-sidebar-future-day").count(),
      2,
    );
    const sidebarReads = await count("planning.calendar.list");
    await page.evaluate((date) => {
      const task = window.planningTest
        .records()
        .find((item) => item.item_id === "fixture-task");
      window.planningTest.replaceRecords([
        ...window.planningTest.records(),
        {
          ...task,
          item_id: "fixture-new-future-task",
          title: "新增后自动重现的未来任务",
          task_date: date,
        },
      ]);
    }, dates.futureTwo);
    await future
      .getByText("新增后自动重现的未来任务", { exact: true })
      .waitFor();
    assert.equal(
      await future.locator(".planning-sidebar-future-day").count(),
      3,
    );
    const dateTitle = (date) =>
      new Intl.DateTimeFormat("zh-CN", {
        year: "numeric",
        month: "long",
        day: "numeric",
        timeZone: "UTC",
      }).format(new Date(`${date}T12:00:00Z`));
    await future
      .getByRole("button", { name: dateTitle(dates.futureTwo), exact: true })
      .waitFor();
    await page.evaluate((date) => {
      window.planningTest.replaceRecords(
        window.planningTest
          .records()
          .map((item) =>
            item.item_id === "fixture-new-future-task"
              ? { ...item, task_date: date, revision: item.revision + 1 }
              : item,
          ),
      );
    }, dates.futureFour);
    await future
      .getByRole("button", { name: dateTitle(dates.futureFour), exact: true })
      .waitFor();
    assert.equal(
      await future
        .getByRole("button", { name: dateTitle(dates.futureTwo), exact: true })
        .count(),
      0,
      "an emptied date disappears after rescheduling",
    );
    assert.equal(
      await future.locator(".planning-sidebar-future-day").count(),
      3,
    );
    assert.ok(
      (await count("planning.calendar.list")) > sidebarReads,
      "changed subscription refreshes future dates",
    );
    await page.evaluate((date) => {
      window.planningTest.setReadProjection("planning.finance.records.list", {
        records: [
          {
            record_id: "fixture-future-income",
            money: { currency: "USD", amount: "88.00" },
            manual_conversion: null,
            date,
            direction: "income",
            title: "未来收支独占的日期",
            notes: "",
            category: null,
            purchase_id: null,
            archived_at_unix_ms: null,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            revision: 1,
          },
        ],
        next_cursor: null,
      });
      window.planningTest.notice();
    }, dates.futureTwo);
    await future.getByText("未来收支独占的日期", { exact: true }).waitFor();
    assert.equal(
      await future.locator(".planning-sidebar-future-day").count(),
      4,
      "future finance-only dates remain",
    );
    await page.locator(".fixture-sidebar").evaluate((element) => {
      element.style.width = "228px";
    });
    await shot("sidebar-narrow");
    const idle = await page.evaluate(() => ({ ...window.planningTest.counts }));
    await page.waitForTimeout(200);
    assert.deepEqual(
      await page.evaluate(() => window.planningTest.counts),
      idle,
      "filtered date lists do not poll",
    );
    await page.evaluate(() => {
      window.planningTest.setReadProjection("planning.finance.records.list", {
        records: [],
        next_cursor: null,
      });
      window.planningTest.replaceRecords(
        window.planningTest
          .records()
          .filter((item) =>
            item.kind === "task"
              ? item.task_date === null ||
                item.task_date <= window.planningTest.today
              : item.schedule?.kind === "all_day" &&
                item.schedule.start_date <= window.planningTest.today,
          ),
      );
    });
    await page.waitForFunction(
      () =>
        document.querySelectorAll(".planning-sidebar-future-day").length === 0,
    );
    await shot("sidebar-future-empty");
  } else {
    await fresh();
    await page
      .getByRole("button", { name: /整理研究资料/ })
      .first()
      .waitFor();
    assert.equal(
      await page
        .getByLabel("新建类型")
        .locator('option[value="plan"], option[value="reminder"]')
        .count(),
      0,
    );
    assert.equal(await nav("提醒").count(), 0);
    await shot("calendar-desktop");
    const beforeIdle = await page.evaluate(() => ({
      ...window.planningTest.counts,
    }));
    await page.waitForTimeout(200);
    assert.deepEqual(
      await page.evaluate(() => window.planningTest.counts),
      beforeIdle,
      "idle view must not poll native commands",
    );
    await page.getByRole("button", { name: "月", exact: true }).click();
    await page.evaluate(() => {
      const event = window.planningTest
        .records()
        .find((item) => item.item_id === "fixture-event");
      window.planningTest.replaceRecords([
        ...window.planningTest.records(),
        ...Array.from({ length: 10 }, (_, index) => ({
          ...event,
          item_id: `dense-${index}`,
          title: `完整显示的月格日程 ${index + 1}`,
        })),
      ]);
    });
    await page
      .getByRole("button", { name: /完整显示的月格日程 10/ })
      .first()
      .waitFor();
    const today = await page.evaluate(() => window.planningTest.today);
    const monthDay = page.getByRole("region", { name: today, exact: true });
    assert.equal(
      await monthDay.locator(".planning-calendar-entry").count(),
      13,
      "month must retain every entry rather than slicing its first three",
    );
    assert.equal(
      await page.evaluate(() => window.planningTimers.count()),
      1,
      "the month grid must share one low-frequency timer",
    );
    await monthDay.hover();
    await page.evaluate(() => window.planningTimers.tick());
    assert.equal(
      await monthDay
        .locator(".planning-calendar-entries")
        .evaluate((element) => element.scrollTop),
      0,
      "hover must pause automatic scrolling",
    );
    await monthDay.locator(".planning-calendar-entries").evaluate((element) => {
      element.scrollTop = element.scrollHeight;
    });
    assert.ok(
      await monthDay
        .locator(".planning-calendar-entries")
        .evaluate((element) => element.scrollTop > 0),
      "overflow remains manually inspectable",
    );
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.waitForFunction(() => window.planningTimers.count() === 0);
    await shot("month-desktop");
    await page.setViewportSize({ width: 390, height: 844 });
    await shot("calendar-narrow");
    await page.emulateMedia({ reducedMotion: "no-preference" });

    await fresh();
    await page.getByLabel("新建类型").selectOption("event");
    const opener = page.getByRole("button", { name: "新建", exact: true });
    await opener.click();
    const title = dialog.getByLabel("标题", { exact: true });
    await title.waitFor();
    assert.ok(
      await title.evaluate((input) => input === document.activeElement),
    );
    await page.keyboard.press("Tab");
    assert.ok(
      await dialog
        .getByRole("group", { name: "时间安排" })
        .getByRole("combobox")
        .evaluate((input) => input === document.activeElement),
    );
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });
    assert.ok(
      await opener.evaluate((button) => button === document.activeElement),
    );
    await opener.click();
    await title.fill("键盘关闭前保留的草稿");
    await page.keyboard.press("Escape");
    await dialog.getByText("放弃未保存的输入？", { exact: true }).waitFor();
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(await title.inputValue(), "键盘关闭前保留的草稿");
    await page.keyboard.press("Escape");
    await dialog.getByRole("button", { name: "确认", exact: true }).click();
    await dialog.waitFor({ state: "hidden" });
    assert.equal(await count("planning.event.create"), 0);

    await page.setViewportSize({ width: 1180, height: 850 });
    await nav("任务").click();
    const tasks = page.getByRole("region", { name: "任务", exact: true });
    const parentExpand = tasks.getByRole("button", {
      name: "项目研究与资料整理任务 展开子任务",
      exact: true,
    });
    await parentExpand.click();
    await tasks
      .getByRole("button", { name: "研究阶段 A 展开子任务", exact: true })
      .click();
    await tasks
      .getByRole("button", { name: "研究阶段 B 展开子任务", exact: true })
      .click();
    await tasks
      .getByRole("checkbox", { name: "阶段 A 已完成资料 完成", exact: true })
      .waitFor();
    assert.equal(
      await tasks
        .getByRole("checkbox", {
          name: "项目研究与资料整理任务 完成",
          exact: true,
        })
        .count(),
      0,
      "parents cannot be checked directly",
    );
    assert.equal(
      await tasks
        .getByRole("progressbar", {
          name: "项目研究与资料整理任务 进度",
          exact: true,
        })
        .getAttribute("aria-valuenow"),
      "50",
    );
    assert.equal(
      await tasks.getByRole("checkbox").count(),
      6,
      "expanded branches retain all leaves even when the root completion filter excludes completed roots",
    );
    await tasks
      .getByRole("checkbox", { name: "阶段 A 已完成资料 完成", exact: true })
      .uncheck();
    await page.waitForFunction(
      () => window.planningTest.counts["planning.task.complete"] === 1,
    );
    const uncheck = await call("planning.task.complete");
    assert.equal(uncheck.completed, false);
    assert.equal(uncheck.precondition.target_id, "fixture-leaf-a-1");
    assert.deepEqual(Object.keys(uncheck).sort(), [
      "completed",
      "mutation_id",
      "precondition",
    ]);
    await tasks
      .getByRole("button", {
        name: "项目研究与资料整理任务 新建子任务",
        exact: true,
      })
      .click();
    await title.waitFor();
    assert.equal(
      await dialog.evaluate(
        (element) =>
          element.matches(".planning-editor--inline") &&
          !element.matches(":modal"),
      ),
      true,
    );
    assert.equal(
      await dialog.getByRole("group", { name: "时间安排" }).count(),
      0,
    );
    assert.equal(await dialog.getByText("重复", { exact: true }).count(), 0);
    await title.fill("同页新建研究子任务");
    await dialog
      .getByLabel("备注", { exact: true })
      .fill("需要保留的完整子任务备注");
    await dialog.getByLabel("任务日期", { exact: true }).fill(today);
    await page.evaluate(() => {
      window.planningTest.block("planning.task.create");
      window.planningTest.failNext(
        "planning.task.create",
        "planning.request_invalid",
      );
    });
    await dialog.getByRole("button", { name: "保存", exact: true }).dblclick();
    await page.waitForFunction(
      () => window.planningTest.counts["planning.task.create"] === 1,
    );
    assert.ok(await title.isDisabled());
    await page.evaluate(() =>
      window.planningTest.release("planning.task.create"),
    );
    await dialog
      .getByRole("alert")
      .filter({ hasText: "planning.request_invalid" })
      .waitFor();
    assert.equal(await title.inputValue(), "同页新建研究子任务");
    assert.equal(
      await dialog.getByLabel("备注", { exact: true }).inputValue(),
      "需要保留的完整子任务备注",
    );
    assert.equal(
      await count("planning.operation.get"),
      0,
      "definite rejection must not query an uncertain receipt",
    );
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await dialog.waitFor({ state: "hidden" });
    const childCreate = await call("planning.task.create");
    assert.equal(childCreate.parent_task_id, "fixture-tree");
    assert.equal(childCreate.task_date, today);
    assert.ok(
      !Object.hasOwn(childCreate, "schedule") &&
        !Object.hasOwn(childCreate, "task_status"),
    );
    await tasks
      .locator(".planning-task-content")
      .filter({ hasText: "同页新建研究子任务" })
      .waitFor();
    await shot("task-tree-desktop");
    await page.setViewportSize({ width: 390, height: 844 });
    await tasks
      .locator(".planning-task-content")
      .filter({ hasText: "整理研究资料" })
      .click();
    await title.fill("切换前保留的任务草稿");
    await page.evaluate(() =>
      window.planningTest.open({ itemId: "fixture-event" }),
    );
    await dialog
      .getByText("放弃未保存的输入，切换视图？", { exact: true })
      .waitFor();
    await dialog.getByRole("button", { name: "取消", exact: true }).click();
    assert.equal(await title.inputValue(), "切换前保留的任务草稿");
    await shot("task-editor-narrow");
    await page.evaluate(() =>
      window.planningTest.open({ itemId: "fixture-event" }),
    );
    await dialog.getByRole("button", { name: "确认", exact: true }).click();
    await page.waitForFunction(
      () => document.querySelector("dialog input")?.value === "例行讨论",
    );
    assert.equal(
      await dialog.getByLabel("备注", { exact: true }).inputValue(),
      "完整备注，不能从列表摘要覆盖。",
    );
    await dialog.getByRole("button", { name: "关闭详情", exact: true }).click();

    await page.setViewportSize({ width: 1180, height: 850 });
    await fresh();
    await nav("计划").click();
    const agenda = page.getByRole("region", { name: "日期计划", exact: true });
    await agenda
      .getByRole("button", { name: /例行讨论/ })
      .first()
      .click();
    await agenda
      .getByText("完整备注，不能从列表摘要覆盖。", { exact: true })
      .waitFor();
    assert.equal(
      await count("planning.items.list"),
      0,
      "date agenda must reuse calendar data, not the removed plan collection",
    );
    await shot("agenda-desktop");
    await page.setViewportSize({ width: 390, height: 844 });
    await shot("agenda-narrow");

    await page.setViewportSize({ width: 1180, height: 850 });
    await fresh();
    await nav("日历").click();
    await page.getByRole("button", { name: "月", exact: true }).click();
    const dates = await page.evaluate(() => ({
      today: window.planningTest.today,
      tomorrow: new Date(
        Date.parse(`${window.planningTest.today}T00:00:00Z`) + 86400000,
      )
        .toISOString()
        .slice(0, 10),
    }));
    const oldDay = page.getByRole("region", { name: dates.today, exact: true });
    const newDay = page.getByRole("region", {
      name: dates.tomorrow,
      exact: true,
    });
    await page.evaluate(() =>
      window.planningTest.failNext(
        "planning.task.update",
        "planning.request_invalid",
      ),
    );
    await oldDay.getByRole("button", { name: /^整理研究资料/ }).dragTo(newDay);
    await page
      .getByRole("alert")
      .filter({ hasText: "planning.request_invalid" })
      .waitFor();
    const taskMove = await call("planning.task.update");
    assert.equal(taskMove.task_date, dates.tomorrow);
    assert.equal(taskMove.notes, "完整备注，不能从列表摘要覆盖。");
    assert.equal(taskMove.parent_task_id, null);
    assert.ok(
      !Object.hasOwn(taskMove, "schedule") &&
        !Object.hasOwn(taskMove, "task_status"),
    );
    assert.equal(
      await oldDay.getByRole("button", { name: /^整理研究资料/ }).count(),
      1,
    );
    await page.evaluate(() =>
      window.planningTest.failNext(
        "planning.event.update",
        "planning.request_invalid",
      ),
    );
    await oldDay.getByRole("button", { name: /^例行讨论/ }).dragTo(newDay);
    const eventMove = await call("planning.event.update");
    assert.equal(eventMove.schedule.start_date, dates.tomorrow);
    assert.equal(
      Date.parse(eventMove.schedule.end_date) -
        Date.parse(eventMove.schedule.start_date),
      86400000,
    );
    assert.equal(eventMove.notes, "完整备注，不能从列表摘要覆盖。");
    assert.equal(await count("planning.event.update"), 1);

    await fresh();
    await page.evaluate(() => {
      const event = window.planningTest
        .records()
        .find((item) => item.item_id === "fixture-event");
      window.planningTest.block("planning.item.get");
      window.planningTest.queueResult("planning.item.get", {
        item: { ...event, title: "旧工作区延迟返回的详情" },
        task_progress: null,
        change_cursor: 0,
      });
      window.planningTest.open({ itemId: "fixture-event" });
    });
    await dialog.getByText("正在读取", { exact: true }).waitFor();
    await page.evaluate(() => window.planningTest.switchScope());
    await dialog.waitFor({ state: "hidden" });
    await page.evaluate(() => {
      window.planningTest.queueResult("planning.item.get", {
        item: window.planningTest
          .records()
          .find((item) => item.item_id === "fixture-event"),
        task_progress: null,
        change_cursor: 0,
      });
      window.planningTest.open({ itemId: "fixture-event" });
    });
    await page.waitForFunction(
      () => window.planningTest.counts["planning.item.get"] === 2,
    );
    await page.evaluate(() => window.planningTest.release("planning.item.get"));
    await page.waitForFunction(
      () =>
        document.querySelector("dialog input")?.value === "新工作区 例行讨论",
    );
    assert.equal(await page.getByRole("alert").count(), 0);

    await fresh("sidebar");
    const sidebar = page.getByRole("region", { name: "计划", exact: true });
    await sidebar
      .getByRole("progressbar", {
        name: "项目研究与资料整理任务 总进度",
        exact: true,
      })
      .waitFor();
    assert.deepEqual(
      await sidebar
        .locator(":scope > .planning-sidebar-section")
        .evaluateAll((sections) =>
          sections.map((section) => section.getAttribute("aria-label")),
        ),
      ["今日计划", "任务", "预算", "未来计划"],
    );
    assert.equal(await sidebar.getByLabel("未来计划天数").inputValue(), "5");
    assert.equal(
      await sidebar.getByText("八天范围内讨论", { exact: true }).count(),
      0,
    );
    await sidebar.getByLabel("未来计划天数").fill("8");
    await sidebar.getByText("八天范围内讨论", { exact: true }).waitFor();
    await page.locator(".fixture-sidebar").evaluate((element) => {
      element.style.width = "228px";
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await shot("sidebar-narrow");
    const sidebarIdle = await page.evaluate(() => ({
      ...window.planningTest.counts,
    }));
    await page.waitForTimeout(200);
    assert.deepEqual(
      await page.evaluate(() => window.planningTest.counts),
      sidebarIdle,
      "sidebar must be event-driven rather than polling",
    );
    await sidebar
      .getByRole("region", { name: "今日计划", exact: true })
      .getByRole("button", { name: /整理研究资料/ })
      .click();
    await dialog.getByLabel("任务日期").waitFor();
    assert.equal(
      await dialog.evaluate((element) =>
        element.matches(".planning-editor--inline"),
      ),
      true,
    );
    assert.equal((await call("planning.item.get")).item_id, "fixture-task");
    await dialog.getByRole("button", { name: "关闭详情", exact: true }).click();
    await page.evaluate(() => window.planningTest.setSurface("sidebar"));
    await sidebar.getByRole("button", { name: /侧栏超额预算/ }).click();
    const financeDialog = page.getByRole("dialog");
    await financeDialog.getByLabel("金额", { exact: true }).waitFor();
    await page.waitForFunction(
      () =>
        document.querySelector('dialog [aria-label="金额"]')?.value ===
        "100.00",
    );
    assert.deepEqual(await call("planning.finance.get"), {
      kind: "budget",
      entity_id: "fixture-exceeded-budget",
    });
    await financeDialog
      .getByRole("button", { name: "关闭财务详情", exact: true })
      .click();
    await page.evaluate(() => window.planningTest.setSurface("sidebar"));
    await sidebar.getByText("记一笔", { exact: true }).click();
    const captureAmount = sidebar.getByLabel("快速记账金额", { exact: true });
    const captureTitle = sidebar.getByLabel("快速记账标题", { exact: true });
    const captureCategory = sidebar.getByLabel("快速记账分类", { exact: true });
    assert.ok(
      (await captureTitle.isVisible()) && (await captureCategory.isVisible()),
    );
    assert.ok(
      !(await captureTitle.evaluate((field) => field.required)) &&
        !(await captureCategory.evaluate((field) => field.required)),
    );
    await captureAmount.fill("12.80");
    await captureTitle.fill(" 午餐 ");
    await captureCategory.fill(" 餐饮 ");
    await page.evaluate(() =>
      window.planningTest.failNext(
        "planning.finance.record.create",
        "planning.request_invalid",
      ),
    );
    await sidebar
      .getByRole("button", { name: "保存快速记账", exact: true })
      .click();
    await sidebar
      .getByRole("alert")
      .filter({ hasText: "planning.request_invalid" })
      .waitFor();
    assert.equal(await captureTitle.inputValue(), " 午餐 ");
    await page.evaluate(() =>
      window.planningTest.queueMutationResult(
        "planning.finance.record.create",
        {
          action: "record_create",
          change_cursor: 1,
        },
      ),
    );
    await sidebar
      .getByRole("button", { name: "保存快速记账", exact: true })
      .click();
    await page.waitForFunction(
      () => document.querySelector('[aria-label="快速记账金额"]')?.value === "",
    );
    const quick = await call("planning.finance.record.create");
    assert.equal(quick.title, "午餐");
    assert.equal(quick.category, "餐饮");
    assert.equal(await captureTitle.inputValue(), "");
    assert.equal(await captureCategory.inputValue(), "");
    await captureAmount.fill("9.00");
    await captureTitle.fill("转详情前的草稿");
    await captureCategory.fill("饮食");
    await sidebar.getByRole("button", { name: "详情", exact: true }).click();
    await financeDialog.getByLabel("金额", { exact: true }).waitFor();
    assert.equal(
      await financeDialog.getByLabel("金额", { exact: true }).inputValue(),
      "9.00",
    );
    assert.equal(
      await financeDialog.getByLabel("标题", { exact: true }).inputValue(),
      "转详情前的草稿",
    );
    assert.equal(
      await financeDialog.getByLabel("分类", { exact: true }).inputValue(),
      "饮食",
    );
    await financeDialog
      .getByLabel("标题", { exact: true })
      .fill("转详情前的草稿 修改");
    await page.evaluate(() =>
      window.planningTest.open({
        finance: {
          kind: "record",
          amount: "9.00",
          currency: "CNY",
          title: "另一条草稿",
          category: "饮食",
        },
      }),
    );
    await financeDialog
      .getByText("放弃未保存的输入？", { exact: true })
      .waitFor();
    await financeDialog
      .getByRole("button", { name: "取消", exact: true })
      .click();
    assert.equal(
      await financeDialog.getByLabel("标题", { exact: true }).inputValue(),
      "转详情前的草稿 修改",
    );

    await fresh();
    await page.evaluate(() => {
      window.planningTest.setReadProjection("planning.finance.settings.get", {
        settings: {
          default_currency: "USD",
          revision: 1,
          updated_at_unix_ms: Date.now(),
        },
      });
      window.planningTest.queueMutationResult(
        "planning.finance.record.create",
        {
          action: "record_create",
          change_cursor: 1,
        },
      );
      window.planningTest.open({ finance: { kind: "record" } });
    });
    await financeDialog.getByLabel("金额", { exact: true }).waitFor();
    await page.waitForFunction(
      () =>
        document.querySelector('dialog [aria-label="币种"]')?.value === "USD",
    );
    for (const name of ["标题", "分类"]) {
      const input = financeDialog.getByLabel(name, { exact: true });
      assert.ok(await input.isVisible());
      assert.ok(!(await input.evaluate((field) => field.required)));
      assert.equal(await input.inputValue(), "");
    }
    await financeDialog.getByLabel("金额", { exact: true }).fill("17.50");
    await shot("finance-editor-narrow");
    await financeDialog
      .getByRole("button", { name: "保存", exact: true })
      .click();
    await financeDialog.waitFor({ state: "hidden" });
    const amountOnly = await call("planning.finance.record.create");
    assert.equal(amountOnly.amount, "17.50");
    assert.equal(amountOnly.currency, "USD");
    assert.equal(amountOnly.title, "");
    assert.equal(amountOnly.category, null);
    assert.equal(amountOnly.manual_conversion, null);
    await page.evaluate(() => {
      window.planningTest.queueMutationResult(
        "planning.finance.record.create",
        {
          action: "record_create",
          change_cursor: 2,
        },
      );
      window.planningTest.open({ finance: { kind: "record" } });
    });
    await financeDialog.getByLabel("金额", { exact: true }).fill("4.00");
    await financeDialog.getByLabel("标题", { exact: true }).fill("材料费");
    await financeDialog.getByLabel("分类", { exact: true }).fill("研究");
    await financeDialog.getByText("更多", { exact: true }).click();
    await financeDialog.getByLabel("手动换算", { exact: true }).check();
    await financeDialog.getByLabel("换算后币种", { exact: true }).fill("CNY");
    await financeDialog.getByLabel("换算后金额", { exact: true }).fill("28.00");
    await page.evaluate(() =>
      window.planningTest.failNext(
        "planning.finance.record.create",
        "planning.request_invalid",
      ),
    );
    await financeDialog
      .getByRole("button", { name: "保存", exact: true })
      .click();
    await financeDialog
      .getByRole("alert")
      .filter({ hasText: "planning.request_invalid" })
      .waitFor();
    assert.equal(
      await financeDialog.getByLabel("标题", { exact: true }).inputValue(),
      "材料费",
    );
    assert.equal(
      await financeDialog.getByLabel("分类", { exact: true }).inputValue(),
      "研究",
    );
    assert.equal(
      await financeDialog.getByLabel("金额", { exact: true }).inputValue(),
      "4.00",
    );
    await financeDialog
      .getByRole("button", { name: "保存", exact: true })
      .click();
    await financeDialog.waitFor({ state: "hidden" });
    const conversion = await call("planning.finance.record.create");
    assert.deepEqual(conversion.manual_conversion, {
      currency: "CNY",
      amount: "28.00",
    });
    assert.equal(conversion.title, "材料费");
    assert.equal(conversion.category, "研究");
    assert.equal(conversion.amount, "4.00");
    await page.evaluate(() => window.planningTest.open({ view: "finance" }));
    await page
      .getByRole("region", { name: "收支与预算", exact: true })
      .waitFor();
    await page
      .getByText("研究材料与设备配件的完整长标题", { exact: true })
      .waitFor();
    await shot("finance-narrow");
    await page.setViewportSize({ width: 1180, height: 850 });
    await shot("finance-desktop");
    for (const [kind, command, name] of [
      ["budget", "planning.finance.budget.create", "研究材料预算"],
      ["purchase", "planning.finance.purchase.create", "设备配件计划"],
    ]) {
      await page.evaluate(
        ({ kind, command }) => {
          window.planningTest.queueMutationResult(command, {
            action: `${kind}_create`,
            change_cursor: 3,
          });
          window.planningTest.open({ finance: { kind } });
        },
        { kind, command },
      );
      await financeDialog.getByLabel("金额", { exact: true }).fill("120.00");
      await financeDialog.getByLabel("名称", { exact: true }).fill(name);
      await shot(`${kind}-editor-desktop`);
      await financeDialog
        .getByRole("button", { name: "保存", exact: true })
        .click();
      await financeDialog.waitFor({ state: "hidden" });
      const request = await call(command);
      assert.equal(request.title, name);
      if (kind === "budget")
        assert.ok(request.period_end_date > request.period_start_date);
      else
        assert.deepEqual(
          request.task,
          { kind: "none" },
          "purchase must not silently create or bind a task",
        );
    }

    await fresh();
    await page.evaluate(() =>
      window.planningTest.open({ itemId: "fixture-event" }),
    );
    await dialog.getByLabel("标题", { exact: true }).waitFor();
    await dialog.getByText("重复", { exact: true }).click();
    await dialog.getByLabel(/^单位/).selectOption("weekly");
    await page.evaluate(() =>
      window.planningTest.queueMutationResult("planning.recurrence.set", {
        operation: "planning.recurrence.set",
        change_cursor: 1,
      }),
    );
    await dialog.getByRole("button", { name: "保存重复", exact: true }).click();
    await page.waitForFunction(
      () => window.planningTest.counts["planning.recurrence.set"] === 1,
    );
    assert.equal(
      (await call("planning.recurrence.set")).item_id,
      "fixture-event",
    );
    await page.setViewportSize({ width: 390, height: 844 });
    await shot("repeat-editor-narrow");
    await dialog.getByRole("button", { name: "关闭详情", exact: true }).click();
    await page.evaluate(() => {
      const event = window.planningTest
        .records()
        .find((item) => item.item_id === "fixture-event");
      window.planningTest.queueMutationResult("planning.occurrence.change", {
        operation: "planning.occurrence.change",
        change_cursor: 2,
      });
      window.planningTest.open({
        occurrence: {
          occurrence_id: "fixture-occurrence",
          series_id: "fixture-series",
          item_id: event.item_id,
          title: "重复日程本次",
          kind: "event",
          original_schedule: event.schedule,
          schedule: event.schedule,
          status: "pending",
          revision: 1,
        },
      });
    });
    const occurrence = page.getByRole("dialog", {
      name: "本次发生详情",
      exact: true,
    });
    await occurrence
      .getByRole("button", { name: "跳过本次", exact: true })
      .click();
    await occurrence.getByRole("button", { name: "确认", exact: true }).click();
    await occurrence.waitFor({ state: "hidden" });
    assert.equal((await call("planning.occurrence.change")).action, "skip");
    assert.deepEqual(
      await page.evaluate(() =>
        window.planningTest.calls
          .map((value) => value.protocol)
          .filter((protocol) =>
            /reminder|missed|planning\.plan\.|task\.schedule/.test(protocol),
          ),
      ),
      [],
      "removed planner and popup reminder endpoints must never be invoked",
    );
  }
  assert.deepEqual(errors, [], "browser must have no uncaught errors");
  process.stdout.write(
    manualReview
      ? "Planning isolated manual-review fixture checks passed; report and viewport screenshots retained. This is not native or packaged-app acceptance.\n"
      : dateListsOnly
      ? "Planning date-list browser checks passed: agenda and sidebar omit empty dates, finance-only dates remain, empty agenda is compact, changed subscriptions restore added/moved dates without polling, narrow layouts fit.\n"
      : "Planning browser checks passed: date calendar/agenda, complete month overflow/shared paused ticker, leaf-only recursive task tree/authoritative percentage, same-page child create and draft/rejection fences, task-date/event drag isolation, late scope replies, compact sidebar order/horizon/entity routing, optional finance title/category promotion and retained conversion, event-only repeat/skip, no popup reminder or independent plan endpoints, no idle polling.\n",
  );
} catch (error) {
  await page?.screenshot({
    path: resolve(output, "failure.png"),
    fullPage: true,
  });
  throw error;
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
