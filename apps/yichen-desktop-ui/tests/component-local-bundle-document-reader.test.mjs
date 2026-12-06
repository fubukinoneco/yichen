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
  platform: "node", format: "cjs", target: "es2022", metafile: true, loader: { ".css": "empty" }, logLevel: "silent" });
const load = result => {
  const module = { exports: {} };
  new Function("require", "module", "exports", result.outputFiles[0].text)(require, module, module.exports);
  return module.exports;
};
const mainBuild = await build({ ...compile([
  "export { createLocalComponentBundleStandardHost } from './components/component-local-bundle-standard-host.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { setReader } from './tools/standard-tools/document-reader.ts';",
  "export { trackDocumentReaderTask } from './tools/document-reader/document-reader-task.ts';",
  "export { DocumentReaderError } from './tools/document-reader/document-reader.ts';",
  "export { pdfTextExtraction } from './tools/document-reader/document-reader-text-extraction.ts';",
].join("\n")), plugins: [{ name: "fixture-original-reader-provider", setup(builder) {
  builder.onResolve({ filter: /tools\/standard-tools\/document-reader\.(?:js|ts)$/ }, () => ({ path: "reader", namespace: "fixture-reader" }));
  builder.onLoad({ filter: /.*/, namespace: "fixture-reader" }, () => ({ contents:
    "let reader; export const setReader = value => { reader = value; }; export const requireStandardDocumentReaderTool = () => reader;", loader: "js" }));
  builder.onResolve({ filter: /component-standard-tools\/(system-file-picker|annotation-store|video|music|document-io)\.js$/ }, args =>
    ({ path: args.path, namespace: "unused-standard" }));
  builder.onLoad({ filter: /.*/, namespace: "unused-standard" }, () => ({ contents: [
    "const unused = () => { throw new Error('unexpected unrelated standard tool'); };",
    "export { unused as requireStandardFilePickerTool, unused as requireStandardAnnotationStoreTool, unused as requireStandardVideoTool,",
    "unused as requireStandardMusicTool, unused as requireStandardDocumentIoTool };",
  ].join("\n"), loader: "js" }));
  builder.onResolve({ filter: /platform\/ipc-client\.(?:js|ts)$/ }, () => ({ path: "unused-native", namespace: "unused-native" }));
  builder.onLoad({ filter: /.*/, namespace: "unused-native" }, () => ({ contents:
    "export const invokeDesktopCommand = () => { throw new Error('unexpected native command'); };", loader: "js" }));
} }] });
const rawBuild = await build({ ...compile([
  "export { requireStandardDocumentReaderTool } from './components/component-standard-tools/document-reader.ts';",
  "export { bindLocalComponentDocumentReader } from './components/component-local-bundle-document-reader.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { createComponentAuthorRpc } from './components/component-author-rpc.ts';",
  "export { registerSelectedDocumentSource, inheritSelectedDocumentSource } from './tools/document-reader/selected-source.ts';",
  "export { readPreparedSource } from '../../../components/system/yichen.research_reader/frontend/source-reader.ts';",
].join("\n")), platform: "browser", define: { "process.env.NODE_ENV": '"production"' }, plugins: [componentRealmToolAliases()] });
const main = load(mainBuild);
const scope = { componentId: "user.reader", instanceId: "instance.reader" };
const READER = ["reader.lifecycle", "reader.open", "reader.render", "reader.search"];
const FILE = ["file_picker.files", "file_picker.read_bytes", "file_picker.release", "file_picker.renew"];
const encode = value => new TextEncoder().encode(value);
const input = (name = "book.pdf", bytes = encode("%PDF-1.4\nreader fixture")) => ({ operation: "open", source_name: name, mime_type: null, source_bytes: bytes });
const pageAnchor = { version: 1, kind: "page", index: 0 };
const sectionAnchor = { version: 1, kind: "section", index: 0 };
const png = Uint8Array.from(Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64"));
function runtime(context, requirements = [{ packageId: "yichen.document_reader", featureSlices: READER }], identity = scope) {
  const value = Object.freeze({ ...identity });
  context.bindComponentStandardToolRequirements(value, value.componentId, requirements); return value;
}
function fixtureReader(executor) {
  const calls = [], sessions = [], tasks = [];
  const createSession = (format, source) => {
    const snapshot = { title: `Original ${format}`, fingerprint: "a".repeat(64), format, pageCount: 1,
      outline: [{ anchor: format === "pdf" ? pageAnchor : sectionAnchor, label: "Original section", level: 1 }] };
    const text = format === "pdf" ? "Original PDF source text" : `Original ${format} sheet/book text`;
    const page = { anchor: format === "pdf" ? pageAnchor : sectionAnchor, title: "Original page", text, sanitizedHtml: null,
      ...(format === "pdf" ? { textExtraction: main.pdfTextExtraction(text, [{ itemIndex: 0, start: 0, end: text.length,
        geometry: { transform: [1, 0, 0, 1, 20, 100], width: 120, height: 12 } }], 0, true) } : {}) };
    let disposed = false;
    const session = { snapshot: () => snapshot, reads: 0, renders: 0, searches: 0, closes: 0,
      async read(anchor, signal) { assert.equal(disposed, false); if (signal?.aborted) throw new main.DocumentReaderError("aborted", "Read cancelled.");
        this.reads += 1; assert.deepEqual(anchor, page.anchor); return page; },
      async search(query, limit) { this.searches += 1; assert.equal(query, "Original"); assert.equal(limit, 10);
        return [{ anchor: page.anchor, excerpt: text, matchStart: 0, matchLength: query.length }]; },
      async renderPdfPage(canvas, anchor, scale, signal) { assert.equal(disposed, false); assert.equal(signal.aborted, false);
        this.renders += 1; assert.deepEqual(anchor, pageAnchor); assert.equal(scale, 100); assert.equal(canvas.hostCanvas, true);
        canvas.width = 1; canvas.height = 1; canvas.painted = true; return page; },
      async dispose() { disposed = true; this.closes += 1; await source?.close(); } };
    sessions.push(session); return session;
  };
  const tracked = (request, options = {}) => {
    calls.push({ request, options });
    const handle = main.trackDocumentReaderTask(options.ownerKey ?? "fixture", true, async context => {
      context.report({ phase: "parsing", completedUnits: 1, totalUnits: 2 });
      if (executor) return executor(request, context, createSession);
      const format = request.source_bytes?.[0] === 80 && request.source_bytes?.[1] === 75 ? "xlsx"
        : request.source_name.endsWith("mobi") ? "mobi" : "pdf";
      return createSession(format, request.source);
    });
    tasks.push(handle); return handle;
  };
  return { tool: { kind: "document_reader", packageId: "yichen.document_reader", version: "0.1.0",
    toolIds: ["yichen.document_reader.session"], featureSlices: READER, openTracked: tracked, openSourceTracked: tracked }, calls, sessions, tasks };
}
function hostFor(fixture, requirements, file, identity) {
  main.setReader(fixture.tool);
  let receive = () => undefined;
  const host = main.createLocalComponentBundleStandardHost({ runtime: runtime(main, requirements, identity), isCurrent: () => true,
    notify: value => receive(JSON.parse(JSON.stringify(value))), ...(file ? { tools: { file: () => file } } : {}) });
  return { ...host, setReceiver: value => { receive = value; } };
}
function link(raw, host) {
  const messages = [], replies = [], waiters = new Map();
  const rpc = raw.createComponentAuthorRpc(body => {
    const request = JSON.parse(body); messages.push(request); waiters.get(request.method)?.(request);
    void host.dispatch(request.method, request.args).then(value => {
      const reply = JSON.parse(JSON.stringify({ request_id: request.request_id, ok: true, value })); replies.push(reply); rpc.receive(reply);
    }, error => rpc.receive({ request_id: request.request_id, ok: false, error: error.code ?? "fixture.failure" }));
  }, { maximumBytes: 262144, maximumPending: 8, timeout: () => undefined, timeoutCode: () => "remote.request_timeout",
    busyCode: "remote.control_busy", retiredCode: "component.port_retired", unavailableCode: "component.port_unavailable",
    oversizedCode: "component.port_message_too_large" });
  host.setReceiver(rpc.receive); raw.bindLocalComponentDocumentReader(rpc);
  return { rpc, messages, replies, waitFor: method => {
    const existing = messages.find(request => request.method === method);
    return existing ? Promise.resolve(existing) : new Promise(resolve => waiters.set(method, resolve));
  } };
}
async function withCanvas(operation) {
  const before = { document: Object.getOwnPropertyDescriptor(globalThis, "document"), createImageBitmap: Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap") };
  const hostCanvases = [], draws = [];
  Object.defineProperty(globalThis, "document", { configurable: true, value: { createElement(kind) {
    assert.equal(kind, "canvas");
    const canvas = { hostCanvas: true, width: 1, height: 1, toBlob(callback, mime) {
      assert.equal(mime, "image/png"); assert.equal(canvas.painted, true); callback(new Blob([png], { type: mime }));
    } }; hostCanvases.push(canvas); return canvas;
  } } });
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, value: async blob => {
    assert.deepEqual(new Uint8Array(await blob.arrayBuffer()), png); return { width: 1, height: 1, close() {} };
  } });
  const rawCanvas = { width: 1, height: 1, getContext(kind) { assert.equal(kind, "2d"); return { drawImage: (...args) => draws.push(args) }; } };
  try { return await operation({ rawCanvas, hostCanvases, draws }); }
  finally { for (const key of Object.keys(before)) {
    if (before[key]) Object.defineProperty(globalThis, key, before[key]); else Reflect.deleteProperty(globalThis, key);
  } }
}

test("the exact reader provider alias is native-free and fixed host formats require the local binding", async () => {
  assertComponentRealmInputs(rawBuild.metafile);
  const inputs = Object.keys(rawBuild.metafile.inputs).map(value => value.replaceAll("\\", "/"));
  assert.ok(inputs.some(value => value.endsWith("/component-local-bundle-document-reader.ts")));
  assert.equal(inputs.some(value => value.endsWith("/tools/standard-tools/document-reader.ts")), false);
  const raw = load(rawBuild), tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  await assert.rejects(tool.open(input()), error => error.code === "environment_unavailable");
});

test("the authorized tracked PDF route preserves session DTOs, coordinates, search and host-canvas PNG transport", async () => {
  let release; const gate = new Promise(resolve => { release = resolve; });
  const fixture = fixtureReader(async (_request, _context, create) => { await gate; return create("pdf"); });
  const host = hostFor(fixture), raw = load(rawBuild), linked = link(raw, host);
  const tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  const bytes = encode(`%PDF-1.4\n${"fixture ".repeat(11000)}`);
  const tracked = tool.openTracked(input("book.pdf", bytes), { ownerKey: "author-must-not-set-host-owner" });
  const states = []; const stop = tracked.subscribe(() => states.push(tracked.snapshot()));
  await linked.waitFor("readerOperationResult");
  assert.equal(fixture.calls.length, 1); assert.deepEqual(fixture.calls[0].request.source_bytes, bytes);
  assert.equal(fixture.calls[0].options.ownerKey, `${scope.componentId}/${scope.instanceId}`);
  assert.deepEqual(tracked.snapshot(), fixture.tasks[0].snapshot());
  release(); const session = await tracked.result; stop();
  assert.equal(tracked.snapshot().state, "succeeded"); assert.ok(states.length > 0);
  assert.equal(session.snapshot().format, "pdf");
  assert.deepEqual(await session.read(pageAnchor), await fixture.sessions[0].read(pageAnchor));
  assert.equal((await session.search("Original", 10))[0].excerpt, "Original PDF source text");
  await withCanvas(async ({ rawCanvas, hostCanvases, draws }) => {
    const page = await session.renderPdfPage(rawCanvas, pageAnchor, 100);
    assert.equal(page.textExtraction.kind, "pdf"); assert.equal(page.textExtraction.runs[0].geometry.width, 120); assert.equal(draws.length, 1);
    assert.equal(hostCanvases.length, 1); assert.notEqual(hostCanvases[0], rawCanvas);
  });
  await session.dispose(); await session.dispose(); assert.equal(fixture.sessions[0].closes, 1);
  assert.equal(fixture.calls.length, 1); assert.equal(linked.messages.filter(value => value.method === "readerOpenBegin").length, 1);
  assert.ok(linked.messages.filter(value => value.method === "readerOpenChunk").length > 2);
  assert.ok(linked.replies.every(value => encode(JSON.stringify(value)).length <= 262144));
  assert.ok(linked.messages.every(value => !["owner", "ownerKey", "workerUrl", "path", "signal", "readRange"].some(key => Object.hasOwn(value.args, key))));
  const prepared = await raw.readPreparedSource(tool, "book.pdf", bytes, { signal: new AbortController().signal, progress() {} });
  assert.equal(prepared.source.blocks[0].text, "Original PDF source text");
  assert.equal(prepared.source.blocks[0].readerLocation.extraction.kind, "pdf");
  assert.deepEqual(prepared.source.blocks[0].readerLocation.extraction.runs[0].geometry.transform, [1, 0, 0, 1, 20, 100]);
  assert.equal(fixture.calls.length, 2); assert.equal(fixture.sessions[1].closes, 1);
  linked.rpc.dispose(); await host.retire();
});

test("TXT and Markdown retain their original local parsers and never open a host operation", async () => {
  const fixture = fixtureReader(), host = hostFor(fixture), raw = load(rawBuild), linked = link(raw, host);
  const tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  for (const [name, text, format] of [["notes.txt", "Original plain text", "plain_text"], ["notes.md", "# Markdown\nOriginal markdown text", "markdown"]]) {
    const session = await tool.open(input(name, encode(text)));
    assert.equal(session.snapshot().format, format); assert.match((await session.read(sectionAnchor)).text, /Original/);
    await session.dispose();
  }
  assert.equal(linked.messages.length, 0); assert.equal(fixture.calls.length, 0);
  linked.rpc.dispose(); await host.retire();
});

test("XLSX and MOBI cross the same one-open route and release their original text sessions", async () => {
  const fixture = fixtureReader(), host = hostFor(fixture), raw = load(rawBuild), linked = link(raw, host);
  const tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  const mobi = new Uint8Array(100); mobi.set(encode("BOOKMOBI"), 60);
  const zip = new JSZip();
  zip.file("[Content_Types].xml", '<Types><Override ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml" /></Types>');
  zip.file("xl/workbook.xml", "<workbook/>");
  const renamed = await zip.generateAsync({ type: "uint8array" });
  for (const [name, bytes, format] of [["sheet.xlsx", new Uint8Array([80, 75, 3, 4, 0]), "xlsx"], ["book.mobi", mobi, "mobi"], ["sheet.data", renamed, "xlsx"]]) {
    const session = await tool.open(input(name, bytes)); assert.equal(session.snapshot().format, format);
    assert.match((await session.read(sectionAnchor)).text, new RegExp(format)); await session.dispose();
  }
  assert.equal(fixture.calls.length, 3); assert.deepEqual(fixture.sessions.map(value => value.closes), [1, 1, 1]);
  linked.rpc.dispose(); await host.retire();
});

test("a selected large PDF keeps its captured ranged source and original single close owner", async () => {
  const size = 40 * 1024 * 1024, reads = [], creates = [], releases = [];
  const reference = "picked.reader.pdf";
  const file = { featureSlices: FILE,
    select: async request => ({ request_id: request.request_id, status: "selected", items: [{ item_ref: reference, kind: "file", display_name: "large.pdf", size_bytes: size }],
      selection_id: "selection.reader", expires_at_unix_ms: Date.now() + 60 * 60 * 1000 }),
    createByteSource: (ref, bytes, options) => {
      creates.push({ ref, bytes, options });
      return { sizeBytes: size, maxRangeBytes: 1048576, readRange: async (offset, length) => {
        reads.push({ offset, length }); const result = new Uint8Array(length); if (offset === 0) result.set(encode("%PDF-1.4")); return result;
      } };
    },
    releaseReferences: async refs => { releases.push(refs); return { released_item_refs: refs }; },
    renewReferences: async refs => ({ renewed_item_refs: refs, expires_at_unix_ms: Date.now() + 60 * 60 * 1000 }) };
  const fixture = fixtureReader(async (request, _context, create) => {
    assert.equal(request.operation, "open_source"); assert.equal(request.source.sizeBytes, size);
    assert.equal((await request.source.readRange(0, 65536)).length, 65536);
    assert.equal((await request.source.readRange(size - 65536, 65536)).length, 65536);
    return create("pdf", request.source);
  });
  const requirements = [{ packageId: "yichen.document_reader", featureSlices: READER }, { packageId: "yichen.system_file_picker", featureSlices: FILE }];
  const host = hostFor(fixture, requirements, file), raw = load(rawBuild), linked = link(raw, host);
  await host.dispatch("fileSelect", { request: { request_id: "pick", mode: "files", multiple: false, recursive: false,
    title: "Select", filters: [], purpose: "reader" } });
  const selected = raw.registerSelectedDocumentSource({ sizeBytes: size, maxRangeBytes: 1048576 }, {
    referenceId: reference, sizeBytes: size, maxRangeBytes: 1048576, maxBytes: 500 * 1024 * 1024 - 1, renewBeforeRead: false });
  let authorCloses = 0, authorReads = 0;
  const sourceInput = raw.inheritSelectedDocumentSource(selected, Object.freeze({ sizeBytes: size, maxRangeBytes: 1048576,
    readRange: async (offset, length) => { authorReads += 1; assert.equal(offset, 0); assert.equal(length, 68); return encode(`%PDF-1.4${" ".repeat(60)}`); },
    close: async () => { authorCloses += 1; await linked.rpc.call("fileRelease", { references: [reference] }); } }), { renewBeforeRead: false });
  const tool = raw.requireStandardDocumentReaderTool(runtime(raw, requirements));
  const session = await tool.openSource({ operation: "open_source", source_name: "large.pdf", mime_type: null, source: sourceInput });
  assert.equal(session.snapshot().format, "pdf"); assert.equal(authorReads, 1); assert.equal(creates.length, 1);
  assert.equal(creates[0].options.maxBytes, 500 * 1024 * 1024 - 1); assert.ok(reads.every(value => value.length <= 1048576));
  assert.equal(linked.messages.filter(value => value.method === "readerOpenChunk" || value.method === "fileRead").length, 0);
  const dispatch = host.dispatch;
  host.dispatch = async (method, args) => {
    const result = await dispatch(method, args);
    if (method === "readerClose") throw Object.assign(new Error("component.fixture_close_reply_failed"), { code: "component.fixture_close_reply_failed" });
    return result;
  };
  await assert.rejects(session.dispose(), /close_reply_failed/);
  await assert.rejects(session.dispose(), /close_reply_failed/);
  assert.equal(authorCloses, 1); assert.deepEqual(releases, [[reference]]); assert.equal(fixture.sessions[0].closes, 1);
  const open = linked.messages.find(value => value.method === "readerOpenSource");
  assert.equal(open.args.reference, reference); assert.equal(Object.hasOwn(open.args, "source"), false);
  linked.rpc.dispose(); await host.retire();
});

test("a pending result leaves cancellation independent, and retirement cancels the original handle immediately", async () => {
  let aborts = 0;
  const fixture = fixtureReader(async (_request, { signal }) => new Promise((_resolve, reject) => {
    signal.addEventListener("abort", () => { aborts += 1; reject(new DOMException("Stopped original open", "AbortError")); }, { once: true });
  }));
  const host = hostFor(fixture), raw = load(rawBuild), linked = link(raw, host);
  const tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  const tracked = tool.openTracked(input()); const observed = assert.rejects(tracked.result, error => error.code === "aborted");
  await linked.waitFor("readerOperationResult"); tracked.cancel(); await observed;
  assert.equal(aborts, 1); assert.equal(tracked.snapshot().state, "cancelled"); assert.equal(fixture.calls.length, 1);
  const pending = tool.openTracked(input()); const retiredResult = assert.rejects(pending.result, /retired/);
  const secondResult = new Promise(resolve => {
    const stop = pending.subscribe(() => { if (/^reader-open-/u.test(pending.snapshot().operationId)) { stop(); resolve(); } });
  });
  await secondResult; await host.retire(); await retiredResult;
  assert.equal(aborts, 2); assert.equal(fixture.calls.length, 2); linked.rpc.dispose();
});

test("the original eight-session budget applies across routed opens and recovers after close", async () => {
  const fixture = fixtureReader(), host = hostFor(fixture), raw = load(rawBuild), linked = link(raw, host);
  const tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  const sessions = [];
  for (let index = 0; index < 8; index += 1) sessions.push(await tool.open(input()));
  assert.throws(() => tool.openTracked(input()), error => error.code === "capacity_reached");
  assert.equal(fixture.calls.length, 8); await sessions[0].dispose();
  sessions.push(await tool.open(input())); assert.equal(fixture.calls.length, 9);
  await Promise.all(sessions.slice(1).map(value => value.dispose())); linked.rpc.dispose(); await host.retire();
});

test("foreign source/session refs, forged selectors and ungranted reader opens are rejected", async () => {
  const fixture = fixtureReader(), host = hostFor(fixture), other = hostFor(fixture, undefined, undefined,
    { componentId: "user.other", instanceId: "instance.other" });
  const empty = { call_id: crypto.randomUUID(), size_bytes: 0, sha256: "0".repeat(64), source_name: "book.pdf", mime_type: null, allowed_formats: null };
  await assert.rejects(host.dispatch("readerOpenBegin", { ...empty, workerUrl: "https://worker.invalid" }), /request_invalid/);
  await assert.rejects(host.dispatch("readerOpenSource", { reference: "foreign.ref", size_bytes: 40000000, max_range_bytes: 1048576,
    source_name: "large.pdf", mime_type: null, allowed_formats: null, renew_before_read: false }), /scope_mismatch/);
  const raw = load(rawBuild), linked = link(raw, host), tool = raw.requireStandardDocumentReaderTool(runtime(raw));
  const session = await tool.open(input()); const ownRead = linked.messages.length;
  await session.read(pageAnchor); const ref = linked.messages.slice(ownRead).find(value => value.method === "readerRead").args.session_id;
  const start = await other.dispatch("readerRead", { session_id: ref, anchor: pageAnchor });
  const reference = await other.dispatch("readerOperationResult", { operation_ref: start.operation_ref });
  const chunk = await other.dispatch("readerResultRead", { result_ref: reference.result_ref, offset: 0 });
  const result = JSON.parse(new TextDecoder().decode(Uint8Array.from(chunk.bytes)));
  assert.equal(result.value.status, "failed"); assert.equal(result.value.result.code, "disposed");
  await assert.rejects(other.dispatch("readerOperationResult", { operation_ref: linked.messages.find(value => value.method === "readerOperationResult").args.operation_ref }), /operation_unavailable/);
  const ungranted = hostFor(fixture, [{ packageId: "yichen.operation_feedback", featureSlices: ["feedback.empty", "feedback.error"] }]);
  await assert.rejects(ungranted.dispatch("readerOpenBegin", empty), /package_not_authorized/);
  assert.deepEqual(ungranted.supportedToolIds, []); assert.equal(ungranted.supportsFeature("yichen.document_reader", "reader.open"), true);
  await session.dispose(); linked.rpc.dispose(); await Promise.all([host.retire(), other.retire(), ungranted.retire()]);
});

test("pure spreadsheet/feedback support reports only the original granted tool IDs", async () => {
  const fixture = fixtureReader();
  const host = hostFor(fixture, [{ packageId: "yichen.spreadsheet_io", featureSlices: ["spreadsheet.export.xlsx"] },
    { packageId: "yichen.operation_feedback", featureSlices: ["feedback.empty", "feedback.error", "feedback.task_progress"] }]);
  assert.deepEqual(host.supportedToolIds, ["yichen.spreadsheet_io.export_xlsx", "yichen.operation_feedback.task_progress"]);
  assert.equal(host.supportsFeature("yichen.spreadsheet_io", "spreadsheet.export.xlsx"), true);
  assert.equal(host.supportsFeature("yichen.spreadsheet_io", "spreadsheet.import.xlsx"), false);
  assert.equal(host.supportsFeature("yichen.operation_feedback", "feedback.empty"), true);
  assert.equal(host.supportsFeature("yichen.operation_feedback", "feedback.error"), true);
  assert.equal(host.handles("feedbackExecute"), false); await host.retire();
});
