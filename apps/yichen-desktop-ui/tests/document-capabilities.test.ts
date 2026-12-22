import assert from "node:assert/strict";
import test from "node:test";
import JSZip from "jszip";

import { assertDocumentAction, detectDocumentFormat, DocumentCapabilityError, resolveDocumentCapabilities } from "../src/tools/document-capabilities/document-capabilities.js";
import { decodeSourceText, encodeSourceText, restoreSourceLineEndings, SourceTextCodecError } from "../src/tools/document-capabilities/source-text-codec.js";
import { openOriginalDocumentSession } from "../src/tools/document-capabilities/original-document-session.js";
import { acceptOfficeFrameEvent, createOfficeServiceAdapter, OfficeServiceError, type OfficeServiceCommand, type OfficeServiceResponse, type OfficeSessionDescriptor } from "../src/tools/document-capabilities/office-service-adapter.js";
import { inspectNativeExport, exportNativeDocument } from "../src/tools/document-io/native-export-plan.js";
import { defaultPage, type NotebookDocument } from "../src/tools/document-core/contracts.js";

const bytes = (text: string) => new TextEncoder().encode(text);
const writable = { readable: true, writeAuthorized: true, actualWritable: true } as const;

function utf16(text: string, littleEndian: boolean): Uint8Array {
  const encoded = new Uint8Array(2 + text.length * 2);
  encoded.set(littleEndian ? [0xff, 0xfe] : [0xfe, 0xff]);
  const view = new DataView(encoded.buffer);
  for (let index = 0; index < text.length; index += 1) view.setUint16(2 + index * 2, text.charCodeAt(index), littleEndian);
  return encoded;
}

test("source codec preserves exact bytes, BOM, CRLF, mixed endings, and terminal newline", () => {
  for (const original of [bytes("a\r\nb\n"), Uint8Array.from([0xef, 0xbb, 0xbf, ...bytes("a\r\n")]), utf16("a\r\nb\r\n", true), utf16("a\r\nb\r\n", false)]) {
    const decoded = decodeSourceText(original);
    assert.deepEqual(encodeSourceText(decoded, decoded.text), original);
    assert.equal(decoded.trailingNewline, true);
    const edited = encodeSourceText(decoded, decoded.text.replace("a", "A"));
    const reopened = decodeSourceText(edited);
    assert.equal(reopened.encoding, decoded.encoding);
    assert.equal(reopened.bom, decoded.bom);
    assert.equal(reopened.text, decoded.text.replace("a", "A"));
  }
  assert.equal(restoreSourceLineEndings("first\r\nsecond\nlast\r", "first\nchanged\nlast\n"), "first\r\nchanged\nlast\r");
  assert.equal(restoreSourceLineEndings("a\r\nb\r\n", "a\nb\n"), "a\r\nb\r\n");
  assert.throws(() => decodeSourceText(Uint8Array.from([0xff, 0xfe, 0x61])), SourceTextCodecError);
  assert.throws(() => encodeSourceText(decodeSourceText(bytes("ok")), "\ud800"), SourceTextCodecError);
});

test("GB18030 edits use verified inverse mappings without replacement characters", () => {
  const source = decodeSourceText(Uint8Array.from([0xc4, 0xe3, 0xba, 0xc3, 13, 10]));
  assert.equal(source.encoding, "gb18030");
  assert.equal(source.text, "你好\r\n");
  const edited = encodeSourceText(source, "您好\r\n");
  assert.equal(decodeSourceText(edited).text, "您好\r\n");
  assert.notDeepEqual(edited, bytes("您好\r\n"));
  const supplementary = encodeSourceText(source, "你好😀");
  assert.equal(new TextDecoder("gb18030", { fatal: true }).decode(supplementary), "你好😀");
});

async function officePackage(kind: "word" | "xl" | "ppt", extra: Record<string, string> = {}): Promise<Uint8Array> {
  const zip = new JSZip();
  const type = kind === "word" ? "wordprocessingml.document" : kind === "xl" ? "spreadsheetml.sheet" : "presentationml.presentation";
  zip.file("[Content_Types].xml", `<Types><Override ContentType="application/vnd.openxmlformats-officedocument.${type}.main+xml"/></Types>`);
  zip.file(kind === "word" ? "word/document.xml" : kind === "xl" ? "xl/workbook.xml" : "ppt/presentation.xml", "<document/>");
  for (const [name, content] of Object.entries(extra)) zip.file(name, content);
  return zip.generateAsync({ type: "uint8array" });
}

test("actual package content wins over suffix and unsupported payloads do not become editable text", async () => {
  const sheet = await detectDocumentFormat({ name: "disguised.docx", bytes: await officePackage("xl") });
  assert.equal(sheet.format, "xlsx");
  assert.equal(sheet.verified, true);
  assert.ok(sheet.warnings.includes("filename_container_mismatch"));
  assert.equal((await detectDocumentFormat({ name: "bad.docx", bytes: bytes("not a package") })).verified, false);
  assert.equal((await detectDocumentFormat({ name: "image.txt", bytes: Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 13, 10, 26, 10]) })).format, "image");
  const special = await detectDocumentFormat({ name: "signed.docm", bytes: await officePackage("word", { "word/vbaProject.bin": "macro", "_xmlsignatures/sig1.xml": "<signature/>", "word/settings.xml": '<w:settings><w:documentProtection w:enforcement="1"/></w:settings>' }) });
  assert.deepEqual([...special.features].sort(), ["macros", "protection", "signature"]);
});

test("capabilities intersect actual permission, file protection, engine evidence and PDF policy", async () => {
  const pdf = await detectDocumentFormat({ name: "file.txt", bytes: bytes("%PDF-1.7\n") });
  const capabilities = resolveDocumentCapabilities({ detection: pdf, source: writable, engines: { officeAvailable: true, originalRoundTripValidated: true } });
  assert.equal(capabilities.actions.read.enabled, true);
  for (const action of ["edit", "save", "annotations", "pageOperations"] as const) assert.throws(() => assertDocumentAction(capabilities, action), DocumentCapabilityError);
  const text = await detectDocumentFormat({ name: "file.md", bytes: bytes("# body") });
  assert.equal(resolveDocumentCapabilities({ detection: text, source: { ...writable, actualWritable: false } }).actions.save.reason, "source_readonly");
  assert.equal(resolveDocumentCapabilities({ detection: text, source: { ...writable, artifact: true } }).actions.edit.reason, "read_only_artifact");
  const sheet = await detectDocumentFormat({ name: "file.xlsx", bytes: await officePackage("xl") });
  assert.equal(resolveDocumentCapabilities({ detection: sheet, source: writable }).actions.edit.reason, "engine_unavailable");
});

test("native Office has a distinct container and does not borrow paged or service capabilities", async () => {
  const detection = await detectDocumentFormat({ name: "sample.ycoffice", bytes: bytes(JSON.stringify({ format: "yichen.office", formatVersion: 1, kind: "workbook" })) });
  assert.equal(detection.format, "native_office");
  assert.equal(detection.verified, true);
  assert.equal(resolveDocumentCapabilities({ detection, source: writable }).actions.edit.reason, "engine_unavailable");
  assert.equal(resolveDocumentCapabilities({ detection, source: writable, engines: { officeAvailable: true, officeFormat: "native_office", originalRoundTripValidated: true } }).actions.edit.reason, "engine_unavailable");
  assert.equal(resolveDocumentCapabilities({ detection, source: writable, engines: { officeAvailable: true, officeFormat: "native_office" } }).actions.read.reason, "engine_unavailable");
  const capabilities = resolveDocumentCapabilities({ detection, source: writable, engines: { nativeOfficeAvailable: true } });
  assert.equal(capabilities.actions.read.enabled, true);
  assert.equal(capabilities.actions.save.enabled, true);
  for (const action of ["nativeObjects", "annotations", "pageOperations", "executeMacros"] as const) assert.equal(capabilities.actions[action].enabled, false);
  assert.equal(resolveDocumentCapabilities({ detection, source: { ...writable, writeAuthorized: false }, engines: { nativeOfficeAvailable: true } }).actions.save.reason, "permission_denied");
  assert.equal(resolveDocumentCapabilities({ detection, source: { ...writable, versionMatches: false }, engines: { nativeOfficeAvailable: true } }).actions.save.reason, "source_changed");
  assert.equal(resolveDocumentCapabilities({ detection, source: writable, engines: { nativeOfficeAvailable: true }, presentation: "read" }).actions.edit.reason, "readonly_projection");
});

test("native Office unknown versions and misleading suffixes never become source-text editing", async () => {
  const future = await detectDocumentFormat({ name: "future.ycoffice", bytes: bytes(JSON.stringify({ format: "yichen.office", formatVersion: 99, kind: "deck" })) });
  assert.equal(future.verified, false);
  assert.ok(future.warnings.includes("native_office_version_unsupported"));
  assert.equal(resolveDocumentCapabilities({ detection: future, source: writable, engines: { nativeOfficeAvailable: true } }).actions.save.reason, "format_unsupported");
  const wrong = await detectDocumentFormat({ name: "wrong.ycoffice", mimeType: "text/plain", bytes: bytes('{"format":"yichen-notebook","version":1}') });
  assert.equal(wrong.format, "unknown");
  assert.equal(wrong.verified, false);
});

test("original source saves exact encoding through injected CAS port and retains edits arriving during save", async () => {
  let settleReceipt!: (value: { baselineId: string }) => void;
  const receipt = new Promise<{ baselineId: string }>(resolve => { settleReceipt = resolve; });
  let markStarted!: () => void;
  const started = new Promise<void>(resolve => { markStarted = resolve; });
  const writes: Array<{ content: Uint8Array; baseline: string }> = [];
  const session = await openOriginalDocumentSession({ source: { sourceId: "source-session", displayName: "source.md", baselineId: "b1", writeSupported: true }, bytes: utf16("# a\r\n", false), write: async (content, baseline) => {
    writes.push({ content, baseline });
    markStarted();
    return receipt;
  } });
  await session.setPresentation("full");
  session.replaceText("# A\n", { normalizedNewlines: true });
  const saving = session.save();
  await started;
  session.replaceText("# B\n", { normalizedNewlines: true });
  settleReceipt({ baselineId: "b2" });
  await saving;
  assert.equal(writes[0]?.baseline, "b1");
  assert.equal(decodeSourceText(writes[0]!.content).text, "# A\r\n");
  assert.equal(session.getSnapshot().baselineId, "b2");
  assert.equal(session.getSnapshot().dirty, true);
  assert.equal(session.getSnapshot().sourceText, "# B\r\n");
  session.updatePermissions({ actualWritable: false });
  assert.throws(() => session.replaceText("denied"), DocumentCapabilityError);
  assert.throws(() => session.save(), DocumentCapabilityError);
  await session.dispose();
});

test("source history, mixed EOL, selection and composition survive read/quick/full projection handoff", async () => {
  const original = "first\r\nsecond\nlast\r";
  const session = await openOriginalDocumentSession({ source: { sourceId: "source-history", displayName: "source.txt", baselineId: "b1", writeSupported: true }, bytes: bytes(original), write: async () => ({ baselineId: "b2" }) });
  const buffer = session.buffer;
  assert.ok(buffer);
  await session.setPresentation("quick");
  buffer.setSelection({ start: 6, end: 12, direction: "forward" });
  buffer.replaceText("first\nchanged\nlast\n", { start: 13, end: 13 });
  assert.equal(session.getSnapshot().sourceText, "first\r\nchanged\nlast\r");
  assert.equal(session.getSnapshot().canUndo, true);
  await session.setPresentation("read");
  assert.throws(() => session.undo(), DocumentCapabilityError);
  await session.setPresentation("full");
  assert.equal(session.buffer, buffer);
  session.undo();
  assert.equal(session.getSnapshot().sourceText, original);
  assert.deepEqual(buffer.getSelection(), { start: 6, end: 12, direction: "forward" });
  session.redo();
  assert.equal(session.getSnapshot().sourceText, "first\r\nchanged\nlast\r");
  buffer.setComposing(true);
  buffer.replaceText("first\ncomposing\nlast\n", { start: 15, end: 15 });
  let finished = false;
  const handoff = session.setPresentation("read").then(() => { finished = true; });
  await Promise.resolve();
  assert.equal(finished, false);
  assert.equal(session.getSnapshot().capabilities.actions.edit.enabled, true);
  buffer.setComposing(false);
  await handoff;
  assert.equal(session.getSnapshot().capabilities.actions.edit.enabled, false);
  await session.setPresentation("quick");
  session.undo();
  assert.equal(session.getSnapshot().sourceText, "first\r\nchanged\nlast\r");
  await session.dispose();
});

test("expired source authorization preserves the draft and removes direct API write access", async () => {
  const session = await openOriginalDocumentSession({ source: { sourceId: "source-expired", displayName: "source.txt", baselineId: "b1", writeSupported: true }, bytes: bytes("old\r\n"), write: async () => { throw new Error("notebook.source_reference_expired"); } });
  await session.setPresentation("full");
  session.replaceText("new\r\n");
  await assert.rejects(session.save(), /notebook.source_reference_expired/u);
  assert.equal(session.getSnapshot().dirty, true);
  assert.equal(session.getSnapshot().sourceText, "new\r\n");
  assert.equal(session.getSnapshot().capabilities.actions.save.reason, "reference_expired");
  const recovered = await session.exportDraftBytes();
  assert.equal(decodeSourceText(recovered.bytes).text, "new\r\n");
  assert.equal(recovered.fileExtension, "txt");
  assert.equal(session.getSnapshot().dirty, true);
  assert.throws(() => session.replaceText("bypass"), DocumentCapabilityError);
  await session.dispose();
});

test("original DOCX never uses the conversion exporter for writeback and Office remains unavailable without service", async () => {
  let writes = 0;
  const docx = await openOriginalDocumentSession({ source: { sourceId: "s", displayName: "source.docx", baselineId: "b", writeSupported: true }, bytes: await officePackage("word"), write: async () => { writes += 1; return { baselineId: "next" }; } });
  assert.equal(docx.getSnapshot().capabilities.actions.edit.reason, "engine_unavailable");
  assert.throws(() => docx.replaceText("lossy reconstruction"), DocumentCapabilityError);
  assert.throws(() => docx.save(), DocumentCapabilityError);
  assert.equal(writes, 0);
  await docx.dispose();
  const sheet = await openOriginalDocumentSession({ source: { sourceId: "s", displayName: "source.xlsx", baselineId: "b", writeSupported: true }, bytes: await officePackage("xl"), write: async () => { writes += 1; return { baselineId: "next" }; } });
  assert.equal(sheet.getSnapshot().capabilities.actions.read.enabled, true);
  assert.equal(sheet.getSnapshot().capabilities.actions.edit.reason, "engine_unavailable");
  assert.equal(sheet.getSnapshot().capabilities.actions.save.enabled, false);
  assert.throws(() => sheet.save(), DocumentCapabilityError);
  assert.equal(writes, 0);
  assert.equal(sheet.getSnapshot().sourceText, null);
  await sheet.dispose();
});

function descriptor(mode: "read" | "edit", override: Partial<OfficeSessionDescriptor> = {}): OfficeSessionDescriptor {
  return { sessionId: "office-1", channelId: "channel-1", frameUrl: "https://office.example.test/session/one", origin: "https://office.example.test", mode, format: "xlsx", engineId: "fixture-professional-engine", engineVersion: "fixture-only", expiresAt: Date.now() + 60000, roundTripValidated: true, preservedFeatures: [], quickEditing: false, readonlyEnforced: true, ...override };
}

test("controlled Office fixture binds session, baseline, original format, origin and save acknowledgement", async () => {
  const commands: OfficeServiceCommand[] = [];
  const content = await officePackage("xl");
  const adapter = createOfficeServiceAdapter({ serviceId: "configured", origin: "https://office.example.test", allowedFormats: ["xlsx"], protocolVersion: 1 }, { execute: async (command): Promise<OfficeServiceResponse> => {
    commands.push(command);
    if (command.operation === "open") return { status: "opened", protocolVersion: 1, engineKind: "professional_office", session: descriptor(command.mode) };
    if (command.operation === "set_mode") return { status: "mode_updated", protocolVersion: 1, session: descriptor(command.mode) };
    if (command.operation === "export_original") return { status: "exported", protocolVersion: 1, sessionId: command.sessionId, baselineId: command.baselineId, format: "xlsx", bytes: content };
    return { status: command.operation === "close" ? "closed" : "acknowledged", protocolVersion: 1, sessionId: command.sessionId };
  } });
  let written: Uint8Array | null = null;
  const session = await openOriginalDocumentSession({ source: { sourceId: "scoped-source-session", displayName: "book.xlsx", baselineId: "b1", writeSupported: true }, bytes: content, office: adapter, write: async (output, baseline) => { assert.equal(baseline, "b1"); written = output; return { baselineId: "b2" }; } });
  assert.equal(session.getSnapshot().officeSession?.mode, "read");
  assert.equal(session.getSnapshot().capabilities.actions.edit.enabled, false);
  await session.setPresentation("full");
  assert.equal(session.getSnapshot().capabilities.actions.edit.enabled, true);
  assert.equal(session.getSnapshot().capabilities.actions.quick.enabled, false);
  const event = { origin: "https://office.example.test", data: { protocolVersion: 1, sessionId: "office-1", channelId: "channel-1", operation: "dirty_changed", dirty: true } };
  assert.equal(await session.handleOfficeEvent({ ...event, origin: "https://attacker.test" }), false);
  assert.equal(await session.handleOfficeEvent(event), true);
  await session.save();
  assert.deepEqual(written, content);
  assert.equal(session.getSnapshot().dirty, false);
  assert.deepEqual(commands.map((command) => command.operation), ["open", "set_mode", "export_original", "acknowledge_saved"]);
  assert.equal(acceptOfficeFrameEvent(descriptor("edit"), { ...event, data: { ...event.data, channelId: "forged" } }), null);
  await session.setPresentation("read");
  assert.equal(session.getSnapshot().officeSession?.mode, "read");
  assert.equal(session.getSnapshot().capabilities.actions.edit.enabled, false);
  await session.dispose();
  assert.equal(commands.at(-1)?.operation, "close");
});

test("Office readonly and origin checks reject widening, forged results and remote document writes", async () => {
  const detection = await detectDocumentFormat({ name: "book.xlsx", bytes: await officePackage("xl") });
  assert.throws(() => createOfficeServiceAdapter({ serviceId: "unsafe", origin: "http://remote.example.test", allowedFormats: ["xlsx"], protocolVersion: 1 }, { execute: async () => { throw new Error("unreachable"); } }), OfficeServiceError);
  const adapter = createOfficeServiceAdapter({ serviceId: "readonly", origin: "https://office.example.test", allowedFormats: ["xlsx"], protocolVersion: 1 }, { execute: async (command): Promise<OfficeServiceResponse> => command.operation === "open"
    ? { status: "opened", protocolVersion: 1, engineKind: "professional_office", session: descriptor(command.mode) }
    : { status: "closed", protocolVersion: 1, sessionId: command.sessionId } });
  const readonly = await adapter.open({ sourceSessionId: "source", baselineId: "b", displayName: "book", detection, mode: "read" });
  await assert.rejects(readonly.exportOriginal("b"), DocumentCapabilityError);
  await readonly.close();
});

test("Office save re-inspects actual bytes before the source writer, and forged mode changes remain readonly", async () => {
  const sheet = await officePackage("xl");
  const wrongBytes = await officePackage("word");
  let writes = 0;
  let forgeMode = false;
  const adapter = createOfficeServiceAdapter({ serviceId: "guarded", origin: "https://office.example.test", allowedFormats: ["xlsx"], protocolVersion: 1 }, { execute: async (command): Promise<OfficeServiceResponse> => {
    if (command.operation === "open") return { status: "opened", protocolVersion: 1, engineKind: "professional_office", session: descriptor("read") };
    if (command.operation === "set_mode") return { status: "mode_updated", protocolVersion: 1, session: descriptor(forgeMode ? "read" : command.mode) };
    if (command.operation === "export_original") return { status: "exported", protocolVersion: 1, sessionId: command.sessionId, baselineId: command.baselineId, format: "xlsx", bytes: wrongBytes };
    return { status: command.operation === "close" ? "closed" : "acknowledged", protocolVersion: 1, sessionId: command.sessionId };
  } });
  const session = await openOriginalDocumentSession({ source: { sourceId: "source", displayName: "book.xlsx", baselineId: "b1", writeSupported: true }, bytes: sheet, office: adapter, write: async () => { writes += 1; return { baselineId: "b2" }; } });
  forgeMode = true;
  await assert.rejects(session.setPresentation("full"), OfficeServiceError);
  assert.equal(session.getSnapshot().officeSession?.mode, "read");
  forgeMode = false;
  await session.setPresentation("full");
  await session.handleOfficeEvent({ origin: "https://office.example.test", data: { protocolVersion: 1, sessionId: "office-1", channelId: "channel-1", operation: "dirty_changed", dirty: true } });
  await assert.rejects(session.save(), DocumentCapabilityError);
  assert.equal(writes, 0);
  assert.equal(session.getSnapshot().dirty, true);
  assert.equal(session.getSnapshot().baselineId, "b1");
  await session.dispose();
});

test("native exports report object and field losses and do not mutate the source or expand leaves", async () => {
  const svg = `data:image/svg+xml;charset=utf-8,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#000"/></svg>')}`;
  const document: NotebookDocument = { id: "document", title: "Report", revision: 1, updatedAt: "2026-10-25T00:00:00.000Z", page: defaultPage(), content: { header: [], main: [{ id: "run", value: "body", bold: true }, { id: "future", type: "image", value: svg, extension: { kind: "future.object", version: 99, hiddenSource: { secretField: "retained" } } }], footer: [] }, leaves: [] };
  const before = structuredClone(document);
  const plan = inspectNativeExport(document, "plain_text");
  assert.ok(plan.losses.some((loss) => loss.objectId === "run" && loss.field === "content.main[0].bold" && loss.disposition === "removed"));
  assert.ok(plan.losses.some((loss) => loss.objectId === "future" && loss.field === "content.main[1].extension.hiddenSource.secretField"));
  const output = await exportNativeDocument(document, "plain_text");
  assert.equal(new TextDecoder().decode(output.bytes), "body");
  assert.deepEqual(document, before);
  const docx = await exportNativeDocument(document, "docx");
  assert.ok(docx.lossReport.losses.some((loss) => loss.objectId === "future" && loss.reason === "image_decode_failed_text_fallback"));
  assert.deepEqual(document, before);
  const canvas: NotebookDocument = { ...document, kind: "canvas", content: { header: [], main: [], footer: [] }, canvas: { version: 1, templateId: "official.infinite-canvas", nodes: [] } };
  assert.equal(inspectNativeExport(canvas, "docx").available, false);
});
