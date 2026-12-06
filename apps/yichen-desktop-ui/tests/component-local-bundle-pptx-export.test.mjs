import assert from "node:assert/strict";
import test, { after } from "node:test";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { build, stop } from "esbuild";
import JSZip from "jszip";
import { assertComponentRealmInputs, componentRealmToolAliases } from "../../../tools/frontend/build-component-author-assets.mjs";

after(() => stop());
const require = createRequire(import.meta.url);
const source = fileURLToPath(new URL("../src/", import.meta.url));
const compile = contents => ({ stdin: { contents, resolveDir: source, loader: "ts" }, bundle: true, write: false,
  platform: "node", format: "cjs", target: "es2022", metafile: true, loader: { ".css": "empty" } });
const load = result => {
  const module = { exports: {} };
  new Function("require", "module", "exports", result.outputFiles[0].text)(require, module, module.exports);
  return module.exports;
};
const mainBuild = await build({ ...compile([
  "export { createLocalComponentBundleStandardHost } from './components/component-local-bundle-standard-host.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { exportPptxCore } from './tools/office/exchange/pptx.ts';",
  "export { OfficeExchangeError } from './tools/office/exchange/common.ts';",
  "export { createDeckDocument } from './tools/office/slides/controller.ts';",
  "export { setNativeExport } from './platform/ipc-client.ts';",
].join("\n")), plugins: [{ name: "only-original-pptx-worker-and-pdf-native", setup(builder) {
  builder.onResolve({ filter: /component-standard-tools\/(system-file-picker|annotation-store|video|music)\.js$/ }, args =>
    ({ path: args.path, namespace: "unused-standard" }));
  builder.onLoad({ filter: /.*/, namespace: "unused-standard" }, () => ({ contents: [
    "const unavailable = () => { throw new Error('unexpected unrelated standard tool'); };",
    "export { unavailable as requireStandardFilePickerTool, unavailable as requireStandardAnnotationStoreTool,",
    "unavailable as requireStandardVideoTool, unavailable as requireStandardMusicTool };",
  ].join("\n"), loader: "js" }));
  builder.onResolve({ filter: /platform\/ipc-client\.(?:js|ts)$/ }, () => ({ path: "pdf-native", namespace: "pdf-native" }));
  builder.onLoad({ filter: /.*/, namespace: "pdf-native" }, () => ({ contents:
    "let native; export const setNativeExport = next => { native = next; }; export const invokeDesktopCommand = (...args) => native(...args);", loader: "js" }));
} }] });
const rawBuild = await build({ ...compile([
  "export * as pptx from './tools/office/exchange/pptx-export-client.ts';",
  "export * as pdf from './tools/document-io/pdf-page-export.ts';",
  "export { requireStandardTextEditorTool } from './components/component-standard-tools/text-editor.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { OfficeExchangeError } from './tools/office/exchange/common.ts';",
  "export { createComponentAuthorRpc } from './components/component-author-rpc.ts';",
].join("\n")), platform: "browser", define: { "process.env.NODE_ENV": '"production"' }, plugins: [componentRealmToolAliases()] });
const main = load(mainBuild);
const scope = { componentId: "user.pptx", instanceId: "instance.pptx" };
const requirements = (slices, pdf = false) => [
  ...(slices.length ? [{ packageId: "yichen.text_editor", featureSlices: [...slices].sort() }] : []),
  ...(pdf ? [{ packageId: "yichen.document_io", featureSlices: ["document.export"] }] : []),
];
const runtime = (context, slices = ["text.document.deck", "text.document.exchange"], pdf = false) => {
  const value = Object.freeze({ ...scope });
  context.bindComponentStandardToolRequirements(value, value.componentId, requirements(slices, pdf)); return value;
};
const hostFor = (slices, pdf = false) => main.createLocalComponentBundleStandardHost({ runtime: runtime(main, slices, pdf), isCurrent: () => true });
const link = (raw, host) => {
  const messages = [], replies = [];
  const rpc = raw.createComponentAuthorRpc(message => {
    const request = JSON.parse(message); messages.push(request);
    void host.dispatch(request.method, request.args).then(value => {
      const reply = JSON.parse(JSON.stringify({ request_id: request.request_id, ok: true, value }));
      replies.push(reply); rpc.receive(reply);
    }, error => rpc.receive({ request_id: request.request_id, ok: false, error: error.code ?? "fixture.failure" }));
  }, { maximumBytes: 262144, maximumPending: 8, timeout: () => undefined, timeoutCode: () => "remote.request_timeout",
    busyCode: "remote.control_busy", retiredCode: "component.port_retired", unavailableCode: "component.port_unavailable",
    oversizedCode: "component.port_message_too_large" });
  raw.pptx.bindLocalComponentPptxExport(rpc); raw.pdf.bindLocalComponentPdfExport(scope, rpc);
  return { rpc, messages, replies };
};
async function withWorker(convert, operation) {
  const before = { Worker: Object.getOwnPropertyDescriptor(globalThis, "Worker"), document: Object.getOwnPropertyDescriptor(globalThis, "document") };
  const workers = [], requests = [];
  class WorkerFixture {
    constructor(url, options) {
      this.url = String(url); this.options = options; this.terminations = 0; workers.push(this);
    }
    postMessage(request) {
      requests.push(structuredClone(request));
      void Promise.resolve().then(() => convert(request)).then(
        result => this.onmessage({ data: { id: request.id, ok: true, result } }),
        cause => this.onmessage({ data: { id: request.id, ok: false,
          code: cause instanceof main.OfficeExchangeError ? cause.code : "invalid_file",
          message: cause.message, losses: cause instanceof main.OfficeExchangeError ? cause.losses : [] } }));
    }
    terminate() { this.terminations += 1; }
  }
  Object.defineProperty(globalThis, "Worker", { configurable: true, value: WorkerFixture });
  Object.defineProperty(globalThis, "document", { configurable: true, value: { baseURI: "https://main-window.example/app/" } });
  try { return await operation({ workers, requests }); }
  finally {
    for (const name of ["Worker", "document"]) {
      if (before[name]) Object.defineProperty(globalThis, name, before[name]); else Reflect.deleteProperty(globalThis, name);
    }
  }
}
const originalCore = request => {
  assert.equal(request.action, "export-pptx");
  assert.deepEqual(Object.keys(request).sort(), ["action", "document", "id", ...(request.consent ? ["consent"] : [])].sort());
  return main.exportPptxCore(request.document, request.consent ? { consent: request.consent } : {});
};
const textElement = { id: "text.portable", type: "text", x: 20, y: 20, width: 400, height: 80, rotation: 0, opacity: 1,
  text: "PPTX portable", fontFamily: "Calibri", fontSize: 24, color: "#112233", bold: false, italic: false,
  underline: false, align: "left", verticalAlign: "top" };
const deckWithLoss = () => {
  const deck = main.createDeckDocument("deck.portable", "Portable deck");
  return { ...deck, model: { ...deck.model, pages: [{ ...deck.model.pages[0], elements: [textElement] }] } };
};
const start = async (host, body) => ({ bytes: body,
  stage: await host.dispatch("pptxExportBegin", { call_id: crypto.randomUUID(), size_bytes: body.length,
    sha256: Buffer.from(await crypto.subtle.digest("SHA-256", body)).toString("hex") }) });
const append = async (host, staged) => {
  for (let offset = 0; offset < staged.bytes.length; offset += 32768)
    await host.dispatch("pptxExportChunk", { stage_ref: staged.stage.stage_ref, offset, bytes: Array.from(staged.bytes.subarray(offset, offset + 32768)) });
};

test("the exact PPTX leaf alias is native-free and unavailable without the fixed local binding", async () => {
  assertComponentRealmInputs(rawBuild.metafile);
  const inputs = Object.keys(rawBuild.metafile.inputs).map(value => value.replaceAll("\\", "/"));
  assert.ok(inputs.some(value => value.endsWith("/component-local-bundle-pptx-export.ts")));
  assert.equal(inputs.some(value => value.endsWith("/exchange/worker-client.ts")), false);
  assert.equal(inputs.some(value => value.endsWith("/exchange/pptx-export-client.ts")), false);
  assert.ok(inputs.some(value => value.endsWith("/standard-tools/text-editor-plain.ts")));
  assert.ok(inputs.some(value => value.endsWith("/standard-tools/text-editor-renderer.ts")));
  assert.ok(inputs.some(value => value.endsWith("/text-editor/formula.tsx")));
  assert.equal(inputs.some(value => value.endsWith("/standard-tools/text-editor.ts")), false);
  assert.equal(inputs.some(value => value.includes("/tools/document-editor/")), false);
  assert.equal(inputs.some(value => value.endsWith("/office/capabilities.ts")), false);
  assert.equal(inputs.filter(value => /(?:^|\/)node_modules\/react\/cjs\/react\.(?:production|development)\.js$/u.test(value)).length, 1);
  const raw = load(rawBuild);
  await assert.rejects(raw.pptx.exportPptx(main.createDeckDocument()), error => error.code === "environment_unavailable");
});

test("authorized bulk export keeps the original host worker, consent, PPTX result and shared PDF path", async () => {
  const raw = load(rawBuild); const host = hostFor(undefined, true); const linked = link(raw, host);
  const tool = raw.requireStandardTextEditorTool(runtime(raw));
  const deckTools = await tool.loadOfficeDeck(); const exchange = await tool.loadOfficeExchange();
  const base = deckTools.createDeckDocument("deck.bulk", "Bulk export");
  let seed = 23;
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
  const note = () => Array.from({ length: 10000 }, () => { seed = (1664525 * seed + 1013904223) >>> 0; return alphabet[seed % alphabet.length]; }).join("");
  const deck = { ...base, model: { ...base.model, pages: Array.from({ length: 50 }, (_, index) => ({
    ...base.model.pages[0], id: `page.${index}`, name: `Slide ${index + 1}`, notes: note(), elements: index === 0 ? [textElement] : [],
  })) } };
  deckTools.validateDeckDocument(deck);
  assert.ok(new TextEncoder().encode(JSON.stringify(deck)).length > 262144);
  let progress = 0;
  await withWorker(originalCore, async ({ workers, requests }) => {
    const exported = await exchange.exportPptx(deck, { consent: { acceptedLossCodes: ["pptx.font.local_fallback"] },
      onProgress: () => { progress += 1; } });
    assert.equal(requests.length, 1); assert.equal(requests[0].action, "export-pptx");
    assert.deepEqual(requests[0].consent, { acceptedLossCodes: ["pptx.font.local_fallback"] });
    assert.equal(workers[0].url, "https://main-window.example/app/assets/office-exchange-worker.js");
    assert.deepEqual(workers[0].options, { type: "module", name: "yichen-office-converter" });
    assert.equal(workers[0].terminations, 1); assert.equal(progress, 0);
    assert.equal(exported.suggestedName, "Bulk export-copy.pptx"); assert.equal(exported.profile.format, "pptx");
    assert.equal(exported.mime, "application/vnd.openxmlformats-officedocument.presentationml.presentation");
    assert.equal(exported.losses[0].code, "pptx.font.local_fallback"); assert.ok(exported.bytes.length > 32768);
    const archive = await JSZip.loadAsync(exported.bytes);
    assert.match(await archive.file("ppt/slides/slide1.xml").async("string"), /PPTX portable/);
    assert.ok((await archive.file("ppt/notesSlides/notesSlide50.xml").async("string")).includes(deck.model.pages[49].notes.slice(0, 80)));
    const chunks = linked.messages.filter(message => message.method === "pptxExportChunk");
    assert.ok(chunks.length > 8); assert.ok(chunks.every(message => message.args.bytes.length <= 32768));
    const reads = linked.messages.filter(message => message.method === "pptxExportResultRead");
    assert.ok(reads.length > 2);
    assert.ok(linked.messages.every(message => !["document", "consent", "workerUrl", "signal", "onProgress", "owner", "action"].some(key => Object.hasOwn(message.args, key))));
    await assert.rejects(host.dispatch("pptxExportResultRead", reads[0].args), /read_reference_invalid/);
    const pdf = new TextEncoder().encode("%PDF-1.7\n%%EOF\n");
    main.setNativeExport(async (_native, _command, payload) => {
      assert.deepEqual(payload.component_scope, { component_id: scope.componentId, instance_id: scope.instanceId });
      return { contract_version: 1, page_count: 1, byte_length: pdf.length, pdf_base64: Buffer.from(pdf).toString("base64") };
    });
    const png = Uint8Array.from(Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64"));
    const exportedPdf = await raw.pdf.exportComponentPdfPages([{ pngBytes: png, widthPoints: 100, heightPoints: 100 }],
      { component_id: scope.componentId, instance_id: scope.instanceId });
    assert.deepEqual(exportedPdf.bytes, pdf); assert.equal(requests.length, 1);
  });
  linked.rpc.dispose(); await host.retire();
});

test("original text grants and finite capability reporting do not grant exchange through deck-only or unrelated support", async () => {
  const raw = load(rawBuild);
  for (const slices of [[], ["text.document.deck"]]) {
    const host = hostFor(slices);
    assert.deepEqual(host.supportedToolIds, slices.length ? ["yichen.text_editor.compose"] : []);
    await assert.rejects(start(host, new Uint8Array()), /standard_tool_(package|feature)_not_authorized/);
    for (const slice of ["text.plain", "text.document", "text.document.deck", "text.document.exchange"])
      assert.equal(host.supportsFeature("yichen.text_editor", slice), true);
    for (const slice of ["text.document.workbook", "text.document.canvas", "text.document.objects", "text.document.pagination"])
      assert.equal(host.supportsFeature("yichen.text_editor", slice), false);
    await host.retire();
  }
  const host = hostFor(["text.document.exchange"]); const linked = link(raw, host);
  const exchangeOnly = raw.requireStandardTextEditorTool(runtime(raw, ["text.document.exchange"]));
  await assert.rejects(exchangeOnly.loadOfficeDeck(), error => error.code === "component.standard_tool_feature_not_authorized");
  await withWorker(originalCore, async () => {
    const exchange = await exchangeOnly.loadOfficeExchange();
    const exported = await exchange.exportPptx(main.createDeckDocument());
    assert.equal(exported.profile.format, "pptx");
  });
  linked.rpc.dispose(); await host.retire();
});

test("consent-required errors preserve the original code, message and large loss lists through bounded metadata", async () => {
  const raw = load(rawBuild); const host = hostFor(); const linked = link(raw, host);
  await withWorker(originalCore, async ({ requests }) => {
    await assert.rejects(raw.pptx.exportPptx(deckWithLoss()), error => error instanceof raw.OfficeExchangeError
      && error.code === "consent_required" && error.losses[0].code === "pptx.font.local_fallback");
    assert.equal(requests.length, 1); assert.equal(Object.hasOwn(requests[0], "consent"), false);
  });
  const losses = Array.from({ length: 1000 }, (_, index) => ({ code: "pptx.font.local_fallback", severity: "warning",
    location: `slide:1/object.${index}.${"x".repeat(400)}`, message: `Original loss ${index}` }));
  assert.ok(new TextEncoder().encode(JSON.stringify(losses)).length > 262144);
  const before = linked.messages.length;
  await withWorker(async () => { throw new main.OfficeExchangeError("consent_required", "Review every original loss.", losses); }, async ({ requests }) => {
    await assert.rejects(raw.pptx.exportPptx(main.createDeckDocument()), error => {
      assert.ok(error instanceof raw.OfficeExchangeError); assert.equal(error.code, "consent_required");
      assert.equal(error.message, "Review every original loss."); assert.deepEqual(error.losses, losses); return true;
    });
    assert.equal(requests.length, 1);
  });
  assert.ok(linked.messages.slice(before).filter(message => message.method === "pptxExportResultRead").length > 8);
  assert.ok(linked.replies.every(reply => new TextEncoder().encode(JSON.stringify(reply)).length <= 262144));
  linked.rpc.dispose(); await host.retire();
});

test("fixed PPTX transport rejects worker overrides, forged actions, oversized chunks and malformed payloads without issuing a worker", async () => {
  const raw = load(rawBuild); const host = hostFor(); const linked = link(raw, host);
  const aborted = new AbortController(); aborted.abort();
  await assert.rejects(raw.pptx.exportPptx(main.createDeckDocument(), { signal: aborted.signal }), error => error.code === "aborted");
  await assert.rejects(raw.pptx.exportPptx(main.createDeckDocument(), { workerUrl: "https://caller.example/worker.js" }), /fixed Office worker/);
  await assert.rejects(raw.pptx.exportPptx(main.createDeckDocument(), { consent: { acceptedLossCodes: [1] } }), error => error.code === "invalid_source");
  assert.equal(linked.messages.length, 0);
  await withWorker(originalCore, async ({ requests }) => {
    const fields = { call_id: crypto.randomUUID(), size_bytes: 0, sha256: "0".repeat(64) };
    await assert.rejects(host.dispatch("pptxExportBegin", { ...fields, owner: "forged" }), /request_invalid/);
    await assert.rejects(host.dispatch("pptxExportBegin", { ...fields, size_bytes: 33554433 }), /request_invalid/);
    await assert.rejects(host.dispatch("pptxExportInvoke", { action: "export-xlsx" }), /unsupported/);
    for (const body of [new Uint8Array([255]), new TextEncoder().encode(JSON.stringify({ document: main.createDeckDocument(), consent: null, action: "export-xlsx" }))]) {
      const staged = await start(host, body);
      await assert.rejects(host.dispatch("pptxExportChunk", { stage_ref: staged.stage.stage_ref, offset: 0, bytes: Array(32769).fill(0) }), /request_invalid/);
      await append(host, staged);
      await assert.rejects(host.dispatch("pptxExportCommit", { stage_ref: staged.stage.stage_ref }), /request_invalid/);
      await host.dispatch("pptxExportRelease", { stage_ref: staged.stage.stage_ref });
    }
    assert.equal(requests.length, 0);
  });
  linked.rpc.dispose(); await host.retire();
});

test("duplicate commits issue one original worker and retirement waits for its result rather than cancelling or resubmitting it", async () => {
  const host = hostFor(); let finish; let started;
  const issued = new Promise(resolve => { started = resolve; });
  await withWorker(() => { started(); return new Promise(resolve => { finish = resolve; }); }, async ({ workers, requests }) => {
    const staged = await start(host, new TextEncoder().encode(JSON.stringify({ document: main.createDeckDocument(), consent: null })));
    await append(host, staged);
    const commits = [host.dispatch("pptxExportCommit", { stage_ref: staged.stage.stage_ref }),
      host.dispatch("pptxExportCommit", { stage_ref: staged.stage.stage_ref })];
    const observed = commits.map(value => assert.rejects(value, /retired/));
    await issued;
    let retired = false; const retirement = host.retire().then(() => { retired = true; });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(retired, false); assert.equal(requests.length, 1); assert.equal(workers[0].terminations, 0);
    finish({ bytes: new Uint8Array([80, 75]), suggestedName: "copy.pptx", mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
      profile: { id: "yichen.pptx.finite", version: 1, format: "pptx", kind: "deck", description: "fixture" }, losses: [] });
    await Promise.all([...observed, retirement]);
    assert.equal(retired, true); assert.equal(requests.length, 1); assert.equal(workers[0].terminations, 1);
  });
});
