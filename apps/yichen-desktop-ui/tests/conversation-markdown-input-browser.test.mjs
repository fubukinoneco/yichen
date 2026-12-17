import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";

const stage = "https://markdown-composer-fixture.invalid";
const html = `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
  <link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css">
  <style>html,body,#root,main { width:100%;height:100%;margin:0;overflow:hidden; }
  .fixture-workbench { display:flex;flex-direction:column;justify-content:end;min-height:100%; }
  </style>
  </head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>`;
const dangerousSource = ["## 范例", "", "**所选文字**", "", "\\(x^2+y^2\\)", "", "| 一 | 二 |", "| --- | --- |", "| 1 | 2 |", "",
  "![外图](https://must-not-load.invalid/markdown.png)", "[外链](https://must-not-load.invalid/)", "",
  '<img src="https://must-not-load.invalid/html.png">', "<script>window.unexpectedComposerExecution = true</script>", "",
  '```yc1', '{"type":"html","html":"<button>not-a-widget</button>"}', '```'].join("\n");

async function select(input, start, end, direction = "forward") {
  await input.evaluate((element, selection) => { element.focus(); element.setSelectionRange(...selection); }, [start, end, direction]);
}

async function waitForDraft(page, wanted) {
  await page.waitForFunction((expected) => document.querySelector("textarea")?.value === expected, wanted);
}

async function verifyMutation(page, count, host, target, body) {
  await page.waitForFunction((length) => window.markdownInputFixture.sends.length === length, count);
  const actions = await page.evaluate(() => window.markdownInputFixture.sends);
  assert.deepEqual({ ...actions.at(-1), key: Boolean(actions.at(-1).key) }, { host, target, text: body, key: target !== "ordinary" });
  return actions;
}

test("shared Markdown composer uses the original controlled drafts and send actions", { timeout: 90_000 }, async (t) => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT, evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(scratch && evidence && basename(scratch) === "scratch" && basename(evidence) === "evidence" &&
    dirname(scratch) === dirname(evidence) && dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"),
  "Run under tools/dev/workspace_artifacts.py to isolate the browser test artifacts");
  const options = await createBuildOptions(scratch, { production: true, splitting: false, entryPointNames: [] });
  const output = await build({ ...options, entryPoints: [resolve(import.meta.dirname, "fixtures/conversation-markdown-input-browser.tsx")],
    outfile: resolve(scratch, "fixture.js"), outdir: undefined, sourcemap: false, write: false, logLevel: "warning" });
  const assets = new Map(output.outputFiles.map((asset) => [`/${basename(asset.path)}`, Buffer.from(asset.contents)]));
  const report = { surface: "Production Personal, Server, remote Beichen, native Beichen and Workbench React composers with synthetic ports; isolated Chromium, not WebView2/IME or peer acceptance.", cases: [] };
  const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  let browser;
  try {
    browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
      args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
    report.browser = browser.version();
    for (const host of ["personal", "server", "remote-beichen", "native", "workbench"]) for (const viewport of [{ width: 1000, height: 650 }, { width: 320, height: 340 }]) {
      await t.test(`${host} ${viewport.width}px`, async () => {
        const result = { host, viewport, errors: [], blocked: [] };
        report.cases.push(result);
        const context = await browser.newContext({ viewport, serviceWorkers: "block" });
        try {
          await context.route("**/*", async (route) => {
            const url = new URL(route.request().url());
            if (url.origin === stage && url.pathname === "/") return route.fulfill({ contentType: "text/html; charset=utf-8", body: html,
              headers: { "Content-Security-Policy": "default-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'none'" } });
            const body = url.origin === stage ? assets.get(url.pathname) : undefined;
            if (body) return route.fulfill({ body, contentType: url.pathname.endsWith(".css") ? "text/css" : "text/javascript" });
            result.blocked.push(url.href);
            return route.abort();
          });
          const page = await context.newPage();
          page.setDefaultTimeout(3_500);
          page.on("pageerror", (error) => result.errors.push(error.message));
          await page.goto(`${stage}/?host=${host}`);
          const trigger = page.getByRole("button", { name: "文字格式", exact: true });
          const textarea = page.locator(".conversation-module__composer textarea");
          const menu = page.getByRole("region", { name: "文字格式", exact: true });
          const preview = page.getByRole("region", { name: "正文预览", exact: true });
          if ((host === "personal" || host === "server") && viewport.width < 700) {
            await page.getByRole("button", { name: host === "personal" ? /工作区公屏/u : /公共聊天室/u }).first().click();
          }
          await page.waitForFunction(() => document.querySelector(".conversation-markdown-trigger:not(:disabled)") !== null);

          await textarea.fill("左 文字 右");
          await select(textarea, 2, 4, "backward");
          const before = await textarea.boundingBox();
          await trigger.press("Enter");
          await menu.waitFor();
          assert.ok(await menu.getByRole("button", { name: "粗体" }).evaluate((button) => button === document.activeElement));
          await menu.getByRole("button", { name: "粗体" }).click();
          await waitForDraft(page, "左 **文字** 右");
          assert.deepEqual(await textarea.evaluate((input) => [input.selectionStart, input.selectionEnd, input.selectionDirection]), [4, 6, "backward"]);
          await textarea.press("Control+z");
          await waitForDraft(page, "左 文字 右");
          await select(textarea, 2, 4);
          await textarea.press("Control+i");
          await waitForDraft(page, "左 *文字* 右");
          await textarea.press("Escape");
          await menu.waitFor({ state: "hidden" });

          await textarea.fill("第一\n第二\n保留");
          await select(textarea, 0, 6);
          await trigger.click();
          await menu.getByRole("button", { name: "有序列表" }).click();
          await waitForDraft(page, "1. 第一\n2. 第二\n保留");
          if (host === "remote-beichen" && viewport.width === 1000) {
            for (const [label, source, expected] of [
              ["标题", "题名", "## 题名"], ["引用", "原句", "> 原句"], ["无序列表", "选项", "- 选项"],
              ["删除线", "删除", "~~删除~~"], ["行内代码", "a`b", "``a`b``"],
              ["代码块", "```原有", "````\n```原有\n````"], ["公式", "x^2", "\\(x^2\\)"],
              ["表格", "江苏|安徽", "| 列 1 | 列 2 |\n| --- | --- |\n| 江苏\\|安徽 |  |"],
            ]) {
              await textarea.fill(source);
              await select(textarea, 0, source.length);
              await menu.getByRole("button", { name: label, exact: true }).click();
              await waitForDraft(page, expected);
            }
          }

          const limit = await textarea.evaluate((input) => input.maxLength);
          if (limit >= 0) {
            assert.equal(limit, 4000);
            const atLimit = "a".repeat(3998) + "😀";
            await textarea.fill(atLimit);
            await select(textarea, 0, 1);
            await menu.getByRole("button", { name: "粗体" }).click();
            await menu.getByRole("status").getByText("超过消息长度上限").waitFor();
            assert.equal(await textarea.inputValue(), atLimit);
          }
          await textarea.fill(dangerousSource);
          await menu.getByRole("button", { name: "预览正文" }).click();
          await preview.getByRole("heading", { name: "范例" }).waitFor();
          await preview.locator("math").waitFor({ state: "attached" });
          assert.equal(await preview.locator("strong").textContent(), "所选文字");
          assert.equal(await preview.locator("table").count(), 1);
          assert.equal(await preview.locator("a,img,script,iframe,object,embed,video,audio").count(), 0);
          assert.ok(await preview.locator("pre").textContent().then((source) => source.includes("not-a-widget")));
          assert.equal(await page.evaluate(() => window.unexpectedComposerExecution), undefined);
          result.popover = await menu.evaluate((element) => {
            const rect = element.getBoundingClientRect();
            return { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom,
              withinViewport: rect.left >= 0 && rect.top >= 0 && rect.right <= innerWidth && rect.bottom <= innerHeight,
              topLayer: element.matches(":popover-open") };
          });
          assert.ok(result.popover.withinViewport && result.popover.topLayer);
          assert.deepEqual(await textarea.boundingBox(), before, "the floating tools do not resize the composer");
          assert.ok(result.popover.bottom <= before.y || result.popover.top >= before.y + before.height, "preview does not cover the editor");
          if (viewport.width === 320) await page.screenshot({ path: resolve(evidence, `${host}-320-format-preview.png`) });
          await textarea.fill(dangerousSource.replace("所选文字", "输入仍可同时编辑"));
          await preview.locator("strong").getByText("输入仍可同时编辑").waitFor();
          await textarea.fill(dangerousSource);
          await page.keyboard.press("Escape");
          await menu.waitFor({ state: "hidden" });
          assert.equal(await textarea.inputValue(), dangerousSource);

          await textarea.fill("拼字");
          await textarea.evaluate((element) => {
            element.focus();
            element.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
            element.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
            element.dispatchEvent(new KeyboardEvent("keydown", { key: "b", ctrlKey: true, bubbles: true, cancelable: true }));
            element.dispatchEvent(new CompositionEvent("compositionend", { data: "拼字", bubbles: true }));
          });
          assert.equal(await textarea.inputValue(), "拼字");
          assert.deepEqual(await page.evaluate(() => window.markdownInputFixture.sends), []);
          await textarea.press("Shift+Enter");
          await waitForDraft(page, "拼字\n");
          if (host === "workbench") {
            const oversizedDraft = "😀".repeat(6144) + "a";
            await textarea.fill(oversizedDraft);
            await page.getByRole("alert").getByText(/字节/u).waitFor();
            await textarea.press("Enter");
            assert.equal(await textarea.inputValue(), oversizedDraft);
            assert.deepEqual(await page.evaluate(() => window.markdownInputFixture.sends), []);
          }
          const exact = "**保真草稿**\n第二行";
          await textarea.fill(exact);
          const reply = page.getByRole("button", { name: "回复同源设备北辰", exact: true });
          const replyDraft = page.locator(".conversation-module__reply-draft");
          if (host === "personal") {
            await page.locator(".conversation-module__message .conversation-markdown strong").getByText("权威分段", { exact: true }).waitFor();
            assert.equal(await reply.count(), 1, "a publication crossing a page boundary has one authentic reply anchor");
            await select(textarea, 2, 6, "backward");
            await reply.press("Enter");
            await replyDraft.waitFor();
            assert.equal(await textarea.inputValue(), exact);
            assert.deepEqual(await textarea.evaluate((input) => [input.selectionStart, input.selectionEnd, input.selectionDirection,
              input === document.activeElement]), [2, 6, "backward", true]);
            await textarea.evaluate((element) => {
              element.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
              element.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
              element.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
              element.dispatchEvent(new CompositionEvent("compositionend", { data: "", bubbles: true }));
            });
            assert.ok(await replyDraft.isVisible());
            assert.deepEqual(await page.evaluate(() => window.markdownInputFixture.personalSends), []);
            await trigger.click();
            await menu.waitFor();
            await textarea.press("Escape");
            await menu.waitFor({ state: "hidden" });
            assert.ok(await replyDraft.isVisible(), "the formatting tools get the first Escape");
            await textarea.press("Escape");
            await replyDraft.waitFor({ state: "hidden" });
            assert.equal(await textarea.inputValue(), exact);
            await reply.click();
            await replyDraft.waitFor();
            if (viewport.width === 320) {
              const [anchorBox, textBox] = await Promise.all([replyDraft.boundingBox(), textarea.boundingBox()]);
              assert.ok(anchorBox && textBox && anchorBox.y + anchorBox.height <= textBox.y, "reply draft does not overlap narrow composer");
              await page.screenshot({ path: resolve(evidence, "personal-320-original-reply.png") });
            }
          }
          if (viewport.width === 1000) {
            await trigger.click();
            if (host === "remote-beichen") {
              await page.evaluate(() => window.markdownInputFixture.setScope(true));
              await waitForDraft(page, "");
              await menu.waitFor({ state: "hidden" });
              await page.evaluate(() => window.markdownInputFixture.setScope(false));
              await waitForDraft(page, exact);
              await trigger.click();
              await page.evaluate(() => window.markdownInputFixture.setReadOnly(true));
              await trigger.waitFor({ state: "hidden" });
              await menu.waitFor({ state: "hidden" });
              await page.evaluate(() => window.markdownInputFixture.setReadOnly(false));
              await waitForDraft(page, exact);
            } else if (host === "personal" || host === "server") {
              await page.getByRole("button", { name: host === "personal" ? /个人示例群/u : /服务器示例群/u }).click();
              await waitForDraft(page, "");
              await menu.waitFor({ state: "hidden" });
              if (host === "personal") await replyDraft.waitFor({ state: "hidden" });
              await textarea.fill("# 群聊");
              await textarea.press("Enter");
              await verifyMutation(page, 1, host, "c".repeat(32), "# 群聊");
              if (host === "server") {
                await page.getByRole("button", { name: /私聊搭档/u }).click();
                await waitForDraft(page, "");
                await textarea.fill("> 仅私聊");
                await textarea.press("Enter");
                await verifyMutation(page, 2, host, "d".repeat(32), "> 仅私聊");
              }
              await page.getByRole("button", { name: host === "personal" ? /工作区公屏/u : /公共聊天室/u }).first().click();
              await waitForDraft(page, exact);
              if (host === "personal") {
                await replyDraft.waitFor({ state: "hidden" });
                await reply.click();
                await replyDraft.waitFor();
              }
            } else if (host === "native") {
              await page.evaluate(() => window.markdownInputFixture.setApproval(true));
              await trigger.waitFor({ state: "hidden" });
              await menu.waitFor({ state: "hidden" });
              assert.ok(await textarea.isDisabled());
              await page.evaluate(() => window.markdownInputFixture.setApproval(false));
              await waitForDraft(page, exact);
            } else {
              await page.evaluate(() => window.markdownInputFixture.setReadOnly(true));
              await menu.waitFor({ state: "hidden" });
              assert.ok(await trigger.isDisabled());
              await textarea.press("Enter");
              assert.deepEqual(await page.evaluate(() => window.markdownInputFixture.sends), []);
              await page.evaluate(() => window.markdownInputFixture.setReadOnly(false));
              await waitForDraft(page, exact);
            }
          }
          const count = await page.evaluate(() => window.markdownInputFixture.sends.length);
          await textarea.press("Enter");
          result.actions = await verifyMutation(page, count + 1, host,
            host === "remote-beichen" ? "f".repeat(64) : host === "native" || host === "workbench" ? "ordinary" : "b".repeat(32), exact);
          await waitForDraft(page, "");
          if (host === "personal") {
            await replyDraft.waitFor({ state: "hidden" });
            const personalSends = await page.evaluate(() => window.markdownInputFixture.personalSends);
            assert.equal(personalSends.at(-1).body, exact);
            assert.equal(personalSends.at(-1).replyId, "3".repeat(32), "send uses the original row, not the publication ID");
            if (viewport.width === 1000) assert.equal(personalSends[0].replyId, null);
            await page.locator(".conversation-module__reply-context").getByText(/同源设备北辰/u).waitFor();
            result.personalSends = personalSends;
          }
          assert.deepEqual({ errors: result.errors, blocked: result.blocked }, { errors: [], blocked: [] });
        } catch (error) { result.failure = String(error); throw error; }
        finally { await context.close(); }
      });
    }
  } finally {
    await browser?.close();
    await writeFile(resolve(evidence, "conversation-markdown-input-browser.json"), JSON.stringify(report, null, 2));
  }
});
