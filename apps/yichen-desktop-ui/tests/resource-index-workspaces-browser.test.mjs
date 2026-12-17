import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const origin = "http://resource-index-fixture.localhost";
const publishedTarget = {
  entry_id: "entry-41",
  resource_id: 41,
  item_id: "item-a",
};
const publicationRef = "b".repeat(64);
const html =
  '<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="img-src \'self\' blob:"><link rel="stylesheet" href="/harness.css"></head><body style="margin:0;font-family:system-ui"><div id="root"></div><script type="module" src="/harness.js"></script></body></html>';

const callsFor = (page, command) =>
  page.evaluate(
    (command) =>
      globalThis.resourceIndexFixture.calls
        .filter((call) => call.command === command)
        .map(({ args }) => args),
    command,
  );
const button = (root, name) =>
  root.getByRole("button", { name, exact: typeof name === "string" });

async function checkLateCatalog(page) {
  for (const view of ["database", "knowledge"]) {
    const query = view === "database" ? "database_status" : "knowledge_workspace_load";
    const name = view === "database" ? "勾选 示例资源包 · 已经发布" : "选择本地资源项 知识学习材料";
    await page.goto(`${origin}/?scenario=cold&view=${view}`);
    await page.getByText(view === "database" ? "本地索引暂无资源项。" : "任务渠道：北辰中枢", { exact: true }).waitFor();
    const row = page.getByRole("checkbox", { name, exact: true });
    assert.equal(await row.count(), 0);
    const publish = (version) => page.evaluate(
      (value) => globalThis.resourceIndexFixture.publishCatalog(value), version);
    await publish("first");
    await row.check();
    await publish("first");
    if (view === "knowledge") {
      await button(page, "学习").click();
      await page.getByText(/未能确认任务是否提交/).waitFor();
    }
    await publish("second");
    await page.waitForFunction((op) =>
      globalThis.resourceIndexFixture.calls.filter((call) => call.command === op).length >= 3, query);
    assert.equal((await callsFor(page, query)).length, 3);
    assert.ok(await row.isChecked(), "late catalog refresh must not remount the page");
    if (view === "knowledge") {
      await page.locator('button[aria-label="刷新知识库"]:enabled').waitFor();
      await page.getByText(/未能确认任务是否提交/).waitFor();
      assert.ok(await button(page, "学习").isDisabled(), "no automatic retry after an unknown write");
      assert.equal((await callsFor(page, "knowledge_learning_start")).length, 1);
    }
  }
}

async function checkDatabase(page, saveScreenshot) {
  await page.goto(`${origin}/`);
  await page
    .getByRole("checkbox", { name: "勾选 示例资源包 · 已经发布", exact: true })
    .check();
  assert.ok(
    await button(page, /^切片索引/).isDisabled(),
    "normal indexing cannot overwrite a publication",
  );
  await button(page, /^重建数据库/).click();
  assert.deepEqual(
    await callsFor(page, "database_enqueue"),
    [],
    "confirmation precedes any write",
  );
  await button(
    page.getByRole("dialog", { name: "重建数据库" }),
    "确认重建",
  ).click();
  await page.getByText("重建数据库：已排队 1 项", { exact: true }).waitFor();
  assert.deepEqual(await callsFor(page, "database_enqueue"), [
    { phase: "slice", items: [publishedTarget], rebuild: true },
  ]);
  await button(page, /^取消切片索引/).click();
  await page.getByText("取消切片索引：已受理 1 项", { exact: true }).waitFor();
  assert.deepEqual(await callsFor(page, "database_cancel"), [
    { phase: "slice", items: [publishedTarget] },
  ]);

  await button(page, "查看 示例资源包 · 已经发布 的已发布切片").click();
  const dialog = page.getByRole("dialog", { name: "已发布切片" });
  const first = dialog
    .getByRole("list", { name: "已发布切片列表" })
    .locator(":scope > li")
    .first();
  await first.getByText("发布时字段", { exact: true }).waitFor();
  assert.ok(
    await first.getByText("发布版本保存的值", { exact: true }).isVisible(),
  );
  assert.deepEqual(
    await callsFor(page, "database_slice_image"),
    [],
    "reading metadata never preloads bitmaps",
  );
  await first.getByText("正文 · 4 字符", { exact: true }).click();
  await button(first, "继续读取正文").click();
  await first.getByText("正文测试", { exact: true }).waitFor();
  await first.getByText("图像 · 2 处", { exact: true }).click();
  await first.getByText(/第 2 页 · 材料块 2.*字符偏移 5/u).waitFor();
  const img = first.getByRole("img", { name: "可见样图" });
  await page.waitForFunction(() =>
    [...document.images].some(
      (image) =>
        image.alt === "可见样图" &&
        image.naturalWidth === 420 &&
        image.naturalHeight === 300,
    ),
  );
  await first
    .locator("figcaption")
    .getByText(/第 2 页 · 材料块 2.*字符偏移 5/u)
    .waitFor();
  const pixels = await img.evaluate((image) => {
    const canvas = document.createElement("canvas");
    const context = canvas.getContext("2d");
    context.drawImage(image, 0, 0);
    return [...context.getImageData(5, 5, 1, 1).data];
  });
  assert.deepEqual(
    pixels,
    [54, 125, 128, 255],
    "the actual native image decoded nonblank fixture pixels",
  );
  assert.match(await img.getAttribute("src"), /^blob:/u);
  assert.deepEqual(
    await callsFor(page, "database_slice_image"),
    [0, 256 * 1024].map((offset) => ({
      ...publishedTarget,
      method: "academic",
      publication_ref: publicationRef,
      slice_id: "slice-1",
      image_index: 0,
      offset,
    })),
  );
  await button(first, "放大图片").click();
  assert.equal(
    await button(first, "还原图片").getAttribute("aria-pressed"),
    "true",
  );
  await saveScreenshot(page, "database-image-wide.png");
  await page.setViewportSize({ width: 480, height: 740 });
  const size = await dialog.boundingBox();
  assert.ok(
    size && size.x >= 0 && size.x + size.width <= 480 && size.height <= 740,
    "narrow viewer stays within the viewport",
  );
  await img.scrollIntoViewIfNeeded();
  await saveScreenshot(page, "database-image-narrow.png");
  await button(first, "图片 2").click();
  await first.getByRole("alert").filter({ hasText: "此图读取失败" }).waitFor();
  assert.equal(
    await first.getByRole("img").count(),
    0,
    "rejected wrong-index bytes can never replace the requested picture",
  );
  assert.equal(
    (await callsFor(page, "database_slice_image")).at(-1).image_index,
    1,
  );
  await button(
    dialog.getByRole("navigation", { name: "切片分页" }),
    "下一页",
  ).click();
  await dialog.getByRole("heading", { name: "样本切片 11" }).waitFor();
  assert.ok(await dialog.getByText("无图像", { exact: true }).isVisible());
  assert.equal((await callsFor(page, "database_slices")).at(-1).offset, 10);
  await button(dialog, "关闭").click();

  await button(page, "数据库页").click();
  await button(page, "打开 样本逻辑库").click();
  await button(page, "检索测试").click();
  await page.getByText("模糊", { exact: true }).click();
  await page.getByRole("searchbox", { name: "检索词" }).fill("样本");
  await button(page, "检索").click();
  const searchPager = page.getByRole("navigation", { name: "检索结果分页" });
  await searchPager.getByRole("combobox", { name: "每页" }).selectOption("5");
  await button(searchPager, "下一页").click();
  await button(page, "查看命中切片 样本切片 6").click();
  await dialog.getByRole("heading", { name: "样本切片 6" }).waitFor();
  assert.deepEqual(
    (await callsFor(page, "database_collection_search_page")).at(-1),
    {
      id: "sample-collection",
      mode: "fuzzy",
      query: "样本",
      limit: 5,
      offset: 5,
    },
  );
  assert.deepEqual((await callsFor(page, "database_slices")).at(-1), {
    ...publishedTarget,
    method: "academic",
    publication_ref: publicationRef,
    slice_id: "slice-6",
    limit: 10,
    offset: 0,
  });

  await button(dialog, "关闭").click();
  await button(page, "索引设置").click();
  await page
    .getByRole("textbox", { name: "阅读与切片" })
    .fill("完整的阅读切片条件\n第二段");
  await button(page, "索引字段").click();
  await button(page, "新增字段").click();
  const field = page.getByRole("dialog", { name: "新增字段" });
  await field.getByRole("textbox", { name: "字段名称" }).fill("核对标签");
  await field.getByRole("radio", { name: "标签" }).check();
  await field.getByRole("textbox", { name: "填写条数" }).fill("3");
  await button(field, "应用到草稿").click();
  assert.deepEqual(
    await callsFor(page, "database_settings_save"),
    [],
    "field edits stay in the draft",
  );
  await button(page, "保存设置").click();
  await page.getByText("设置已保存。", { exact: true }).waitFor();
  const [{ settings }] = await callsFor(page, "database_settings_save");
  const [method] = settings.methods;
  assert.equal(method.reading, "完整的阅读切片条件\n第二段");
  assert.equal(method.requirements, "索引设置");
  assert.match(method.fields[0].key, /^field_/u);
  assert.deepEqual(
    { ...method.fields[0], key: "stable" },
    {
      key: "stable",
      label: "核对标签",
      kind: "tags",
      count: 3,
      description: "",
    },
  );
}

async function checkDatabaseRecovery(page) {
  await page.goto(`${origin}/?scenario=recovery`);
  const hot = page.getByRole("checkbox", {
    name: "勾选 示例资源包 · 原运行尚在",
  });
  await hot.check();
  assert.ok(await button(page, /^切片索引/).isDisabled());
  await button(page, /^复核原切片任务/).click();
  await page
    .getByText("复核原切片任务：已排队 1 项", { exact: true })
    .waitFor();
  assert.deepEqual(await callsFor(page, "database_reconcile"), [
    { phase: "slice", items: [{ ...publishedTarget, item_id: "hot-unknown" }] },
  ]);
  assert.deepEqual(await callsFor(page, "database_enqueue"), []);

  await hot.uncheck();
  await page
    .getByRole("checkbox", { name: "勾选 示例资源包 · 原运行已断开" })
    .check();
  await button(page, /^新建切片任务/).click();
  const confirmation = page.getByRole("dialog", { name: "新建切片任务" });
  await confirmation.getByText(/不会重放旧任务/u).waitFor();
  assert.deepEqual(await callsFor(page, "database_enqueue"), []);
  await button(confirmation, "确认新建任务").click();
  await page.getByText("新建切片任务：已排队 1 项", { exact: true }).waitFor();
  assert.deepEqual(await callsFor(page, "database_enqueue"), [
    {
      phase: "slice",
      items: [{ ...publishedTarget, item_id: "cold-unknown" }],
    },
  ]);
  assert.ok(
    await page.getByText("old-cold-01", { exact: true }).isVisible(),
    "old unknown result remains in the ledger",
  );
  assert.ok(
    await button(
      page,
      "示例资源包 · 旧发布暂不可读 的已发布切片暂不可读",
    ).isDisabled(),
  );
}

async function checkDatabaseReconnect(page) {
  await page.goto(`${origin}/?scenario=reconnect`);
  await page
    .getByText("resource.index_workspace.worker_unavailable", { exact: true })
    .waitFor();
  assert.deepEqual(await callsFor(page, "database_reconnect"), []);
  const refresh = button(page, "刷新索引状态");
  await refresh.click();
  await page
    .getByText("resource.index_workspace.busy", { exact: true })
    .waitFor();
  assert.deepEqual(await callsFor(page, "database_reconnect"), [{}]);
  await refresh.click();
  await page
    .getByRole("checkbox", { name: "勾选 示例资源包 · 已经发布", exact: true })
    .waitFor();
  assert.equal(await page.getByText("数据库索引读取失败").count(), 0);
  assert.deepEqual(await callsFor(page, "database_reconnect"), [{}, {}]);
  assert.deepEqual(await callsFor(page, "database_enqueue"), []);
  assert.deepEqual(await callsFor(page, "database_reconcile"), []);
}

async function checkDatabaseOcrResume(page) {
  await page.goto(`${origin}/?scenario=ocr-recovery`);
  const control = (name) => page.getByRole("checkbox", { name: `勾选 示例资源包 · ${name}` });
  const prepare = button(page, /^整理材料/u);
  const entries = () => callsFor(page, "database_enqueue");
  const partial = control("尚未发布");
  const hot = control("原运行尚在");
  const cold = control("原运行已断开");
  const running = control("整理尚在执行");
  await page.getByText("有 3 项 OCR 待继续处理，勾选相应资源项。", { exact: true }).waitFor();

  await running.check();
  await page.getByRole("status").filter({ hasText: /正在整理，等本次任务结束/u }).waitFor();
  assert.ok(await prepare.isDisabled());
  assert.deepEqual(await entries(), []);
  await running.uncheck();

  await partial.check();
  await page.getByRole("status").filter({ hasText: /已核实并保存 6 页。待补 2 页，首个是第 11 页/u }).waitFor();
  await prepare.click();
  await page.getByText("整理材料：已排队 1 项", { exact: true }).waitFor();
  assert.deepEqual(await entries(), [{ phase: "prepare", items: [{ ...publishedTarget, item_id: "item-b" }] }]);
  await partial.uncheck();

  await hot.check();
  await page.getByRole("status").filter({ hasText: /先核对原任务，不重发未确认的任务/u }).waitFor();
  await prepare.click();
  await page.waitForFunction(() =>
    globalThis.resourceIndexFixture.calls.filter((call) => call.command === "database_enqueue").length === 2);
  assert.deepEqual((await entries()).at(-1), {
    phase: "prepare", items: [{ ...publishedTarget, item_id: "hot-unknown" }],
  });
  await hot.uncheck();

  await cold.check();
  await page.getByRole("status").filter({ hasText: /原 OCR 任务已离线/u }).waitFor();
  assert.ok(await prepare.isDisabled());
  await button(page, /^继续 OCR 整理/u).click();
  const confirm = page.getByRole("dialog", { name: "继续 OCR 整理" });
  await confirm.getByText(/新任务只补未核实的页，不重发原任务/u).waitFor();
  assert.equal((await entries()).length, 2);
  await button(confirm, "确认新建任务").click();
  await page.getByText("继续 OCR 整理：已排队 1 项", { exact: true }).waitFor();
  assert.deepEqual((await entries()).at(-1), {
    phase: "prepare", items: [{ ...publishedTarget, item_id: "cold-unknown", original_job_id: "a".repeat(32) }],
  });
}

async function checkKnowledge(page, saveScreenshot) {
  await page.setViewportSize({ width: 1024, height: 768 });
  await page.goto(`${origin}/?view=knowledge`);
  const tabs = page.getByRole("navigation", { name: "知识库子页面" });
  await page.getByText("任务渠道：北辰中枢", { exact: true }).waitFor();
  await page
    .getByText("knowledge.source_catalog_unavailable", { exact: false })
    .waitFor();
  const coldSource = page.getByRole("row").filter({ hasText: "知识学习材料" });
  const preparedSource = page
    .getByRole("row")
    .filter({ hasText: "已整理且未切片的知识材料" });
  await coldSource.getByText("标准材料状态未确认", { exact: true }).waitFor();
  await preparedSource.getByText("已有标准材料", { exact: true }).waitFor();
  await page
    .getByRole("checkbox", { name: "选择本地资源项 知识学习材料" })
    .check();
  await button(page, "学习").click();
  await page.getByText("逐项结果（1）", { exact: true }).click();
  await page.getByText("beichen-run-1", { exact: true }).waitFor();
  assert.deepEqual(await callsFor(page, "knowledge_learning_start"), [
    { sources: [{ kind: "local", id: "fixture-source" }] },
  ]);

  await button(tabs, "临时知识库").click();
  await button(page, "查看 临时样本 1 的完整内容").waitFor();
  const pager = page.getByRole("navigation", { name: "临时知识库分页" });
  await pager.getByRole("combobox", { name: "每页" }).selectOption("5");
  await button(pager, "下一页").click();
  await button(page, "查看 临时样本 6 的完整内容").click();
  const entry = page.getByRole("dialog", { name: "临时样本 6" });
  await entry.getByText("已归档字段", { exact: true }).waitFor();
  assert.ok(await entry.getByText("原字段值", { exact: true }).isVisible());
  assert.ok(
    await entry
      .getByText("这段正文在真实详情弹窗呈现。", { exact: true })
      .isVisible(),
  );
  assert.deepEqual((await callsFor(page, "knowledge_entries")).at(-1), {
    scope: "temporary",
    query: "",
    offset: 5,
    limit: 5,
  });
  await button(entry, "关闭").click();
  await page.getByRole("searchbox", { name: "搜索临时知识库" }).fill("样本 3");
  await button(page, "搜索").click();
  await button(page, "查看 临时样本 3 的完整内容").waitFor();
  assert.deepEqual((await callsFor(page, "knowledge_entries")).at(-1), {
    scope: "temporary",
    query: "样本 3",
    offset: 0,
    limit: 5,
  });
  await button(page, "完成内化整理").click();
  await page.getByText("待内化 0 条", { exact: true }).waitFor();
  assert.deepEqual(await callsFor(page, "knowledge_internalize_start"), [{}]);
  await button(tabs, "正式知识库").click();
  await button(page, "查看 正式样本 1 的完整内容").waitFor();
  assert.equal(
    (await callsFor(page, "knowledge_entries")).at(-1).scope,
    "formal",
  );

  await button(tabs, "学习设置").click();
  const learn = page.getByRole("textbox", { name: "材料学习提示词" });
  const internalize = page.getByRole("textbox", { name: "内化整理提示词" });
  await learn.waitFor();
  assert.equal(await learn.inputValue(), "学习原稿\n完整段落");
  await learn.fill("完整学习提示词\n第二段");
  await button(page, "内化整理").click();
  assert.equal(await internalize.inputValue(), "内化原稿\n完整段落");
  await internalize.fill("完整内化提示词\n第二段");
  await button(tabs, "正式知识库").click();
  await button(tabs, "学习设置").click();
  await button(page, "材料学习").click();
  assert.equal(
    await learn.inputValue(),
    "完整学习提示词\n第二段",
    "unsaved text survives another subpage",
  );
  await button(page, "保存设置").click();
  await page.getByText("保存结果未确认", { exact: true }).waitFor();
  assert.ok(await button(page, "保存设置").isDisabled());
  await button(page, "核对保存结果").click();
  await page.getByText("已核对，草稿尚未保存。", { exact: true }).waitFor();
  assert.equal(
    (await callsFor(page, "knowledge_settings_save")).length,
    1,
    "re-read cannot silently resubmit an unknown write",
  );
  await button(page, "保存设置").click();
  await page.getByText("设置已保存。", { exact: true }).waitFor();
  const settings = {
    read_window_bytes: 4096,
    related_limit: 2,
    learn_prompt: "完整学习提示词\n第二段",
    internalize_prompt: "完整内化提示词\n第二段",
    fields: [],
  };
  assert.deepEqual(await callsFor(page, "knowledge_settings_save"), [
    { settings },
    { settings },
  ]);
  const dirtyStates = await page.evaluate(
    () => globalThis.resourceIndexFixture.dirtyStates,
  );
  assert.ok(
    dirtyStates.includes(true) && dirtyStates.at(-1) === false,
    "desktop parent receives draft dirtiness and clean completion",
  );
  await saveScreenshot(page, "knowledge-settings.png");
}

test("formal resource workspaces keep publication pins, image bytes, and Beichen drafts separate", {
  timeout: 90_000,
}, async () => {
  const { outputFiles } = await build({
    absWorkingDir: root,
    entryPoints: [
      "apps/yichen-desktop-ui/tests/browser/resource-index-workspaces-harness.tsx",
    ],
    bundle: true,
    format: "esm",
    platform: "browser",
    jsx: "automatic",
    write: false,
    outfile: resolve(root, "harness.js"),
  });
  const packageRoot =
    process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT ||
    resolve(
      homedir(),
      ".cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright",
    );
  const { chromium } = await import(
    pathToFileURL(resolve(packageRoot, "index.mjs")).href
  );
  const executablePath = process.env.YICHEN_BROWSER_EXECUTABLE_PATH;
  const browser = await chromium.launch({
    headless: true,
    ...(executablePath ? { executablePath } : {}),
  });
  const output = process.env.YICHEN_ARTIFACT_EVIDENCE;
  const saveScreenshot = async (page, file) => {
    if (!output) return;
    await mkdir(output, { recursive: true });
    await page.screenshot({ path: resolve(output, file) });
  };
  try {
    const context = await browser.newContext({
      viewport: { width: 1366, height: 900 },
    });
    const page = await context.newPage();
    page.setDefaultTimeout(8_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await context.route(`${origin}/**`, (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === "/")
        return route.fulfill({ contentType: "text/html", body: html });
      const file = outputFiles.find(
        (file) => `/${basename(file.path)}` === path,
      );
      if (!file) return route.fulfill({ status: 404 });
      return route.fulfill({
        contentType: path.endsWith(".css") ? "text/css" : "text/javascript",
        body: file.text,
      });
    });
    await checkLateCatalog(page);
    await checkDatabase(page, saveScreenshot);
    await checkDatabaseRecovery(page);
    await checkDatabaseOcrResume(page);
    await checkDatabaseReconnect(page);
    await checkKnowledge(page, saveScreenshot);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
