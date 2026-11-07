import assert from "node:assert/strict";
import test, { after } from "node:test";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { build, stop } from "esbuild";
import { assertComponentRealmInputs, componentRealmToolAliases } from "../../../tools/frontend/build-component-author-assets.mjs";

after(() => stop());
const require = createRequire(import.meta.url);
const source = fileURLToPath(new URL("../src/", import.meta.url));
const compile = contents => ({ stdin: { contents, resolveDir: source, loader: "ts" },
  bundle: true, write: false, platform: "node", format: "cjs", target: "es2022", metafile: true });
const load = result => {
  const module = { exports: {} };
  new Function("require", "module", "exports", result.outputFiles[0].text)(require, module, module.exports);
  return module.exports;
};
const mainBuild = await build({ ...compile([
  "export { createLocalComponentBundleStandardHost } from './components/component-local-bundle-standard-host.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { setNativeExport } from './platform/ipc-client.ts';",
].join("\n")), plugins: [{ name: "only-pdf-native-fixture", setup(builder) {
  builder.onResolve({ filter: /component-standard-tools\/(system-file-picker|annotation-store|video|music)\.js$/ }, args =>
    ({ path: args.path, namespace: "unused-standard" }));
  builder.onLoad({ filter: /.*/, namespace: "unused-standard" }, () => ({ contents: [
    "const unavailable = () => { throw new Error('unexpected unrelated standard tool'); };",
    "export { unavailable as requireStandardFilePickerTool, unavailable as requireStandardAnnotationStoreTool,",
    "unavailable as requireStandardVideoTool, unavailable as requireStandardMusicTool };",
  ].join("\n"), loader: "js" }));
  builder.onResolve({ filter: /platform\/ipc-client\.(?:js|ts)$/ }, () => ({ path: "pdf-native", namespace: "pdf-native" }));
  builder.onLoad({ filter: /.*/, namespace: "pdf-native" }, () => ({ contents: [
    "let native; export const setNativeExport = next => { native = next; };",
    "export const invokeDesktopCommand = (...args) => native(...args);",
  ].join("\n"), loader: "js" }));
} }] });
const rawBuild = await build({ ...compile([
  "export * as pdf from './tools/document-io/pdf-page-export.ts';",
  "export { requireStandardDocumentIoTool } from './components/component-standard-tools/document-io.ts';",
  "export { bindComponentStandardToolRequirements } from './components/component-standard-tool-authority.ts';",
  "export { createComponentAuthorRpc } from './components/component-author-rpc.ts';",
].join("\n")), plugins: [componentRealmToolAliases()] });
const main = load(mainBuild);
const png = Uint8Array.from(Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64"));
// Match the existing document-reader text-PDF fixture, with enough padding to exercise read chunks.
function pdfFixture(pageCount) {
  const objects = ["<< /Type /Catalog /Pages 2 0 R >>", "", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"];
  const pageIds = [];
  for (let index = 0; index < pageCount; index += 1) {
    const pageId = objects.length + 1; pageIds.push(pageId);
    const content = `BT /F1 12 Tf 20 100 Td (PDF readback ${index + 1}) Tj ET`;
    objects.push(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 3 0 R >> >> /Contents ${pageId + 1} 0 R >>`,
      `<< /Length ${content.length} >>\nstream\n${content}\nendstream`);
  }
  objects[1] = `<< /Type /Pages /Kids [${pageIds.map(id => `${id} 0 R`).join(" ")}] /Count ${pageCount} >>`;
  let body = `%PDF-1.4\n%${"readback".repeat(10_000)}\n`;
  const offsets = [];
  objects.forEach((object, index) => { offsets.push(body.length); body += `${index + 1} 0 obj\n${object}\nendobj\n`; });
  const xref = body.length;
  body += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n${offsets.map(offset => `${String(offset).padStart(10, "0")} 00000 n \n`).join("")}`;
  return new TextEncoder().encode(`${body}trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`);
}
const page = (pngBytes = png) => ({ pngBytes, widthPoints: 595.2755905511812, heightPoints: 841.8897637795276 });
const scope = { componentId: "user.pdf", instanceId: "instance.pdf" };
const req = slices => [{ packageId: "yichen.document_io", featureSlices: [...slices].sort() }];
const runtime = (context, slices = ["document.export"]) => {
  const value = Object.freeze({ ...scope });
  context.bindComponentStandardToolRequirements(value, value.componentId, slices.length ? req(slices) : []);
  return value;
};
const response = (pages = 1) => {
  const bytes = pdfFixture(pages);
  return { contract_version: 1, pdf_base64: Buffer.from(bytes).toString("base64"), byte_length: bytes.length, page_count: pages };
};
const descriptor = value => ({ byte_length: value.pngBytes.length, width_points: value.widthPoints, height_points: value.heightPoints });
const digest = async bytes => Buffer.from(await crypto.subtle.digest("SHA-256", bytes)).toString("hex");
const begin = async (host, pages, call = crypto.randomUUID()) => {
  const bytes = Uint8Array.from(pages.flatMap(value => Array.from(value.pngBytes)));
  const input = { call_id: call, size_bytes: bytes.length, sha256: await digest(bytes), pages: pages.map(descriptor) };
  return { bytes, input, stage: await host.dispatch("pdfExportBegin", input) };
};
const append = async (host, stage, bytes) => {
  for (let offset = 0; offset < bytes.length; offset += 32768)
    await host.dispatch("pdfExportChunk", { stage_ref: stage.stage_ref, offset, bytes: Array.from(bytes.subarray(offset, offset + 32768)) });
};
function link(raw, host) {
  const messages = [];
  const rpc = raw.createComponentAuthorRpc(message => {
    const request = JSON.parse(message); messages.push(request);
    void host.dispatch(request.method, request.args).then(
      value => rpc.receive(JSON.parse(JSON.stringify({ request_id: request.request_id, ok: true, value }))),
      error => rpc.receive({ request_id: request.request_id, ok: false, error: error.code ?? "fixture.failure" }));
  }, { maximumBytes: 262144, maximumPending: 8, timeout: () => undefined, timeoutCode: () => "remote.request_timeout",
    busyCode: "remote.control_busy", retiredCode: "component.port_retired", unavailableCode: "component.port_unavailable",
    oversizedCode: "component.port_message_too_large" });
  raw.pdf.bindLocalComponentPdfExport(scope, rpc);
  return { messages, rpc };
}

test("the exact raw PDF alias is native-free and never grants an unbound or unscoped converter", async () => {
  assertComponentRealmInputs(rawBuild.metafile);
  const inputs = Object.keys(rawBuild.metafile.inputs).map(value => value.replaceAll("\\", "/"));
  assert.ok(inputs.some(value => value.endsWith("/component-local-bundle-pdf-export.ts")));
  assert.equal(inputs.some(value => value.endsWith("/tools/document-io/pdf-page-export.ts")), false);
  const raw = load(rawBuild);
  await assert.rejects(raw.pdf.exportComponentPdfPages([page()], { component_id: scope.componentId, instance_id: scope.instanceId }),
    error => error.code === "environment_unavailable");
  await assert.rejects(raw.pdf.exportPdfPages([page()]), error => error.code === "environment_unavailable");
});

test("the original authorized component facade exports PDF through bounded chunks and the captured native scope", async () => {
  const captured = runtime(main, ["document.export", "document.import"]);
  const calls = [];
  main.setNativeExport(async (nativeCommand, command, payload) => {
    assert.equal(nativeCommand, "document_io_export_pdf_pages"); assert.equal(command, "document_io.export_pdf_pages");
    calls.push(payload); return response(payload.pages.length);
  });
  const host = main.createLocalComponentBundleStandardHost({ runtime: captured, isCurrent: () => true });
  assert.deepEqual(host.supportedToolIds, ["yichen.document_io.convert"]);
  assert.equal(host.supportsFeature("yichen.document_io", "document.export"), true);
  assert.equal(host.supportsFeature("yichen.document_io", "document.import"), true);
  const raw = load(rawBuild);
  const { rpc, messages } = link(raw, host);
  const author = runtime(raw, ["document.export", "document.import"]);
  const padded = new Uint8Array(70001); padded.set(png); padded[padded.length - 1] = 255;
  const input = [page(padded), page()];
  const result = await raw.requireStandardDocumentIoTool(author).exportPdfPages(input,
    { component_scope: { component_id: "forged", instance_id: "forged" } });
  const pdf = pdfFixture(input.length);
  assert.deepEqual(result, { format: "pdf", bytes: pdf, mimeType: "application/pdf", fileExtension: "pdf", pageCount: 2 });
  assert.notEqual(result.bytes, pdf); assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].component_scope, { component_id: captured.componentId, instance_id: captured.instanceId });
  assert.equal(calls[0].pages[0].png_base64, Buffer.from(padded).toString("base64"));
  assert.equal(calls[0].pages[1].width_points, input[1].widthPoints);
  const chunks = messages.filter(message => message.method === "pdfExportChunk");
  assert.ok(chunks.length > 2); assert.ok(chunks.every(message => message.args.bytes.length <= 32768));
  const reads = messages.filter(message => message.method === "pdfExportResultRead");
  assert.ok(reads.length > 2);
  const { getDocument } = await import("pdfjs-dist/legacy/build/pdf.mjs");
  const document = await getDocument({ data: new Uint8Array(result.bytes), disableFontFace: true, isEvalSupported: false }).promise;
  try {
    assert.equal(document.numPages, 2);
    const text = await (await document.getPage(2)).getTextContent();
    assert.equal(text.items.map(item => item.str ?? "").join(""), "PDF readback 2");
  } finally { await document.destroy(); }
  assert.ok(messages.every(message => !["component_scope", "owner", "path", "signal"].some(key => Object.hasOwn(message.args, key))));
  await assert.rejects(host.dispatch("pdfExportResultRead", reads[0].args), /read_reference_invalid/);
  const before = messages.length;
  await assert.rejects(raw.pdf.exportPdfPages(input), error => error.code === "environment_unavailable");
  await assert.rejects(raw.pdf.exportComponentPdfPages(input, { component_id: captured.componentId, instance_id: "forged" }), /scope_invalid/);
  assert.equal(messages.length, before); assert.equal(calls.length, 1);
  rpc.dispose(); await host.retire();
});

test("the original grant and PNG validation reject unauthorized, forged, malformed and oversized inputs", async () => {
  let nativeCalls = 0;
  main.setNativeExport(async () => { nativeCalls += 1; return response(); });
  for (const slices of [[], ["document.import"]]) {
    const host = main.createLocalComponentBundleStandardHost({ runtime: runtime(main, slices), isCurrent: () => true });
    assert.deepEqual(host.supportedToolIds, slices.length ? ["yichen.document_io.convert"] : []);
    await assert.rejects(begin(host, [page()]), /standard_tool_(package|feature)_not_authorized/);
    await host.retire();
  }
  const host = main.createLocalComponentBundleStandardHost({ runtime: runtime(main), isCurrent: () => true });
  const staged = await begin(host, [page(new Uint8Array(40))]);
  await assert.rejects(host.dispatch("pdfExportBegin", { ...staged.input, owner: "forged" }), /request_invalid/);
  await assert.rejects(host.dispatch("pdfExportBegin", { ...staged.input, size_bytes: 41 }), /request_invalid/);
  await assert.rejects(host.dispatch("pdfExportBegin", { ...staged.input, size_bytes: 33554433 }), /request_invalid/);
  await assert.rejects(host.dispatch("pdfExportBegin", { ...staged.input, pages: Array(257).fill(staged.input.pages[0]) }), /request_invalid/);
  await assert.rejects(host.dispatch("pdfExportChunk", { stage_ref: staged.stage.stage_ref, offset: 0, bytes: Array(32769).fill(0) }), /request_invalid/);
  await append(host, staged.stage, staged.bytes);
  await assert.rejects(host.dispatch("pdfExportCommit", { stage_ref: staged.stage.stage_ref }), error => error.code === "invalid_document");
  await assert.rejects(host.dispatch("pdfExportCommit", { stage_ref: staged.stage.stage_ref }), error => error.code === "invalid_document");
  assert.equal(nativeCalls, 0);
  await host.dispatch("pdfExportRelease", { stage_ref: staged.stage.stage_ref });
  const raw = load(rawBuild); const linked = link(raw, host);
  const importOnly = raw.requireStandardDocumentIoTool(runtime(raw, ["document.import"]));
  assert.throws(() => importOnly.exportPdfPages([page()]), error => error.code === "component.standard_tool_feature_not_authorized");
  assert.equal(linked.messages.length, 0);
  linked.rpc.dispose(); await host.retire();
});

test("all 256 page descriptors fit without using the small metadata slot and retries keep their first page table", async () => {
  const host = main.createLocalComponentBundleStandardHost({ runtime: runtime(main), isCurrent: () => true });
  const pages = Array.from({ length: 256 }, () => page());
  let calls = 0;
  main.setNativeExport(async (_native, _command, payload) => {
    calls += 1;
    assert.equal(payload.pages.length, pages.length);
    assert.equal(payload.pages[255].width_points, pages[255].widthPoints);
    return response(payload.pages.length);
  });
  const staged = await begin(host, pages, "maximum-pages");
  assert.ok(JSON.stringify(staged.input.pages).length > 8192);
  assert.deepEqual(await host.dispatch("pdfExportBegin", structuredClone(staged.input)), staged.stage);
  const changed = structuredClone(staged.input); changed.pages[255].width_points += 1;
  assert.deepEqual(await host.dispatch("pdfExportBegin", changed), staged.stage);
  await append(host, staged.stage, staged.bytes);
  const exported = await host.dispatch("pdfExportCommit", { stage_ref: staged.stage.stage_ref });
  assert.equal(calls, 1); assert.equal(exported.pageCount, pages.length);
  await host.dispatch("pdfExportResultRelease", { result_ref: exported.bytes.result_ref });
  await host.dispatch("pdfExportRelease", { stage_ref: staged.stage.stage_ref });
  await host.retire();
});

test("an issued original sink is never retried on failure and retirement waits for it before discarding its result", async () => {
  const host = main.createLocalComponentBundleStandardHost({ runtime: runtime(main), isCurrent: () => true });
  let calls = 0;
  main.setNativeExport(async () => { calls += 1; throw Object.assign(new Error("remote.request_timeout"), { code: "remote.request_timeout" }); });
  const first = await begin(host, [page()]); await append(host, first.stage, first.bytes);
  const commit = () => host.dispatch("pdfExportCommit", { stage_ref: first.stage.stage_ref });
  await assert.rejects(commit(), /request_timeout/); await assert.rejects(commit(), /request_timeout/);
  assert.equal(calls, 1);
  await host.dispatch("pdfExportRelease", { stage_ref: first.stage.stage_ref });
  let complete;
  const started = new Promise(resolve => main.setNativeExport(() => { calls += 1; resolve(); return new Promise(value => { complete = value; }); }));
  const second = await begin(host, [page()]); await append(host, second.stage, second.bytes);
  const commits = [host.dispatch("pdfExportCommit", { stage_ref: second.stage.stage_ref }),
    host.dispatch("pdfExportCommit", { stage_ref: second.stage.stage_ref })];
  const observed = commits.map(value => assert.rejects(value, /retired/));
  await started;
  let retired = false;
  const retirement = host.retire().then(() => { retired = true; });
  await new Promise(resolve => setImmediate(resolve)); assert.equal(retired, false); assert.equal(calls, 2);
  await assert.rejects(host.dispatch("pdfExportCommit", { stage_ref: second.stage.stage_ref }), /retired/);
  complete(response()); await Promise.all([...observed, retirement]); assert.equal(retired, true); assert.equal(calls, 2);
});

test("AbortSignal stays local, prevents initial submission and discards one already-issued PDF result", async () => {
  const host = main.createLocalComponentBundleStandardHost({ runtime: runtime(main), isCurrent: () => true });
  const raw = load(rawBuild); const { rpc, messages } = link(raw, host);
  const tool = raw.requireStandardDocumentIoTool(runtime(raw));
  const before = new AbortController(); before.abort("before submission");
  await assert.rejects(tool.exportPdfPages([page()], { signal: before.signal }), error => error.code === "aborted");
  assert.equal(messages.length, 0);
  let complete; let calls = 0;
  const started = new Promise(resolve => main.setNativeExport(() => { calls += 1; resolve(); return new Promise(value => { complete = value; }); }));
  const during = new AbortController();
  const operation = tool.exportPdfPages([page()], { signal: during.signal });
  const observed = assert.rejects(operation, error => error.code === "aborted");
  await started; during.abort("after submission"); complete(response()); await observed;
  assert.equal(calls, 1);
  assert.ok(messages.every(message => !Object.hasOwn(message.args, "signal")));
  rpc.dispose(); await host.retire();
});
