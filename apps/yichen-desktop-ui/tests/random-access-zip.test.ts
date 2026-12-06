import assert from "node:assert/strict";
import test from "node:test";

import JSZip from "jszip";

import {
  openRandomAccessZip,
  RandomAccessZipError,
} from "../src/tools/document-reader/random-access-zip.js";
import type { SystemFileByteSource } from "../src/tools/system-file-picker.js";

type TestByteSource = Readonly<{
  source: SystemFileByteSource;
  requests: Array<Readonly<{ offset: number; length: number }>>;
  blockNextRead(): Promise<void>;
}>;

test("random-access ZIP opens metadata without materializing entries", async () => {
  const payload = new Uint8Array(2 * 1024 * 1024);
  for (let index = 0; index < payload.length; index += 1) {
    payload[index] = index % 251;
  }
  const bytes = await zipBytes(
    [
      ["book/page-001.bin", payload],
      ["book/title.txt", "Example"],
    ],
    "STORE",
  );
  const fixture = byteSource(bytes);
  const archive = await openRandomAccessZip(fixture.source);
  const bytesReadAtOpen = fixture.requests.reduce(
    (total, request) => total + request.length,
    0,
  );

  assert.ok(bytesReadAtOpen < bytes.byteLength / 4);
  assert.ok(
    fixture.requests.every(
      (request) => request.length <= fixture.source.maxRangeBytes,
    ),
  );
  const page = archive.entries.find(
    (entry) => entry.path === "book/page-001.bin",
  );
  assert.ok(page);
  assert.deepEqual(await archive.readEntry(page.id), payload);
  await archive.close();
  await archive.close();
  await assert.rejects(
    () => archive.readEntry(page.id),
    (error: unknown) => zipErrorCode(error) === "closed",
  );
});

test("random-access ZIP extracts deflated entries with signature checks", async () => {
  const payload = new Uint8Array(64 * 1024);
  let value = 0x12345678;
  for (let index = 0; index < payload.length; index += 1) {
    value = (Math.imul(value, 1_664_525) + 1_013_904_223) >>> 0;
    payload[index] = value & 0xff;
  }
  const bytes = await zipBytes([["chapter.bin", payload]], "DEFLATE");
  const archive = await openRandomAccessZip(byteSource(bytes).source);
  const chapter = archive.entries.find((entry) => entry.path === "chapter.bin");
  assert.ok(chapter);
  assert.deepEqual(await archive.readEntry(chapter.id), payload);
  await archive.close();
});

test("ZIP worker opt-out preserves deflate, CRC, traversal and expansion checks", async () => {
  for (const strategy of [undefined, false]) {
    const options = strategy === undefined ? {} : { useWebWorkers: strategy };
    const payload = "Native bounded ZIP extraction";
    const deflated = await zipBytes([["entry.txt", payload]], "DEFLATE");
    const archive = await openRandomAccessZip(
      byteSource(deflated).source,
      options,
    );
    const entry = archive.entries.find((item) => item.path === "entry.txt");
    assert.ok(entry);
    assert.equal(
      new TextDecoder().decode(await archive.readEntry(entry.id)),
      payload,
    );
    await archive.close();
    const traversing = new JSZip();
    traversing.file("../outside.txt", "unsafe");
    await assert.rejects(
      openRandomAccessZip(
        byteSource(await generateZip(traversing)).source,
        options,
      ),
      (error) => zipErrorCode(error) === "unsafe_path",
    );
    const compressed = await zipBytes(
      [["large.txt", new Uint8Array(64 * 1024)]],
      "DEFLATE",
    );
    await assert.rejects(
      openRandomAccessZip(byteSource(compressed).source, {
        ...options,
        maxCompressionRatio: 10,
      }),
      (error) => zipErrorCode(error) === "compression_ratio_exceeded",
    );
    const corrupt = await zipBytes(
      [["crc.txt", "CRC must be checked"]],
      "STORE",
    );
    const header = new DataView(
        corrupt.buffer,
        corrupt.byteOffset,
        corrupt.byteLength,
      ),
      offset = 30 + header.getUint16(26, true) + header.getUint16(28, true);
    corrupt[offset] = (corrupt[offset] ?? 0) ^ 1;
    const damaged = await openRandomAccessZip(
      byteSource(corrupt).source,
      options,
    );
    const damagedEntry = damaged.entries.find(
      (item) => item.path === "crc.txt",
    );
    assert.ok(damagedEntry);
    await assert.rejects(
      damaged.readEntry(damagedEntry.id),
      (error) => zipErrorCode(error) === "extraction_failed",
    );
    await damaged.close();
  }
});

test("random-access ZIP rejects traversing paths and symbolic links", async () => {
  const traversing = new JSZip();
  traversing.file("../outside.txt", "unsafe");
  const traversingBytes = await generateZip(traversing);
  await assert.rejects(
    () => openRandomAccessZip(byteSource(traversingBytes).source),
    (error: unknown) => zipErrorCode(error) === "unsafe_path",
  );

  const symbolic = new JSZip();
  symbolic.file("book/link", "target", { unixPermissions: 0o120777 });
  const symbolicBytes = await symbolic.generateAsync({
    type: "uint8array",
    compression: "STORE",
    platform: "UNIX",
  });
  await assert.rejects(
    () => openRandomAccessZip(byteSource(symbolicBytes).source),
    (error: unknown) => zipErrorCode(error) === "unsafe_path",
  );
});

test("random-access ZIP enforces entry, expanded-size, and ratio limits", async () => {
  const many = await zipBytes(
    [
      ["a.txt", "a"],
      ["b.txt", "b"],
      ["c.txt", "c"],
    ],
    "STORE",
  );
  await assert.rejects(
    () => openRandomAccessZip(byteSource(many).source, { maxEntries: 2 }),
    (error: unknown) => zipErrorCode(error) === "entry_limit_exceeded",
  );

  const expanded = await zipBytes(
    [
      ["a.txt", "1234"],
      ["b.txt", "5678"],
    ],
    "STORE",
  );
  await assert.rejects(
    () =>
      openRandomAccessZip(byteSource(expanded).source, { maxTotalBytes: 7 }),
    (error: unknown) => zipErrorCode(error) === "expanded_size_exceeded",
  );

  const compressed = await zipBytes(
    [["large.txt", new Uint8Array(64 * 1024)]],
    "DEFLATE",
  );
  await assert.rejects(
    () =>
      openRandomAccessZip(byteSource(compressed).source, {
        maxCompressionRatio: 10,
      }),
    (error: unknown) => zipErrorCode(error) === "compression_ratio_exceeded",
  );
});

test("random-access ZIP propagates AbortSignal while extracting", async () => {
  const bytes = await zipBytes(
    [["page.bin", new Uint8Array(512 * 1024).fill(7)]],
    "STORE",
  );
  const fixture = byteSource(bytes);
  const archive = await openRandomAccessZip(fixture.source);
  const page = archive.entries.find((entry) => entry.path === "page.bin");
  assert.ok(page);
  const blocked = fixture.blockNextRead();
  const controller = new AbortController();
  const extraction = archive.readEntry(page.id, { signal: controller.signal });
  await blocked;
  controller.abort();
  await assert.rejects(
    () => extraction,
    (error: unknown) =>
      error instanceof DOMException && error.name === "AbortError",
  );
  await archive.close();

  const alreadyAborted = new AbortController();
  alreadyAborted.abort();
  const untouched = byteSource(bytes);
  await assert.rejects(
    () =>
      openRandomAccessZip(untouched.source, { signal: alreadyAborted.signal }),
    (error: unknown) =>
      error instanceof DOMException && error.name === "AbortError",
  );
  assert.equal(untouched.requests.length, 0);
});

function byteSource(bytes: Uint8Array): TestByteSource {
  const requests: Array<Readonly<{ offset: number; length: number }>> = [];
  let block = false;
  let started: (() => void) | null = null;
  const source: SystemFileByteSource = Object.freeze({
    sizeBytes: bytes.byteLength,
    maxRangeBytes: 64 * 1024,
    readRange: async (offset, length, options = {}) => {
      requests.push({ offset, length });
      if (block) {
        block = false;
        started?.();
        await new Promise<void>((_resolve, reject) => {
          if (options.signal?.aborted === true) {
            reject(new DOMException("aborted", "AbortError"));
            return;
          }
          options.signal?.addEventListener(
            "abort",
            () => reject(new DOMException("aborted", "AbortError")),
            { once: true },
          );
        });
      }
      if (options.signal?.aborted === true) {
        throw new DOMException("aborted", "AbortError");
      }
      return bytes.slice(offset, offset + length);
    },
  });
  return {
    source,
    requests,
    blockNextRead: () => {
      block = true;
      return new Promise<void>((resolve) => {
        started = resolve;
      });
    },
  };
}

async function zipBytes(
  entries: ReadonlyArray<readonly [string, string | Uint8Array]>,
  compression: "DEFLATE" | "STORE",
): Promise<Uint8Array> {
  const zip = new JSZip();
  for (const [path, value] of entries) zip.file(path, value);
  return generateZip(zip, compression);
}

function generateZip(
  zip: JSZip,
  compression: "DEFLATE" | "STORE" = "STORE",
): Promise<Uint8Array> {
  return zip.generateAsync({ type: "uint8array", compression });
}

function zipErrorCode(error: unknown): string | null {
  return error instanceof RandomAccessZipError ? error.code : null;
}
