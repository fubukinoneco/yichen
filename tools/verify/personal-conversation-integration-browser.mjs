import assert from "node:assert/strict";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const started = performance.now();
const artifactDirectory = resolve(root, `.tmp/personal-conversation-integration-browser-${Date.now()}`);
await mkdir(artifactDirectory, { recursive: true });
const reportPath = resolve(artifactDirectory, "report.json");
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const options = await createBuildOptions(artifactDirectory, {
  production: true, entryPointNames: ["main"], splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [resolve(root, "apps/yichen-desktop-ui/tests/fixtures/personal-conversation-integration-browser.tsx")],
  outfile: resolve(artifactDirectory, "fixture.js"), outdir: undefined,
  splitting: false, write: false, minify: false,
});
const files = new Map(result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]));
const server = createServer((request, response) => {
  const name = request.url?.slice(1);
  const file = files.get(name);
  if (file !== undefined) {
    response.setHeader("Content-Type", name.endsWith(".css") ? "text/css" : "text/javascript");
    response.end(file.contents);
  } else if (request.url === "/") {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end('<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>');
  } else response.writeHead(404).end();
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
let page;
const errors = [];
const externalRequests = [];
const phases = [];
const screenshots = [];
const report = { boundary: "Actual PersonalConversationWorkspace and shared roster; synthetic readonly runtime and native body, not a full native Harness", status: "running" };

try {
  browser = await chromium.launch({ headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH ? { executablePath: process.env.YICHEN_CHROMIUM_PATH } : {}),
  });
  page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(10_000);
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (url.hostname === "127.0.0.1") return route.continue();
    externalRequests.push(url.origin);
    return route.abort();
  });
  const snapshot = () => page.evaluate(() => window.personalConversationIntegration.snapshot());
  const configure = async (next) => {
    await page.evaluate((value) => window.personalConversationIntegration.configure(value), next);
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  };
  const nativeActive = (active) => page.waitForFunction(
    (expected) => window.personalConversationIntegration.snapshot().nativeActive === expected, active,
  );
  const body = (text) => page.locator(".conversation-module__messages").getByText(text, { exact: false }).waitFor({ state: "visible" });
  const contact = (name) => page.locator(`.conversation-module__contact[title="${name}"]`);
  const screenshot = async (name) => {
    const path = resolve(artifactDirectory, `${name}.png`);
    await page.screenshot({ path, fullPage: true });
    screenshots.push(path);
  };
  const geometry = async () => {
    const value = await page.locator(".conversation-module__chat").evaluate((chat) => {
      const back = chat.querySelector('.conversation-module__mobile-back').getBoundingClientRect();
      const bounds = chat.getBoundingClientRect();
      const content = [...chat.querySelectorAll('.conversation-module__message header, .conversation-module__message p')]
        .map((element) => element.getBoundingClientRect())
        .filter((rect) => rect.width > 0 && rect.height > 0 && rect.bottom > 0 && rect.top < innerHeight);
      return { count: content.length,
        overlap: content.some((rect) => rect.left < back.right && rect.right > back.left && rect.top < back.bottom && rect.bottom > back.top),
        outside: content.some((rect) => rect.left < bounds.left - 1 || rect.right > bounds.right + 1),
        horizontalOverflow: document.documentElement.scrollWidth > innerWidth + 1,
        back: { x: back.x, y: back.y, width: back.width, height: back.height },
      };
    });
    assert.ok(value.count > 0, "the visible transcript must have real message content");
    assert.equal(value.overlap, false, "back control must not occlude the author, time, or message");
    assert.equal(value.outside, false, "messages must remain within the chat width");
    assert.equal(value.horizontalOverflow, false, "the document must not overflow horizontally");
    assert.ok(value.back.width > 0 && value.back.height > 0, "back control must have a stable visible box");
    return value;
  };

  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  await nativeActive(true);
  await body("NATIVE_BODY_FIXTURE");
  await contact("工作区公屏").waitFor();
  await contact("协作群").waitFor();
  assert.equal(await contact("本机北辰").count(), 1);
  assert.equal(await contact("工作区本机北辰").count(), 0, "the native entry must not be duplicated as a regular contact");
  let current = await snapshot();
  assert.equal(current.reads.filter(({ operation }) => operation === "history" || operation === "profile").length, 0,
    "default native entry must not read hidden shared history or profiles");
  assert.equal(current.projection?.kind, "native");
  const icons = await page.locator('.conversation-module__contact[title="工作区公屏"] svg, .conversation-module__contact[title="协作群"] svg').evaluateAll((values) =>
    values.map((svg) => { const box = svg.getBBox(); return { width: box.width, height: box.height, shapes: svg.querySelectorAll("path,circle,line,polyline,rect").length }; }));
  assert.equal(icons.length, 2);
  assert.ok(icons.every((icon) => icon.width > 0 && icon.height > 0 && icon.shapes > 0));
  phases.push({ name: "local-default-native", icons });

  await contact("工作区公屏").click();
  await body("PUBLIC_THREAD_BODY");
  await nativeActive(false);
  await page.getByRole("button", { name: "查看更早消息", exact: true }).click();
  await body("OLDER_PUBLIC_HISTORY");
  await contact("协作群").click();
  await body("GROUP_THREAD_BODY");
  await contact("本机北辰").click();
  await nativeActive(true);
  await page.getByLabel("相关会话", { exact: true }).click();
  await page.getByRole("button", { name: "本机北辰的工作区会话", exact: true }).click();
  await body("RELATED_LOCAL_HISTORY");
  await nativeActive(false);
  await page.getByRole("button", { name: "其他已有会话", exact: true }).click();
  await body("RELATED_PRIVATE_HISTORY");
  await page.getByLabel("相关会话", { exact: true }).click();
  await contact("手机北辰").click();
  await body("REMOTE_PHONE_THREAD_BODY");
  await contact("本机北辰").click();
  await nativeActive(true);
  phases.push({ name: "native-public-group-related-phone-switching" });

  await page.evaluate(() => window.personalConversationIntegration.holdRoster());
  await page.getByRole("button", { name: "成员名单", exact: true }).click();
  await page.waitForFunction(() => window.personalConversationIntegration.snapshot().activeRosterReads === 1);
  await configure({ extraRosters: true });
  assert.equal(await page.locator(".workspace-member-list").count(), 3);
  current = await snapshot();
  assert.equal(current.rosterReads, 1, "three mounted panels must share one source reader");
  assert.equal(current.activeRosterReads, 1);
  assert.equal(current.peakRosterReads, 1);
  await page.evaluate(() => window.personalConversationIntegration.releaseRoster());
  await page.waitForFunction(() => window.personalConversationIntegration.snapshot().activeRosterReads === 0);
  await page.waitForFunction(() => document.querySelectorAll(".workspace-member-list li").length === 6);
  await page.evaluate(() => window.personalConversationIntegration.holdRoster());
  await page.getByRole("button", { name: "刷新成员名单", exact: true }).evaluateAll((buttons) => buttons.forEach((button) => button.click()));
  await page.waitForFunction(() => window.personalConversationIntegration.snapshot().activeRosterReads === 1);
  assert.equal((await snapshot()).rosterReads, 2, "simultaneous refreshes must reuse the same pending read");
  await page.evaluate(() => window.personalConversationIntegration.releaseRoster());
  await page.waitForFunction(() => window.personalConversationIntegration.snapshot().activeRosterReads === 0);
  await page.getByRole("button", { name: "成员名单", exact: true }).click();
  await configure({ extraRosters: false });
  assert.equal(await page.locator(".workspace-member-list").count(), 0);
  const closedRosterReads = (await snapshot()).rosterReads;
  await page.waitForTimeout(8_150);
  assert.equal((await snapshot()).rosterReads, closedRosterReads, "closing the final panel must stop the periodic reader");
  phases.push({ name: "three-panels-one-reader-and-close", reads: closedRosterReads, peakConcurrentReads: (await snapshot()).peakRosterReads });

  const beforeContacts = (await snapshot()).reads.length;
  await configure({ mode: "local", presentation: "contacts", remount: true });
  await contact("本机北辰").waitFor({ state: "visible" });
  await nativeActive(false);
  assert.equal((await snapshot()).reads.slice(beforeContacts).filter(({ operation }) => operation === "history" || operation === "profile").length, 0);
  await contact("本机北辰").click();
  await nativeActive(true);
  await page.getByRole("button", { name: "返回联系人", exact: true }).click();
  await nativeActive(false);
  await contact("工作区公屏").click();
  await body("PUBLIC_THREAD_BODY");
  const desktopGeometry = await geometry();
  await screenshot("desktop-contacts-public");
  await page.setViewportSize({ width: 375, height: 812 });
  const narrowGeometry = await geometry();
  await screenshot("narrow-contacts-public");
  await page.getByRole("button", { name: "返回联系人", exact: true }).click();
  await contact("本机北辰").click();
  await nativeActive(true);
  await body("NATIVE_BODY_FIXTURE");
  const narrowNativeGeometry = await geometry();
  await screenshot("narrow-contacts-native");
  await page.getByRole("button", { name: "返回联系人", exact: true }).click();
  await nativeActive(false);
  await contact("协作群").click();
  await body("GROUP_THREAD_BODY");
  phases.push({ name: "contacts-native-activation-and-responsive-bounds", desktopGeometry, narrowGeometry, narrowNativeGeometry });

  await page.setViewportSize({ width: 1280, height: 800 });
  const remoteStart = (await snapshot()).reads.length;
  await configure({ mode: "remote", presentation: "split", remount: true });
  await body("REMOTE_PUBLIC_HISTORY");
  await nativeActive(false);
  assert.equal(await page.locator("[data-native-synthetic]").count(), 0, "remote personal device must not mount the local native body");
  assert.equal(await contact("本机北辰").count(), 0);
  await contact("手机北辰").click();
  await body("REMOTE_PHONE_THREAD_BODY");
  current = await snapshot();
  assert.ok(current.reads.slice(remoteStart).length > 0);
  assert.ok(current.reads.slice(remoteStart).every(({ workspace }) => workspace === "b".repeat(32)), "remote navigation must retain its original source workspace");
  assert.notEqual(current.projection?.kind, "native");
  phases.push({ name: "remote-device-never-falls-back-to-local-native", reads: current.reads.length - remoteStart });

  await configure({ active: false, mounted: false });
  const stopped = await snapshot();
  await page.waitForTimeout(8_150);
  current = await snapshot();
  assert.equal(current.reads.length, stopped.reads.length, "inactive and unmounted conversation must stop periodic reads");
  assert.equal(current.rosterReads, stopped.rosterReads);
  assert.equal(current.nativeActive, false);
  assert.deepEqual(current.mutations, []);
  assert.deepEqual(errors, []);
  assert.deepEqual(externalRequests, []);
  phases.push({ name: "unmount-stops-readers-readonly-no-errors" });
  report.status = "passed";
  report.callsByOperation = Object.fromEntries([...new Set(current.reads.map(({ operation }) => operation))]
    .map((operation) => [operation, current.reads.filter((call) => call.operation === operation).length]));
  report.metrics = { readonlyCalls: current.reads.length, mutations: current.mutations.length, rosterReads: current.rosterReads,
    peakRosterReads: current.peakRosterReads, nativeMounts: current.nativeMounts, nativeTransitions: current.nativeTransitions,
    modelCalls: 0, retries: 0, renderLayer: "actual workspace -> supplied synthetic native body", rosterLayer: "actual panels -> one actual shared runtime -> readonly reader" };
} catch (error) {
  report.status = "failed";
  report.failure = error.stack ?? String(error);
  if (page !== undefined) {
    report.lastSnapshot = await page.evaluate(() => window.personalConversationIntegration?.snapshot()).catch(() => null);
    const path = resolve(artifactDirectory, "failure.png");
    await page.screenshot({ path, fullPage: true }).then(() => screenshots.push(path)).catch(() => {});
  }
  process.exitCode = 1;
} finally {
  report.elapsedMs = Math.round((performance.now() - started) * 100) / 100;
  report.phases = phases;
  report.screenshots = screenshots;
  report.pageErrors = errors;
  report.externalRequests = externalRequests;
  await browser?.close();
  await new Promise((done) => server.close(done));
  await writeFile(reportPath, `${JSON.stringify(report, null, 2)}\n`, "utf8");
  console.log(JSON.stringify({ ...report, reportPath }, null, 2));
}
