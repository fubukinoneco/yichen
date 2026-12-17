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
const scratch = resolve(process.env.YICHEN_ARTIFACT_OUTPUT ?? resolve(root, ".tmp/private-composer-browser"));
const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;

async function verify(page, url, result) {
  const editor = page.getByRole("textbox", { name: "消息内容" });
  const send = page.getByRole("button", { name: "发送消息", exact: true });
  const recovery = page.getByRole("button", { name: "核对本机草稿", exact: true });
  const menu = page.getByText("Switch chat", { exact: true });
  const editable = async () => page.waitForFunction(() => {
    const textarea = document.querySelector("textarea");
    return textarea !== null && !textarea.readOnly && !textarea.disabled;
  });
  async function open(name) {
    await menu.click();
    await page.getByRole("button", { name, exact: true }).click();
    await menu.click();
    await page.getByRole("region", { name, exact: true }).waitFor();
    await editable();
  }
  const metrics = () => page.evaluate(() => window.privateProbe.metrics);
  async function clearWithKeyboard() {
    await editor.press("Control+a");
    await editor.press("Backspace");
    assert.equal((await editor.inputValue()).length, 0, "keyboard clear left text in the editor");
  }

  await page.goto(url);
  await open("Source chat");
  await page.getByRole("button", { name: "复制总结", exact: true }).click();
  await page.waitForFunction(() => window.privateProbe.copiedExactly);
  const copied = await page.evaluate(() => window.privateProbe.clipboardText);
  const paste = async (value) => {
    await editor.focus();
    assert.equal(await editor.evaluate((target, text) => {
      const transfer = new DataTransfer();
      transfer.setData("text/plain", text);
      return target.dispatchEvent(new ClipboardEvent("paste", { clipboardData: transfer, bubbles: true, cancelable: true }));
    }, value), true, "plain-text Paste was intercepted");
    // Chromium's native input event, without using the OS clipboard.
    await page.keyboard.insertText(value);
  };

  await page.evaluate(() => window.privateProbe.failNextSave("lost"));
  await paste(copied.replaceAll("\n", "\r\n"));
  await page.getByRole("alert").filter({ hasText: "可以编辑或清空" }).waitFor();
  assert.ok((await editor.inputValue()) === copied, "pasted line breaks or Unicode differed");
  assert.equal(await send.isDisabled(), true);
  await editor.press("Enter");
  assert.equal((await metrics()).sendAttempts, 0);
  await open("Other chat");
  assert.equal((await editor.inputValue()).length, 0, "source draft leaked to another conversation");
  await open("Source chat");
  assert.ok((await editor.inputValue()) === copied, "source lost its editable draft on return");
  await clearWithKeyboard();
  await recovery.click();
  await page.waitForFunction(() => window.privateProbe.diskCleared);
  result.lostDraftReceipt = { exactPaste: true, switchIsolated: true, keyboardClear: true, clearedAfterRecheck: true, sends: 0 };

  const beforeOversize = (await metrics()).replaceAttempts;
  await paste("\u4e2d".repeat(90_000));
  await page.getByText(/消息正文超过/u).waitFor();
  await page.getByText(/草稿超过本机保存容量/u).waitFor();
  assert.equal(await send.isDisabled(), true);
  assert.equal((await metrics()).replaceAttempts, beforeOversize);
  await clearWithKeyboard();
  result.oversize = { sendDisabled: true, noDraftWrite: true, keyboardClear: true };

  await paste(copied);
  await editor.press("Shift+Enter");
  await page.keyboard.insertText("Local edit.");
  const edited = copied + "\nLocal edit.";
  await page.waitForFunction((text) => window.privateProbe.exactDraft(text), edited);

  await page.evaluate(() => window.privateProbe.failNextSave("busy"));
  await send.click();
  await page.getByRole("alert").filter({ hasText: "无法保存本机草稿，消息未发送" }).waitFor();
  assert.equal((await metrics()).sendAttempts, 0, "an unconfirmed pre-send draft reached the turn port");
  await recovery.click();
  await editable();
  await page.getByRole("status").filter({ hasText: "正在核对本机草稿" }).waitFor({ state: "hidden" });
  assert.ok(await page.evaluate((text) => window.privateProbe.exactDraft(text), edited));
  result.preSendBusy = { sends: 0, savedAfterRecheck: true };

  await page.evaluate(() => window.privateProbe.failNextSave("hold"));
  await send.click();
  await page.waitForFunction(() => window.privateProbe.metrics.held);
  await open("Other chat");
  assert.equal((await editor.inputValue()).length, 0);
  await page.evaluate(() => window.privateProbe.releaseSave());
  await open("Source chat");
  await page.getByRole("alert").filter({ hasText: "发送前会话已切换或不可用" }).waitFor();
  assert.equal((await metrics()).sendAttempts, 0, "a delayed draft acknowledgement sent from a no-longer-selected view");
  result.switchBeforeSend = { sends: 0, otherDraftEmpty: true };

  await page.evaluate(() => window.privateProbe.loseNextSend());
  await send.click();
  await page.getByRole("alert").filter({ hasText: "本次发送结果未确认" }).waitFor();
  assert.ok((await editor.inputValue()) === edited, "an unconfirmed send cleared or altered the source draft");
  await editor.press("Enter");
  assert.equal((await metrics()).sendAttempts, 1);
  await page.evaluate(() => window.privateProbe.revealReceipt());
  await page.getByRole("button", { name: "核对发送状态", exact: true }).click();
  await page.waitForFunction(() => window.privateProbe.diskCleared);
  assert.equal((await editor.inputValue()).length, 0);
  assert.equal((await metrics()).sendAttempts, 1);
  assert.equal((await metrics()).requestConfirmedBeforeSend, true);
  result.send = { sends: 1, durableBeforeDispatch: true, retainedUntilOriginalReceipt: true, noResend: true };

  await page.evaluate(() => window.privateProbe.failNextSave("denied"));
  await editor.fill("Synthetic denied edit.");
  await page.getByRole("alert").filter({ hasText: "本机草稿的身份或会话权限已失效" }).waitFor();
  assert.equal((await editor.inputValue()).length, 0);
  assert.equal(await editor.evaluate((target) => target.readOnly), true);
  assert.equal((await metrics()).sendAttempts, 1);
  result.denied = { blank: true, readOnly: true, additionalSends: 0 };
}

test("the production composer edits and sends only after the scoped private draft is confirmed", { timeout: 105_000 }, async (t) => {
  const options = await createBuildOptions(scratch, { production: true, splitting: false });
  const result = await build({ ...options, outdir: scratch, entryNames: "[name]", minify: false, write: false,
    entryPoints: { fixture: "apps/yichen-desktop-ui/tests/fixtures/private-composer-browser.tsx" } });
  const assets = new Map(result.outputFiles.map((file) => ["/" + basename(file.path), file.contents]));
  assets.set("/desktop-v2.css", await readFile(resolve(root, "apps/yichen-desktop-ui/src/design/desktop-v2.css")));
  const server = createServer((request, response) => {
    const path = new URL(request.url, "http://fixture.invalid").pathname;
    const asset = assets.get(path);
    if (asset !== undefined) {
      response.setHeader("Content-Type", path.endsWith(".css") ? "text/css" : "text/javascript");
      response.end(asset);
    } else if (path === "/") {
      response.setHeader("Content-Type", "text/html; charset=utf-8");
      response.end('<!doctype html><html lang="zh-CN"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/desktop-v2.css"><link rel="stylesheet" href="/fixture.css"><div id="root"></div><script type="module" src="/fixture.js"></script>');
    } else response.writeHead(404).end();
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const url = `http://127.0.0.1:${server.address().port}`;
  const report = { scope: "production React in headless Chromium with synthetic native IPC; no OS clipboard, real account or model", viewports: {} };
  let browser;
  try {
    browser = await chromium.launch({ headless: true,
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    report.chromium = browser.version();
    for (const viewport of [{ width: 1240, height: 860 }, { width: 390, height: 844 }]) {
      await t.test(String(viewport.width), async () => {
        const counts = report.viewports[viewport.width] = {};
        const page = await browser.newPage({ viewport });
        let external = 0, pageErrors = 0;
        page.setDefaultTimeout(9_000);
        page.on("pageerror", () => { pageErrors++; });
        await page.route("**/*", (route) => {
          if (new URL(route.request().url()).origin === url) return route.continue();
          external++;
          return route.abort();
        });
        try { await verify(page, url, counts); }
        finally {
          counts.external = external;
          counts.pageErrors = pageErrors;
          await page.close();
          assert.deepEqual({ external, pageErrors }, { external: 0, pageErrors: 0 });
        }
      });
    }
  } finally {
    await browser?.close();
    await new Promise((done) => server.close(done));
    if (evidence) {
      await mkdir(evidence, { recursive: true });
      await writeFile(resolve(evidence, "private-composer-browser.json"), JSON.stringify(report, null, 2));
    }
  }
});
