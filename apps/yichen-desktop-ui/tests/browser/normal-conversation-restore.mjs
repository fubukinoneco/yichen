import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { basename, resolve } from "node:path";
import { build } from "esbuild";
import {
  createBuildOptions,
  root,
} from "../../../../tools/frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const nativeBrowserOnly = process.env.YICHEN_NATIVE_CONVERSATION_BROWSER_ONLY === "1";
const output = resolve(root, process.env.YICHEN_NORMAL_CONVERSATION_EVIDENCE_ROOT ??
  (nativeBrowserOnly ? ".tmp/native-conversation-browser" : ".validation/rel19/conversation-ui-restore"));
await mkdir(output, { recursive: true });
const options = await createBuildOptions(output, {
  production: true,
  splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [
    resolve(import.meta.dirname, "normal-conversation-restore-harness.tsx"),
  ],
  outdir: undefined,
  outfile: resolve(output, "fixture.js"),
  write: false,
  minify: false,
});
const assets = new Map(
  result.outputFiles.map((file) => [`/${basename(file.path)}`, file.contents]),
);
const server = createServer((req, res) => {
  const path = new URL(req.url, "http://localhost").pathname;
  const asset = assets.get(path);
  if (asset) {
    res.setHeader(
      "Content-Type",
      path.endsWith(".css") ? "text/css" : "text/javascript",
    );
    res.end(asset);
  } else if (path === "/") {
    res.setHeader("Content-Type", "text/html; charset=utf-8");
    res.end(
      '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"><style>html,body,#root{margin:0;width:100%;height:100%}</style><div id="root"></div><script type="module" src="/fixture.js"></script>',
    );
  } else res.writeHead(404).end();
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const origin = `http://127.0.0.1:${server.address().port}`;
const report = {
  boundary:
    "Actual ConversationWindowSurface; all records and bridge calls synthetic; no native desktop or user data.",
  pages: [],
  screenshots: [],
  pageErrors: [],
  blockedRequests: [],
};
let browser;
let page;

const snapshot = () =>
  page.evaluate(() => window.normalConversationRestoreFixture);
const screenshot = async (name) => {
  const path = resolve(output, `${name}.png`);
  await page.screenshot({ path, animations: "disabled" });
  report.screenshots.push(path);
};
const contact = (name) =>
  page.locator(`.conversation-module__contact[title="${name}"]`);
const projection = (sessionId) =>
  page.waitForFunction((expected) => {
    const { projection, visible } = window.normalConversationRestoreFixture;
    return expected === null
      ? projection === null && !visible
      : projection?.kind === "native" &&
          projection.conversationId === expected &&
          visible;
  }, sessionId);
const verifyNoOverflow = () =>
  page.evaluate(() => {
    const root = document.querySelector("#root");
    return (
      document.documentElement.scrollWidth <= innerWidth + 1 &&
      root.scrollWidth <= root.clientWidth + 1
    );
  });

async function openPage(width, height, query = "") {
  page = await browser.newPage({
    viewport: { width, height },
    timezoneId: "Asia/Hong_Kong",
  });
  page.setDefaultTimeout(6_000);
  page.on("pageerror", (error) => report.pageErrors.push(error.message));
  await page.route("**/*", (route) => {
    if (new URL(route.request().url()).origin === origin)
      return route.continue();
    report.blockedRequests.push(route.request().url());
    return route.abort();
  });
  await page.goto(`${origin}/${query}`);
  await page.evaluate(() => document.fonts.ready);
}

async function verifyDirectoryStartup(fullPage) {
  await openPage(1280, 800, `?directory_startup=1${fullPage ? "&full_page=1" : ""}`);
  const directory = page.getByRole("navigation", { name: "会话列表", exact: true });
  const notReady = directory.getByText("暂时无法访问会话来源。", { exact: true });
  const session = directory.getByRole("button", { name: "合成会话：周末计划", exact: true });
  await notReady.waitFor();
  if (fullPage) await page.waitForFunction(() => window.normalConversationRestoreFixture.personalDirectoryReads > 0);
  const reads = ({ ipcReads }) => ipcReads.filter((command) => command === "beichen_conversation_session_list").length;
  const beforeReady = await snapshot();
  await page.evaluate(async () => {
    window.publishNormalConversationReady("stale");
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  });
  assert.equal(reads(await snapshot()), reads(beforeReady), "readiness from another workspace cannot refresh the current directory");
  assert.ok(await notReady.isVisible());
  await page.evaluate(() => window.publishNormalConversationReady("current"));
  await session.waitFor();
  assert.equal(await notReady.count(), 0);
  const afterReady = await snapshot();
  assert.equal(reads(afterReady), reads(beforeReady) + 1, "same owner must get one read-only refresh on readiness");
  assert.equal(afterReady.personalDirectoryReads, beforeReady.personalDirectoryReads, "native readiness must not refresh another authority");
  assert.deepEqual(afterReady.sent, []);
  assert.deepEqual(afterReady.denied, []);
  report.pages.push({ name: fullPage ? "full-page-directory-startup" : "normal-directory-startup", state: afterReady });
  await page.close();
}

async function verifyNormal(name, width, height, narrow) {
  await openPage(width, height);
  const sidebar = page.locator(
    ".personal-conversation > .conversation-module__contacts",
  );
  const chat = page.locator(
    ".personal-conversation > .conversation-module__chat",
  );
  const sidebarSnapshot = async () => ({
    bounds: await sidebar.boundingBox(),
    contacts: await sidebar
      .locator(".conversation-module__contact")
      .evaluateAll((items) =>
        items.map((item) => ({
          title: item.title,
          active: item.getAttribute("aria-current"),
        })),
      ),
    hasRelated: await sidebar.getByLabel("相关会话", { exact: true }).count(),
  });
  await contact("合成协作群").waitFor();
  const sidebarElement = await sidebar.elementHandle();
  const contactList = await sidebarSnapshot();
  assert.deepEqual(
    contactList.contacts.map(({ title }) => title),
    ["本机北辰", "工作区公屏", "测试设备北辰", "合成协作群"],
  );
  assert.equal(contactList.hasRelated, 1);
  if (narrow) await contact("本机北辰").click();
  const transcript = chat.locator(".ai-conversation");
  const reply = transcript.getByText("这是合成回复，仅用于界面验证。", {
    exact: false,
  });
  const input = chat.getByRole("textbox", { name: "对话输入" });
  const toolbar = chat.getByRole("toolbar", { name: "消息工具" });
  const back = chat.getByRole("button", { name: "返回会话列表", exact: true });
  const directory = chat.getByRole("navigation", {
    name: "会话列表",
    exact: true,
  });
  const first = directory.getByRole("button", {
    name: "合成会话：周末计划",
    exact: true,
  });
  const second = directory.getByRole("button", {
    name: "合成会话：读书笔记",
    exact: true,
  });
  await reply.waitFor();
  await projection("fixture-native-primary");
  await back.waitFor();
  const splitter = page.getByRole("separator", { name: "调整联系人列表宽度" });
  assert.equal(await splitter.isVisible(), !narrow);
  if (!narrow) {
    const grab = await splitter.boundingBox(), original = await sidebar.boundingBox();
    assert.ok(grab && original);
    await page.mouse.move(grab.x + grab.width / 2, grab.y + grab.height / 2);
    await page.mouse.down();
    await page.mouse.move(grab.x + grab.width / 2 + 72, grab.y + grab.height / 2, { steps: 6 });
    await page.mouse.up();
    assert.equal(Math.round((await sidebar.boundingBox()).width - original.width), 72, "drag must change the actual visible contact column");
    const widened = Number(await splitter.getAttribute("aria-valuenow"));
    await splitter.press("End");
    assert.equal(await splitter.getAttribute("aria-valuenow"), await splitter.getAttribute("aria-valuemax"));
    assert.ok((await chat.boundingBox()).width >= 360);
    await splitter.press("ArrowLeft");
    assert.ok(Number(await splitter.getAttribute("aria-valuenow")) < Number(await splitter.getAttribute("aria-valuemax")));
    await splitter.press("Home");
    assert.equal(await splitter.getAttribute("aria-valuenow"), await splitter.getAttribute("aria-valuemin"));
    for (let width = Number(await splitter.getAttribute("aria-valuemin")); width < widened; width += 16) await splitter.press("ArrowRight");
  }
  assert.equal(
    await directory.isVisible(),
    false,
    "normal detail must not show the session directory",
  );
  assert.deepEqual(
    (await snapshot()).historyReads,
    [],
    "native detail must not load hidden public/group history",
  );
  assert.ok(await verifyNoOverflow(), "detail must fit the module viewport");
  const detailSidebar = await sidebarSnapshot();
  assert.equal(detailSidebar.bounds !== null, !narrow);
  const composer = chat.locator(".ai-composer");
  const [composerBounds, transcriptBounds, backBounds, chatBounds] =
    await Promise.all(
      [composer, transcript, back, chat].map((item) => item.boundingBox()),
    );
  assert.ok(composerBounds && transcriptBounds && backBounds && chatBounds);
  assert.ok(
    transcriptBounds.y + transcriptBounds.height <= composerBounds.y + 1,
    "composer cannot overlap the transcript",
  );
  assert.ok(
    backBounds.y + backBounds.height <= transcriptBounds.y + 1,
    "Back must be in the header above the transcript",
  );
  assert.ok(
    backBounds.y + backBounds.height <= chatBounds.y + chatBounds.height + 1,
    "Back must stay in the chat area",
  );
  for (const button of ["添加附件", "表情包", "单次语音", "连续语音"]) {
    const control = toolbar.getByRole("button", { name: button, exact: true });
    assert.ok(
      (await control.isVisible()) && (await control.isEnabled()),
      `${button} missing or unavailable`,
    );
  }
  const currentView = toolbar.getByRole("button", { name: "传递当前视图", exact: true });
  const send = toolbar.getByRole("button", { name: "发送消息", exact: true });
  assert.equal(await currentView.getAttribute("aria-pressed"), "false");
  assert.equal(await toolbar.getByRole("checkbox").count(), 0);
  const controls = await Promise.all(["添加附件", "表情包", "单次语音", "连续语音", "传递当前视图", "发送消息"]
    .map(label => toolbar.getByRole("button", { name: label, exact: true }).boundingBox()));
  assert.ok(controls.every(item => item && Math.abs(item.y - controls[0].y) <= 1
    && item.x >= chatBounds.x && item.x + item.width <= chatBounds.x + chatBounds.width));
  assert.ok(controls.slice(1).every((item, index) => item.x >= controls[index].x + controls[index].width));
  const currentViewLabel = currentView.locator("span");
  if (await currentViewLabel.isVisible()) {
    const label = await currentViewLabel.boundingBox();
    const button = await currentView.boundingBox();
    assert.ok(label && button && label.x + label.width <= button.x + button.width,
      "visible view-transfer text must fit inside its button");
  }
  const continuous = toolbar.getByRole("button", { name: "连续语音", exact: true });
  assert.equal(await continuous.getAttribute("aria-pressed"), "false");
  await continuous.click();
  assert.equal(await continuous.getAttribute("aria-pressed"), "true");
  const saved = await page.evaluate(() => JSON.parse(localStorage.getItem("yichen.automatic-voice.v1:fixture-voice-owner")));
  assert.equal(saved.mode, "continuous");
  assert.equal(saved.enabled, true);
  await continuous.click();
  assert.equal(await continuous.getAttribute("aria-pressed"), "false");
  await transcript.getByText("思考失败", { exact: true }).waitFor();
  assert.match(await transcript.getByRole("alert").textContent(), /beichen\.agent_model_budget_exceeded/);
  assert.equal(await transcript.getByText("正在思考", { exact: true }).count(), 0);
  await input.fill("默认不传");
  await send.click();
  await currentView.click();
  assert.equal(await currentView.getAttribute("aria-pressed"), "true");
  const pressedBackground = await currentView.evaluate(button => getComputedStyle(button).backgroundColor);
  assert.equal(pressedBackground, "rgb(44, 48, 53)");
  await input.fill("发送并传递");
  await input.press("Enter");
  assert.deepEqual((await snapshot()).sent, [
    { text: "默认不传", includeCurrentView: false, surface: "fixture:conversation" },
    { text: "发送并传递", includeCurrentView: true, surface: "fixture:conversation" },
  ]);
  if (narrow) await currentView.click();
  await input.fill("这是未发送的合成草稿。");
  assert.ok(
    await chat
      .getByRole("button", { name: "发送消息", exact: true })
      .isEnabled(),
  );
  await toolbar.getByRole("button", { name: "添加附件" }).click();
  const menu = chat.getByRole("menu");
  assert.deepEqual(await menu.getByRole("menuitem").allTextContents(), [
    "文件",
    "图片",
    "音频",
    "视频",
  ]);
  await menu.getByRole("menuitem", { name: "文件", exact: true }).click();
  const removeAttachment = chat.getByRole("button", {
    name: "移除 合成附件.txt",
  });
  await removeAttachment.waitFor();
  await screenshot(`${name}-detail`);

  await back.click();
  await first.waitFor();
  await second.waitFor();
  await projection(null);
  assert.equal(
    await input.isVisible(),
    false,
    "session browsing must not display a composer for the previous session",
  );
  assert.equal(await reply.isVisible(), false);
  assert.deepEqual(
    (await snapshot()).selections,
    [],
    "Back must not clear or reselect the underlying session",
  );
  assert.deepEqual(
    await sidebarSnapshot(),
    detailSidebar,
    "Back must keep the same contact sidebar and geometry",
  );
  assert.ok(
    await sidebar.evaluate(
      (current, original) => current === original,
      sidebarElement,
    ),
    "Back must not remount the contact sidebar",
  );
  assert.ok(await verifyNoOverflow(), "directory must fit the module viewport");
  const directoryBounds = await directory.boundingBox();
  assert.ok(
    directoryBounds &&
      directoryBounds.x >= chatBounds.x - 1 &&
      directoryBounds.x + directoryBounds.width <=
        chatBounds.x + chatBounds.width + 1,
    "directory must replace only the chat area",
  );
  await screenshot(`${name}-session-list`);

  await first.click();
  await reply.waitFor();
  await projection("fixture-native-primary");
  assert.equal(await input.inputValue(), "这是未发送的合成草稿。");
  await removeAttachment.click();
  await removeAttachment.waitFor({ state: "hidden" });
  assert.deepEqual(
    await sidebarSnapshot(),
    detailSidebar,
    "reselecting the native session must not rebuild the contact sidebar",
  );
  await back.click();
  await second.click();
  await transcript
    .getByText("这是第二个会话的合成回复。", { exact: true })
    .waitFor();
  await projection("fixture-native-secondary");

  if (narrow) {
    await chat.getByRole("button", { name: "返回联系人", exact: true }).click();
    await contact("工作区公屏").waitFor();
    assert.deepEqual(
      (await sidebarSnapshot()).contacts.map(({ title }) => title),
      contactList.contacts.map(({ title }) => title),
    );
  } else {
    await contact("工作区公屏").click();
    await chat
      .getByText("合成公屏消息，仅用于界面验证。", { exact: true })
      .waitFor();
    await contact("合成协作群").click();
    await chat
      .getByText("合成群聊消息，仅用于界面验证。", { exact: true })
      .waitFor();
    await sidebar.getByLabel("相关会话", { exact: true }).click();
    await sidebar
      .getByRole("button", { name: "本机北辰的工作区会话", exact: true })
      .click();
    await chat
      .getByText("合成相关会话消息，仅用于界面验证。", { exact: true })
      .waitFor();
  }
  const state = await snapshot();
  assert.deepEqual(state.picked, ["file"]);
  assert.deepEqual(state.removed, ["fixture-attachment"]);
  assert.deepEqual(state.denied, []);
  report.pages.push({
    name,
    viewport: { width, height },
    sidebar: detailSidebar,
    composerBounds,
    backBounds,
    directoryBounds,
    state,
  });
  await page.close();
  page = undefined;
}

async function verifyNativeBrowser(name, width, height, narrow) {
  await openPage(width, height, "?native_browser=1");
  const chat = page.locator(".personal-conversation > .conversation-module__chat");
  if (narrow) await contact("本机北辰").click();
  const toggle = chat.getByRole("button", { name: "会话浏览器侧栏" });
  const pane = chat.getByRole("complementary", { name: "会话侧栏" });
  const input = chat.getByRole("textbox", { name: "对话输入" });
  const create = pane.getByRole("button", { name: "新建网页" });
  await toggle.waitFor();
  await page.waitForFunction(() => window.normalConversationRestoreFixture.browserCalls.some(call => call.action === "document_offers"));
  assert.deepEqual((await snapshot()).browserCalls, [
    { action: "open_native_conversation", session: "202611130230-1" },
    { action: "document_offers", session: "202611130230-1" },
  ], "an unopened browser pane only reads scoped document offers");
  assert.equal(await pane.count(), 0);
  await input.fill("侧栏不会丢弃北辰草稿。");
  await toggle.click();
  await pane.getByRole("button", { name: "本会话模型网页", exact: true }).waitFor();
  assert(await create.isEnabled(), "only the native owner decides whether its pool can recycle at capacity");
  assert.equal((await snapshot()).browserCalls.find((call) => call.action === "open_native_conversation")?.session, "202611130230-1");
  await create.click();
  await pane.getByRole("button", { name: "人工新建网页", exact: true }).waitFor();
  const key = JSON.stringify(["native", "a".repeat(32), "202611130230-1"]);
  assert.deepEqual((await snapshot()).browserCalls.filter((call) => call.action === "create"), [
    { action: "create", session: "202611130230-1", viewKey: key },
  ]);
  assert.ok(await verifyNoOverflow());
  await screenshot(name + "-browser");
  await pane.getByRole("button", { name: "收起会话侧栏" }).click();
  await pane.waitFor({ state: "detached" });
  assert.equal(await input.inputValue(), "侧栏不会丢弃北辰草稿。");
  assert.equal((await snapshot()).browserCalls.filter((call) => call.action === "close_page").length, 0, "hide only releases presentation");
  await toggle.click();
  await pane.getByRole("button", { name: "人工新建网页", exact: true }).waitFor();
  assert.equal((await snapshot()).browserCalls.filter((call) => call.action === "open_native_conversation").length, 1);
  await pane.getByRole("button", { name: "收起会话侧栏" }).click();
  await chat.getByRole("button", { name: "返回会话列表", exact: true }).click();
  await page.waitForFunction(() => window.normalConversationRestoreFixture.browserCalls.some((call) => call.action === "close_page"));
  await chat.getByRole("button", { name: "合成会话：读书笔记", exact: true }).click();
  await toggle.click();
  await pane.getByText("暂无网页", { exact: true }).waitFor();
  await page.waitForFunction(() => window.normalConversationRestoreFixture.browserCalls.some((call) => call.action === "snapshot" && call.session === "202611130235-2"));
  assert.equal(await pane.getByRole("button", { name: /本会话模型网页|人工新建网页/u }).count(), 0);
  await pane.getByRole("button", { name: "收起会话侧栏" }).click();
  if (narrow) await chat.getByRole("button", { name: "返回联系人", exact: true }).click();
  await contact("工作区公屏").click();
  await chat.getByText("合成公屏消息，仅用于界面验证。", { exact: true }).waitFor();
  assert.equal(await toggle.count(), 0, "no browser page is attached to the shared conversation");
  const state = await snapshot();
  assert.deepEqual(state.denied, []);
  assert.deepEqual(state.browserCalls.filter((call) => call.action.startsWith("open")), [
    { action: "open_native_conversation", session: "202611130230-1" }, { action: "open_native_conversation", session: "202611130235-2" },
  ]);
  report.pages.push({ name, viewport: { width, height }, state });
  await page.close();
  page = undefined;
}

try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  if (nativeBrowserOnly) {
    await verifyNativeBrowser("native-desktop", 1280, 800, false);
    await verifyNativeBrowser("native-narrow", 620, 760, true);
  } else {
  await verifyDirectoryStartup(false);
  await verifyDirectoryStartup(true);
  await verifyNormal("desktop", 1280, 800, false);
  await verifyNormal("narrow-module", 360, 760, true);

  await openPage(1440, 900, "?full_page=1");
  const standalone = page.locator('.unified-conversation[data-full="true"]');
  await standalone
    .getByRole("navigation", { name: "会话列表", exact: true })
    .waitFor();
  await standalone
    .getByRole("button", { name: "合成会话：周末计划", exact: true })
    .waitFor();
  await standalone
    .getByText("这是合成回复，仅用于界面验证。", { exact: false })
    .waitFor();
  await standalone
    .getByRole("complementary", { name: "会话侧栏", exact: true })
    .waitFor();
  assert.equal(
    await standalone
      .getByRole("button", { name: "返回会话列表", exact: true })
      .count(),
    0,
  );
  assert.ok(await verifyNoOverflow());
  assert.deepEqual((await snapshot()).denied, []);
  await screenshot("standalone-desktop");
  report.pages.push({ name: "standalone-desktop", state: await snapshot() });
  }
  assert.deepEqual(report.pageErrors, []);
  assert.deepEqual(report.blockedRequests, []);
  report.status = "passed";
} catch (error) {
  report.status = "failed";
  report.failure = error.stack;
  if (page && !page.isClosed()) {
    report.lastSnapshot = await snapshot().catch(() => null);
    await screenshot("failure").catch(() => {});
  }
  throw error;
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
  await writeFile(
    resolve(output, "results.json"),
    `${JSON.stringify(report, null, 2)}\n`,
  );
}

console.log(nativeBrowserOnly
  ? "PASS: scoped native Beichen sidebar browser, desktop and narrow; " + output
  : "PASS: desktop and narrow normal conversation, sidebar and draft retention, standalone layout; " + output);
