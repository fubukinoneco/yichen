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
  page.locator(".conversation-module__contact").filter({ has: page.getByText(name, { exact: true }) });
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
  if (!fullPage) await contact("本机北辰").click();
  const directory = page.getByRole("navigation", { name: "北辰会话列表", exact: true });
  const notReady = directory.getByText("暂时无法访问会话来源。", { exact: true });
  const session = directory.getByRole("button", { name: "合成会话：周末计划", exact: true });
  await notReady.waitFor();
  assert.equal(await session.count(), 0, "an unavailable source must not show a selectable session");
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
  await projection(null);
  assert.deepEqual(afterReady.selections, [], "readiness must not activate a session");
  assert.deepEqual(afterReady.sent, []);
  assert.deepEqual(afterReady.denied, []);
  report.pages.push({ name: fullPage ? "full-page-directory-startup" : "normal-directory-startup", state: afterReady });
  await page.close();
}

async function verifyNormal(name, width, height, narrow) {
  await openPage(width, height);
  const workspace = page.locator('.personal-conversation[data-managed="false"]');
  const sidebar = workspace.locator(":scope > .conversation-module__contacts");
  const sharedChat = workspace.locator(":scope > .conversation-module__chat");
  const native = workspace.locator(":scope > .conversation-sidebar__scope > .unified-conversation");
  const chat = native.locator(".unified-conversation__main");
  const sidebarSnapshot = async () => ({
    bounds: await sidebar.boundingBox(),
    contacts: await sidebar
      .locator(".conversation-module__contact")
      .evaluateAll((items) =>
        items.map((item) => ({
          label: item.querySelector("strong")?.textContent,
          active: item.getAttribute("aria-current"),
        })),
      ),
    hasOtherSessions: await sidebar.getByRole("button", { name: "其他已有会话", exact: true }).count(),
  });
  await contact("合成协作群").waitFor();
  const workspaceElement = await workspace.elementHandle();
  assert.deepEqual(
    (await sidebarSnapshot()).contacts.map(({ label }) => label),
    ["本机北辰", "工作区公屏", "测试设备北辰", "合成协作群", "本机北辰的工作区会话"],
  );
  const splitter = workspace.getByRole("separator", { name: "调整联系人列表宽度" });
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
    assert.ok((await sharedChat.boundingBox()).width >= 360);
    await splitter.press("ArrowLeft");
    assert.ok(Number(await splitter.getAttribute("aria-valuenow")) < Number(await splitter.getAttribute("aria-valuemax")));
    await splitter.press("Home");
    assert.equal(await splitter.getAttribute("aria-valuenow"), await splitter.getAttribute("aria-valuemin"));
    for (let width = Number(await splitter.getAttribute("aria-valuemin")); width < widened; width += 16) await splitter.press("ArrowRight");
  }
  const publicMessage = sharedChat.getByText("合成公屏消息，仅用于界面验证。", { exact: true });
  const contactsBack = sharedChat.getByRole("button", { name: "返回会话列表", exact: true });
  const publicContact = contact("工作区公屏");
  await publicContact.click();
  await publicMessage.waitFor();
  if (narrow) {
    await contactsBack.press("Enter");
    await publicContact.waitFor();
    assert.ok(await publicContact.evaluate((button) => button === document.activeElement));
  }
  assert.equal(await publicContact.getAttribute("aria-current"), "page");
  const contactList = await sidebarSnapshot();
  assert.ok(contactList.bounds);
  assert.equal(contactList.hasOtherSessions, 1);
  const publicHistory = async () => {
    const { historyReads } = await snapshot();
    assert.ok(historyReads.length > 0 && historyReads.every((id) => id === "d".repeat(32)),
      "opening only the public room must not read group or private history");
    return historyReads;
  };
  let sharedReads = await publicHistory();

  // The native browser is a nested view of the same personal workspace.
  await contact("本机北辰").click();
  const transcript = chat.locator(".ai-conversation");
  const reply = transcript.getByText("这是合成回复，仅用于界面验证。", {
    exact: false,
  });
  const input = chat.getByRole("textbox", { name: "对话输入" });
  const toolbar = chat.getByRole("toolbar", { name: "消息工具" });
  const header = chat.locator(".unified-conversation__session-header");
  const back = header.getByRole("button", { name: "返回会话列表", exact: true });
  const directory = native.locator('nav[aria-label="北辰会话列表"]');
  const workspaceBack = directory.getByRole("button", { name: "返回个人工作区对话", exact: true });
  const first = directory.getByRole("button", {
    name: "合成会话：周末计划",
    exact: true,
  });
  const second = directory.getByRole("button", {
    name: "合成会话：读书笔记",
    exact: true,
  });
  await reply.waitFor();
  await header.getByRole("heading", { name: "合成会话：周末计划", exact: true }).waitFor();
  await projection("fixture-native-primary");
  let directoryElement = await directory.elementHandle();
  assert.ok(directoryElement);
  assert.equal(await sidebar.isVisible(), false);
  assert.equal(await sharedChat.isVisible(), false);
  assert.equal(await back.isVisible(), narrow);
  assert.equal(
    await directory.isVisible(),
    !narrow,
    "wide native detail shares the window with the directory; narrow detail does not",
  );
  assert.deepEqual(
    (await snapshot()).historyReads,
    sharedReads,
    "native detail must not load hidden public/group history",
  );
  assert.ok(await verifyNoOverflow(), "detail must fit the module viewport");
  const composer = chat.locator(".ai-composer");
  const [composerBounds, transcriptBounds, headerBounds, chatBounds] =
    await Promise.all(
      [composer, transcript, header, chat].map((item) => item.boundingBox()),
    );
  const backBounds = narrow ? await back.boundingBox() : null;
  assert.ok(composerBounds && transcriptBounds && headerBounds && chatBounds);
  assert.ok(
    transcriptBounds.y + transcriptBounds.height <= composerBounds.y + 1,
    "composer cannot overlap the transcript",
  );
  assert.ok(
    headerBounds.y + headerBounds.height <= transcriptBounds.y + 1,
    "the session title must be in the header above the transcript",
  );
  if (narrow) {
    assert.ok(backBounds && backBounds.y >= headerBounds.y - 1 &&
      backBounds.y + backBounds.height <= headerBounds.y + headerBounds.height + 1,
    "Back must stay in the detail header");
  }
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
  await currentView.hover();
  const offBackground = await currentView.evaluate((button) => getComputedStyle(button).backgroundColor);
  await currentView.click();
  assert.equal(await currentView.getAttribute("aria-pressed"), "true");
  const [pressedBackground, activeColor] = await currentView.evaluate((button) => {
    const style = getComputedStyle(button);
    const probe = document.createElement("span");
    probe.hidden = true;
    probe.style.color = style.getPropertyValue("--color-text-primary");
    button.append(probe);
    const activeColor = getComputedStyle(probe).color;
    probe.remove();
    return [style.backgroundColor, activeColor];
  });
  assert.equal(pressedBackground, activeColor);
  assert.notEqual(pressedBackground, offBackground, "the selected state must be visually distinct");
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

  const returnToWorkspace = async () => {
    assert.deepEqual((await snapshot()).historyReads, sharedReads, "native navigation must not read hidden shared history");
    await workspaceBack.press("Enter");
    await sidebar.waitFor();
    await native.waitFor({ state: "detached" });
    await projection(null);
    assert.ok(await workspace.evaluate((current, original) => current === original, workspaceElement),
      "returning from the nested native browser must not remount the personal workspace");
    assert.deepEqual(await sidebarSnapshot(), contactList,
      "returning from the nested native browser must restore contacts, selection and geometry");
  };
  const returnToDirectory = async (active) => {
    await back.press("Enter");
    await active.waitFor();
    await projection(null);
    assert.equal(await input.isVisible(), false, "the narrow directory must hide the composer");
    assert.equal(await transcript.isVisible(), false);
    assert.equal(await active.getAttribute("aria-current"), "true");
    assert.ok(await directory.evaluate((list) => list.contains(document.activeElement)),
      "Back must restore keyboard focus to the directory, not leave it in hidden detail");
  };
  if (narrow) await returnToDirectory(first);
  else await first.waitFor();
  await second.waitFor();
  assert.ok(
    await directory.evaluate(
      (current, original) => current === original,
      directoryElement,
    ),
    "narrow Back must reveal the same native directory, not replace it",
  );
  assert.equal(await first.getAttribute("aria-current"), "true");
  assert.deepEqual((await snapshot()).selections, [], "entering and browsing must not clear or reselect the underlying session");
  assert.ok(await verifyNoOverflow(), "directory must fit the module viewport");
  const directoryBounds = await directory.boundingBox();
  const nativeBounds = await native.boundingBox();
  assert.ok(
    directoryBounds && nativeBounds &&
      directoryBounds.x >= nativeBounds.x - 1 &&
      directoryBounds.x + directoryBounds.width <= nativeBounds.x + nativeBounds.width + 1,
    "directory must stay inside the native workspace view",
  );
  if (narrow) {
    assert.ok(Math.abs(directoryBounds.x - chatBounds.x) <= 1 &&
      Math.abs(directoryBounds.width - chatBounds.width) <= 1, "the narrow directory must use the detail column");
  } else {
    assert.ok(directoryBounds.x + directoryBounds.width <= chatBounds.x + 1, "the wide directory must not cover the detail");
    assert.ok(await reply.isVisible());
  }
  await screenshot(`${name}-session-list`);

  if (!narrow) {
    // Wide mode has no directory-only pane. Close the nested view to prove draft restoration.
    await returnToWorkspace();
    await publicMessage.waitFor();
    sharedReads = await publicHistory();
    await contact("本机北辰").press("Enter");
    await reply.waitFor();
    await projection("fixture-native-primary");
    assert.deepEqual((await snapshot()).selections, [], "reopening the nested view must retain the native selection");
    directoryElement = await directory.elementHandle();
    assert.ok(directoryElement);
  }
  await first.press("Enter");
  await reply.waitFor();
  await projection("fixture-native-primary");
  if (narrow) assert.ok(await back.evaluate((button) => button === document.activeElement), "keyboard entry must focus detail Back");
  assert.equal(await input.inputValue(), "这是未发送的合成草稿。");
  await removeAttachment.click();
  await removeAttachment.waitFor({ state: "hidden" });
  assert.ok(await directory.evaluate((current, original) => current === original, directoryElement),
    "reselecting the native session must not remount its directory");
  if (narrow) await returnToDirectory(first);
  await second.press("Enter");
  await header.getByRole("heading", { name: "合成会话：读书笔记", exact: true }).waitFor();
  await transcript
    .getByText("这是第二个会话的合成回复。", { exact: true })
    .waitFor();
  await projection("fixture-native-secondary");
  assert.equal(await reply.count(), 0, "switching sessions must not show the old transcript");

  if (narrow) await returnToDirectory(second);
  await returnToWorkspace();
  assert.deepEqual((await snapshot()).selections, ["fixture-native-primary", "fixture-native-secondary"],
    "only explicit native row selections may change the active native session");

  await publicContact.click();
  await publicMessage.waitFor();
  if (narrow) await contactsBack.press("Enter");
  await contact("合成协作群").click();
  await sharedChat.getByText("合成群聊消息，仅用于界面验证。", { exact: true }).waitFor();
  if (narrow) await contactsBack.press("Enter");
  await contact("本机北辰的工作区会话").click();
  await sharedChat.getByText("合成相关会话消息，仅用于界面验证。", { exact: true }).waitFor();
  const state = await snapshot();
  assert.deepEqual(state.picked, ["file"]);
  assert.deepEqual(state.removed, ["fixture-attachment"]);
  assert.deepEqual(state.denied, []);
  report.pages.push({
    name,
    viewport: { width, height },
    sidebar: contactList,
    composerBounds,
    backBounds,
    directoryBounds,
    state,
  });
  await page.close();
  page = undefined;
}

async function verifyCompactInspectorKeyboard() {
  await openPage(1440, 850, "?native_browser=1&outer_layer=1");
  await contact("本机北辰").click();
  const host = page.locator(".native-conversation-browser");
  const main = host.locator(".native-conversation-browser__main");
  const toggle = main.getByRole("button", { name: "会话浏览器侧栏" });
  const input = main.getByRole("textbox", { name: "对话输入" });
  const pane = host.getByRole("complementary", { name: "会话侧栏" });
  const dismiss = pane.getByRole("button", { name: "收起会话侧栏" });
  const containsFocus = (owner) => owner.evaluate((el) => el.contains(document.activeElement));
  const resize = async (width) => {
    await host.evaluate((el, px) => { el.style.width = px + "px"; }, width);
    await page.waitForFunction((px) => {
      const el = document.querySelector(".native-conversation-browser");
      return el.clientWidth === px && el.dataset.compact === String(px < 680);
    }, width);
  };
  await toggle.waitFor();
  await resize(679);
  const draft = "保留原稿，不能误发送。";
  await input.fill(draft);
  const composer = await input.elementHandle();
  await toggle.click();
  await dismiss.waitFor();
  const covered = await main.evaluate((el) => {
    const send = el.querySelector('button[title="发送"], button[aria-label="发送"]');
    if (!send) throw new Error("Missing actual composer send button");
    const box = send.getBoundingClientRect();
    return document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)
      ?.closest(".unified-conversation__inspector") != null;
  });
  assert.ok(covered, "the compact sidebar actually covers the send action");
  const entered = await containsFocus(pane);
  await composer.focus();
  const canFocusCoveredComposer = await containsFocus(main);
  await dismiss.focus();
  await dismiss.dispatchEvent("keydown", { key: "Escape", isComposing: true, bubbles: true });
  await dismiss.evaluate((el) => el.addEventListener("keydown", (event) => event.preventDefault(), { once: true }));
  await page.keyboard.press("Escape");
  assert.equal(await pane.count(), 1);
  assert.equal((await snapshot()).outerCloses, 0, "composition and nested handlers get first refusal");
  await page.keyboard.press("Escape");
  const observed = { covered, entered, canFocusCoveredComposer, open: await pane.count(),
    returned: await containsFocus(toggle), outerCloses: (await snapshot()).outerCloses };
  report.keyboard = observed;
  assert.deepEqual(observed, { covered: true, entered: true, canFocusCoveredComposer: false, open: 0, returned: true, outerCloses: 0 });
  assert.equal(await input.inputValue(), draft);
  await page.keyboard.press("Enter");
  await dismiss.waitFor();
  for (const key of ["Tab", "Shift+Tab"]) {
    await dismiss.focus();
    for (let count = 0; count < 15; count++) {
      await page.keyboard.press(key);
      assert.equal(await containsFocus(main), false, key + " reached the occluded conversation");
    }
  }
  await dismiss.click();
  assert.equal(await containsFocus(toggle), true);
  await resize(680);
  await toggle.click();
  await input.focus();
  assert.ok(await containsFocus(input), "the wide split keeps both columns available");
  await resize(679);
  assert.ok(await containsFocus(pane), "narrowing must not strand focus under the panel");
  await dismiss.click();
  assert.ok(await containsFocus(input));
  await resize(680);
  await toggle.click();
  const outerClose = page.getByRole("button", { name: "关闭合成对话" });
  await outerClose.focus();
  await resize(679);
  assert.ok(await containsFocus(outerClose), "resizing a background conversation must not steal focus");
  assert.equal(await composer.inputValue(), draft);
  const state = await snapshot();
  assert.deepEqual(state.sent, []);
  assert.deepEqual(state.denied, []);
  assert.equal(state.browserCalls.filter((call) => call.action === "close_page").length, 0);
  await page.keyboard.press("Escape");
  assert.equal((await snapshot()).outerCloses, 1, "outside focus still belongs to the shell");
  await page.close();
  page = undefined;
}

async function verifyNativeBrowser(name, width, height, narrow) {
  await openPage(width, height, "?native_browser=1");
  await contact("本机北辰").click();
  const chat = page.locator('.personal-conversation .unified-conversation[data-embedded="true"]');
  const toggle = chat.getByRole("button", { name: "会话浏览器侧栏" });
  const pane = chat.getByRole("complementary", { name: "会话侧栏" });
  const input = chat.getByRole("textbox", { name: "对话输入" });
  const create = pane.getByRole("button", { name: "新建网页" });
  await toggle.waitFor();
  await page.waitForFunction(() => ["document_offers", "public_page_offers"].every(
    (action) => window.normalConversationRestoreFixture.browserCalls.some((call) => call.action === action)));
  const [opened, ...offers] = (await snapshot()).browserCalls;
  assert.deepEqual([opened, ...offers.sort((left, right) => left.action.localeCompare(right.action))], [
    { action: "open_native_conversation", session: "202611130230-1" },
    { action: "document_offers", session: "202611130230-1" },
    { action: "public_page_offers", session: "202611130230-1" },
  ], "an unopened browser pane only reads scoped offers");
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
  if (narrow) await chat.getByRole("button", { name: "返回会话列表", exact: true }).click();
  await chat.getByRole("button", { name: "合成会话：读书笔记", exact: true }).click();
  await page.waitForFunction(() => window.normalConversationRestoreFixture.browserCalls.some((call) => call.action === "close_page"));
  await toggle.click();
  await pane.getByText("暂无网页", { exact: true }).waitFor();
  await page.waitForFunction(() => window.normalConversationRestoreFixture.browserCalls.some((call) => call.action === "snapshot" && call.session === "202611130235-2"));
  assert.equal(await pane.getByRole("button", { name: /本会话模型网页|人工新建网页/u }).count(), 0);
  await pane.getByRole("button", { name: "收起会话侧栏" }).click();
  if (narrow) await chat.getByRole("button", { name: "返回会话列表", exact: true }).click();
  await chat.getByRole("button", { name: "返回个人工作区对话", exact: true }).click();
  await contact("工作区公屏").click();
  await page.getByText("合成公屏消息，仅用于界面验证。", { exact: true }).waitFor();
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
    await verifyCompactInspectorKeyboard();
    await verifyNativeBrowser("native-desktop", 1280, 800, false);
    await verifyNativeBrowser("native-narrow", 620, 760, true);
  } else {
    await verifyDirectoryStartup(false);
    await verifyDirectoryStartup(true);
    await verifyNormal("desktop", 1280, 800, false);
    await verifyNormal("narrow-module", 360, 760, true);

    // The standalone presentation is distinct from the shell's expansion of a module.
    await openPage(1440, 900, "?full_page=1");
    const standalone = page.locator('.unified-conversation[data-full="true"]');
    const directory = standalone.getByRole("navigation", { name: "北辰会话列表", exact: true });
    const first = directory.getByRole("button", { name: "合成会话：周末计划", exact: true });
    const detail = standalone.locator(".unified-conversation__main");
    const inspector = standalone.getByRole("complementary", { name: "会话侧栏", exact: true });
    await first.waitFor();
    await detail.getByRole("heading", { name: "合成会话：周末计划", exact: true }).waitFor();
    await detail.getByText("这是合成回复，仅用于界面验证。", { exact: false }).waitFor();
    await inspector.waitFor();
    await projection("fixture-native-primary");
    assert.equal(await first.getAttribute("aria-current"), "true");
    assert.equal(
      await detail.getByRole("button", { name: "返回会话列表", exact: true }).count(),
      0,
    );
    assert.ok(await verifyNoOverflow());
    const state = await snapshot();
    assert.deepEqual(state.selections, []);
    assert.deepEqual(state.sent, []);
    assert.deepEqual(state.denied, []);
    await screenshot("standalone-desktop");
    report.pages.push({ name: "standalone-desktop", state });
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
