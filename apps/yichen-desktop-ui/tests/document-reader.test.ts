import assert from "node:assert/strict";
import test from "node:test";
import JSZip from "jszip";
import {
  createDocumentReaderProtocolAdapterForTesting,
  normalizeDocumentReaderLabel,
  openPdfForTesting,
} from "../src/tools/document-reader/document-reader.js";
import {
  DOCUMENT_READER_MAX_HEAVY_OPENS,
  DOCUMENT_READER_MAX_PENDING_HEAVY_OPENS,
  type DocumentReaderTaskHandle,
  type DocumentReaderTaskProgress,
  documentReaderTaskSchedulerSnapshot,
  trackDocumentReaderTask,
} from "../src/tools/document-reader/document-reader-task.js";

import {
  createDocumentReaderProtocolAdapter,
  DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS,
  DOCUMENT_READER_MAX_CONCURRENT_RENDERS,
  DOCUMENT_READER_MAX_PENDING_RENDERS,
  DOCUMENT_READER_MAX_SESSIONS,
  DocumentReaderError,
  type DocumentReaderProtocolCommand,
  openDocumentReader,
  pageAnchor,
  sectionAnchor,
} from "../src/tools/document-reader/index.js";

const encode = (value: string) => new TextEncoder().encode(value);
const openInput = (
  source_name: string,
  source_bytes: Uint8Array,
  mime_type: string | null = null,
) => ({ operation: "open" as const, source_name, mime_type, source_bytes });

function buildTextPdf(pageTexts: ReadonlyArray<string>): Uint8Array {
  const objects: string[] = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  const pageIds: number[] = [];
  for (const pageText of pageTexts) {
    const pageId = objects.length + 1;
    const contentId = pageId + 1;
    pageIds.push(pageId);
    objects.push(
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 3 0 R >> >> /Contents ${contentId} 0 R >>`,
    );
    const escaped = pageText
      .replaceAll("\\", "\\\\")
      .replaceAll("(", "\\(")
      .replaceAll(")", "\\)");
    const content = `BT /F1 12 Tf 20 100 Td (${escaped}) Tj ET`;
    objects.push(
      `<< /Length ${encode(content).byteLength} >>\nstream\n${content}\nendstream`,
    );
  }
  objects[1] = `<< /Type /Pages /Kids [${pageIds.map((id) => `${id} 0 R`).join(" ")}] /Count ${pageIds.length} >>`;

  let source = "%PDF-1.4\n";
  const offsets = [0];
  for (const [index, object] of objects.entries()) {
    offsets.push(encode(source).byteLength);
    source += `${index + 1} 0 obj\n${object}\nendobj\n`;
  }
  const xrefOffset = encode(source).byteLength;
  source += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const offset of offsets.slice(1)) {
    source += `${String(offset).padStart(10, "0")} 00000 n \n`;
  }
  source += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
  return encode(source);
}

test("plain-text reader opens, searches, reads, and disposes one bounded session", async () => {
  const session = await openDocumentReader(
    openInput("notes.txt", encode("Alpha beta\nA second alpha."), "text/plain"),
  );
  const snapshot = session.snapshot();
  assert.match(snapshot.fingerprint, /^[0-9a-f]{64}$/u);
  assert.deepEqual(
    { ...snapshot, fingerprint: "sha256" },
    {
      title: "notes.txt",
      fingerprint: "sha256",
      format: "plain_text",
      pageCount: 1,
      outline: [
        {
          anchor: { version: 1, kind: "section", index: 0 },
          label: "第 1 节",
          level: 1,
        },
      ],
    },
  );
  const page = await session.read(sectionAnchor(0));
  assert.equal(page.text, "Alpha beta\nA second alpha.");
  assert.equal(page.sanitizedHtml, null);
  const matches = await session.search("ALPHA", 10);
  assert.equal(matches.length, 2);
  assert.deepEqual(
    matches.map((match) => match.anchor.index),
    [0, 0],
  );

  await session.dispose();
  await assert.rejects(
    () => session.read(sectionAnchor(0)),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "disposed",
  );
});

test("catalog protocol adapter owns bounded session identifiers and lifecycle", async () => {
  const protocol = createDocumentReaderProtocolAdapter();
  const opened = await protocol.execute(
    openInput("protocol.txt", encode("protocol searchable text")),
  );
  assert.equal(opened.status, "opened");
  assert.match(opened.session_id ?? "", /^reader-[0-9a-f]{32}$/u);
  const sessionId = opened.session_id;
  assert.ok(sessionId !== null);
  const rendered = await protocol.execute({
    operation: "read",
    session_id: sessionId,
    anchor: sectionAnchor(0),
  });
  assert.equal(rendered.status, "read");
  const searched = await protocol.execute({
    operation: "search",
    session_id: sessionId,
    query: "searchable",
    limit: 10,
  });
  assert.equal(searched.status, "searched");
  assert.equal(Array.isArray(searched.result) ? searched.result.length : 0, 1);
  assert.equal(
    (
      await protocol.execute({
        operation: "close",
        session_id: sessionId,
      })
    ).status,
    "closed",
  );
  await protocol.dispose();
});

test("protocol disposal joins an in-flight open without leaking a session", async () => {
  const protocol = createDocumentReaderProtocolAdapter();
  const opening = protocol.execute(
    openInput("closing.txt", encode("dispose during open")),
  );
  const disposal = protocol.dispose();
  const result = await opening;
  assert.equal(result.status, "failed");
  assert.deepEqual(result.result, {
    code: "disposed",
    message: "The document-reader protocol adapter is closed.",
  });
  await disposal;
});

test("protocol rejects an open before allocating resources when secure ids are unavailable", async () => {
  const cryptoDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "crypto",
  );
  Object.defineProperty(globalThis, "crypto", {
    configurable: true,
    value: undefined,
  });
  try {
    const protocol = createDocumentReaderProtocolAdapter();
    const result = await protocol.execute(
      openInput("unavailable.txt", encode("must not be opened")),
    );
    assert.equal(result.status, "failed");
    assert.equal(result.session_id, null);
    assert.equal(
      (result.result as { code?: unknown }).code,
      "environment_unavailable",
    );
    await protocol.dispose();
  } finally {
    if (cryptoDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, "crypto");
    } else {
      Object.defineProperty(globalThis, "crypto", cryptoDescriptor);
    }
  }
});

test("protocol disposal joins a concurrent close operation", async () => {
  const protocol = createDocumentReaderProtocolAdapter();
  const opened = await protocol.execute(
    openInput("closing-large.txt", encode("x".repeat(1_200_000))),
  );
  const sessionId = opened.session_id;
  assert.ok(sessionId !== null);
  const search = protocol.execute({
    operation: "search",
    session_id: sessionId,
    query: "not-present",
    limit: 10,
  });
  let closeFinished = false;
  const close = protocol
    .execute({ operation: "close", session_id: sessionId })
    .then((result) => {
      closeFinished = true;
      return result;
    });
  const disposal = protocol.dispose();

  await Promise.resolve();
  assert.equal(closeFinished, false);
  await disposal;
  assert.equal(closeFinished, true);
  assert.equal((await close).status, "closed");
  assert.equal((await search).status, "failed");
});

test("protocol enforces the public session cap for settled and in-flight opens", async () => {
  assert.equal(DOCUMENT_READER_MAX_SESSIONS, 8);
  const settledProtocol = createDocumentReaderProtocolAdapter();
  const settled = [];
  for (let index = 0; index < DOCUMENT_READER_MAX_SESSIONS; index += 1) {
    settled.push(
      await settledProtocol.execute(
        openInput(`settled-${index}.txt`, encode(`document ${index}`)),
      ),
    );
  }
  const settledOverflow = await settledProtocol.execute(
    openInput("settled-overflow.txt", encode("overflow")),
  );
  assert.equal(settledOverflow.status, "failed");
  assert.equal(
    (settledOverflow.result as { code?: unknown }).code,
    "environment_unavailable",
  );
  await Promise.all(
    settled.map((opened) =>
      settledProtocol.execute({
        operation: "close",
        session_id: opened.session_id ?? "missing",
      }),
    ),
  );
  await settledProtocol.dispose();

  const concurrentProtocol = createDocumentReaderProtocolAdapter();
  const concurrent = await Promise.all(
    Array.from({ length: DOCUMENT_READER_MAX_SESSIONS + 1 }, (_, index) =>
      concurrentProtocol.execute(
        openInput(`concurrent-${index}.txt`, encode(`document ${index}`)),
      ),
    ),
  );
  assert.equal(
    concurrent.filter((result) => result.status === "opened").length,
    DOCUMENT_READER_MAX_SESSIONS,
  );
  assert.equal(
    concurrent.filter((result) => result.status === "failed").length,
    1,
  );
  await Promise.all(
    concurrent
      .filter((result) => result.status === "opened")
      .map((opened) =>
        concurrentProtocol.execute({
          operation: "close",
          session_id: opened.session_id ?? "missing",
        }),
      ),
  );
  await concurrentProtocol.dispose();
});

test("protocol keeps closing sessions reserved until teardown settles", async () => {
  const protocol = createDocumentReaderProtocolAdapter();
  const source = encode("a".repeat(64_000 * 9));
  const opened = [];
  for (let index = 0; index < DOCUMENT_READER_MAX_SESSIONS; index += 1) {
    opened.push(
      await protocol.execute(openInput(`closing-${index}.txt`, source)),
    );
  }
  const searches = opened.map((result) =>
    protocol.execute({
      operation: "search",
      session_id: result.session_id ?? "missing",
      query: "missing",
      limit: 1,
    }),
  );
  const closes = opened.map((result) =>
    protocol.execute({
      operation: "close",
      session_id: result.session_id ?? "missing",
    }),
  );
  const overflow = await protocol.execute(
    openInput("closing-overflow.txt", encode("must wait")),
  );
  assert.equal(overflow.status, "failed");
  assert.equal(
    (overflow.result as { code?: unknown }).code,
    "environment_unavailable",
  );
  await Promise.all([...searches, ...closes]);
  const recovered = await protocol.execute(
    openInput("closing-recovered.txt", encode("capacity recovered")),
  );
  assert.equal(recovered.status, "opened");
  await protocol.dispose();
});

test("protocol retains failed teardown reservations and reports disposal failure", async () => {
  let openCount = 0;
  const protocol = createDocumentReaderProtocolAdapterForTesting(
    async (input) => {
      openCount += 1;
      const failure = new Error(`dispose failed for ${input.source_name}`);
      return {
        snapshot: () => ({
          title: input.source_name,
          fingerprint: "0".repeat(64),
          format: "plain_text" as const,
          pageCount: 1,
          outline: [],
        }),
        read: async (anchor) => ({
          anchor,
          title: null,
          text: "mock",
          sanitizedHtml: null,
        }),
        renderPdfPage: async (_canvas, anchor) => ({
          anchor,
          title: null,
          text: "mock",
          sanitizedHtml: null,
        }),
        search: async () => [],
        dispose: async () => {
          throw failure;
        },
      };
    },
  );
  for (let index = 0; index < DOCUMENT_READER_MAX_SESSIONS; index += 1) {
    const opened = await protocol.execute(
      openInput(`failed-close-${index}.txt`, encode("mock")),
    );
    assert.equal(opened.status, "opened");
    const closed = await protocol.execute({
      operation: "close",
      session_id: opened.session_id ?? "missing",
    });
    assert.equal(closed.status, "failed");
    assert.equal((closed.result as { code?: unknown }).code, "dispose_failed");
  }
  const overflow = await protocol.execute(
    openInput("failed-close-overflow.txt", encode("must not open")),
  );
  assert.equal(overflow.status, "failed");
  assert.equal(openCount, DOCUMENT_READER_MAX_SESSIONS);
  await assert.rejects(
    () => protocol.dispose(),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "dispose_failed",
  );
});

test("protocol wraps malformed runtime commands in the declared failure envelope", async () => {
  const protocol = createDocumentReaderProtocolAdapter();
  const result = await protocol.execute(
    null as unknown as DocumentReaderProtocolCommand,
  );
  assert.equal(result.status, "failed");
  assert.equal(result.session_id, null);
  assert.deepEqual(result.result, {
    code: "invalid_document",
    message: "The document-reader command is invalid.",
  });
  for (const sessionId of ["x".repeat(129), "reader-control\u0001id"]) {
    const invalidId = await protocol.execute({
      operation: "read",
      session_id: sessionId,
      anchor: sectionAnchor(0),
    });
    assert.equal(invalidId.status, "failed");
    assert.equal(invalidId.session_id, null);
  }
  await protocol.dispose();
});

test("reader rejects path-like names, malformed image archives, and invalid anchors", async () => {
  await assert.rejects(
    () =>
      openDocumentReader(
        openInput("C:\\private\\notes.txt", encode("private")),
      ),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_document",
  );
  await assert.rejects(
    () =>
      openDocumentReader(
        openInput("archive.zip", new Uint8Array([0x50, 0x4b, 0x03, 0x04])),
      ),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_document",
  );

  const session = await openDocumentReader(
    openInput("one.txt", encode("one page")),
  );
  await assert.rejects(
    () => session.read(sectionAnchor(1)),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_anchor",
  );
  await session.dispose();
});

test("EPUB preflight rejects an oversized central-directory count", async () => {
  const eocd = new Uint8Array(22);
  const view = new DataView(eocd.buffer);
  view.setUint32(0, 0x06054b50, true);
  view.setUint16(8, 4_001, true);
  view.setUint16(10, 4_001, true);
  await assert.rejects(
    () => openDocumentReader(openInput("oversized.epub", eocd)),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_document",
  );
});

test("EPUB extraction streams through the per-entry byte limit", async () => {
  const zip = new JSZip();
  zip.file("mimetype", "x".repeat(10_000), { compression: "DEFLATE" });
  const bytes = await zip.generateAsync({ type: "uint8array" });
  await assert.rejects(
    () => openDocumentReader(openInput("bounded.epub", bytes)),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_document",
  );
});

test("reader cancellation stops bounded full-text search", async () => {
  const session = await openDocumentReader(
    openInput("search.txt", encode("searchable text")),
  );
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    () => session.search("text", 10, controller.signal),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "aborted",
  );
  await session.dispose();
});

test("reader accepts catalog-sized astral MIME types and search queries", async () => {
  const query = "😀".repeat(128);
  const session = await openDocumentReader({
    ...openInput("unicode.txt", encode(query)),
    mime_type: "😀".repeat(128),
  });
  assert.equal((await session.search(query, 1)).length, 1);
  await session.dispose();
});

test("reader snapshots validated scalar input before asynchronous hashing", async () => {
  const cryptoDescriptor = Object.getOwnPropertyDescriptor(
    globalThis,
    "crypto",
  );
  let releaseDigest!: (value: ArrayBuffer) => void;
  const digest = new Promise<ArrayBuffer>((resolve) => {
    releaseDigest = resolve;
  });
  Object.defineProperty(globalThis, "crypto", {
    configurable: true,
    value: { subtle: { digest: () => digest } },
  });
  try {
    const mutable = {
      operation: "open" as const,
      source_name: "safe.txt",
      mime_type: "text/plain" as string | null,
      source_bytes: encode("safe content"),
    };
    const opening = openDocumentReader(mutable);
    mutable.source_name = "C:\\private\\unsafe.pdf";
    mutable.mime_type = "x".repeat(129);
    releaseDigest(new ArrayBuffer(32));

    const session = await opening;
    assert.equal(session.snapshot().title, "safe.txt");
    assert.equal(session.snapshot().format, "plain_text");
    await session.dispose();
  } finally {
    if (cryptoDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, "crypto");
    } else {
      Object.defineProperty(globalThis, "crypto", cryptoDescriptor);
    }
  }
});

test("section search yields so a new request can cancel an in-flight scan", async () => {
  const session = await openDocumentReader(
    openInput("large.txt", encode("x".repeat(1_200_000))),
  );
  const controller = new AbortController();
  const search = session.search("not-present", 10, controller.signal);
  queueMicrotask(() => controller.abort());
  await assert.rejects(
    () => search,
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "aborted",
  );
  await session.dispose();
});

test("section reader disposal joins an in-flight yielded search", async () => {
  const session = await openDocumentReader(
    openInput("large.txt", encode("x".repeat(1_200_000))),
  );
  const search = session.search("not-present", 10);
  let disposalFinished = false;
  const disposal = session.dispose().then(() => {
    disposalFinished = true;
  });

  await Promise.resolve();
  assert.equal(disposalFinished, false);
  await assert.rejects(
    () => search,
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "disposed",
  );
  await disposal;
  assert.equal(disposalFinished, true);
});

test("section sessions cap concurrent reads and recover settled capacity", async () => {
  const session = await openDocumentReader(
    openInput("bounded-reads.txt", encode("one section")),
  );
  const reads = Array.from(
    { length: DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS },
    () => session.read(sectionAnchor(0)),
  );
  await assert.rejects(
    () => session.read(sectionAnchor(0)),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "capacity_reached",
  );
  await Promise.all(reads);
  assert.equal((await session.read(sectionAnchor(0))).text, "one section");
  await session.dispose();
});

test("section sessions cap concurrent searches and recover settled capacity", async () => {
  const source = "a".repeat(64_000 * 9);
  const session = await openDocumentReader(
    openInput("bounded-searches.txt", encode(source)),
  );
  const searches = Array.from(
    { length: DOCUMENT_READER_MAX_CONCURRENT_OPERATIONS },
    () => session.search("missing", 1),
  );
  await assert.rejects(
    () => session.search("missing", 1),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "capacity_reached",
  );
  await Promise.all(searches);
  assert.deepEqual(await session.search("missing", 1), []);
  await session.dispose();
});

test("plain-text reader falls back to GB18030 for common legacy Chinese files", async () => {
  const session = await openDocumentReader(
    openInput("legacy.txt", new Uint8Array([0xc4, 0xe3, 0xba, 0xc3])),
  );
  assert.equal((await session.read(sectionAnchor(0))).text, "你好");
  await session.dispose();
});

test("markdown pagination preserves content beyond one bounded section", async () => {
  const session = await openDocumentReader(
    openInput("long.md", encode(`# 开始\n${"a".repeat(70_000)}\nTAIL-MARKER`)),
  );
  assert.ok(session.snapshot().pageCount > 1);
  const matches = await session.search("TAIL-MARKER", 10);
  assert.equal(matches.length, 1);
  const match = matches[0];
  assert.ok(match !== undefined);
  assert.ok(match.anchor.index > 0);
  await session.dispose();
});

test("plain-text pagination never splits a surrogate pair", async () => {
  const source = `${"a".repeat(63_999)}\u{1f600}tail`;
  const session = await openDocumentReader(
    openInput("unicode-boundary.txt", encode(source)),
  );
  assert.equal(session.snapshot().pageCount, 2);
  const first = await session.read(sectionAnchor(0));
  const second = await session.read(sectionAnchor(1));
  assert.equal(first.text + second.text, source);
  assert.equal(first.text.includes("\ufffd"), false);
  assert.equal(second.text.startsWith("\u{1f600}"), true);
  assert.deepEqual(
    (await session.search("\u{1f600}", 10)).map((match) => match.anchor.index),
    [1],
  );
  await session.dispose();
});

test("outline labels truncate by Unicode code point", () => {
  const heading = `${"a".repeat(159)}\u{1f600}`;
  const label = normalizeDocumentReaderLabel(`${heading}trailing`);
  assert.equal(label, heading);
  assert.equal(label?.includes("\ufffd"), false);
});

test("reader search rejects a raw query over the catalog code-point limit", async () => {
  const session = await openDocumentReader(
    openInput("query.txt", encode("searchable")),
  );
  await assert.rejects(
    () => session.search(` ${"\u{1f600}".repeat(128)}`, 10),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_document",
  );
  await session.dispose();
});

test("search excerpts preserve surrogate pairs at both boundaries", async () => {
  const startSource = `\u{1f600}${"a".repeat(47)}start-boundary`;
  const startSession = await openDocumentReader(
    openInput("excerpt-start.txt", encode(startSource)),
  );
  const startMatch = (await startSession.search("start-boundary", 1))[0];
  assert.ok(startMatch !== undefined);
  assert.equal(startMatch.excerpt.startsWith("\u{1f600}"), true);
  assert.equal(startMatch.matchStart, 49);
  await startSession.dispose();

  const endSource = `end-boundary${"a".repeat(71)}\u{1f600}tail`;
  const endSession = await openDocumentReader(
    openInput("excerpt-end.txt", encode(endSource)),
  );
  const endMatch = (await endSession.search("end-boundary", 1))[0];
  assert.ok(endMatch !== undefined);
  assert.equal(endMatch.excerpt.includes("\u{1f600}"), false);
  const finalUnit = endMatch.excerpt.charCodeAt(endMatch.excerpt.length - 1);
  assert.equal(finalUnit >= 0xd800 && finalUnit <= 0xdbff, false);
  await endSession.dispose();
});

test("search coordinates map lowercase expansions back to source text", async () => {
  const session = await openDocumentReader(
    openInput("case-fold.txt", encode("\u0130x")),
  );
  const xMatch = (await session.search("x", 1))[0];
  assert.ok(xMatch !== undefined);
  assert.equal(xMatch.excerpt, "\u0130x");
  assert.equal(xMatch.matchStart, 1);
  assert.equal(xMatch.matchLength, 1);

  const expandedMatch = (await session.search("i\u0307", 1))[0];
  assert.ok(expandedMatch !== undefined);
  assert.equal(expandedMatch.matchStart, 0);
  assert.equal(expandedMatch.matchLength, 1);
  await session.dispose();
});

test("markup extraction preserves searchable boundaries between blocks", async () => {
  const session = await openDocumentReader(
    openInput("blocks.html", encode("<p>alpha</p><p>beta</p>")),
  );
  assert.equal(
    session.snapshot().presentation?.fidelity,
    "sanitized_structure",
  );
  assert.equal(
    session
      .snapshot()
      .presentation?.warnings.some((warning) =>
        /scripts/iu.test(warning.message),
      ),
    true,
  );
  const page = await session.read(sectionAnchor(0));
  assert.equal(page.text, "alpha beta");
  assert.equal((await session.search("alpha beta", 10)).length, 1);
  await session.dispose();
});

test("PDF reader streams text and searches beyond the first 500 pages", async () => {
  const pages = Array.from({ length: 501 }, (_, index) =>
    index === 500 ? "needle on final page" : `ordinary page ${index + 1}`,
  );
  const session = await openDocumentReader(
    openInput("long.pdf", buildTextPdf(pages)),
  );
  assert.equal(session.snapshot().pageCount, 501);
  assert.equal((await session.read(pageAnchor(0))).text, "ordinary page 1");
  const matches = await session.search("needle", 1);
  assert.equal(matches.length, 1);
  assert.equal(matches[0]?.anchor.index, 500);
  const interruptedSearch = session.search("not-present-in-document", 1);
  await session.dispose();
  await assert.rejects(
    () => interruptedSearch,
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "disposed",
  );
});

test("PDF page rendering honors a per-render abort signal", async () => {
  const session = await openDocumentReader(
    openInput("abort-render.pdf", buildTextPdf(["render me"])),
  );
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    () =>
      session.renderPdfPage(
        {} as HTMLCanvasElement,
        pageAnchor(0),
        100,
        controller.signal,
      ),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "aborted",
  );
  await session.dispose();
});

test("PDF disposal drains operations but reports worker teardown failure", async () => {
  const session = await openDocumentReader(
    openInput("dispose-failure.pdf", buildTextPdf(["dispose me"])),
  );
  const internals = session as unknown as {
    document: { destroy(): Promise<void> };
  };
  Object.defineProperty(internals.document, "destroy", {
    configurable: true,
    value: async () => {
      throw new Error("worker destroy failed");
    },
  });
  await assert.rejects(
    () => session.dispose(),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "dispose_failed",
  );
  await assert.rejects(
    () => session.dispose(),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "dispose_failed",
  );
});

test("concurrent PDF opens serialize quarantined worker cleanup", async () => {
  let markDestroyStarted!: () => void;
  const destroyStarted = new Promise<void>((resolve) => {
    markDestroyStarted = resolve;
  });
  let releaseFirstDestroy!: () => void;
  const firstDestroyGate = new Promise<void>((resolve) => {
    releaseFirstDestroy = resolve;
  });
  let destroyAttempts = 0;
  let activeDestroys = 0;
  let maxActiveDestroys = 0;
  const fakeDocument = {
    numPages: 1,
    getOutline: async () => {
      throw new Error("outline parse failed");
    },
    destroy: async () => {
      destroyAttempts += 1;
      activeDestroys += 1;
      maxActiveDestroys = Math.max(maxActiveDestroys, activeDestroys);
      try {
        if (destroyAttempts === 1) {
          markDestroyStarted();
          await firstDestroyGate;
          throw new Error("worker cleanup failed");
        }
      } finally {
        activeDestroys -= 1;
      }
    },
  };
  const fakeLoading = {
    promise: Promise.resolve(fakeDocument),
    destroy: async () => undefined,
  };
  const firstOpen = openPdfForTesting(
    "partial-open.pdf",
    encode("%PDF-1.4"),
    "0".repeat(64),
    async () =>
      ({
        GlobalWorkerOptions: { workerSrc: "" },
        getDocument: () => fakeLoading,
      }) as never,
  );
  await destroyStarted;
  let retryLoaderCalls = 0;
  const secondOpen = openPdfForTesting(
    "retry.pdf",
    encode("%PDF-1.4"),
    "1".repeat(64),
    async () => {
      retryLoaderCalls += 1;
      throw new Error("expected retry parse failure");
    },
  );
  const firstCheck = assert.rejects(
    firstOpen,
    (error: unknown) =>
      error instanceof DocumentReaderError &&
      error.code === "dispose_failed" &&
      error.cause instanceof AggregateError &&
      error.cause.errors.some(
        (cause) =>
          cause instanceof Error && cause.message === "outline parse failed",
      ) &&
      error.cause.errors.some(
        (cause) =>
          cause instanceof Error && cause.message === "worker cleanup failed",
      ),
  );
  const secondCheck = assert.rejects(
    secondOpen,
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "invalid_document",
  );
  await Promise.resolve();
  assert.equal(destroyAttempts, 1);
  assert.equal(retryLoaderCalls, 0);
  releaseFirstDestroy();
  await Promise.all([firstCheck, secondCheck]);
  assert.equal(destroyAttempts, 2);
  assert.equal(maxActiveDestroys, 1);
  assert.equal(retryLoaderCalls, 1);
});

test("PDF open admission bounds the serialized loader queue", async () => {
  let markFirstLoaderStarted!: () => void;
  const firstLoaderStarted = new Promise<void>((resolve) => {
    markFirstLoaderStarted = resolve;
  });
  let releaseFirstLoader!: () => void;
  const firstLoaderGate = new Promise<void>((resolve) => {
    releaseFirstLoader = resolve;
  });
  const openings = Array.from(
    { length: DOCUMENT_READER_MAX_SESSIONS },
    (_, index) =>
      openPdfForTesting(
        `queued-${index}.pdf`,
        encode("%PDF-1.4"),
        `${index}`.padStart(64, "0"),
        async () => {
          if (index === 0) {
            markFirstLoaderStarted();
            await firstLoaderGate;
          }
          throw new Error(`expected loader failure ${index}`);
        },
      ),
  );
  await firstLoaderStarted;
  await assert.rejects(
    openPdfForTesting(
      "queue-overflow.pdf",
      encode("%PDF-1.4"),
      "f".repeat(64),
      async () => {
        throw new Error("overflow loader must not start");
      },
    ),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "capacity_reached",
  );

  releaseFirstLoader();
  const results = await Promise.allSettled(openings);
  assert.equal(
    results.every(
      (result) =>
        result.status === "rejected" &&
        result.reason instanceof DocumentReaderError &&
        result.reason.code === "invalid_document",
    ),
    true,
  );
});

test("PDF sessions cap distinct canvas renders and recover settled capacity", async () => {
  const session = await openDocumentReader(
    openInput("bounded-render.pdf", buildTextPdf(["render me"])),
  );
  const canvas = () =>
    ({ getContext: () => null }) as unknown as HTMLCanvasElement;
  const renders = Array.from(
    { length: DOCUMENT_READER_MAX_CONCURRENT_RENDERS },
    () => session.renderPdfPage(canvas(), pageAnchor(0), 100),
  );
  await assert.rejects(
    () => session.renderPdfPage(canvas(), pageAnchor(0), 100),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "capacity_reached",
  );
  await Promise.allSettled(renders);
  await assert.rejects(
    () => session.renderPdfPage(canvas(), pageAnchor(0), 100),
    (error: unknown) =>
      error instanceof DocumentReaderError &&
      error.code === "environment_unavailable",
  );
  await session.dispose();
});

test("PDF sessions bound same-canvas supersede queues", async () => {
  const session = await openDocumentReader(
    openInput("bounded-supersede.pdf", buildTextPdf(["render me"])),
  );
  const canvas = {
    getContext: () => null,
  } as unknown as HTMLCanvasElement;
  const renders = Array.from(
    { length: DOCUMENT_READER_MAX_PENDING_RENDERS },
    () => session.renderPdfPage(canvas, pageAnchor(0), 100),
  );
  await assert.rejects(
    () => session.renderPdfPage(canvas, pageAnchor(0), 100),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "capacity_reached",
  );
  await Promise.allSettled(renders);
  await assert.rejects(
    () => session.renderPdfPage(canvas, pageAnchor(0), 100),
    (error: unknown) =>
      error instanceof DocumentReaderError &&
      error.code === "environment_unavailable",
  );
  await session.dispose();
});

function createDocumentReaderTaskGate(): Readonly<{
  promise: Promise<void>;
  release(): void;
}> {
  let release!: () => void;
  const promise = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { promise, release };
}

test("document-reader task scheduler captures synchronous executor failures and returns to idle", async () => {
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
  const expected = new Error("synchronous reader failure");
  const handle = trackDocumentReaderTask("sync-throw", true, () => {
    throw expected;
  });
  let notifications = 0;
  handle.subscribe(() => {
    throw new Error("observer failure must stay isolated");
  });
  handle.subscribe(() => {
    notifications += 1;
  });

  await assert.rejects(handle.result, (error: unknown) => error === expected);
  assert.equal(handle.snapshot().state, "failed");
  assert.equal(handle.snapshot().cancellable, false);
  assert.equal(notifications, 1);
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
});

test("document-reader task scheduler rejects queue overflow with one stable error", async () => {
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
  const activeGate = createDocumentReaderTaskGate();
  const active = Array.from(
    { length: DOCUMENT_READER_MAX_HEAVY_OPENS },
    (_, index) =>
      trackDocumentReaderTask(`capacity-active-${index}`, true, async () => {
        await activeGate.promise;
        return index;
      }),
  );
  const queued = Array.from(
    { length: DOCUMENT_READER_MAX_PENDING_HEAVY_OPENS },
    (_, index) =>
      trackDocumentReaderTask(
        `capacity-queued-${index}`,
        true,
        async () => index,
      ),
  );
  let overflowExecutorCalls = 0;
  const overflow = Array.from({ length: 2 }, (_, index) =>
    trackDocumentReaderTask(`capacity-overflow-${index}`, true, async () => {
      overflowExecutorCalls += 1;
      return index;
    }),
  );

  try {
    assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
      activeHeavyOpens: DOCUMENT_READER_MAX_HEAVY_OPENS,
      pendingHeavyOpens: DOCUMENT_READER_MAX_PENDING_HEAVY_OPENS,
    });
    for (const handle of overflow) {
      assert.deepEqual(
        {
          state: handle.snapshot().state,
          queuePosition: handle.snapshot().queuePosition,
          cancellable: handle.snapshot().cancellable,
        },
        { state: "failed", queuePosition: null, cancellable: false },
      );
      await assert.rejects(
        handle.result,
        (error: unknown) =>
          error instanceof Error &&
          error.message === "document_reader.open_queue_full",
      );
    }
    assert.equal(overflowExecutorCalls, 0);
  } finally {
    activeGate.release();
    await Promise.allSettled([
      ...active.map((handle) => handle.result),
      ...queued.map((handle) => handle.result),
    ]);
  }

  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
});

test("document-reader task scheduler makes cancellation win a completion race", async () => {
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
  let lateReport!: (progress: DocumentReaderTaskProgress) => void;
  const handle = trackDocumentReaderTask(
    "cancel-race",
    true,
    ({ signal, report }) => {
      lateReport = report;
      return new Promise<string>((_resolve, reject) => {
        signal.addEventListener(
          "abort",
          () => reject(new Error("executor-specific abort failure")),
          { once: true },
        );
      });
    },
  );
  let notifications = 0;
  handle.subscribe(() => {
    notifications += 1;
  });

  handle.cancel();
  await assert.rejects(
    handle.result,
    (error: unknown) =>
      error instanceof DOMException &&
      error.name === "AbortError" &&
      error.message === "The reader operation was cancelled.",
  );
  lateReport({ phase: "parsing", completedUnits: 1, totalUnits: 1 });
  await Promise.resolve();
  assert.equal(handle.snapshot().state, "cancelled");
  assert.equal(notifications, 1);
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
});

test("document-reader task scheduler watchdog aborts stalling work and clears observers and timers", async () => {
  const originalSetTimeout = globalThis.setTimeout;
  const originalClearTimeout = globalThis.clearTimeout;
  const scheduled: Array<{
    handle: ReturnType<typeof globalThis.setTimeout>;
    callback: () => void;
  }> = [];
  const cleared: ReturnType<typeof globalThis.setTimeout>[] = [];
  let nextTimer = 1;
  let handle: DocumentReaderTaskHandle<string> | null = null;
  let lateReport: (progress: DocumentReaderTaskProgress) => void = () => {
    throw new Error("watchdog executor did not expose progress reporting");
  };
  let notifications = 0;

  try {
    globalThis.setTimeout = ((
      callback: (...args: unknown[]) => void,
      _delay?: number,
      ...args: unknown[]
    ) => {
      const timerHandle = nextTimer as unknown as ReturnType<
        typeof globalThis.setTimeout
      >;
      nextTimer += 1;
      scheduled.push({
        handle: timerHandle,
        callback: () => callback(...args),
      });
      return timerHandle;
    }) as unknown as typeof globalThis.setTimeout;
    globalThis.clearTimeout = ((
      timerHandle?: ReturnType<typeof globalThis.setTimeout>,
    ) => {
      if (timerHandle !== undefined) cleared.push(timerHandle);
    }) as typeof globalThis.clearTimeout;

    handle = trackDocumentReaderTask(
      "watchdog",
      false,
      ({ signal, report }) => {
        lateReport = report;
        report({ phase: "decompressing", completedUnits: 1, totalUnits: 2 });
        return new Promise<string>((_resolve, reject) => {
          signal.addEventListener("abort", () => reject(signal.reason), {
            once: true,
          });
        });
      },
    );
    handle.subscribe(() => {
      notifications += 1;
    });
    assert.equal(scheduled.length, 2);
    assert.deepEqual(cleared, [scheduled[0]?.handle]);
    scheduled[1]?.callback();
    assert.equal(handle.snapshot().state, "cancelled");
    assert.deepEqual(cleared, [scheduled[0]?.handle, scheduled[1]?.handle]);
  } finally {
    globalThis.setTimeout = originalSetTimeout;
    globalThis.clearTimeout = originalClearTimeout;
  }

  assert.ok(handle !== null);
  await assert.rejects(
    handle.result,
    (error: unknown) =>
      error instanceof Error &&
      error.message === "document_reader.phase_stalled",
  );
  lateReport({ phase: "indexing", completedUnits: 2, totalUnits: 2 });
  assert.equal(notifications, 1);
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
});

test("document-reader task scheduler rotates fairly across queued owners", async () => {
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
  const firstBlocker = createDocumentReaderTaskGate();
  const secondBlocker = createDocumentReaderTaskGate();
  const blockers = [
    trackDocumentReaderTask("blocker", true, async () => {
      await firstBlocker.promise;
    }),
    trackDocumentReaderTask("owner-a", true, async () => {
      await secondBlocker.promise;
    }),
  ];
  const specifications = [
    ["owner-a", "a-1"],
    ["owner-a", "a-2"],
    ["owner-b", "b-1"],
    ["owner-b", "b-2"],
    ["owner-c", "c-1"],
  ] as const;
  const gates = new Map(
    specifications.map(([, label]) => [label, createDocumentReaderTaskGate()]),
  );
  const dispatches = specifications.map(() => createDocumentReaderTaskGate());
  const started: string[] = [];
  const queued = specifications.map(([ownerKey, label]) =>
    trackDocumentReaderTask(ownerKey, true, async () => {
      const dispatchIndex = started.length;
      started.push(label);
      dispatches[dispatchIndex]?.release();
      await gates.get(label)?.promise;
      return label;
    }),
  );

  try {
    assert.deepEqual(
      queued.map((handle) => handle.snapshot().queuePosition),
      [2, 5, 1, 4, 3],
    );
    firstBlocker.release();
    await dispatches[0]?.promise;
    assert.deepEqual(started, ["b-1"]);
    gates.get("b-1")?.release();
    await dispatches[1]?.promise;
    assert.deepEqual(started, ["b-1", "a-1"]);
    gates.get("a-1")?.release();
    await dispatches[2]?.promise;
    assert.deepEqual(started, ["b-1", "a-1", "c-1"]);
  } finally {
    firstBlocker.release();
    secondBlocker.release();
    for (const gate of gates.values()) gate.release();
    await Promise.allSettled([
      ...blockers.map((handle) => handle.result),
      ...queued.map((handle) => handle.result),
    ]);
  }

  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
});
