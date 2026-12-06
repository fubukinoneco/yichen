import assert from "node:assert/strict";
import test from "node:test";

import JSZip from "jszip";
import {
  openPdfForTesting,
  openPdfSourceForTesting,
} from "../src/tools/document-reader/document-reader.js";
import { documentReaderTaskSchedulerSnapshot } from "../src/tools/document-reader/document-reader-task.js";
import {
  type DocumentReaderByteSource,
  DocumentReaderError,
  openDocumentReader,
  openDocumentReaderSource,
  sectionAnchor,
} from "../src/tools/document-reader/index.js";

const encode = (value: string) => new TextEncoder().encode(value);

test("ranged EPUB reuses spine parsing and releases archive ownership before returning", async () => {
  const normalizedChapter = "OPS/caf\u00e9.xhtml";
  const decomposedChapter = "OPS/cafe\u0301.xhtml";
  const bytes = await zipBytes([
    ["mimetype", "application/epub+zip"],
    ["META-INF/container.xml", "TEST_CONTAINER"],
    ["OPS/package.opf", "TEST_PACKAGE"],
    [decomposedChapter, "<h1>Chapter</h1><p>Hello EPUB</p>"],
  ]);
  const fixture = byteSource(bytes);
  const originalDomParser = globalThis.DOMParser;
  globalThis.DOMParser = testDomParser("OPS/package.opf", decomposedChapter);
  try {
    const session = await openDocumentReaderSource({
      operation: "open_source",
      source: fixture.source,
      source_name: "book.epub",
      mime_type: "application/epub+zip",
    });
    assert.equal(fixture.closeCalls, 1);
    assert.equal(session.snapshot().format, "epub");
    assert.equal(session.snapshot().pageCount, 1);
    assert.match((await session.read(sectionAnchor(0))).text, /Hello EPUB/u);
    assert.equal(
      fixture.requests.some((request) => request.length === bytes.byteLength),
      true,
    );
    assert.equal(normalizedChapter, decomposedChapter.normalize("NFC"));
    await session.dispose();
    assert.equal(fixture.closeCalls, 1);
  } finally {
    globalThis.DOMParser = originalDomParser;
  }
});

test("ranged CBZ opens lazily, naturally sorts, bounds its URL LRU, and disposes once", async () => {
  const pages = Array.from({ length: 10 }, (_, index) => {
    const pageNumber = index === 0 ? 10 : index;
    return [`book/page-${pageNumber}.png`, pngBytes(64 + index)] as const;
  });
  const bytes = await zipBytes(pages);
  const fixture = byteSource(bytes, { maxRangeBytes: 2 * 1024 * 1024 });
  await withObjectUrlSpies(async ({ created, revoked }) => {
    const session = await openDocumentReaderSource({
      operation: "open_source",
      source: fixture.source,
      source_name: "pages.cbz",
      mime_type: "application/vnd.comicbook+zip",
    });
    assert.equal(fixture.closeCalls, 0);
    assert.equal(created.length, 0);
    assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
      activeHeavyOpens: 0,
      pendingHeavyOpens: 0,
    });
    const snapshot = session.snapshot();
    assert.equal(snapshot.pageCount, 10);
    assert.equal(snapshot.outline[0]?.label, "book/page-1.png");
    assert.equal(snapshot.outline[9]?.label, "book/page-10.png");

    for (let index = 0; index < snapshot.pageCount; index += 1) {
      const page = await session.read(sectionAnchor(index));
      assert.equal(page.imageUrl, `blob:test-${index + 1}`);
    }
    assert.equal(created.length, 10);
    assert.equal(revoked.length, 2);
    await session.dispose();
    await session.dispose();
    assert.equal(fixture.closeCalls, 1);
    assert.deepEqual(new Set(revoked), new Set(created));
    await assert.rejects(
      () => session.read(sectionAnchor(0)),
      (error: unknown) => readerErrorCode(error) === "disposed",
    );
  });
});

test("ranged CBZ page reads honor caller cancellation and session disposal", {
  timeout: 10_000,
}, async () => {
  const bytes = await zipBytes([["page.png", pngBytes(512 * 1024)]]);

  const callerFixture = byteSource(bytes);
  const callerSession = await openDocumentReaderSource({
    operation: "open_source",
    source: callerFixture.source,
    source_name: "caller.cbz",
    mime_type: null,
  });
  const callerBlocked = callerFixture.blockNextRead();
  const callerController = new AbortController();
  const callerRead = callerSession.read(
    sectionAnchor(0),
    callerController.signal,
  );
  await callerBlocked;
  callerController.abort();
  await assert.rejects(
    callerRead,
    (error: unknown) => readerErrorCode(error) === "aborted",
  );
  await callerSession.dispose();
  assert.equal(callerFixture.closeCalls, 1);

  const disposeFixture = byteSource(bytes);
  const disposeSession = await openDocumentReaderSource({
    operation: "open_source",
    source: disposeFixture.source,
    source_name: "dispose.cbz",
    mime_type: null,
  });
  const disposeBlocked = disposeFixture.blockNextRead();
  const pendingRead = disposeSession.read(sectionAnchor(0));
  await disposeBlocked;
  const disposal = disposeSession.dispose();
  await assert.rejects(
    pendingRead,
    (error: unknown) => readerErrorCode(error) === "disposed",
  );
  await disposal;
  assert.equal(disposeFixture.closeCalls, 1);
  assert.deepEqual(documentReaderTaskSchedulerSnapshot(), {
    activeHeavyOpens: 0,
    pendingHeavyOpens: 0,
  });
});

test("ranged archive failures close the source and preserve cleanup failures", async () => {
  const bytes = await zipBytes([["notes.txt", "not an image"]]);
  const fixture = byteSource(bytes);
  await assert.rejects(
    () =>
      openDocumentReaderSource({
        operation: "open_source",
        source: fixture.source,
        source_name: "invalid.cbz",
        mime_type: null,
      }),
    (error: unknown) => readerErrorCode(error) === "invalid_document",
  );
  assert.equal(fixture.closeCalls, 1);

  const closeFailure = new Error("source close failed");
  const failingFixture = byteSource(bytes, { closeFailure });
  await assert.rejects(
    () =>
      openDocumentReaderSource({
        operation: "open_source",
        source: failingFixture.source,
        source_name: "cleanup.cbz",
        mime_type: null,
      }),
    (error: unknown) =>
      error instanceof DocumentReaderError &&
      error.code === "dispose_failed" &&
      error.cause instanceof AggregateError &&
      error.cause.errors.some(
        (cause) =>
          cause instanceof DocumentReaderError &&
          cause.code === "invalid_document",
      ) &&
      error.cause.errors.includes(closeFailure),
  );
  assert.equal(failingFixture.closeCalls, 1);

  const disposeCloseFailure = new Error("session source close failed");
  const disposeFixture = byteSource(
    await zipBytes([["page.png", pngBytes(64)]]),
    { closeFailure: disposeCloseFailure },
  );
  const session = await openDocumentReaderSource({
    operation: "open_source",
    source: disposeFixture.source,
    source_name: "dispose-failure.cbz",
    mime_type: null,
  });
  const firstDisposal = session.dispose();
  const secondDisposal = session.dispose();
  assert.equal(firstDisposal, secondDisposal);
  await assert.rejects(
    firstDisposal,
    (error: unknown) =>
      error instanceof DocumentReaderError &&
      error.code === "dispose_failed" &&
      error.cause instanceof AggregateError &&
      error.cause.errors.includes(disposeCloseFailure),
  );
  await assert.rejects(secondDisposal);
  assert.equal(disposeFixture.closeCalls, 1);
});

test("lazy CBZ verifies page content before creating an object URL", async () => {
  const bytes = await zipBytes([["page.png", "not actually a PNG"]]);
  const fixture = byteSource(bytes);
  await withObjectUrlSpies(async ({ created, revoked }) => {
    const session = await openDocumentReaderSource({
      operation: "open_source",
      source: fixture.source,
      source_name: "spoofed.cbz",
      mime_type: null,
    });
    await assert.rejects(
      () => session.read(sectionAnchor(0)),
      (error: unknown) => readerErrorCode(error) === "invalid_document",
    );
    assert.deepEqual(created, []);
    assert.deepEqual(revoked, []);
    await session.dispose();
    assert.equal(fixture.closeCalls, 1);
  });
});

test("small image paths use content MIME and reject disguised non-images", async () => {
  await withObjectUrlSpies(async ({ created, mimeTypes, revoked }) => {
    const image = await openDocumentReader({
      operation: "open",
      source_bytes: pngBytes(64),
      source_name: "mismatch.jpg",
      mime_type: null,
    });
    assert.equal((await image.read(sectionAnchor(0))).imageUrl, "blob:test-1");
    assert.equal(mimeTypes[0], "image/png");
    await image.dispose();

    const archiveBytes = await zipBytes([["page.jpg", pngBytes(64)]]);
    const archive = await openDocumentReader({
      operation: "open",
      source_bytes: archiveBytes,
      source_name: "small.cbz",
      mime_type: null,
    });
    assert.equal(
      (await archive.read(sectionAnchor(0))).imageUrl,
      "blob:test-2",
    );
    assert.equal(mimeTypes[1], "image/png");
    await archive.dispose();

    const avif = await openDocumentReader({
      operation: "open",
      source_bytes: compatibleBrandAvifBytes(),
      source_name: "compatible.avif",
      mime_type: null,
    });
    assert.equal((await avif.read(sectionAnchor(0))).imageUrl, "blob:test-3");
    assert.equal(mimeTypes[2], "image/avif");
    await avif.dispose();
    assert.equal(created.length, 3);

    await assert.rejects(
      () =>
        openDocumentReader({
          operation: "open",
          source_bytes: encode("<svg xmlns='http://www.w3.org/2000/svg'/>"),
          source_name: "disguised.png",
          mime_type: "image/png",
        }),
      (error: unknown) => readerErrorCode(error) === "unsupported_format",
    );
    const spoofedArchive = await zipBytes([["page.png", "not a PNG"]]);
    const spoofedSession = await openDocumentReader({
      operation: "open",
      source_bytes: spoofedArchive,
      source_name: "spoofed-small.cbz",
      mime_type: null,
    });
    await assert.rejects(
      () => spoofedSession.read(sectionAnchor(0)),
      (error: unknown) => readerErrorCode(error) === "invalid_document",
    );
    await spoofedSession.dispose();
    assert.equal(created.length, 3);
    assert.equal(revoked.length, 3);
  });
});

test("ranged PDF disposal destroys PDF.js before closing its source", async () => {
  const destroyGate = deferred<void>();
  const destroyStarted = deferred<void>();
  const fixture = byteSource(encode("%PDF-1.4"));
  const fakeDocument = {
    numPages: 1,
    getOutline: async () => null,
    destroy: async () => {
      destroyStarted.resolve(undefined);
      await destroyGate.promise;
    },
  };
  class FakeRangeTransport {
    onDataRange(): void {}
    onDataProgress(): void {}
  }
  const session = await openPdfSourceForTesting(
    "ordered.pdf",
    fixture.source,
    "a".repeat(64),
    new AbortController().signal,
    async () =>
      ({
        GlobalWorkerOptions: { workerSrc: "" },
        PDFDataRangeTransport: FakeRangeTransport,
        getDocument: () => ({
          promise: Promise.resolve(fakeDocument),
          destroy: async () => undefined,
        }),
      }) as never,
  );
  const disposal = session.dispose();
  await destroyStarted.promise;
  assert.equal(fixture.closeCalls, 0);
  destroyGate.resolve(undefined);
  await disposal;
  assert.equal(fixture.closeCalls, 1);
});

test("ranged document hashing caps reads even when a source advertises huge ranges", async () => {
  const bytes = new Uint8Array(2 * 1024 * 1024 + 17);
  bytes.set(encode("%PDF-1.4\n"));
  const fixture = byteSource(bytes, { maxRangeBytes: bytes.byteLength });
  await assert.rejects(
    () =>
      openDocumentReaderSource({
        operation: "open_source",
        source: fixture.source,
        source_name: "invalid-large-range.pdf",
        mime_type: "application/pdf",
      }),
    (error: unknown) => readerErrorCode(error) === "invalid_document",
  );
  assert.equal(
    fixture.requests.every((request) => request.length <= 1024 * 1024),
    true,
  );
  assert.equal(fixture.closeCalls, 1);
});

test("small PDF cancellation destroys the pending PDF.js loading task", async () => {
  const loadingStarted = deferred<void>();
  let destroyCalls = 0;
  const controller = new AbortController();
  const opening = openPdfForTesting(
    "cancel.pdf",
    encode("%PDF-1.4"),
    "b".repeat(64),
    async () => {
      return {
        GlobalWorkerOptions: { workerSrc: "" },
        getDocument: () => {
          loadingStarted.resolve(undefined);
          return {
            promise: new Promise<never>(() => undefined),
            destroy: async () => {
              destroyCalls += 1;
            },
          };
        },
      } as never;
    },
    controller.signal,
  );
  await loadingStarted.promise;
  controller.abort();
  await assert.rejects(
    opening,
    (error: unknown) => readerErrorCode(error) === "aborted",
  );
  assert.equal(destroyCalls, 1);
});

type ByteSourceFixture = Readonly<{
  source: DocumentReaderByteSource;
  requests: Array<Readonly<{ offset: number; length: number }>>;
  readonly closeCalls: number;
  blockNextRead(): Promise<void>;
}>;

function byteSource(
  bytes: Uint8Array,
  options: Readonly<{
    maxRangeBytes?: number;
    closeFailure?: Error;
  }> = {},
): ByteSourceFixture {
  const requests: Array<Readonly<{ offset: number; length: number }>> = [];
  let closeCalls = 0;
  let block = false;
  let markBlocked: (() => void) | null = null;
  const source: DocumentReaderByteSource = Object.freeze({
    sizeBytes: bytes.byteLength,
    maxRangeBytes: options.maxRangeBytes ?? 64 * 1024,
    readRange: async (offset, length, rangeOptions = {}) => {
      requests.push({ offset, length });
      if (block) {
        block = false;
        markBlocked?.();
        await new Promise<never>((_resolve, reject) => {
          const abort = () =>
            reject(new DOMException("blocked read aborted", "AbortError"));
          rangeOptions.signal?.addEventListener("abort", abort, { once: true });
          if (rangeOptions.signal?.aborted === true) abort();
        });
      }
      if (rangeOptions.signal?.aborted === true) {
        throw new DOMException("read aborted", "AbortError");
      }
      return bytes.slice(offset, offset + length);
    },
    close: async () => {
      closeCalls += 1;
      if (options.closeFailure !== undefined) throw options.closeFailure;
    },
  });
  return {
    source,
    requests,
    get closeCalls() {
      return closeCalls;
    },
    blockNextRead: () => {
      block = true;
      return new Promise<void>((resolve) => {
        markBlocked = resolve;
      });
    },
  };
}

function pngBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(Math.max(length, 8));
  bytes.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  for (let index = 8; index < bytes.length; index += 1) {
    bytes[index] = (index * 37) % 251;
  }
  return bytes;
}

function compatibleBrandAvifBytes(): Uint8Array {
  const bytes = new Uint8Array(24);
  bytes.set(encode("ftyp"), 4);
  bytes.set(encode("mif1"), 8);
  bytes.set(encode("avif"), 16);
  return bytes;
}

async function zipBytes(
  entries: ReadonlyArray<readonly [string, string | Uint8Array]>,
): Promise<Uint8Array> {
  const zip = new JSZip();
  for (const [path, value] of entries) zip.file(path, value);
  return zip.generateAsync({ type: "uint8array", compression: "STORE" });
}

function readerErrorCode(error: unknown): string | null {
  return error instanceof DocumentReaderError ? error.code : null;
}

function deferred<T>(): Readonly<{
  promise: Promise<T>;
  resolve(value: T extends void ? undefined : T): void;
}> {
  let resolvePromise!: (value: T) => void;
  const promise = new Promise<T>((resolve) => {
    resolvePromise = resolve;
  });
  return {
    promise,
    resolve: (value) => resolvePromise(value as T),
  };
}

async function withObjectUrlSpies<T>(
  run: (
    state: Readonly<{
      created: string[];
      mimeTypes: string[];
      revoked: string[];
    }>,
  ) => Promise<T>,
): Promise<T> {
  const originalCreate = Object.getOwnPropertyDescriptor(
    URL,
    "createObjectURL",
  );
  const originalRevoke = Object.getOwnPropertyDescriptor(
    URL,
    "revokeObjectURL",
  );
  const created: string[] = [];
  const mimeTypes: string[] = [];
  const revoked: string[] = [];
  Object.defineProperty(URL, "createObjectURL", {
    configurable: true,
    value: (blob: Blob) => {
      const url = `blob:test-${created.length + 1}`;
      created.push(url);
      mimeTypes.push(blob.type);
      return url;
    },
  });
  Object.defineProperty(URL, "revokeObjectURL", {
    configurable: true,
    value: (url: string) => revoked.push(url),
  });
  try {
    return await run({ created, mimeTypes, revoked });
  } finally {
    if (originalCreate === undefined) {
      Reflect.deleteProperty(URL, "createObjectURL");
    } else Object.defineProperty(URL, "createObjectURL", originalCreate);
    if (originalRevoke === undefined) {
      Reflect.deleteProperty(URL, "revokeObjectURL");
    } else Object.defineProperty(URL, "revokeObjectURL", originalRevoke);
  }
}

function testDomParser(
  packagePath: string,
  chapterHref: string,
): typeof DOMParser {
  const node = (attributes: Readonly<Record<string, string>>) => ({
    getAttribute: (name: string) => attributes[name] ?? null,
  });
  return class {
    parseFromString(value: string, type: DOMParserSupportedType): Document {
      if (type === "text/html") {
        const textContent = value.replace(/<[^>]*>/gu, " ");
        return {
          body: {
            querySelector: () => null,
            querySelectorAll: () => [],
            textContent,
          },
          createTextNode: () => ({}),
        } as unknown as Document;
      }
      const containerRoot = node({ "full-path": packagePath });
      const manifestItem = node({
        id: "chapter",
        href: chapterHref.slice(chapterHref.lastIndexOf("/") + 1),
        "media-type": "application/xhtml+xml",
      });
      const spineItem = node({ idref: "chapter" });
      return {
        querySelector: (selector: string) => {
          if (selector === "parsererror") return null;
          if (selector === "rootfile" && value === "TEST_CONTAINER") {
            return containerRoot;
          }
          return null;
        },
        querySelectorAll: (selector: string) => {
          if (value !== "TEST_PACKAGE") return [];
          if (selector === "manifest > item") return [manifestItem];
          if (selector === "spine > itemref") return [spineItem];
          return [];
        },
        getElementsByTagNameNS: () => [],
      } as unknown as Document;
    }
  } as unknown as typeof DOMParser;
}
