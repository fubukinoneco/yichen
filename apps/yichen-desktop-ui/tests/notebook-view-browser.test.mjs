import assert from "node:assert/strict";
import { readFile, mkdir, stat, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_NOTEBOOK_EVIDENCE_ROOT || ".notebook-build/notebook-view-browser");

async function fileAction(page, label) {
  const menu = page.locator(".notebook-file-menu");
  if (await menu.getAttribute("open") === null) await menu.locator("summary").click();
  await menu.getByRole("button", { name: label, exact: true }).click();
}

test("Notebook zoom preserves control focus and retained document selection", { timeout: 120_000 }, async () => {
  await prepare();
  const evidence = resolve(root, process.env.YICHEN_NOTEBOOK_ZOOM_EVIDENCE_ROOT || resolve(output, "zoom-focus"));
  await mkdir(evidence, { recursive: true });
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
  const server = createServer(async (request, response) => {
    try {
      if (request.url === "/") {
        response.setHeader("content-type", "text/html;charset=utf-8");
        response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}body{overflow:hidden}</style></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (["/harness.js", "/harness.css"].includes(request.url)) {
        response.setHeader("content-type", request.url.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, request.url.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const report = { kind: "notebook_zoom_focus_browser", status: "running", cases: [],
    fixtureBuilds: process.env.YICHEN_NOTEBOOK_REUSE_BUNDLE === "1" ? 0 : 1, productBuilds: 0, cleanup: {} };
  const settle = page => page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
  const snapshot = page => page.evaluate(() => ({ content: JSON.stringify(window.notebookUi.editor().read()),
    selection: window.notebookUi.editor().selection().text, canUndo: window.notebookUi.snapshot().canUndo,
    session: window.notebookUi.controller.sessionId, documentSession: window.notebookUi.snapshot().documentSessionId }));
  const waitZoom = async (page, zoom) => {
    await page.waitForFunction(value => window.notebookUi.controller.getViewState().zoom === value, zoom);
    await settle(page);
  };
  const selected = async (page, read = false) => {
    await page.getByRole("tab", { name: "视图", exact: true }).click();
    await page.evaluate(() => window.notebookUi.editor().format("selectAll"));
    await page.waitForFunction(() => window.notebookUi.editor().selection().text.includes("Notebook integration"));
    if (read) await page.getByRole("button", { name: "阅读视图", exact: true }).click();
    await settle(page);
  };
  const addTargets = page => page.evaluate(() => {
    const host = document.createElement("div");
    host.style.cssText = "position:fixed;right:4px;top:4px;z-index:10000";
    host.innerHTML = '<input id="zoom-focus-a" aria-label="Focus A"><input id="zoom-focus-b" aria-label="Focus B"><input id="zoom-focus-c" aria-label="Focus C">';
    document.body.append(host);
  });
  const scenarios = [
    ["selected-reading-keyboard-buttons", async page => {
      await selected(page, true);
      const before = await snapshot(page);
      const range = page.getByRole("slider", { name: "文档缩放", exact: true });
      await range.focus();
      await page.keyboard.press("End");
      await waitZoom(page, 1.5);
      assert.equal(await page.locator(".document-footer").getByRole("button", { name: "放大", exact: true }).isDisabled(), true);
      assert.equal(await range.evaluate(element => document.activeElement === element), true);
      await page.keyboard.press("Home");
      await waitZoom(page, 0.3);
      assert.equal(await page.locator(".document-footer").getByRole("button", { name: "缩小", exact: true }).isDisabled(), true);
      assert.equal(await range.evaluate(element => document.activeElement === element), true);
      await page.keyboard.press("ArrowRight");
      await waitZoom(page, 0.35);
      await page.getByRole("button", { name: "放大纸张", exact: true }).click();
      await waitZoom(page, 0.45);
      assert.equal(await range.evaluate(element => document.activeElement === element), true);
      await page.getByRole("button", { name: "适合页面宽度", exact: true }).click();
      await page.waitForFunction(() => window.notebookUi.controller.getViewState().fit === "width");
      await settle(page);
      assert.equal(await range.evaluate(element => document.activeElement === element), true);
      const fit = page.locator('.document-footer button[title="自动适合整页"]');
      await fit.click();
      await page.waitForFunction(() => window.notebookUi.controller.getViewState().fit === "page");
      await settle(page);
      assert.equal(await fit.evaluate(element => document.activeElement === element), true);
      assert.deepEqual(await snapshot(page), before);
      const pixels = await page.locator(".engine-mount canvas").first().evaluate(canvas => {
        const data = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
        let ink = 0; for (let i = 0; i < data.length; i += 4) if (data[i + 3] && Math.min(data[i], data[i + 1], data[i + 2]) < 220) ink++;
        return ink;
      });
      assert.ok(pixels > 100);
      await page.screenshot({ path: resolve(evidence, "reading-desktop.png"), fullPage: true });
      await page.setViewportSize({ width: 390, height: 844 });
      await settle(page);
      await page.screenshot({ path: resolve(evidence, "reading-mobile.png"), fullPage: true });
      assert.deepEqual(await snapshot(page), before);
      return { pixels, continuousEndHomeWithoutRefocus: true, contentAndSelectionUnchanged: true };
    }],
    ["editable-caret-and-undo", async page => {
      await page.getByRole("tab", { name: "视图", exact: true }).click();
      await page.evaluate(() => { const e = window.notebookUi.editor(); e.setContent({ header: [], main: [{ value: "abcdef" }], footer: [] }); e.format("selectAll"); });
      await page.waitForFunction(() => document.activeElement?.matches(".ce-inputarea"));
      await page.keyboard.press("ArrowLeft");
      await page.keyboard.press("ArrowRight"); await page.keyboard.press("ArrowRight");
      const before = await snapshot(page);
      const range = page.getByRole("slider", { name: "文档缩放", exact: true });
      await range.focus(); await page.keyboard.press("End"); await waitZoom(page, 1.5);
      await page.keyboard.press("Home"); await waitZoom(page, 0.3);
      assert.equal(await range.evaluate(element => document.activeElement === element), true);
      assert.equal((await snapshot(page)).content, before.content);
      await page.evaluate(() => window.notebookUi.editor().focus());
      await page.waitForFunction(() => document.activeElement?.matches(".ce-inputarea"));
      await page.keyboard.type("X");
      const text = () => page.evaluate(() => window.notebookUi.editor().read().main.map(item => item.value ?? "").join("").replaceAll("\u200b", ""));
      assert.equal(await text(), "abXcdef");
      await page.evaluate(() => window.notebookUi.editor().format("undo"));
      assert.equal(await text(), "abcdef");
      await page.evaluate(() => window.notebookUi.editor().format("redo"));
      assert.equal(await text(), "abXcdef");
      return { caretPreservedAtCharacter2: true, undo: true, redo: true };
    }],
    ["later-focus-and-replaced-scale", async page => {
      await selected(page, true); await addTargets(page);
      const before = await snapshot(page);
      await page.evaluate(() => {
        const e = window.notebookUi.editor();
        document.getElementById("zoom-focus-a").focus(); e.setScale(0.75); document.getElementById("zoom-focus-b").focus();
      });
      await settle(page);
      assert.equal(await page.evaluate(() => document.activeElement.id), "zoom-focus-b");
      const pending = await page.evaluate(() => {
        const e = window.notebookUi.editor();
        document.getElementById("zoom-focus-a").focus(); e.setScale(0.65);
        document.getElementById("zoom-focus-b").focus(); e.setScale(1.1);
        document.getElementById("zoom-focus-c").focus();
        return window.zoomFocusProbe.count();
      });
      assert.equal(pending, 3);
      await settle(page);
      assert.equal(await page.evaluate(() => document.activeElement.id), "zoom-focus-c");
      assert.equal(await page.evaluate(() => window.zoomFocusProbe.count()), 0);
      await page.evaluate(() => {
        const target = document.getElementById("zoom-focus-a"); target.onblur = () => target.remove();
        target.focus(); window.notebookUi.editor().setScale(1.2);
      });
      await settle(page);
      assert.equal(await page.locator("#zoom-focus-a").count(), 0);
      assert.equal(await page.evaluate(() => window.zoomFocusProbe.count()), 0);
      assert.deepEqual(await snapshot(page), before);
      return { latestControlPreserved: true, replacedScaleListeners: pending, removedTargetNotReplayed: true };
    }],
    ["explicit-entry-two-editors-and-dispose", async page => {
      await selected(page); await addTargets(page);
      for (const intent of ["focus", "tab", "pointer"]) {
        await page.evaluate(intent => {
          const e = window.notebookUi.editor(), range = document.querySelector('[aria-label="文档缩放"]'), input = document.querySelector(".engine-mount .ce-inputarea");
          range.focus(); e.setScale(intent === "focus" ? 0.85 : intent === "tab" ? 0.95 : 1.05);
          if (intent === "focus") e.focus();
          else {
            if (intent === "tab") range.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
            else input.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
            input.focus();
          }
        }, intent);
        await settle(page);
        assert.equal(await page.evaluate(() => document.activeElement?.matches(".engine-mount .ce-inputarea")), true);
      }
      const concurrent = await page.evaluate(() => {
        const e = window.notebookUi.editor(), host = document.createElement("div");
        host.style.cssText = "position:fixed;left:0;bottom:0;width:200px;height:100px;overflow:hidden"; document.body.append(host);
        const other = new e.constructor(host, { content: e.read(), page: e.getPage(), looseLeaf: false, onChange() {}, onStatus() {} });
        window.zoomOther = other; other.format("selectAll");
        document.querySelector('[aria-label="文档缩放"]').focus(); e.setScale(0.8); other.setScale(0.7);
        const input = host.querySelector(".ce-inputarea"); input.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })); input.focus();
        e.setScale(1.15); window.zoomOtherInput = input;
        return window.zoomFocusProbe.count();
      });
      assert.equal(concurrent, 6);
      await settle(page);
      assert.equal(await page.evaluate(() => document.activeElement === window.zoomOtherInput), true);
      assert.equal(await page.evaluate(() => window.zoomFocusProbe.count()), 0);
      const stopped = await page.evaluate(() => {
        const e = window.notebookUi.editor(); e.setScale(0.9); window.zoomOther.setScale(0.85);
        document.getElementById("zoom-focus-c").focus(); e.dispose(); window.zoomOther.dispose();
        return window.zoomFocusProbe.count();
      });
      assert.equal(stopped, 0);
      await settle(page);
      assert.equal(await page.evaluate(() => document.activeElement.id), "zoom-focus-c");
      return { explicitFocusAllowed: true, pendingTurnTabAndPointerIntentAllowed: true, concurrentListeners: concurrent, listenersAfterDispose: stopped };
    }],
  ];
  let browser;
  try {
    browser = await chromium.launch({ headless: true,
      args: ["--disable-background-networking", "--disable-component-update", "--no-first-run", "--no-default-browser-check", "--mute-audio"],
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    for (const [name, run] of scenarios) {
      const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
      const item = { name, status: "running", errors: [], consoleErrors: [], nonlocalRequests: [] };
      report.cases.push(item);
      page.on("pageerror", error => item.errors.push(error.message));
      page.on("console", message => { if (message.type() === "error") item.consoleErrors.push(message.text()); });
      await page.route("**/*", route => {
        if (new URL(route.request().url()).hostname === "127.0.0.1") return route.continue();
        item.nonlocalRequests.push(new URL(route.request().url()).hostname); return route.abort();
      });
      try {
        await page.goto(`http://127.0.0.1:${server.address().port}/`);
        await page.waitForFunction(() => window.notebookUi?.snapshot().saveState === "saved" && document.querySelector(".engine-mount canvas"));
        await settle(page);
        await page.evaluate(() => {
          const add = document.addEventListener, remove = document.removeEventListener, live = new Map();
          const tracked = (type, options) => ["focusin", "pointerdown", "keydown"].includes(type) && options === true;
          document.addEventListener = function(type, listener, options) { if (tracked(type, options)) live.set(listener, type); return add.call(this, type, listener, options); };
          document.removeEventListener = function(type, listener, options) { if (tracked(type, options)) live.delete(listener); return remove.call(this, type, listener, options); };
          window.zoomFocusProbe = { count: () => live.size };
        });
        item.result = await run(page);
        assert.deepEqual(item.errors, []); assert.deepEqual(item.consoleErrors, []); assert.deepEqual(item.nonlocalRequests, []);
        item.status = "passed";
      } catch (error) {
        item.status = "failed"; item.error = String(error.stack || error);
        item.observation = await page.evaluate(() => ({ active: document.activeElement?.outerHTML.slice(0, 500), view: window.notebookUi?.viewState(), listeners: window.zoomFocusProbe?.count() })).catch(() => null);
        await page.screenshot({ path: resolve(evidence, `failure-${name}.png`), fullPage: true }).catch(() => undefined);
        await writeFile(resolve(evidence, `failure-${name}.json`), JSON.stringify(item, null, 2));
      } finally { await page.close(); item.pageClosed = page.isClosed(); }
    }
    report.status = report.cases.every(item => item.status === "passed") ? "passed" : "failed";
    assert.equal(report.status, "passed", JSON.stringify(report.cases.filter(item => item.status !== "passed")));
  } catch (error) {
    if (report.status === "running") report.status = report.cases.length ? "failed" : "blocked_before_page";
    report.failure = String(error.stack || error);
    throw error;
  } finally {
    await browser?.close(); report.cleanup.browserDisconnected = !browser || !browser.isConnected();
    await new Promise(done => server.close(done)); report.cleanup.httpServerClosed = !server.listening;
    await writeFile(resolve(evidence, "receipt.json"), JSON.stringify(report, null, 2));
  }
});

test("Notebook PDF capture uses the real editor pages without changing content or physical size with zoom", { timeout: 90_000 }, async () => {
  await prepare();
  const evidence = resolve(root, process.env.YICHEN_NOTEBOOK_PDF_EVIDENCE_ROOT || ".validation/notebook-pdf-capture");
  await mkdir(evidence, { recursive: true });
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
  const server = createServer(async (request, response) => {
    try {
      if (request.url === "/") {
        response.setHeader("content-type", "text/html;charset=utf-8");
        response.end('<!doctype html><html><head><meta charset="utf-8"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}</style></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (["/harness.js", "/harness.css"].includes(request.url)) {
        response.setHeader("content-type", request.url.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, request.url.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  let browser;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    const errors = []; page.on("pageerror", error => errors.push(error.message));
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    await page.waitForFunction(() => window.notebookUi?.snapshot().doc && document.querySelector(".engine-mount canvas"));
    const result = await page.evaluate(async () => {
      const editor = window.notebookUi.editor();
      const before = JSON.stringify(editor.read());
      const presentation = editor.getPresentation();
      const captures = [];
      for (const scale of [0.75, 1.25]) {
        editor.setScale(scale);
        const pages = await editor.capturePdfPages();
        captures.push(pages.map(value => ({ widthPoints: value.widthPoints, heightPoints: value.heightPoints, png: Array.from(value.pngBytes) })));
      }
      return { captures, unchanged: before === JSON.stringify(editor.read()), samePresentation: presentation === editor.getPresentation() };
    });
    assert.equal(result.unchanged, true); assert.equal(result.samePresentation, true);
    assert.ok(result.captures[0].length > 0);
    assert.deepEqual(result.captures[0].map(({ widthPoints, heightPoints }) => [widthPoints, heightPoints]), result.captures[1].map(({ widthPoints, heightPoints }) => [widthPoints, heightPoints]));
    for (const [index, image] of result.captures[0].entries()) {
      assert.deepEqual(image.png.slice(0, 8), [137, 80, 78, 71, 13, 10, 26, 10]);
      await writeFile(resolve(evidence, `editor-page-${index + 1}.png`), Buffer.from(image.png));
    }
    assert.deepEqual(errors, []);
    await writeFile(resolve(evidence, "report.json"), JSON.stringify({ unchanged: result.unchanged, samePresentation: result.samePresentation,
      captures: result.captures.map(pages => pages.map(({ widthPoints, heightPoints, png }) => ({ widthPoints, heightPoints, byteLength: png.length }))),
      backend: "real-editor-isolated-memory-storage", errors }, null, 2));
  } finally {
    await browser?.close(); await new Promise(done => server.close(done));
  }
});

async function prepare() {
  await mkdir(output, { recursive: true });
  if (process.env.YICHEN_NOTEBOOK_REUSE_BUNDLE === "1") {
    for (const file of ["harness.js", "harness.css"]) {
      const info = await stat(resolve(output, file));
      assert.ok(info.isFile() && info.size > 0, "Explicit reuse requires the existing fixture bundle.");
    }
    return;
  }
  await build({
    absWorkingDir: root,
    entryPoints: [
      "apps/yichen-desktop-ui/tests/browser/notebook-view-harness.tsx",
    ],
    bundle: true,
    format: "esm",
    platform: "browser",
    outfile: resolve(output, "harness.js"),
    loader: { ".css": "css" },
    plugins: [
      {
        name: "inline-css",
        setup(builder) {
          builder.onResolve({ filter: /\.css\?inline$/ }, async (args) => {
            const resolved = await builder.resolve(args.path.slice(0, -7), {
              resolveDir: args.resolveDir, kind: args.kind,
            });
            if (resolved.errors.length) return { errors: resolved.errors };
            return { path: resolved.path, namespace: "inline-css" };
          });
          builder.onLoad(
            { filter: /.*/, namespace: "inline-css" },
            async (args) => ({
              contents: `export default ${JSON.stringify(await readFile(args.path, "utf8"))};`,
              loader: "js",
            }),
          );
        },
      },
    ],
  });
}

test("Notebook deterministic import shows verified formats, preserves defaults and only saves with native confirmation", { timeout: 90_000 }, async () => {
  await prepare();
  const evidence = resolve(root, process.env.YICHEN_NOTEBOOK_IMPORT_EVIDENCE || process.env.YICHEN_ARTIFACT_EVIDENCE || ".validation/notebook-import-ui-20261207");
  await mkdir(evidence, { recursive: true });
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
  const fixtureRoot = resolve(root, "tools/design/notebook-import-20261207");
  const originals = await Promise.all(["source-01.jpg", "source-02.png", "source-03.jpg"].map((name) => readFile(resolve(fixtureRoot, name))));
  // Source 3's file pixels are landscape; adding EXIF orientation 6 makes ordinary browser display portrait.
  const orientationTag = Buffer.from("ffe100224578696600004d4d002a00000008000101120003000000010006000000000000", "hex");
  originals[2] = Buffer.concat([originals[2].subarray(0, 2), orientationTag, originals[2].subarray(2)]);
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://fixture.invalid").pathname;
      if (path === "/") {
        response.setHeader("content-type", "text/html;charset=utf-8");
        response.setHeader("content-security-policy", "img-src 'self' blob: data:");
        response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}</style></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (["/harness.js", "/harness.css"].includes(path)) {
        response.setHeader("content-type", path.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, path.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  let browser, page;
  const errors = [];
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage({ viewport: { width: 1260, height: 800 } });
    const unintendedThumbnailRequests = [];
    page.on("request", (request) => { if (request.url().endsWith("/must-not-request-thumbnail.jpg")) unintendedThumbnailRequests.push(request.url()); });
    page.on("pageerror", (error) => errors.push(error.message));
    await page.addInitScript((fixtures) => {
      const batch = ["第一页.jpg", "第二页.png", "第三页-20261207-会议记录-同类照片识别与合订顺序验证.jpg"];
      const bytes = fixtures.map((fixture) => Uint8Array.from(fixture).buffer);
      const mock = window.notebookImportFixture = { kind: "image", outcome: "cancel", calls: [], pickGate: null, saveGate: null,
        cancelGate: null, photoGate: null, bytes, activePhotoReads: 0, maxPhotoReads: 0, blobUrls: [], revokedUrls: [] };
      const createUrl = URL.createObjectURL.bind(URL);
      const revokeUrl = URL.revokeObjectURL.bind(URL);
      URL.createObjectURL = (blob) => {
        const url = createUrl(blob);
        if (blob.type.startsWith("image/")) mock.blobUrls.push(url);
        return url;
      };
      URL.revokeObjectURL = (url) => {
        if (mock.blobUrls.includes(url)) mock.revokedUrls.push(url);
        revokeUrl(url);
      };
      window.__TAURI_INTERNALS__ = { invoke: async (name, { request }) => {
        if (request.command !== name.replace("notebook_", "notebook.") || request.protocol_version.major !== 0 || request.protocol_version.minor !== 1 || !request.trace.trace_id) {
          throw new Error("Invalid notebook import command envelope");
        }
        mock.calls.push({ name, payload: request.payload });
        let data;
        if (name === "notebook_import_pick") {
          if (mock.pickGate) await mock.pickGate;
          if (mock.kind === "cancel") data = { cancelled: true };
          else {
            const kind = ["single", "unpreviewable", "crowd"].includes(mock.kind) ? "image" : mock.kind;
            const names = kind !== "image" ? ["课程笔记.sdocx"] : mock.kind === "single" ? [batch[0]] : mock.kind === "crowd"
              ? Array.from({ length: 14 }, (_, index) => `照片-${index + 1}.jpg`) : batch;
            const supported = kind !== "unsupported";
            data = { cancelled: false, selection_id: `fixture-${mock.kind}`, names,
              inspection: {
                kind, supported, output_formats: supported ? ["docx"] : [],
                photo_modes: kind === "image" ? ["image", "auto", "photo"] : [],
                trace_modes: ["off", "pixel", "color"],
                inputs: names.map((name) => ({ name, kind, supported, ...(supported
                  ? kind === "image" ? { page_count: 1, width: 640, height: 480 } : { page_count: 8 }
                  : { reason: "unsupported_format" }) })),
              },
            };
          }
        } else if (name === "notebook_import_photo") {
          const { selection_id, index } = request.payload;
          if (selection_id !== `fixture-${mock.kind}` || !Number.isInteger(index)) throw new Error("Wrong photo selection or source index");
          mock.activePhotoReads += 1;
          mock.maxPhotoReads = Math.max(mock.maxPhotoReads, mock.activePhotoReads);
          try {
            if (mock.photoGate) await mock.photoGate;
            if (mock.kind === "unpreviewable") {
              if (index === 0) return Uint8Array.of(0xff, 0xd8, 0xff, 0x00).buffer;
              if (index === 1) return "/must-not-request-thumbnail.jpg";
              return new ArrayBuffer(16 * 1024 * 1024 + 1);
            }
            return bytes[index % bytes.length].slice(0);
          } finally {
            mock.activePhotoReads -= 1;
          }
        } else if (name === "notebook_import_save") {
          if (mock.saveGate) await mock.saveGate;
          if (mock.outcome === "existing") throw "notebook.import_target_exists";
          if (mock.outcome === "missing") throw "notebook.import_worker_unavailable";
          data = mock.outcome === "cancel" ? { cancelled: true }
            : mock.outcome === "unknown" ? { cancelled: false, display_name: null }
              : { cancelled: false, display_name: "合订成果.docx", ...(mock.saveWarnings !== undefined && { warnings: mock.saveWarnings }) };
        } else if (name === "notebook_import_cancel") {
          if (mock.cancelGate) await mock.cancelGate;
          data = {};
        }
        else throw new Error(`Unexpected IPC command: ${name}`);
        return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
      } };
    }, originals.map((bytes) => [...bytes]));
    const origin = `http://127.0.0.1:${server.address().port}/`;
    await page.goto(`${origin}?file-import-fixture`);
    await page.waitForFunction(() => window.notebookUi?.snapshot().doc);
    const documentBefore = await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc));
    await page.getByRole("button", { name: "文档库", exact: true }).click();
    const entry = page.getByRole("button", { name: "导入文件", exact: true });
    assert.equal(await page.getByRole("button", { name: "打开原文件", exact: true }).isVisible(), true);
    assert.equal(await page.getByRole("button", { name: "导入原生文档副本", exact: true }).isVisible(), true);
    await page.evaluate(() => {
      const mock = window.notebookImportFixture;
      mock.photoGate = new Promise((resolve) => { mock.releasePhoto = resolve; });
    });
    await entry.click();
    const photos = page.getByRole("dialog", { name: "导入照片" });
    const save = page.getByRole("button", { name: "选择位置并保存", exact: true });
    await photos.waitFor();
    const persistedCalls = (command) => page.evaluate((command) => window.notebookImportFixture.calls.filter((call) => call.name === command).map((call) => call.payload), command);
    const saveCalls = () => persistedCalls("notebook_import_save");
    const photoCalls = () => persistedCalls("notebook_import_photo");
    const chooseAgain = () => page.getByRole("button", { name: "重新选择", exact: true });
    assert.equal(await photos.getByRole("radio", { name: "保留原样", exact: true }).isChecked(), true);
    assert.equal(await photos.getByRole("combobox").count(), 0);
    assert.equal(await photos.getByText("如果需要转写为标准文本，请使用对话工作台或北辰中枢完成", { exact: true }).isVisible(), true);
    const photoPreviews = photos.locator(".notebook-import-thumbnail img");
    await page.waitForFunction(() => window.notebookImportFixture.activePhotoReads >= 2);
    assert.deepEqual((await photoCalls()).map(({ index }) => index).sort(), [0, 1], "Only two visible originals may be read concurrently.");
    assert.equal(await photoPreviews.count(), 0, "Picking does not supply or prepare preview images.");
    await page.evaluate(() => { window.notebookImportFixture.photoGate = null; window.notebookImportFixture.releasePhoto(); });
    await page.waitForFunction(() => {
      const previews = [...document.querySelectorAll(".notebook-import-thumbnail img")];
      return previews.length === 3 && previews.every((img) => img.complete && img.naturalWidth > 0);
    });
    const originalThumbs = await photoPreviews.evaluateAll((images) => images.map((img) => img.src));
    assert.equal(new Set(originalThumbs).size, 3);
    assert.equal(originalThumbs.every((url) => url.startsWith("blob:")), true);
    assert.deepEqual(await photoPreviews.evaluateAll((images) => Promise.all(images.map(async (image, index) => {
      const response = await fetch(image.src);
      const original = new Uint8Array(window.notebookImportFixture.bytes[index]);
      const displayed = new Uint8Array(await response.arrayBuffer());
      return [response.headers.get("content-type"), original.length === displayed.length && original.every((byte, offset) => byte === displayed[offset])];
    }))), [["image/jpeg", true], ["image/png", true], ["image/jpeg", true]]);
    assert.deepEqual(await photoPreviews.last().evaluate(async (image) => {
      const probe = image.cloneNode();
      probe.style.cssText = `position:absolute; top:-2000px; width:auto; height:100px; image-orientation:${getComputedStyle(image).imageOrientation}`;
      document.body.append(probe);
      await probe.decode();
      const rawWidth = probe.offsetWidth;
      probe.style.imageOrientation = "from-image";
      const correctedWidth = probe.offsetWidth;
      probe.remove();
      return [rawWidth, correctedWidth];
    }), [131, 77], "The visible original uses its encoded landscape orientation, not the EXIF portrait orientation.");
    await page.screenshot({ path: resolve(evidence, "import-photos-desktop.png") });
    await photos.getByRole("button", { name: "下移 第一页.jpg", exact: true }).click();
    assert.match(await photos.getByRole("listitem").first().innerText(), /第二页\.png/u);
    assert.deepEqual(await photoPreviews.evaluateAll((images) => images.map((img) => img.src)), [originalThumbs[1], originalThumbs[0], originalThumbs[2]]);
    assert.deepEqual((await photoCalls()).map(({ index }) => index).sort(), [0, 1, 2], "Reordering retains original URLs and does not re-read them.");
    await save.click();
    await save.waitFor();
    assert.deepEqual(await saveCalls(), [{ selection_id: "fixture-image", order: [1, 0, 2], options: { format: "docx", process_photos: false } }]);
    assert.equal(await photos.getByRole("radio", { name: "保留原样", exact: true }).isChecked(), true);
    await photos.getByRole("radio", { name: "自动处理", exact: true }).check();
    await photos.getByLabel("处理方式").selectOption("photo");
    await photos.getByLabel("图像质量").selectOption("high");
    await photos.getByLabel("图像描摹").selectOption("pixel");
    await photos.getByLabel("取景范围").selectOption("full");
    assert.equal(await photos.getByRole("option", { name: "手动输入四角" }).count(), 0);
    await page.setViewportSize({ width: 390, height: 740 });
    assert.equal(await photos.evaluate((element) => element.scrollWidth <= element.clientWidth + 1), true);
    assert.equal(await photos.evaluate((element) => {
      const { x, y, right, bottom } = element.querySelector("footer").getBoundingClientRect();
      return x >= 0 && y >= 0 && right <= innerWidth && bottom <= innerHeight;
    }), true);
    assert.equal(await photoPreviews.evaluateAll((images) => images.every((img) => {
      const slot = img.parentElement;
      const name = slot.nextElementSibling;
      return getComputedStyle(img).objectFit === "contain" && getComputedStyle(img).imageOrientation === "none" && img.offsetHeight <= slot.clientHeight &&
        img.offsetWidth <= slot.clientWidth && slot.getBoundingClientRect().right <= name.getBoundingClientRect().left;
    })), true);
    assert.equal(await photos.locator(".notebook-import-order").evaluate((list) => list.scrollHeight <= list.clientHeight + 1), true);
    await page.screenshot({ path: resolve(evidence, "import-photos-narrow.png") });
    await page.evaluate(() => {
      const mock = window.notebookImportFixture;
      mock.outcome = "existing";
      mock.saveGate = new Promise((resolve) => { mock.releaseSave = resolve; });
    });
    await save.click();
    const pending = photos.getByRole("button", { name: "等待保存完成…", exact: true });
    assert.equal(await pending.isDisabled(), true);
    await page.keyboard.press("Escape");
    assert.equal(await photos.isVisible(), true);
    assert.equal((await saveCalls()).length, 2);
    await page.evaluate(() => { window.notebookImportFixture.saveGate = null; window.notebookImportFixture.releaseSave(); });
    await photos.getByRole("alert").getByText(/已有同名文件/u).waitFor();
    assert.deepEqual((await saveCalls())[1], { selection_id: "fixture-image", order: [1, 0, 2], options: { format: "docx", process_photos: true, mode: "photo", quality: "high", trace: "pixel", full_page: true } });
    assert.equal(await photos.getByLabel("取景范围").inputValue(), "full");
    await page.evaluate(() => { window.notebookImportFixture.outcome = "saved"; });
    await save.click();
    const saved = page.getByRole("dialog", { name: "导入完成" });
    const savedNotices = saved.getByRole("list", { name: "转换提示" });
    await saved.getByText("合订成果.docx", { exact: true }).waitFor();
    assert.equal(await savedNotices.count(), 0, "An older save receipt without warnings still shows ordinary success.");
    await page.waitForFunction((urls) => urls.every((url) => window.notebookImportFixture.revokedUrls.includes(url)), originalThumbs);
    await saved.getByRole("button", { name: "完成", exact: true }).click();
    assert.equal(await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc)), documentBefore);
    assert.deepEqual(await persistedCalls("notebook_import_cancel"), [], "Successful selections are consumed by the native owner.");

    await page.setViewportSize({ width: 1260, height: 800 });
    await page.evaluate(() => { window.notebookImportFixture.kind = "samsung"; window.notebookImportFixture.outcome = "unknown"; });
    await fileAction(page, "导入文件");
    const samsung = page.getByRole("dialog", { name: "导入三星笔记" });
    await samsung.waitFor();
    assert.equal(await samsung.getByRole("radio").count(), 0);
    await samsung.getByLabel("导入页码").fill("9");
    assert.equal(await save.isDisabled(), true);
    await samsung.getByLabel("导入页码").fill("1,3-5");
    await samsung.getByLabel("图层顺序").selectOption("source");
    await save.click();
    const unknown = page.getByRole("dialog", { name: "导入未完成" });
    await unknown.getByText(/无法确认文件是否已保存/u).waitFor();
    assert.deepEqual((await saveCalls())[3], { selection_id: "fixture-samsung", options: { format: "docx", pages: "1,3-5", samsung_order: "source" } });
    assert.equal(await save.count(), 0);
    assert.equal(await chooseAgain().count(), 0);
    await unknown.getByRole("button", { name: "关闭", exact: true }).last().click();

    await page.evaluate(() => {
      const mock = window.notebookImportFixture;
      mock.kind = "unsupported";
      mock.cancelGate = new Promise((resolve) => { mock.releaseCancel = resolve; });
    });
    await entry.click();
    const blocked = page.getByRole("dialog", { name: "无法导入" });
    await blocked.getByText(/无法识别此文件格式/u).waitFor();
    assert.equal(await save.count(), 0, "A similar file extension cannot activate a conversion panel.");
    assert.deepEqual(await persistedCalls("notebook_import_cancel"), [{ selection_id: "fixture-samsung" }, { selection_id: "fixture-unsupported" }]);
    await page.evaluate(() => { window.notebookImportFixture.kind = "single"; window.notebookImportFixture.outcome = "cancel"; });
    await chooseAgain().click();
    await page.getByRole("dialog", { name: "导入文件" }).waitFor();
    assert.equal((await persistedCalls("notebook_import_pick")).length, 3, "A new picker must not race the previous native cancellation.");
    await page.evaluate(() => { window.notebookImportFixture.cancelGate = null; window.notebookImportFixture.releaseCancel(); });
    await photos.getByRole("radio", { name: "自动处理" }).check();
    await photos.getByLabel("处理方式").selectOption("photo");
    await photos.getByLabel("取景范围").selectOption("manual");
    assert.equal(await save.isDisabled(), true);
    for (const [corner, x, y] of [["左上", "0", "0"], ["右上", "639", "0"], ["右下", "639", "479"], ["左下", "0", "479"]]) {
      await photos.getByRole("spinbutton", { name: `${corner} X`, exact: true }).fill(x);
      await photos.getByRole("spinbutton", { name: `${corner} Y`, exact: true }).fill(y);
    }
    await save.click();
    await save.waitFor();
    assert.deepEqual((await saveCalls())[4].options.corners, [[0, 0], [639, 0], [639, 479], [0, 479]]);
    await page.evaluate(() => { window.notebookImportFixture.outcome = "missing"; });
    await save.click();
    await photos.getByRole("alert").getByText(/请修复易辰安装/u).waitFor();
    await photos.getByRole("button", { name: "取消", exact: true }).click();

    const beforeUnavailable = await page.evaluate(() => {
      window.notebookImportFixture.kind = "unpreviewable";
      return window.notebookImportFixture.blobUrls.length;
    });
    await entry.click();
    await photos.waitFor();
    await page.waitForFunction((initial) => {
      const mock = window.notebookImportFixture;
      return mock.calls.filter((call) => call.name === "notebook_import_photo" && call.payload.selection_id === "fixture-unpreviewable").length === 3 &&
        mock.activePhotoReads === 0 && mock.blobUrls.slice(initial).some((url) => mock.revokedUrls.includes(url));
    }, beforeUnavailable);
    assert.equal(await page.evaluate((initial) => window.notebookImportFixture.blobUrls.length - initial, beforeUnavailable), 1,
      "Wrong-type or oversized binary responses never get URL objects; bad image decodes revoke the URL.");
    assert.equal(await photos.locator(".notebook-import-thumbnail svg").count(), 3);
    assert.equal(await photoPreviews.count(), 0);
    assert.equal(await photos.getByText("第一页.jpg", { exact: true }).isVisible(), true);
    assert.equal(await photos.getByText("第二页.png", { exact: true }).isVisible(), true);
    assert.equal(await save.isEnabled(), true, "Thumbnail decoding is not a prerequisite for importing supported source files.");
    await photos.getByRole("button", { name: "取消", exact: true }).click();

    await page.evaluate(() => { window.notebookImportFixture.kind = "crowd"; });
    await entry.click();
    await photos.waitFor();
    const orderList = photos.locator(".notebook-import-order");
    await orderList.locator("li").first().locator("img").waitFor();
    const crowdCalls = () => photoCalls().then((calls) => calls.filter(({ selection_id }) => selection_id === "fixture-crowd"));
    assert.equal((await crowdCalls()).every(({ index }) => index < 5), true, "Picking a long list must not read offscreen rows.");
    await orderList.evaluate((list) => { list.scrollTop = (list.scrollHeight - list.clientHeight) / 2; });
    await orderList.locator("li").nth(7).locator("img").waitFor();
    await page.waitForFunction(() => window.notebookImportFixture.activePhotoReads === 0);
    const beforeLate = await page.evaluate(() => {
      const mock = window.notebookImportFixture;
      mock.photoGate = new Promise((resolve) => { mock.releasePhoto = resolve; });
      return mock.blobUrls.slice();
    });
    await orderList.evaluate((list) => { list.scrollTop = list.scrollHeight; });
    await page.waitForFunction(() => window.notebookImportFixture.activePhotoReads === 2);
    assert.equal((await crowdCalls()).some(({ index }) => index >= 10), true, "Scrolling an original row into view starts the read.");
    await photos.getByRole("button", { name: "取消", exact: true }).click();
    await photos.waitFor({ state: "detached" });
    await page.evaluate(() => { window.notebookImportFixture.photoGate = null; window.notebookImportFixture.releasePhoto(); });
    await page.waitForFunction((urls) => {
      const mock = window.notebookImportFixture;
      return mock.activePhotoReads === 0 && urls.every((url) => mock.revokedUrls.includes(url));
    }, beforeLate);
    assert.deepEqual(await page.evaluate(() => window.notebookImportFixture.blobUrls), beforeLate, "A response after closing cannot create or leak an object URL.");
    assert.equal(await page.evaluate(() => window.notebookImportFixture.maxPhotoReads), 2);

    await page.evaluate(() => {
      const mock = window.notebookImportFixture;
      mock.pickGate = new Promise((resolve) => { mock.releasePick = resolve; });
    });
    await entry.click();
    await page.getByRole("dialog", { name: "导入文件" }).getByRole("status").waitFor();
    await page.waitForFunction(() => window.notebookImportFixture.calls.filter((call) => call.name === "notebook_import_pick").length === 7);
    await page.evaluate(() => window.notebookUi.setPresentation("read"));
    assert.equal(await entry.count(), 0);
    await page.evaluate(() => { window.notebookImportFixture.pickGate = null; window.notebookImportFixture.releasePick(); });
    await page.waitForFunction(() => window.notebookImportFixture.calls.filter((call) => call.name === "notebook_import_cancel").length === 6);
    await page.evaluate(() => window.notebookUi.setPresentation("full"));
    assert.equal(await page.locator("dialog[open]").count(), 0, "A late picker response cannot reopen a replaced projection.");
    assert.equal((await saveCalls()).length, 6);

    await page.setViewportSize({ width: 390, height: 740 });
    await page.evaluate(() => {
      const mock = window.notebookImportFixture;
      mock.kind = "onenote";
      mock.outcome = "saved";
      mock.saveWarnings = ["image_reencoded_for_docx", "native_approximation", "native_approximation", "onenote_layout_approximate",
        "UNRECOGNIZED_WORKER_DIAGNOSTIC", "__proto__", { message: "PRIVATE_DETAILS" }, null];
    });
    await fileAction(page, "导入文件");
    await save.click();
    await saved.getByRole("status").getByText("合订成果.docx", { exact: true }).waitFor();
    const notices = await savedNotices.getByRole("listitem").allTextContents();
    assert.equal(notices.length, 3, "Only the three supported warning codes render, once each.");
    assert.match(notices[0], /汉字字形、表情符号、链接文字.*原应用导出 PDF/u);
    assert.match(notices[1], /OneNote.*页面布局、模板和文字为近似还原/u);
    assert.match(notices[2], /转换为 PNG 以兼容 Word，原文件未改动/u);
    assert.doesNotMatch(await saved.innerText(), /UNRECOGNIZED_WORKER_DIAGNOSTIC|PRIVATE_DETAILS|__proto__/u);
    assert.equal(await saved.getByRole("alert").count(), 0, "Conversion notices are not failures.");
    assert.equal(await saved.evaluate((element) => element.scrollWidth <= element.clientWidth + 1), true);
    await page.screenshot({ path: resolve(evidence, "import-save-notices-narrow.png") });
    await saved.getByRole("button", { name: "完成", exact: true }).click();

    await page.setViewportSize({ width: 1260, height: 800 });
    await page.evaluate(() => { window.notebookImportFixture.saveWarnings = "native_approximation"; });
    await fileAction(page, "导入文件");
    await save.click();
    await saved.getByRole("status").waitFor();
    assert.equal(await savedNotices.count(), 0, "Malformed warnings do not invalidate a successful save.");
    await saved.getByRole("button", { name: "完成", exact: true }).click();
    assert.equal((await saveCalls()).length, 8, "Success warnings never retry conversion.");
    assert.equal((await persistedCalls("notebook_import_cancel")).length, 6, "Warned successes are consumed as usual.");
    assert.equal(await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc)), documentBefore);
    assert.deepEqual(unintendedThumbnailRequests, []);
    assert.deepEqual(errors, []);
    await writeFile(resolve(evidence, "import-browser-result.json"), JSON.stringify({ status: "passed", mockedIpc: true,
      originalDefault: true, reorderedPhotos: true, cancelledSaveRetained: true, blockedUnknown: true, noSuccessOnUnknown: true,
      staleSelectionReleased: true, desktopAndNarrow: true, currentNotebookUnchanged: true,
      byteExactOriginals: true, noAutomaticOrientation: true, visibilityAndConcurrency: true, noReloadOnReorder: true,
      revokedOnCloseAndDecodeFailure: true, thumbnailFallbackAndNoExternalRequests: true,
      successWarningCodesLocalizedAndDeduplicated: true, unknownOrMalformedWarningsStayNonFatal: true, errors }, null, 2));
  } catch (error) {
    await page?.screenshot({ path: resolve(evidence, "import-browser-failure.png") }).catch(() => {});
    throw error;
  } finally {
    await browser?.close();
    await new Promise((done) => server.close(done));
  }
});

test("Notebook ordinary original-file buttons share selection, show pending state, and preserve cancelled drafts", { timeout: 90_000 }, async () => {
  await prepare();
  const evidence = resolve(root, process.env.YICHEN_NOTEBOOK_PICKER_EVIDENCE_ROOT || ".validation/notebook-original-picker-frontend-20261031-a02/browser");
  await mkdir(evidence, { recursive: true });
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://fixture.invalid").pathname;
      if (path === "/") {
        response.setHeader("content-type", "text/html;charset=utf-8");
        response.end('<!doctype html><html><head><meta charset="utf-8"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}</style></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (["/harness.js", "/harness.css"].includes(path)) {
        response.setHeader("content-type", path.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, path.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  let browser, page;
  const errors = [];
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.on("pageerror", error => errors.push(error.message));
    const origin = `http://127.0.0.1:${server.address().port}/`;
    await page.goto(origin);
    await page.waitForFunction(() => window.notebookUi?.snapshot().doc && document.querySelector(".engine-mount canvas"));
    const before = await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc));
    await page.getByRole("button", { name: "文档库", exact: true }).click();
    await page.getByRole("tab", { name: /^来源/u }).click();
    const open = page.getByRole("button", { name: "打开原文件", exact: true });
    assert.equal(await open.isEnabled(), true);
    await open.click();
    await page.waitForFunction(() => window.notebookUi.originalSelections.calls === 1);
    await page.waitForFunction(() => !document.querySelector('[aria-label="打开原文件"]').disabled);
    assert.equal(await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc)), before);
    assert.equal(await page.evaluate(() => window.notebookUi.sourceSession() === null), true);
    await page.evaluate(() => window.notebookUi.openSourceFixture());
    await fileAction(page, "返回当前文档");
    const textbox = page.getByRole("textbox", { name: "review-source.txt", exact: true });
    await textbox.fill("Draft kept when another file picker is cancelled.");
    await page.getByRole("button", { name: "文档库", exact: true }).click();
    await page.evaluate(() => window.notebookUi.holdOriginalSelection());
    await open.click();
    await page.waitForFunction(() => window.notebookUi.originalSelections.calls === 2);
    assert.equal(await open.isDisabled(), true);
    await page.evaluate(() => window.notebookUi.releaseOriginalSelection());
    await page.waitForFunction(() => !document.querySelector('.notebook-source-workspace .library-surface-actions button:last-child').disabled);
    assert.equal(await open.isEnabled(), true);
    assert.equal(await page.evaluate(() => window.notebookUi.sourceSession().getSnapshot().sourceText), "Draft kept when another file picker is cancelled.");
    assert.equal(await page.evaluate(() => window.notebookUi.sourceFixture.writes), 0);
    await page.evaluate(() => { window.notebookUi.originalSelections.failure = "notebook.source_reference_expired"; });
    await open.click();
    await page.getByRole("alert").filter({ hasText: "notebook.source_reference_expired" }).waitFor();
    await page.screenshot({ path: resolve(evidence, "source-library-entry.png") });
    await page.goto(`${origin}?empty=1`);
    await page.waitForSelector(".notebook-empty-library");
    assert.equal(await open.isEnabled(), true);
    await open.click();
    await page.waitForFunction(() => window.notebookUi.originalSelections.calls === 1);
    assert.equal(await page.evaluate(() => window.notebookUi.snapshot().doc), null);
    assert.deepEqual(errors, []);
    await writeFile(resolve(evidence, "result.json"), JSON.stringify({ status: "passed", libraryEntry: true, sourceEntry: true, emptyLibraryEntry: true,
      pendingDisabled: true, cancelledDraftRetained: true, selectionErrorSurfaced: true, sourceWrites: 0, errors }, null, 2));
  } catch (error) {
    await page?.screenshot({ path: resolve(evidence, "failure.png") }).catch(() => {});
    throw error;
  } finally {
    await browser?.close();
    await new Promise(done => server.close(done));
  }
});

test("Notebook design review stays available without replacing native or original-file sessions", {
  timeout: 120_000,
}, async (context) => {
  await prepare();
  const evidence = resolve(root, process.env.YICHEN_NOTEBOOK_REVIEW_EVIDENCE_ROOT || ".validation/mainline-integration-20261026/notebook-review-browser-a01");
  const scope = process.env.YICHEN_NOTEBOOK_REVIEW_SCOPE || "all";
  assert.ok(["all", "source"].includes(scope));
  await mkdir(evidence, { recursive: true });
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation
    ? pathToFileURL(resolve(automation, "index.mjs")).href
    : "playwright");
  const server = createServer(async (request, response) => {
    try {
      if (new URL(request.url, "http://127.0.0.1").pathname === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}body{overflow:hidden}</style></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (["/harness.js", "/harness.css"].includes(request.url)) {
        response.setHeader("content-type", request.url.endsWith(".css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, request.url.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  let browser, page;
  const errors = [], externalRequests = [], observations = [];
  const visibleReview = async () => {
    assert.equal(await page.getByRole("region", { name: "设计审查", exact: true }).count(), 1);
    assert.equal(await page.getByRole("navigation", { name: "审查分类" }).count(), 1);
  };
  const assertFits = async (label) => {
    const bounds = await page.evaluate(() => {
      const elements = [document.documentElement, document.querySelector(".notebook-view"), document.querySelector(".review-workspace")];
      return elements.map(element => ({ client: element.clientWidth, scroll: element.scrollWidth }));
    });
    assert.ok(bounds.every(item => item.scroll <= item.client + 1), `${label}: horizontal overflow ${JSON.stringify(bounds)}`);
    observations.push({ label, bounds });
  };
  try {
    browser = await chromium.launch({ headless: true,
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}),
    });
    const address = server.address();
    assert.ok(address && typeof address !== "string");
    page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
    page.on("pageerror", error => errors.push(error.stack || error.message));
    page.on("console", message => { if (message.type() === "error") errors.push(message.text()); });
    page.on("request", request => {
      const url = new URL(request.url());
      if (url.origin !== `http://127.0.0.1:${address.port}` && url.protocol !== "data:") externalRequests.push(request.url());
    });
    await page.goto(`http://127.0.0.1:${address.port}/`);
    await page.waitForFunction(() => window.notebookUi?.snapshot().doc && document.querySelector(".engine-mount canvas"));
    if (scope === "all") {
    await page.evaluate(() => {
      const h = window.notebookUi;
      h.reviewEditor = h.editor();
      h.reviewInitial = JSON.stringify(h.snapshot().doc.content);
      h.editor().focus();
    });
    await page.keyboard.press("Control+End");
    await page.keyboard.type(" Review draft retained.");
    await page.waitForFunction(() => JSON.stringify(window.notebookUi.snapshot().doc.content).includes("Review draft retained."));
    const native = await page.evaluate(() => {
      const h = window.notebookUi;
      h.editor().format("selectAll");
      const { revision, updatedAt, ...payload } = h.snapshot().doc;
      return { session: h.controller.sessionId, documentSession: h.snapshot().documentSessionId,
        document: JSON.stringify(payload), selection: h.editor().selection().text, canUndo: h.snapshot().canUndo };
    });
    assert.ok(native.canUndo);
    assert.ok(native.selection.includes("Review draft retained."));
    await fileAction(page, "设计审查");
    await visibleReview();
    assert.match(await page.locator(".notebook-review-status").innerText(), /工作簿与演示使用共享内核及独立原生模型/);
    await assertFits("native full current capabilities");
    for (const label of ["历史设计基线", "历史模板审查", "历史格式审查", "历史备注审查"]) {
      await page.getByRole("button", { name: label, exact: true }).click();
      assert.match(await page.locator(".notebook-review-status").innerText(), /不代表当前生产能力/);
    }
    await page.getByRole("button", { name: "历史设计基线", exact: true }).click();
    await page.getByText("原型工程校准", { exact: true }).click();
    assert.equal(await page.getByRole("article", { name: "笔记本工程稿审查" }).count(), 1);
    await page.getByRole("button", { name: "历史格式审查", exact: true }).click();
    assert.match(await page.getByRole("article", { name: "文件格式兼容审查" }).innerText(), /首期包含完整表格编辑/);
    await page.evaluate(() => window.notebookUi.handoff("full_page"));
    await visibleReview();
    assert.equal(await page.getByRole("button", { name: "历史格式审查", exact: true }).getAttribute("aria-current"), "page");
    await page.screenshot({ path: resolve(evidence, "native-full-page-review.png") });
    for (const mode of ["read", "quick"]) {
      await page.evaluate(mode => window.notebookUi.setPresentation(mode), mode);
      assert.equal(await page.getByRole("button", { name: "设计审查", exact: true }).count(), 0);
      assert.equal(await page.getByRole("navigation", { name: "审查分类" }).count(), 0);
      assert.equal(await page.locator(".engine-mount canvas:visible").count() > 0, true);
    }
    await page.evaluate(() => window.notebookUi.setPresentation("full"));
    await fileAction(page, "设计审查");
    await visibleReview();
    assert.equal(await page.getByRole("button", { name: "历史格式审查", exact: true }).getAttribute("aria-current"), "page");
    await fileAction(page, "返回当前文档");
    const returned = await page.evaluate(() => {
      const h = window.notebookUi;
      const { revision, updatedAt, ...payload } = h.snapshot().doc;
      return { session: h.controller.sessionId, documentSession: h.snapshot().documentSessionId,
        document: JSON.stringify(payload), selection: h.editor().selection().text, canUndo: h.snapshot().canUndo, same: h.editor() === h.reviewEditor };
    });
    assert.equal(returned.same, true);
    delete returned.same;
    assert.deepEqual(returned, native);
    await page.getByRole("button", { name: "撤销", exact: true }).click();
    assert.equal(await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc.content)), await page.evaluate(() => window.notebookUi.reviewInitial));
    await page.getByRole("button", { name: "重做", exact: true }).click();
    assert.equal(await page.evaluate(() => JSON.stringify(window.notebookUi.snapshot().doc.content)), JSON.stringify(JSON.parse(native.document).content));

    await page.getByRole("button", { name: "文档库", exact: true }).click();
    await page.getByRole("button", { name: "格式兼容审查", exact: true }).click();
    await visibleReview();
    await page.setViewportSize({ width: 560, height: 760 });
    for (const label of ["当前能力", "历史设计基线", "历史模板审查", "历史格式审查", "历史备注审查"]) {
      await page.getByRole("button", { name: label, exact: true }).click();
      await assertFits(`native narrow ${label}`);
    }
    await page.screenshot({ path: resolve(evidence, "native-narrow-review.png") });
    await writeFile(resolve(evidence, "native-result.json"), JSON.stringify({ status: "passed", observations }, null, 2));
    }

    await page.setViewportSize({ width: 560, height: 760 });
    await page.evaluate(() => window.notebookUi.openSourceFixture());
    await page.waitForSelector('.original-document-view--source');
    const sourceBox = page.getByRole("textbox", { name: "review-source.txt", exact: true });
    await sourceBox.fill("Original source draft retained through design review.");
    await sourceBox.evaluate(element => {
      element.focus();
      element.setSelectionRange(9, 21, "forward");
      element.dispatchEvent(new Event("select", { bubbles: true }));
    });
    await page.evaluate(() => {
      window.notebookUi.reviewSource = window.notebookUi.sourceSession();
      window.notebookUi.reviewSource.buffer.setSelection({ start: 9, end: 21, direction: "forward" });
    });
    const source = await page.evaluate(() => {
      const h = window.notebookUi, session = h.sourceSession();
      return { sourceId: session.getSnapshot().sourceId, baseline: session.getSnapshot().baselineId,
        text: session.getSnapshot().sourceText, selection: session.buffer.getSelection(), canUndo: session.getSnapshot().canUndo, dirty: session.getSnapshot().dirty, writes: h.sourceFixture.writes };
    });
    assert.ok(source.dirty && source.canUndo);
    assert.equal(source.writes, 0);
    await fileAction(page, "文件状态");
    assert.equal(await page.getByRole("article", { name: "当前文件状态" }).count(), 1);
    await page.getByRole("button", { name: "文档库", exact: true }).click();
    await fileAction(page, "设计审查");
    await visibleReview();
    await page.getByRole("button", { name: "当前能力", exact: true }).click();
    assert.equal(await page.getByRole("article", { name: "当前文件状态" }).count(), 1);
    await assertFits("source narrow capabilities");
    await page.evaluate(() => window.notebookUi.handoff("full_page"));
    await visibleReview();
    for (const mode of ["read", "quick"]) {
      await page.evaluate(mode => window.notebookUi.setPresentation(mode), mode);
      assert.equal(await page.getByRole("button", { name: "设计审查", exact: true }).count(), 0);
      assert.equal(await page.getByRole("navigation", { name: "审查分类" }).count(), 0);
      assert.equal(await page.getByRole("textbox", { name: "review-source.txt", exact: true }).inputValue(), source.text);
    }
    const restoredLeases = await page.evaluate(() => window.notebookUi.bindingRestores.filter(value => value.sourceId === "notebook-review-source"));
    assert.ok(restoredLeases.length >= 2);
    assert.ok(restoredLeases.every(value => value.current === true));
    assert.ok(restoredLeases.some(value => value.readOnly === true) && restoredLeases.some(value => value.readOnly === false));
    assert.ok(new Set(restoredLeases.map(value => value.generation)).size >= 2);
    assert.deepEqual(await page.evaluate(() => window.notebookUi.rejectStaleBindingRestore()), { error: "notebook.projection_superseded", unchanged: true });
    await page.evaluate(() => window.notebookUi.setPresentation("full"));
    await fileAction(page, "设计审查");
    await visibleReview();
    await fileAction(page, "返回当前文档");
    const sourceReturned = await page.evaluate(() => {
      const h = window.notebookUi, session = h.sourceSession();
      return { sourceId: session.getSnapshot().sourceId, baseline: session.getSnapshot().baselineId,
        text: session.getSnapshot().sourceText, selection: session.buffer.getSelection(), canUndo: session.getSnapshot().canUndo, dirty: session.getSnapshot().dirty, writes: h.sourceFixture.writes, same: session === h.reviewSource };
    });
    assert.equal(sourceReturned.same, true);
    delete sourceReturned.same;
    assert.deepEqual(sourceReturned, source);
    await page.evaluate(() => window.notebookUi.sourceSession().undo());
    assert.equal(await page.evaluate(() => window.notebookUi.sourceSession().getSnapshot().sourceText), "Original source fixture");
    await page.evaluate(() => window.notebookUi.sourceSession().redo());
    assert.equal(await page.evaluate(() => window.notebookUi.sourceSession().getSnapshot().sourceText), source.text);
    assert.equal(await page.evaluate(() => window.notebookUi.sourceFixture.writes), 0);
    await fileAction(page, "设计审查");
    await page.screenshot({ path: resolve(evidence, "source-narrow-review.png") });
    await writeFile(resolve(evidence, "source-result.json"), JSON.stringify({ status: "passed", restoredLeases, writes: 0, errors }, null, 2));
    await page.goto(`http://127.0.0.1:${address.port}/?empty=1`);
    await page.waitForFunction(() => window.notebookUi && document.querySelector(".notebook-empty-library"));
    await fileAction(page, "设计审查");
    await visibleReview();
    assert.match(await page.getByRole("article", { name: "生产能力审查" }).innerText(), /尚未选择文档/);
    await assertFits("empty library review");
    await page.evaluate(() => window.notebookUi.handoff("full_page"));
    await visibleReview();
    await page.getByRole("button", { name: "文档库", exact: true }).click();
    assert.equal(await page.getByRole("button", { name: "新建分页文档", exact: true }).count(), 1);
    assert.deepEqual(errors, []);
    assert.deepEqual(externalRequests, []);
    await writeFile(resolve(evidence, "result.json"), JSON.stringify({ status: "passed", scope, observations, restoredLeases, errors, externalRequests, sourceWrites: 0 }, null, 2));
  } catch (error) {
    await writeFile(resolve(evidence, "failure.json"), JSON.stringify({ error: String(error.stack || error), errors, externalRequests, observations, body: await page?.locator("body").innerText().catch(() => "") }, null, 2));
    await page?.screenshot({ path: resolve(evidence, "failure.png") }).catch(() => undefined);
    throw error;
  } finally {
    await browser?.close();
    await new Promise(resolve => server.close(resolve));
  }
});

test("production NotebookView preserves one rich session across read, quick, full and full-page projections", {
  timeout: 180_000,
}, async (context) => {
  await prepare();
  if (process.env.YICHEN_NOTEBOOK_PREPARE_ONLY === "1") {
    context.skip("Bundle prepared only; no browser assertions were executed.");
    return;
  }
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(
    automation
      ? pathToFileURL(resolve(automation, "index.mjs")).href
      : "playwright"
  );
  const server = createServer(async (request, response) => {
    try {
      if (request.url === "/") {
        response.setHeader("content-type", "text/html");
        response.end(
          '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}body{overflow:hidden}</style></head><body><div id="root"></div><script type="module" src="/harness.js"></script></body></html>',
        );
        return;
      }
      if (!["/harness.js", "/harness.css"].includes(request.url || "")) {
        response.writeHead(404).end();
        return;
      }
      response.setHeader(
        "content-type",
        request.url.endsWith(".css") ? "text/css" : "text/javascript",
      );
      response.end(await readFile(resolve(output, request.url.slice(1))));
    } catch (error) {
      response.writeHead(500).end(String(error));
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  let browser, page, lastObjectClick;
  const errors = [],
    consoleErrors = [],
    failedRequests = [];
  const settle = () => page.evaluate(() => new Promise(done =>
    requestAnimationFrame(() => requestAnimationFrame(done))));
  const waitEnabled = async (control, enabled) => {
    await page.waitForFunction(({ element, expected }) => element.disabled === !expected,
      { element: await control.elementHandle(), expected: enabled });
    assert.equal(await control.isEnabled(), enabled);
  };
  const viewOnlySnapshot = () => page.evaluate(() => {
    const h = window.notebookUi;
    return {
      session: h.controller.sessionId,
      documentSession: h.snapshot().documentSessionId,
      document: JSON.stringify(h.snapshot().doc),
      saveState: h.snapshot().saveState,
      canUndo: h.snapshot().canUndo,
      sameEditor: h.editor() === h.originalEditor,
      selection: h.editor().selection().text,
    };
  });
  const compactZoom = async () => {
    // Autosave metadata must settle before comparing view-only operations.
    await page.waitForFunction(() => window.notebookUi.snapshot().saveState === "saved");
    await page.setViewportSize({ width: 360, height: 240 });
    await settle();
    const before = await viewOnlySnapshot();
    const controls = page.getByRole("group", { name: "文档缩放", exact: true });
    for (const name of ["缩小纸张", "放大纸张", "适合整页", "适合页面宽度"]) {
      assert.equal(await controls.getByRole("button", { name, exact: true }).isVisible(), true);
    }
    const layout = await controls.evaluate(element => {
      const rect = element.getBoundingClientRect();
      const bar = element.parentElement.getBoundingClientRect();
      const stage = document.querySelector(".document-stage").getBoundingClientRect();
      const save = element.parentElement.querySelector(".notebook-save-controls")?.getBoundingClientRect();
      return { width: rect.width, height: rect.height, left: rect.left, right: rect.right,
        barRight: bar.right, barBottom: bar.bottom, stageTop: stage.top, saveLeft: save?.left, saveRight: save?.right };
    });
    assert.equal(layout.width, 118);
    assert.equal(layout.height, 28);
    assert.ok(layout.left >= 0 && layout.right <= 360);
    assert.ok(layout.barBottom <= layout.stageTop + 1);
    if (layout.saveLeft !== undefined) {
      assert.ok(layout.right <= layout.saveLeft && layout.saveRight <= layout.barRight);
    }
    await controls.getByRole("button", { name: "适合整页", exact: true }).click();
    await page.waitForFunction(() => window.notebookUi.controller.getViewState()?.fit === "page");
    const pageWidth = await page.locator(".engine-mount canvas").first().evaluate(element => element.getBoundingClientRect().width);
    await waitEnabled(controls.getByRole("button", { name: "缩小纸张", exact: true }), false);
    await controls.getByRole("button", { name: "放大纸张", exact: true }).click();
    await page.waitForFunction(width => document.querySelector(".engine-mount canvas").getBoundingClientRect().width > width,
      pageWidth);
    assert.equal(await page.evaluate(() => window.notebookUi.controller.getViewState().fit), false);
    const enlarged = await page.evaluate(() => window.notebookUi.controller.getViewState().zoom);
    await controls.getByRole("button", { name: "缩小纸张", exact: true }).click();
    await page.waitForFunction(previous => window.notebookUi.controller.getViewState().zoom < previous, enlarged);
    assert.ok(await page.evaluate(() => window.notebookUi.controller.getViewState().zoom) < enlarged);
    await controls.getByRole("button", { name: "适合页面宽度", exact: true }).click();
    await page.waitForFunction(width => window.notebookUi.controller.getViewState().fit === "width" &&
      document.querySelector(".engine-mount canvas").getBoundingClientRect().width > width, pageWidth);
    await controls.getByRole("button", { name: "适合整页", exact: true }).click();
    await page.waitForFunction(() => window.notebookUi.controller.getViewState().fit === "page");
    await settle();
    assert.deepEqual(await viewOnlySnapshot(), before);
  };
  try {
    browser = await chromium.launch({
      headless: true,
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH
        ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH }
        : {}),
    });
    const address = server.address();
    assert.ok(address && typeof address !== "string");
    page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
    page.on("pageerror", (error) => errors.push(error.stack || error.message));
    page.on("console", (message) => {
      if (message.type() === "error") consoleErrors.push(message.text());
    });
    page.on("requestfailed", (request) =>
      failedRequests.push({ url: request.url(), failure: request.failure() }),
    );
    await page.goto(`http://127.0.0.1:${address.port}/`);
    await page.waitForFunction(
      () =>
        window.notebookUi?.snapshot().doc &&
        document.querySelector(".engine-mount canvas"),
    );
    assert.equal(
      await page
        .locator(".document-body")
        .evaluate((element) => getComputedStyle(element).display),
      "grid",
    );
    assert.equal(
      await page.locator(".notebook-file-bar:visible").count(),
      1,
    );
    assert.equal(await page.locator(".notebook-file-menu").getByRole("button", { name: "设计审查", exact: true, includeHidden: true }).count(), 1);
    assert.equal(await page.getByRole("navigation", { name: "审查分类" }).count(), 0);
    const identity = await page.evaluate(() => {
      const h = window.notebookUi,
        e = h.editor();
      h.originalEditor = e;
      e.format("selectAll");
      return {
        session: h.controller.sessionId,
        documentSession: h.snapshot().documentSessionId,
        tree: JSON.stringify(h.snapshot().doc),
        selection: e.selection().text,
      };
    });
    assert.ok(identity.selection.includes("Notebook integration"));
    await page.keyboard.press("ArrowLeft");
    assert.equal(
      await page.evaluate(() => window.notebookUi.editor().selection().text),
      "",
    );
    await page.keyboard.press("Shift+ArrowRight");
    assert.equal(
      await page.evaluate(() => window.notebookUi.editor().selection().text),
      "N",
    );
    await page.keyboard.press("Control+End");
    assert.equal(
      await page.evaluate(() => window.notebookUi.editor().selection().text),
      "",
    );
    await page.evaluate(() => window.notebookUi.editor().format("selectAll"));
    assert.equal(
      await page.evaluate(() =>
        JSON.stringify(window.notebookUi.snapshot().doc),
      ),
      identity.tree,
    );
    await page.evaluate(() => window.notebookUi.setPresentation("read"));
    assert.equal(
      await page
        .locator(
          ".notebook-file-bar:visible,.document-ribbon:visible,.document-navigation:visible,.notes-pane:visible,.document-footer:visible",
        )
        .count(),
      0,
    );
    const read = await page.evaluate(() => {
      const h = window.notebookUi,
        e = h.editor();
      let rejected = false;
      try {
        e.insert([{ value: "forbidden" }]);
      } catch {
        rejected = true;
      }
      return {
        rejected,
        selection: e.selection().text,
        tree: JSON.stringify(h.snapshot().doc),
        same: e === h.originalEditor,
      };
    });
    assert.equal(read.rejected, true);
    assert.equal(read.tree, identity.tree);
    assert.equal(read.selection, identity.selection);
    assert.equal(read.same, true);
    await compactZoom();
    await page.evaluate(() => window.notebookUi.setPresentation("quick"));
    assert.equal(await page.locator(".notebook-quick-save:visible").count(), 1);
    assert.equal(
      await page
        .locator(
          ".notebook-file-bar:visible,.document-ribbon:visible,.document-navigation:visible,.notes-pane:visible",
        )
        .count(),
      0,
    );
    await compactZoom();
    await page.evaluate(() => window.notebookUi.setPresentation("full"));
    await page.setViewportSize({ width: 640, height: 400 });
    await page.getByRole("tab", { name: "视图", exact: true }).click();
    await page.getByRole("button", { name: "阅读视图", exact: true }).click();
    await settle();
    const preview = await viewOnlySnapshot();
    const ribbon = page.locator(".document-ribbon");
    const zoomRange = ribbon.getByRole("slider", { name: "文档缩放", exact: true });
    assert.equal(await zoomRange.isEnabled(), true);
    assert.equal(await zoomRange.getAttribute("title"), "文档缩放");
    for (const name of ["适合整页", "适合页面宽度"]) {
      assert.equal(await ribbon.getByRole("button", { name, exact: true }).isEnabled(), true);
      await ribbon.getByRole("button", { name, exact: true }).click();
    }
    const footer = page.locator(".document-footer");
    assert.equal(await footer.getByRole("button", { name: "放大", exact: true }).isEnabled(), true);
    await footer.getByRole("button", { name: "放大", exact: true }).click();
    assert.match(await footer.locator('button[title="自动适合整页"]').innerText(), /^\d+%$/);
    await zoomRange.focus();
    await page.keyboard.press("End");
    await waitEnabled(footer.getByRole("button", { name: "放大", exact: true }), false);
    await waitEnabled(ribbon.getByRole("button", { name: "放大纸张", exact: true }), false);
    await page.keyboard.press("Home");
    await waitEnabled(footer.getByRole("button", { name: "缩小", exact: true }), false);
    await waitEnabled(ribbon.getByRole("button", { name: "缩小纸张", exact: true }), false);
    assert.equal(await page.evaluate(() => {
      try { window.notebookUi.editor().insert([{ value: "forbidden after zoom" }]); return false; }
      catch { return true; }
    }), true);
    assert.deepEqual(await viewOnlySnapshot(), preview);
    await footer.locator('button[title="自动适合整页"]').click();
    await ribbon.getByRole("button", { name: "编辑视图", exact: true }).click();
    await page.evaluate(() => window.notebookUi.setPresentation("quick"));
    await page.setViewportSize({ width: 1440, height: 1000 });
    await page.evaluate(() => window.notebookUi.holdNextSave());
    await page.evaluate(() => window.notebookUi.editor().focus());
    await page.keyboard.press("ArrowRight");
    await page.keyboard.type(" quick addition");
    await page.waitForFunction(() =>
      JSON.stringify(window.notebookUi.snapshot().doc.content).includes(
        "quick addition",
      ),
    );
    const quick = await page.evaluate(() => window.notebookUi.snapshot().doc);
    assert.deepEqual(
      quick.content.main.find((item) => item.id === "opaque-fixture").extension,
      { kind: "vendor.opaque", version: 7, payload: { keep: ["exact", 42] } },
    );
    assert.equal(quick.leaves.length, 3);
    if (
      await page.evaluate(
        () => window.notebookUi.snapshot().saveState !== "saving",
      )
    )
      await page.getByRole("button", { name: "保存", exact: true }).click();
    await page.waitForFunction(
      () => window.notebookUi.snapshot().saveState === "saving",
    );
    await page.evaluate(() => window.notebookUi.setPresentation("full"));
    const beforeTransfer = await page.evaluate(() => {
      const h = window.notebookUi;
      h.editor().format("selectAll");
      return {
        selection: h.editor().selection().text,
        tree: JSON.stringify(h.snapshot().doc),
        canUndo: h.snapshot().canUndo,
      };
    });
    await page.evaluate(() => window.notebookUi.handoff("full_page"));
    const transferred = await page.evaluate(() => {
      const h = window.notebookUi;
      return {
        session: h.controller.sessionId,
        documentSession: h.snapshot().documentSessionId,
        selection: h.editor().selection().text,
        same: h.editor() === h.originalEditor,
        tree: JSON.stringify(h.snapshot().doc),
        canUndo: h.snapshot().canUndo,
      };
    });
    assert.equal(transferred.session, identity.session);
    assert.equal(transferred.documentSession, identity.documentSession);
    assert.equal(transferred.same, true);
    assert.equal(transferred.selection, beforeTransfer.selection);
    assert.equal(transferred.tree, beforeTransfer.tree);
    assert.equal(transferred.canUndo, beforeTransfer.canUndo);
    assert.equal(
      await page.evaluate(() => window.notebookUi.snapshot().saveState),
      "saving",
    );
    await page.evaluate(() => window.notebookUi.releaseSave());
    await page.waitForFunction(
      () => window.notebookUi.snapshot().saveState === "saved",
    );
    await page
      .locator(".document-ribbon")
      .getByRole("button", { name: "撤销", exact: true })
      .click();
    await page.waitForFunction(
      () =>
        !JSON.stringify(window.notebookUi.snapshot().doc.content).includes(
          "quick addition",
        ),
    );
    await page
      .locator(".document-ribbon")
      .getByRole("button", { name: "重做", exact: true })
      .click();
    await page.waitForFunction(() =>
      JSON.stringify(window.notebookUi.snapshot().doc.content).includes(
        "quick addition",
      ),
    );
    const pageCount = await page.evaluate(
      () => window.notebookUi.editor().getStatus().pages,
    );
    await page.getByRole("tab", { name: "插入", exact: true }).click();
    await page.getByRole("button", { name: /新增下一页/ }).click();
    await page.waitForFunction(
      (before) => window.notebookUi.editor().getStatus().pages >= before + 2,
      pageCount,
    );
    await page.evaluate(() => window.notebookUi.controller.flush());
    const beforeChrome = await page.evaluate(() =>
      JSON.stringify(window.notebookUi.snapshot().doc),
    );
    if (!await page.locator(".document-navigation").isVisible()) await page.getByRole("button", { name: "切换导航窗格", exact: true }).click();
    if (!await page.locator(".notes-pane").isVisible()) await page.getByRole("button", { name: "切换记录窗格", exact: true }).click();
    await page
      .getByRole("button", { name: "收起文档导航", exact: true })
      .first()
      .click();
    await page
      .getByRole("button", { name: "收起日志与注释", exact: true })
      .click();
    await page
      .getByRole("button", { name: "展开文档导航", exact: true })
      .click();
    await page
      .getByRole("button", { name: "展开日志与注释", exact: true })
      .click();
    assert.equal(
      await page.evaluate(() =>
        JSON.stringify(window.notebookUi.snapshot().doc),
      ),
      beforeChrome,
    );
    const nav = page.locator(".document-navigation");
    await nav.getByRole("tab", { name: /活页本/ }).click();
    await nav.getByRole("button", { name: /^Field canvas\b/ }).click();
    await page.waitForSelector('[data-canvas-node="canvas-semantic"] img');
    async function editField(nodeId, text, transfer = false) {
      const image = page.locator(`[data-canvas-node="${nodeId}"] img`);
      const visual = page.locator(
        `[data-canvas-node="${nodeId}"] .canvas-visual`,
      );
      await visual.scrollIntoViewIfNeeded();
      const box = await image.boundingBox();
      const buttonBox = await visual.boundingBox();
      assert.ok(box && buttonBox);
      const geometry = await page.evaluate((id) => {
        const h = window.notebookUi;
        const node = h
          .snapshot()
          .doc.leaves.find((leaf) => leaf.id === "leaf-canvas")
          .canvas.nodes.find((node) => node.id === id);
        return {
          field: h.fields(id)[0],
          width: Number(node.content.width),
          height: Number(node.content.height),
        };
      }, nodeId);
      const { field, width, height } = geometry;
      assert.ok(field);
      const scale = Math.min(box.width / width, box.height / height);
      const point = {
        x:
          box.x -
          buttonBox.x +
          (box.width - width * scale) / 2 +
          (field.x + Math.min(12, field.width / 2)) * scale,
        y:
          box.y -
          buttonBox.y +
          (box.height - height * scale) / 2 +
          (field.y + field.height / 2) * scale,
      };
      lastObjectClick = { nodeId, box, buttonBox, field, point };
      await visual.dblclick({ position: point });
      const afterBox = await image.boundingBox();
      lastObjectClick.afterBox = afterBox;
      assert.ok(
        afterBox &&
          Math.abs(afterBox.x - box.x) < 1 &&
          Math.abs(afterBox.y - box.y) < 1,
        "selecting a canvas object must not move its double-click target",
      );
      await page.getByLabel("对象输入框内容").fill(text);
      if (transfer) {
        await page.evaluate(() => window.notebookUi.handoff("window"));
        assert.equal(
          await page.getByLabel("对象输入框内容").inputValue(),
          text,
        );
      }
      await page.getByRole("button", { name: "保存文字", exact: true }).click();
      await page.waitForFunction(
        ({ id, value }) => window.notebookUi.fields(id)[0]?.text === value,
        { id: nodeId, value: text },
      );
    }
    await editField(
      "canvas-semantic",
      "Unsaved semantic draft survived handoff",
      true,
    );
    assert.equal(
      await page.evaluate(() => window.notebookUi.semantic().children[0].value),
      "retained child",
    );
    assert.equal(
      await page.evaluate(
        () =>
          window.notebookUi
            .snapshot()
            .doc.leaves.find((leaf) => leaf.id === "leaf-canvas")
            .canvas.nodes.find((node) => node.id === "canvas-semantic").content
            .id,
      ),
      await page.evaluate(() => window.notebookUi.semanticId),
    );
    await editField("canvas-ink", "Edited typed ink source");
    assert.deepEqual(
      await page.evaluate(() => window.notebookUi.ink().strokes),
      await page.evaluate(() => window.notebookUi.originalInkStrokes),
    );
    await page.evaluate(() => window.notebookUi.setPresentation("quick"));
    const canvasText = page.getByLabel("画布文字");
    await canvasText.click();
    await canvasText.fill("Canvas quick input preserved");
    await canvasText.evaluate((input) => input.setSelectionRange(2, 8));
    await page.evaluate(() => window.notebookUi.handoff("full_page"));
    assert.equal(await canvasText.inputValue(), "Canvas quick input preserved");
    assert.deepEqual(
      await canvasText.evaluate((input) => [
        input.selectionStart,
        input.selectionEnd,
      ]),
      [2, 8],
    );
    assert.equal(
      await page
        .locator(
          ".canvas-toolbar:visible,.canvas-object-tools:visible,.document-ribbon:visible",
        )
        .count(),
      0,
    );
    await page.evaluate(() => window.notebookUi.setPresentation("full"));
    await page.screenshot({
      path: resolve(output, "canvas.png"),
      fullPage: true,
    });
    await nav.getByRole("button", { name: /^Independent notes\b/ }).click();
    assert.equal(await nav.getByRole("tab", { name: /目录/ }).count(), 0);
    const independent = await page.evaluate(() =>
      JSON.stringify(
        window.notebookUi
          .snapshot()
          .doc.leaves.find((leaf) => leaf.id === "leaf-paged").content,
      ),
    );
    await page
      .getByRole("button", { name: "移除此引用 reference-main", exact: true })
      .click();
    await page
      .locator(".leaf-unlink-confirm")
      .getByRole("button", { name: "解除", exact: true })
      .click();
    await page
      .getByRole("button", { name: "移除此引用 reference-canvas", exact: true })
      .click();
    await page
      .locator(".leaf-unlink-confirm")
      .getByRole("button", { name: "解除", exact: true })
      .click();
    const unlinked = await page.evaluate(() =>
      window.notebookUi
        .snapshot()
        .doc.leaves.find((leaf) => leaf.id === "leaf-paged"),
    );
    assert.equal(unlinked.references.length, 0);
    assert.equal(JSON.stringify(unlinked.content), independent);
    assert.ok(
      await nav
        .getByRole("button", { name: /^Unreferenced notes\b/ })
        .isVisible(),
    );
    const beforeDelete = await page.evaluate(() =>
      JSON.stringify(
        window.notebookUi
          .snapshot()
          .doc.leaves.find((leaf) => leaf.id === "leaf-canvas").canvas,
      ),
    );
    await nav
      .getByRole("button", {
        name: "删除活页本「Independent notes」",
        exact: true,
      })
      .click();
    await page
      .getByRole("dialog")
      .getByRole("button", { name: "删除此活页本", exact: true })
      .click();
    assert.equal(
      await page.evaluate(() =>
        window.notebookUi
          .snapshot()
          .doc.leaves.some((leaf) => leaf.id === "leaf-paged"),
      ),
      false,
    );
    assert.equal(
      await page.evaluate(() =>
        JSON.stringify(
          window.notebookUi
            .snapshot()
            .doc.leaves.find((leaf) => leaf.id === "leaf-canvas").canvas,
        ),
      ),
      beforeDelete,
    );
    await nav.getByRole("button", { name: "主文档", exact: true }).click();
    await page.evaluate(() => window.notebookUi.controller.flush());
    await page.locator(".engine-mount canvas").first().scrollIntoViewIfNeeded();
    const rendered = await page.waitForFunction(() => {
      const canvas = document.querySelector(".engine-mount canvas");
      if (!canvas) return false;
      const data = canvas
        .getContext("2d")
        .getImageData(0, 0, canvas.width, canvas.height).data;
      let ink = 0;
      for (let i = 0; i < data.length; i += 4)
        if (
          data[i + 3] > 0 &&
          (data[i] < 220 || data[i + 1] < 220 || data[i + 2] < 220)
        )
          ink++;
      return ink > 100 ? ink : false;
    });
    assert.ok(
      (await rendered.jsonValue()) > 100,
      "the actual shared engine must render document pixels",
    );
    await rendered.dispose();
    await page.screenshot({
      path: resolve(output, "desktop.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForFunction(
      () =>
        !document.querySelector(".document-navigation") ||
        getComputedStyle(document.querySelector(".document-navigation"))
          .display === "none",
    );
    await page.screenshot({
      path: resolve(output, "mobile.png"),
      fullPage: true,
    });
    assert.ok(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth + 1,
      ),
    );
    assert.deepEqual(errors, []);
    assert.deepEqual(consoleErrors, []);
  } catch (error) {
    const fixture = await page
      ?.evaluate(() => {
        const h = window.notebookUi;
        if (!h) return null;
        let editor;
        try {
          const instance = h.editor();
          editor = {
            presentation: instance.getPresentation(),
            content: instance.read(),
            selection: instance.selection().text,
          };
        } catch {}
        return {
          snapshot: h.snapshot(),
          viewState: h.viewState(),
          editor,
          activeElement: document.activeElement?.outerHTML.slice(0, 500),
          editorMount: document
            .querySelector(".engine-mount > div")
            ?.outerHTML.slice(0, 400),
        };
      })
      .catch(() => null);
    const diagnostics = {
      errors,
      consoleErrors,
      failedRequests,
      lastObjectClick,
      body: await page
        ?.locator("body")
        .innerText()
        .catch(() => ""),
      fixture,
    };
    await writeFile(
      resolve(output, "failure.json"),
      JSON.stringify(diagnostics, null, 2),
    );
    await page
      ?.screenshot({ path: resolve(output, "failure.png"), fullPage: true })
      .catch(() => undefined);
    context.diagnostic(
      JSON.stringify({
        ...diagnostics,
        fixture: fixture && {
          saveState: fixture.snapshot.saveState,
          viewState: {
            surface: fixture.viewState?.surface,
            flowId: fixture.viewState?.flowId,
            dialog: fixture.viewState?.dialog,
            selectedObjectId: fixture.viewState?.selectedObject?.id,
            fieldObjectId: fixture.viewState?.fieldSession?.objectId,
          },
          presentation: fixture.editor?.presentation,
          selection: fixture.editor?.selection,
          activeElement: fixture.activeElement,
          editorMount: fixture.editorMount,
        },
      }),
    );
    throw error;
  } finally {
    await browser?.close();
    await new Promise((resolve) => server.close(resolve));
  }
});
