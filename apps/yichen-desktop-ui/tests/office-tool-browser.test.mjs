import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, relative, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  Document,
  ImageRun,
  Packer,
  Paragraph,
  Table,
  TableCell,
  TableRow,
  TextRun,
} from "docx";
import { build } from "esbuild";
import { createBuildOptions } from "../../../tools/frontend/config.mjs";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(
  root,
  ".validation/office-production-tools-20261027-a01/browser",
);
const heavy =
  /(?:@univerjs\/|konva\/|pptxgenjs\/|pptxtojson\/|yichen-office-vendor-css)/u;

function staticInputs(metafile, source) {
  const entry = Object.entries(metafile.outputs).find(([, item]) =>
    item.entryPoint?.replaceAll("\\", "/").endsWith(source),
  );
  assert.ok(entry, source);
  const seen = new Set(),
    inputs = new Set();
  function visit(path) {
    if (seen.has(path)) return;
    seen.add(path);
    const item = metafile.outputs[path];
    assert.ok(item, path);
    for (const key of Object.keys(item.inputs))
      inputs.add(key.replaceAll("\\", "/"));
    for (const imported of item.imports)
      if (!imported.external && imported.kind !== "dynamic-import")
        visit(imported.path);
  }
  visit(entry[0]);
  return { inputs: [...inputs], css: entry[1].cssBundle };
}

test("DOCX codecs stay out of the initial converter and reopen from local chunks after a failed load", {
  timeout: 60_000,
}, async () => {
  const destination = resolve(process.env.YICHEN_ARTIFACT_OUTPUT ?? output, "docx-splitting");
  const options = await createBuildOptions(destination, {
    production: true, entryPointNames: ["office-exchange-worker"], splitting: false, metafile: true,
  });
  const worker = await build({ ...options, write: false, logLevel: "silent" });
  const codecs = await build({ ...options, write: false, splitting: true, logLevel: "silent", entryPoints: {
    document: resolve(root, "apps/yichen-desktop-ui/src/tools/document-io/index.ts"),
    exchange: resolve(root, "apps/yichen-desktop-ui/src/tools/office/exchange/docx.ts"),
  } });
  const heavyCodec = /node_modules\/(?:docx|mammoth|dingbat-to-unicode)\//u;
  for (const entry of ["document-io/index.ts", "exchange/docx.ts"]) {
    assert.deepEqual(staticInputs(codecs.metafile, entry).inputs.filter((path) => heavyCodec.test(path)), []);
  }
  const assets = new Map([...codecs.outputFiles, ...worker.outputFiles].map((file) =>
    ["/" + relative(destination, file.path).replaceAll("\\", "/"), file.contents]));
  const writer = [...assets.keys()].find((path) => /\/rich-document-docx-.*\.js$/u.test(path));
  assert.ok(writer, "the rich writer must be delivered as a local chunk");
  const config = JSON.parse(await readFile(resolve(root, "apps/yichen-desktop/src-tauri/tauri.conf.json"), "utf8"));
  const server = createServer((request, response) => {
    const direct = request.url === "/local-direct";
    response.setHeader("content-security-policy", config.app.security.csp +
      (direct ? "; worker-src 'self' blob: data:" : ""));
    if (request.url === "/" || direct) {
      response.setHeader("content-type", "text/html;charset=utf-8");
      return response.end('<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">');
    }
    const file = assets.get(request.url);
    if (!file) return response.writeHead(404).end();
    response.setHeader("content-type", "text/javascript");
    response.end(file);
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const outside = [];
  let browser;
  try {
    const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
    const { chromium } = await import(automation ? pathToFileURL(resolve(automation, "index.mjs")).href : "playwright");
    const executablePath = process.env.YICHEN_BROWSER_EXECUTABLE_PATH;
    browser = await chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) });
    const createPage = async (missingWriter, path = "/") => {
      const page = await browser.newPage();
      await page.route("**/*", (route) => {
        const url = new URL(route.request().url());
        if (["blob:", "data:"].includes(url.protocol)) return route.continue();
        if (url.origin !== origin) { outside.push(url.origin); return route.abort(); }
        return missingWriter && url.pathname === writer ? route.abort() : route.continue();
      });
      await page.goto(origin + path);
      return page;
    };
    const failed = await createPage(true);
    assert.deepEqual(await failed.evaluate(async () => {
      const { exportDocument, exportRichDocument, importDocumentBytes } = await import("/assets/document.js");
      const doc = await importDocumentBytes({ name: "draft.txt", bytes: new TextEncoder().encode("Still editable") });
      try { await exportDocument(doc, "docx"); }
      catch (error) { return { code: error.code, recoverable: error.recoverable, text: new TextDecoder().decode(exportRichDocument(doc, "plain_text").bytes) }; }
      return null;
    }), { code: "environment_unavailable", recoverable: true, text: "Still editable" });
    await failed.close();
    const recovered = await createPage(false);
    assert.deepEqual(await recovered.evaluate(async () => {
      const { exportDocument, exportNativeDocument, importDocumentBytes, inspectNativeExport } = await import("/assets/document.js");
      const { importDocx } = await import("/assets/exchange.js");
      const doc = await importDocumentBytes({ name: "draft.html", bytes: new TextEncoder().encode("<h1>DOCX test</h1><p><strong>Portable body</strong></p>") });
      const rich = await exportDocument(doc, "docx");
      const warm = await exportDocument(doc, "docx");
      const draft = { id: "native", title: "DOCX test", revision: 1, updatedAt: "2026-12-19T00:00:00.000Z",
        content: { header: [], main: [{ value: "Detached native" }], footer: [] }, leaves: [],
        page: { paper: "A4", landscape: false, margins: [17, 17, 17, 17] } };
      const plan = inspectNativeExport(draft, "docx");
      const native = exportNativeDocument(draft, "docx");
      draft.content.main[0].value = "Later edit";
      const read = async ({ bytes }) => {
        const { document } = await importDocx("generated.docx", bytes);
        const body = new DOMParser().parseFromString(document.html, "text/html").body;
        return Array.from(body.children, (line) => line.textContent);
      };
      return { planIsSynchronous: plan.available === true, first: await read(rich), second: await read(warm), native: await read(await native) };
    }), { planIsSynchronous: true, first: ["DOCX test", "Portable body"], second: ["DOCX test", "Portable body"],
      native: ["Detached native"] });
    await recovered.close();
    // The direct package probe uses an inline ZIP worker unlike the isolated Office path.
    const direct = await createPage(false, "/local-direct");
    assert.equal(await direct.evaluate(async () => {
      const { exportDocument, importDocumentBytes } = await import("/assets/document.js");
      const doc = await importDocumentBytes({ name: "direct.txt", bytes: new TextEncoder().encode("Local reader") });
      const { bytes } = await exportDocument(doc, "docx");
      return (await importDocumentBytes({ name: "direct.docx", bytes })).text;
    }), "Local reader");
    assert.deepEqual(outside, []);
  } finally {
    await browser?.close();
    await new Promise((done) => server.close(done));
  }
});

test("production Office remains lazy, honors legacy component limits, and renders under the actual app CSP", {
  timeout: 120_000,
}, async () => {
  await mkdir(output, { recursive: true });
  const options = await createBuildOptions(output, {
    production: true,
    entryPointNames: ["office-exchange-worker"],
    metafile: true,
  });
  options.logLevel = "silent";
  options.entryPoints = {
    ...options.entryPoints,
    harness: resolve(
      root,
      "apps/yichen-desktop-ui/tests/browser/office-tools-harness.ts",
    ),
    plain: resolve(
      root,
      "apps/yichen-desktop-ui/src/tools/standard-tools/text-editor-plain.ts",
    ),
    report: resolve(
      root,
      "apps/yichen-desktop-ui/src/tools/standard-tools/spreadsheet-io.ts",
    ),
    full: resolve(
      root,
      "apps/yichen-desktop-ui/src/tools/standard-tools/text-editor.ts",
    ),
    component: resolve(
      root,
      "apps/yichen-desktop-ui/src/components/component-standard-tools/text-editor.ts",
    ),
    authority: resolve(
      root,
      "apps/yichen-desktop-ui/src/components/component-standard-tool-authority.ts",
    ),
  };
  const built = await build(options);
  const boundaries = {};
  for (const source of [
    "standard-tools/text-editor-plain.ts",
    "standard-tools/spreadsheet-io.ts",
    "standard-tools/text-editor.ts",
  ]) {
    const graph = staticInputs(built.metafile, source);
    assert.deepEqual(
      graph.inputs.filter((path) => heavy.test(path)),
      [],
      `Initial ${source} JS must not include Office kernels`,
    );
    if (graph.css)
      assert.doesNotMatch(
        await readFile(resolve(root, graph.css), "utf8"),
        /\.univer-|\.office-workbook|\.deck-editor/u,
      );
    boundaries[source] = graph;
  }
  await writeFile(
    resolve(output, "bundle-boundaries.json"),
    JSON.stringify(boundaries, null, 2),
  );
  const config = JSON.parse(
    await readFile(
      resolve(root, "apps/yichen-desktop/src-tauri/tauri.conf.json"),
      "utf8",
    ),
  );
  const csp = config.app.security.csp;
  const html =
    '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>body{margin:0;font:14px system-ui;background:#edf3f1}body>main{display:grid;gap:12px;padding:12px;min-width:0}body>main>section{height:420px;min-width:0;overflow:hidden;background:white}#deck{height:680px}</style></head><body><main><section id="book-one"></section><section id="book-two"></section><section id="deck"></section></main><script type="module" src="/assets/harness.js"></script></body></html>';
  const server = createServer(async (request, response) => {
    response.setHeader("content-security-policy", csp);
    const pathname = new URL(request.url || "/", "http://localhost").pathname;
    if (pathname === "/") {
      response.setHeader("content-type", "text/html; charset=utf-8");
      response.end(html);
      return;
    }
    if (pathname === "/blank") {
      response.setHeader("content-type", "text/html");
      response.end("<!doctype html><title>Production boundary test</title>");
      return;
    }
    try {
      const file = resolve(output, `.${pathname}`),
        inside = relative(output, file);
      if (!inside || inside.startsWith("..")) {
        response.writeHead(404).end();
        return;
      }
      response.setHeader(
        "content-type",
        {
          ".js": "text/javascript",
          ".css": "text/css",
          ".json": "application/json",
        }[extname(file)] || "application/octet-stream",
      );
      response.end(await readFile(file));
    } catch (error) {
      response
        .writeHead(error.code === "ENOENT" ? 404 : 500)
        .end(String(error));
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const address = server.address(),
    origin = `http://127.0.0.1:${address.port}`;
  let browser;
  let phase = "browser-launch";
  const consoleMessages = [];
  try {
    const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
    const { chromium } = await import(
      automation
        ? pathToFileURL(resolve(automation, "index.mjs")).href
        : "playwright"
    );
    browser = await chromium.launch({
      headless: true,
      channel: "chrome",
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH
        ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH }
        : {}),
    });
    const page = await browser.newPage({
      viewport: { width: 1280, height: 900 },
    });
    const errors = [],
      remote = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error") consoleMessages.push(message.text());
    });
    await page.context().route("**/*", (route) => {
      const url = route.request().url();
      if (
        !url.startsWith(origin) &&
        !url.startsWith("data:") &&
        !url.startsWith("blob:")
      ) {
        remote.push(url);
        return route.abort();
      }
      return route.continue();
    });
    await page.goto(`${origin}/blank`);
    phase = "legacy-lightweight";
    const initial = await page.evaluate(async () => {
      const plain = await import("/assets/plain.js"),
        report = await import("/assets/report.js");
      const memo = plain
        .requireStandardPlainTextEditorTool()
        .createBuffer({ editorId: "memo-production", maxContentBytes: 262144 });
      memo.replaceText("local memo");
      const exported = await report
        .requireStandardSpreadsheetIoTool()
        .exportXlsx({
          sheetName: "Report",
          columns: [{ key: "v", label: "V" }],
          rows: [{ cells: ["value"] }],
        });
      const authority = await import("/assets/authority.js"),
        component = await import("/assets/component.js");
      const runtime = { componentId: "office.compatibility" };
      authority.bindComponentStandardToolRequirements(
        runtime,
        runtime.componentId,
        [{ packageId: "yichen.text_editor", featureSlices: ["text.plain"] }],
      );
      const tool = component.requireStandardTextEditorTool(runtime),
        buffer = tool.createBuffer({
          editorId: "bounded-component",
          maxContentBytes: 65536,
        });
      return {
        text: memo.getSnapshot().content.text,
        bytes: exported.bytes.byteLength,
        resultKeys: Object.keys(exported),
        componentKeys: Object.keys(tool),
        bufferKeys: Object.keys(buffer).sort(),
        styles: [
          ...document.querySelectorAll("style[data-yichen-component-style]"),
        ].map((item) => item.dataset.yichenComponentStyle),
      };
    });
    assert.equal(initial.text, "local memo");
    assert.ok(initial.bytes > 1000);
    assert.deepEqual(initial.resultKeys, ["bytes"]);
    assert.deepEqual(initial.bufferKeys, ["getSnapshot", "replaceText"]);
    assert.equal(
      initial.componentKeys.some((key) => /office/i.test(key)),
      false,
    );
    assert.equal(
      initial.styles.some((name) => /office\./u.test(name)),
      false,
    );
    await page.goto(origin);
    await page.waitForFunction(() => window.officeProduction);
    await page.evaluate(() => window.officeProduction.create());
    phase = "office-editing-and-worker";
    const semantics = await page.evaluate(() =>
      window.officeProduction.exercise(),
    );
    assert.equal(semantics.renamedTitle, "Renamed Book");
    assert.equal(semantics.renamedEngineName, "Renamed Book");
    assert.equal(semantics.undoneTitle, "Book One");
    assert.equal(semantics.reopened.status, "opened");
    assert.equal(semantics.denied, true);
    assert.equal(semantics.otherTitle, "Book Two");
    assert.equal(semantics.otherCanUndo, false);
    assert.equal(semantics.deckUndone, "Deck One");
    assert.equal(semantics.deckTitle, "Renamed Deck");
    assert.equal(semantics.imported.kind, "workbook");
    assert.ok(semantics.outputBytes > 1000);
    const png = Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
      "base64",
    );
    const fixture = new Document({
      sections: [
        {
          children: [
            new Paragraph({
              children: [new TextRun({ text: "Real paragraph", bold: true })],
            }),
            new Table({
              rows: [
                new TableRow({
                  children: [
                    new TableCell({
                      children: [new Paragraph("Real table cell")],
                    }),
                  ],
                }),
              ],
            }),
            new Paragraph({
              children: [
                new ImageRun({
                  type: "png",
                  data: png,
                  transformation: { width: 48, height: 48 },
                }),
              ],
            }),
          ],
        },
      ],
    });
    phase = "docx-paged-bridge";
    const paged = await page.evaluate(
      (bytes) => window.officeProduction.exercisePaged(bytes),
      [...(await Packer.toBuffer(fixture))],
    );
    assert.equal(paged.document.title, "Paged copy");
    assert.deepEqual(paged.reopened.content, paged.document.content);
    const serializedPaged = JSON.stringify(paged.document.content);
    assert.match(serializedPaged, /Real paragraph/u);
    assert.match(serializedPaged, /Real table cell/u);
    assert.match(serializedPaged, /"type":"table"/u);
    assert.match(serializedPaged, /"type":"image"/u);
    assert.equal(paged.sourceUntouched, true);
    assert.ok(
      paged.losses.some((loss) => loss.code === "paged.structure.basic"),
    );
    assert.ok(paged.rejected.every((value) => value !== "accepted"));
    await writeFile(
      resolve(output, "semantic-evidence.json"),
      JSON.stringify({ semantics, paged }, null, 2),
    );
    phase = "layout-pixels";
    const pixels = await page.evaluate(() => {
      const sample = (selector) =>
        [...document.querySelectorAll(selector)]
          .filter(
            (canvas) =>
              canvas.width &&
              canvas.height &&
              canvas.clientWidth &&
              getComputedStyle(canvas).display !== "none",
          )
          .map((canvas) => {
            const context = canvas.getContext("2d");
            if (!context) return 0;
            const data = context.getImageData(
              0,
              0,
              canvas.width,
              canvas.height,
            ).data;
            let count = 0;
            for (let index = 0; index < data.length; index += 4)
              if (
                data[index + 3] &&
                (data[index] < 220 ||
                  data[index + 1] < 220 ||
                  data[index + 2] < 220)
              )
                count++;
            return count;
          });
      return {
        workbook: sample("#book-one canvas"),
        deck: sample("#deck canvas"),
      };
    });
    assert.ok(pixels.workbook.some((value) => value > 100));
    assert.ok(pixels.deck.some((value) => value > 100));
    await page.screenshot({
      path: resolve(output, "desktop.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({
      path: resolve(output, "narrow.png"),
      fullPage: true,
    });
    phase = "style-disposal";
    const styleCount = () =>
      page
        .locator(
          'style[data-yichen-component-style="yichen.text_editor.office.workbook.v1"]',
        )
        .count();
    assert.equal(await styleCount(), 1);
    await page.evaluate(() => window.officeProduction.disposeFirst());
    assert.equal(await styleCount(), 1);
    await page.evaluate(() => window.officeProduction.disposeSecond());
    assert.equal(await styleCount(), 0);
    await page.evaluate(() => window.officeProduction.disposeAll());
    phase = "complete";
    assert.deepEqual(errors, []);
    assert.deepEqual(remote, []);
    await writeFile(
      resolve(output, "evidence.json"),
      JSON.stringify(
        {
          browserVersion: browser.version(),
          launch: { headless: true, channel: "chrome" },
          csp,
          initial,
          semantics,
          paged,
          pixels,
          errors,
          remote,
        },
        null,
        2,
      ),
    );
  } finally {
    await writeFile(
      resolve(output, "runtime-diagnostics.json"),
      JSON.stringify({ phase, consoleMessages }, null, 2),
    );
    await browser?.close();
    await new Promise((done) => {
      server.close(done);
      server.closeAllConnections();
    });
  }
});
