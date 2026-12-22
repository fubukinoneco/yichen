import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, relative, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";
import { createBuildOptions } from "../../../tools/frontend/config.mjs";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(
  root,
  process.env.YICHEN_ARTIFACT_OUTPUT ?? ".validation/office-toolbar-20261027-a01/verified",
);
const evidenceOutput = process.env.YICHEN_ARTIFACT_EVIDENCE ?? output;

test("two workbook ribbons keep sheet controls and independent cell text, format and history across focus changes", {
  timeout: 90_000,
}, async () => {
  await mkdir(output, { recursive: true });
  await mkdir(evidenceOutput, { recursive: true });
  const options = await createBuildOptions(output, {
    production: true,
    entryPointNames: [],
  });
  options.logLevel = "silent";
  options.entryPoints = {
    harness: resolve(
      root,
      "apps/yichen-desktop-ui/tests/browser/office-workbook-toolbar-harness.ts",
    ),
  };
  await build(options);
  const csp = JSON.parse(
    await readFile(
      resolve(root, "apps/yichen-desktop/src-tauri/tauri.conf.json"),
      "utf8",
    ),
  ).app.security.csp;
  const html =
    '<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>body{margin:0;font:14px system-ui;background:#edf3f1}body>main{display:grid;gap:12px;padding:12px;min-width:0}body>main>section{height:420px;min-width:0;overflow:hidden;background:white}</style><main><section id="first"></section><section id="second"></section><div id="reader"></div></main><script type="module" src="/assets/harness.js"></script>';
  const server = createServer(async (request, response) => {
    response.setHeader("content-security-policy", csp);
    const pathname = new URL(request.url || "/", "http://localhost").pathname;
    if (pathname === "/") {
      response.setHeader("content-type", "text/html; charset=utf-8");
      response.end(html);
      return;
    }
    const file = resolve(output, `.${pathname}`),
      inside = relative(output, file);
    if (!inside || inside.startsWith("..")) {
      response.writeHead(404).end();
      return;
    }
    try {
      response.setHeader(
        "content-type",
        { ".js": "text/javascript", ".css": "text/css" }[extname(file)] ||
          "application/octet-stream",
      );
      response.end(await readFile(file));
    } catch {
      response.writeHead(404).end();
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const evidence = {
    csp,
    stages: [],
    semantics: {},
    errors: [],
    consoleErrors: [],
    remote: [],
  };
  let browser;
  try {
    const runtime = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
    const { chromium } = await import(
      runtime ? pathToFileURL(resolve(runtime, "index.mjs")).href : "playwright"
    );
    browser = await chromium.launch({ headless: true, channel: "chrome" });
    evidence.browserVersion = browser.version();
    evidence.launch = { headless: true, channel: "chrome" };
    const page = await browser.newPage({
      viewport: { width: 1280, height: 920 },
    });
    page.on("pageerror", (error) => evidence.errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error")
        evidence.consoleErrors.push(message.text());
    });
    await page.context().route("**/*", (route) => {
      const url = route.request().url();
      if (!url.startsWith(origin) && !/^(?:data|blob):/u.test(url)) {
        evidence.remote.push(url);
        return route.abort();
      }
      return route.continue();
    });
    await page.goto(origin);
    await page.waitForFunction(() => window.workbookToolbar);
    await page.evaluate(() => window.workbookToolbar.create());
    const toolbar = (id) =>
      page.locator(`#${id} [data-u-comp="ribbon-toolbar"]`);
    const command = (id, name) =>
      toolbar(id).locator(`[data-u-command="${name}"]`);
    const snapshot = (id) =>
      page.evaluate((id) => window.workbookToolbar.snapshot(id), id);
    async function ribbons(stage, narrow = false) {
      await page.evaluate(
        () =>
          new Promise((done) =>
            requestAnimationFrame(() => requestAnimationFrame(done)),
          ),
      );
      const documents = await page.evaluate(() =>
        ["first", "second"].map((id) => {
          const root = document.getElementById(id),
            toolbars = root.querySelectorAll('[data-u-comp="ribbon-toolbar"]');
          return {
            id,
            headerCount: root.querySelectorAll('[data-u-comp="headerbar"]')
              .length,
            toolbarCount: toolbars.length,
            commands: [...toolbars].flatMap((toolbar) =>
              [...toolbar.querySelectorAll("[data-u-command]")].map((item) =>
                item.getAttribute("data-u-command"),
              ),
            ),
          };
        }),
      );
      evidence.stages.push({ stage, documents });
      for (const document of documents) {
        assert.equal(document.headerCount, 1);
        assert.equal(document.toolbarCount, 1);
        assert.deepEqual(
          document.commands.filter((id) => id.startsWith("doc.")),
          [],
          `${stage}/${document.id} must not expose standalone Doc controls`,
        );
        assert.equal(
          new Set(document.commands).size,
          document.commands.length,
          `${stage}/${document.id} must not register duplicate command buttons`,
        );
        if (!narrow)
          for (const id of [
            "sheet.menu.paste",
            "sheet.command.set-range-bold",
            "sheet.command.set-range-font-family",
            "sheet.command.set-range-fontsize",
          ]) {
            assert.equal(
              document.commands.filter((command) => command === id).length,
              1,
              `${stage}/${document.id}/${id}`,
            );
          }
      }
    }
    await ribbons("initial");
    for (const [id, text, font, size] of [
      ["first", "First local text", "Calibri", "18"],
      ["second", "Second local text", "Arial", "22"],
    ]) {
      assert.equal(
        await page.evaluate((id) => window.workbookToolbar.begin(id, "A2"), id),
        true,
      );
      await page.keyboard.insertText(text);
      assert.equal((await snapshot(id)).cell.v, text);
      await page.evaluate((id) => window.workbookToolbar.select(id, "A2"), id);
      await ribbons(`${id}-focused`);
      const family = command(id, "sheet.command.set-range-font-family").locator(
        "input",
      );
      await family.fill(font);
      await family.press("Enter");
      const fontSize = command(id, "sheet.command.set-range-fontsize").locator(
        "input",
      );
      await fontSize.fill(size);
      await fontSize.press("Enter");
      await command(id, "sheet.command.set-range-bold").click();
      const result = await snapshot(id);
      assert.equal(result.cell.v, text);
      assert.equal(result.style.ff, font);
      assert.equal(result.style.fs, Number(size));
      assert.equal(result.style.bl, 1);
      evidence.semantics[id] = result;
    }
    const firstStyled = await snapshot("first"),
      secondStyled = await snapshot("second");
    const focusWorkbook = (id) =>
      page
        .locator(`#${id} .office-workbook`)
        .click({ position: { x: 75, y: 132 } });
    await focusWorkbook("second");
    assert.equal(
      await command("first", "univer.command.undo").isEnabled(),
      false,
    );
    await command("second", "univer.command.undo").click();
    const secondUndone = await snapshot("second");
    assert.notEqual(secondUndone.style?.bl, 1);
    assert.deepEqual((await snapshot("first")).document, firstStyled.document);
    await focusWorkbook("first");
    await command("first", "univer.command.undo").click();
    const firstUndone = await snapshot("first");
    assert.notEqual(firstUndone.style?.bl, 1);
    assert.deepEqual(
      (await snapshot("second")).document,
      secondUndone.document,
    );
    await command("first", "univer.command.redo").click();
    await focusWorkbook("second");
    await command("second", "univer.command.redo").click();
    assert.deepEqual((await snapshot("first")).cell, firstStyled.cell);
    assert.deepEqual((await snapshot("second")).cell, secondStyled.cell);
    evidence.history = { firstUndone, secondUndone, independent: true };
    assert.equal(
      await page.evaluate(() => window.workbookToolbar.begin("first", "A3")),
      true,
    );
    await page.keyboard.insertText("Plain ");
    await page.keyboard.press("Control+b");
    await page.keyboard.insertText("bold span");
    const inline = await page.evaluate(() =>
      window.workbookToolbar.snapshot("first", 2),
    );
    assert.match(JSON.stringify(inline.cell), /Plain /u);
    assert.match(JSON.stringify(inline.cell), /bold span/u);
    assert.ok(
      inline.cell.p?.body?.textRuns?.some((run) => run.ts?.bl === 1),
      "The original inline cell text editor must retain its bold text runs",
    );
    evidence.inline = inline;
    await page.evaluate(() => window.workbookToolbar.remount("first"));
    await ribbons("first-remounted");
    await page.screenshot({
      path: resolve(output, "desktop.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 390, height: 900 });
    await ribbons("narrow", true);
    await page.screenshot({
      path: resolve(output, "narrow.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 1280, height: 920 });
    const beforePaste = await snapshot("first");
    await assert.rejects(page.evaluate(() => window.workbookToolbar.paste("first", "A4", '=INDIRECT("A2")')), /INDIRECT/u);
    const errorBar = page.locator("#first .office-workbook__error:visible");
    await errorBar.waitFor();
    assert.match(await errorBar.innerText(), /INDIRECT/u);
    const afterPaste = await snapshot("first");
    assert.equal(afterPaste.generation, beforePaste.generation);
    assert.deepEqual(afterPaste.document, beforePaste.document);
    assert.equal(await page.evaluate(() => window.workbookToolbar.begin("first", "A4")), true);
    await page.keyboard.insertText('=INDIRECT("A2")');
    const activeError = await page.evaluate(async () => {
      try { await window.workbookToolbar.snapshot("first"); return null; }
      catch (error) { return error.message; }
    });
    assert.match(activeError ?? "", /INDIRECT/u);
    await page.keyboard.press("Escape");
    assert.deepEqual((await snapshot("first")).document, beforePaste.document);
    assert.equal(await page.evaluate(() => window.workbookToolbar.begin("first", "A4")), true);
    await page.keyboard.insertText("=SUM(1,2");
    const accepted = await page.evaluate(() => window.workbookToolbar.snapshot("first", 3));
    assert.equal(accepted.cell.f, "=SUM(1,2)");
    evidence.workbookRecovery = { ignoredPasteGeneration: afterPaste.generation, activeError, acceptedFormula: accepted.cell.f };

    await page.evaluate(() => window.readerReview.mount());
    const reader = page.locator("#reader");
    await reader.getByRole("button", { name: "重新读取文件" }).click();
    await reader.getByText("Fixture page 1").waitFor({ state: "attached" });
    await reader.getByRole("button", { name: "下一页或章节" }).click();
    const retryPage = reader.getByRole("button", { name: "重试当前页" });
    await retryPage.waitFor();
    assert.equal(await reader.getByRole("button", { name: "上一页或章节" }).isEnabled(), true);
    assert.equal(await reader.getByRole("button", { name: "下一页或章节" }).isEnabled(), true);
    assert.equal(await reader.getByRole("combobox", { name: "文档目录" }).inputValue(), "1");
    await retryPage.click();
    await page.waitForFunction(() => window.readerReview.state().failedPageAttempts === 2);
    await reader.getByRole("spinbutton", { name: "当前页或章节" }).fill("3");
    await reader.getByText("Fixture page 3").waitFor({ state: "attached" });
    await page.evaluate(() => window.readerReview.release());
    await page.waitForFunction(() => window.readerReview.state().abortedRetry);
    assert.equal(await reader.getByText("Fixture page 2").count(), 0);
    const pixel = await reader.locator("canvas:not([hidden])").evaluate(canvas => [...canvas.getContext("2d").getImageData(0, 0, 1, 1).data]);
    assert.deepEqual(pixel, [0, 128, 0, 255]);
    await reader.getByRole("combobox", { name: "文档目录" }).selectOption("1");
    await reader.getByText("Fixture page 2").waitFor({ state: "attached" });
    evidence.readerRecovery = await page.evaluate(() => window.readerReview.state());
    assert.deepEqual(evidence.readerRecovery, { opens: 2, failedPageAttempts: 3, abortedRetry: true });
    assert.deepEqual(evidence.errors, []);
    assert.deepEqual(evidence.consoleErrors, []);
    assert.deepEqual(evidence.remote, []);
    await page.evaluate(() => window.workbookToolbar.dispose());
    evidence.passed = true;
  } finally {
    await writeFile(
      resolve(evidenceOutput, "evidence.json"),
      JSON.stringify(evidence, null, 2),
    );
    await browser?.close();
    await new Promise((done) => {
      server.close(done);
      server.closeAllConnections();
    });
  }
});
