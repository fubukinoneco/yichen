import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { CommandEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import { requireStandardDocumentIoTool as requireComponentDocumentIo } from "../src/components/component-standard-tools/document-io.js";
import {
  DocumentIoError,
  exportPdfPages,
  PDF_EXPORT_MAX_BYTES,
  PDF_EXPORT_MAX_PAGES,
  type DocumentPdfExportOptions,
  type DocumentPdfPageInput,
} from "../src/tools/document-io/index.js";
import { requireStandardDocumentIoTool } from "../src/tools/standard-tools/document-io.js";

const png = Uint8Array.from(Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
  "base64",
));
const pdf = new TextEncoder().encode("%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n");
const page = (pngBytes: Uint8Array = png): DocumentPdfPageInput => ({
  pngBytes,
  widthPoints: 595.2755905511812,
  heightPoints: 841.8897637795276,
});

type Payload = {
  contract_version: number;
  pages: { png_base64: string; width_points: number; height_points: number }[];
  component_scope?: { component_id: string; instance_id: string };
};

function response(bytes = pdf, pageCount = 1) {
  return {
    contract_version: 1,
    pdf_base64: Buffer.from(bytes).toString("base64"),
    byte_length: bytes.byteLength,
    page_count: pageCount,
  };
}

async function withNativeExport(
  handle: (request: CommandEnvelope<Payload>) => unknown | Promise<unknown>,
  operation: () => void | Promise<void>,
): Promise<void> {
  const before = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: { crypto: globalThis.crypto },
  });
  try {
    mockIPC(async (command, input) => {
      assert.equal(command, "document_io_export_pdf_pages");
      const request = (input as { request: CommandEnvelope<Payload> }).request;
      assert.equal(request.command, "document_io.export_pdf_pages");
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: { status: "succeeded", data: await handle(request) },
      };
    });
    await operation();
  } finally {
    clearMocks();
    if (before) Object.defineProperty(globalThis, "window", before);
    else Reflect.deleteProperty(globalThis, "window");
  }
}

function hasIoCode(code: DocumentIoError["code"]) {
  return (error: unknown): boolean => {
    assert.ok(error instanceof DocumentIoError);
    assert.equal(error.code, code);
    return true;
  };
}

test("shared PDF export uses the byte-only native command and returns owned PDF bytes", async () => {
  const source = page();
  const original = Uint8Array.from(source.pngBytes);
  const calls: CommandEnvelope<Payload>[] = [];
  let callbackCalls = 0;
  const untrustedOptions = {
    component_scope: { component_id: "forged", instance_id: "forged" },
    invoke: () => { callbackCalls += 1; },
  } as unknown as DocumentPdfExportOptions;
  await withNativeExport((request) => {
    calls.push(request);
    return response();
  }, async () => {
    const tool = requireStandardDocumentIoTool();
    assert.equal(tool.exportPdfPages, exportPdfPages);
    assert.equal("exportComponentPdfPages" in tool, false);
    const exported = await tool.exportPdfPages([source], untrustedOptions);
    assert.deepEqual(exported, {
      format: "pdf", bytes: pdf, mimeType: "application/pdf",
      fileExtension: "pdf", pageCount: 1,
    });
    assert.notEqual(exported.bytes, pdf);
  });
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0]?.payload, {
    contract_version: 1,
    pages: [{
      png_base64: Buffer.from(png).toString("base64"),
      width_points: source.widthPoints,
      height_points: source.heightPoints,
    }],
  });
  assert.deepEqual(source.pngBytes, original);
  assert.equal(callbackCalls, 0);
});

test("PDF PNG encoding preserves byte offsets and multi-chunk data", async () => {
  const container = new Uint8Array(24_576 * 2 + 41);
  const bytes = container.subarray(17, container.length - 9);
  bytes.set(png);
  bytes[bytes.length - 1] = 255;
  await withNativeExport((request) => {
    assert.equal(request.payload.pages[0]?.png_base64, Buffer.from(bytes).toString("base64"));
    return response();
  }, async () => {
    await exportPdfPages([page(bytes)]);
  });
});

test("PDF export refuses empty, malformed, or over-budget inputs before IPC", async () => {
  let calls = 0;
  const tooMany = Array.from({ length: PDF_EXPORT_MAX_PAGES + 1 }, () => page());
  const oversized = pngWithDimensions(1, 1, PDF_EXPORT_MAX_BYTES + 1);
  const halfOversized = pngWithDimensions(1, 1, PDF_EXPORT_MAX_BYTES / 2 + 1);
  const invalidHeader = Uint8Array.from(png);
  invalidHeader[12] = 0;
  const invalidInputs: readonly (readonly DocumentPdfPageInput[])[] = [
    [],
    [null as unknown as DocumentPdfPageInput],
    [page(new Uint8Array())],
    [page(new Uint8Array(64))],
    [page(png.subarray(0, 32))],
    [page(invalidHeader)],
    [page(pngWithDimensions(0, 1))],
    ...[0, -1, Number.NaN, Number.POSITIVE_INFINITY, 14_400.01].flatMap((dimension) => [
      [{ ...page(), widthPoints: dimension }],
      [{ ...page(), heightPoints: dimension }],
    ]),
  ];
  const excessiveInputs = [
    tooMany,
    [page(oversized)],
    [page(halfOversized), page(halfOversized)],
    [page(pngWithDimensions(4_001, 4_000))],
    Array.from({ length: 9 }, () => page(pngWithDimensions(4_000, 4_000))),
  ];
  await withNativeExport(() => {
    calls += 1;
    return response();
  }, async () => {
    for (const pages of invalidInputs) {
      await assert.rejects(exportPdfPages(pages), hasIoCode("invalid_document"));
    }
    for (const pages of excessiveInputs) {
      await assert.rejects(exportPdfPages(pages), hasIoCode("file_too_large"));
    }
  });
  assert.equal(calls, 0);
});

test("PDF export accepts the page and physical-size boundaries without truncation", async () => {
  const pages = Array.from({ length: PDF_EXPORT_MAX_PAGES }, () => ({
    ...page(), widthPoints: 14_400, heightPoints: 14_400,
  }));
  await withNativeExport((request) => {
    assert.equal(request.payload.pages.length, PDF_EXPORT_MAX_PAGES);
    assert.equal(request.payload.pages.at(-1)?.width_points, 14_400);
    return response(pdf, PDF_EXPORT_MAX_PAGES);
  }, async () => {
    const result = await exportPdfPages(pages);
    assert.equal(result.pageCount, PDF_EXPORT_MAX_PAGES);
  });
});

test("PDF export validates response version, declared counts, byte lengths, encoding, and signature", async () => {
  const valid = response();
  const padded = response(new TextEncoder().encode("%PDF-1.7\nX"));
  assert.equal(padded.pdf_base64.endsWith("=="), true);
  const noncanonical = `${padded.pdf_base64.slice(0, -3)}h==`;
  const malformed: unknown[] = [
    null,
    { ...valid, contract_version: 2 },
    { ...valid, page_count: 0 },
    { ...valid, page_count: 2 },
    { ...valid, page_count: "1" },
    { ...valid, byte_length: 0 },
    { ...valid, byte_length: valid.byte_length + 1 },
    { ...valid, byte_length: valid.byte_length - 1 },
    { ...valid, byte_length: 1.5 },
    { ...valid, byte_length: PDF_EXPORT_MAX_BYTES + 1 },
    { ...valid, pdf_base64: 5 },
    { ...valid, pdf_base64: `${valid.pdf_base64}\n` },
    { ...valid, pdf_base64: `!${valid.pdf_base64.slice(1)}` },
    { ...padded, pdf_base64: noncanonical },
    response(new TextEncoder().encode("not a PDF document")),
  ];
  let index = 0;
  await withNativeExport(() => malformed[index++], async () => {
    for (let caseIndex = 0; caseIndex < malformed.length; caseIndex += 1) {
      await assert.rejects(exportPdfPages([page()]), hasIoCode("conversion_failed"));
    }
  });
  assert.equal(index, malformed.length);
});

test("PDF abort prevents submission or discards a completed native result", async () => {
  const before = new AbortController();
  before.abort("not submitted");
  let calls = 0;
  let complete: (value: unknown) => void = () => assert.fail("native call not started");
  const nativeResult = new Promise<unknown>((resolve) => { complete = resolve; });
  await withNativeExport(() => {
    calls += 1;
    return nativeResult;
  }, async () => {
    await assert.rejects(exportPdfPages([page()], { signal: before.signal }), hasIoCode("aborted"));
    assert.equal(calls, 0);
    const during = new AbortController();
    const pending = exportPdfPages([page()], { signal: during.signal });
    assert.equal(calls, 1);
    during.abort("discard output");
    complete(response());
    await assert.rejects(pending, hasIoCode("aborted"));
    assert.equal(calls, 1, "abort does not replay IPC or claim to stop the native worker");
  });
});

test("PDF native failures are surfaced once without an alternate backend or save", async () => {
  let calls = 0;
  await withNativeExport(() => {
    calls += 1;
    throw "document_io.pdf_backend_unavailable";
  }, async () => {
    await assert.rejects(exportPdfPages([page()]), { code: "document_io.pdf_backend_unavailable" });
  });
  assert.equal(calls, 1);
});

test("component PDF facade guards every call and injects only its bound runtime scope", async () => {
  const importOnly = requireComponentDocumentIo(runtime("import-only", ["document.import"]));
  const first = requireComponentDocumentIo(runtime("first", ["document.export"]));
  const second = requireComponentDocumentIo(runtime("second", ["document.export"]));
  const scopes: Payload["component_scope"][] = [];
  let callbackCalls = 0;
  const forgedOptions = {
    component_scope: { component_id: "forged", instance_id: "forged" },
    componentScope: { component_id: "forged", instance_id: "forged" },
    invoke: () => { callbackCalls += 1; },
  } as unknown as DocumentPdfExportOptions;
  await withNativeExport((request) => {
    scopes.push(request.payload.component_scope);
    return response();
  }, async () => {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      assert.throws(
        () => importOnly.exportPdfPages([page()]),
        /component\.standard_tool_feature_not_authorized/u,
      );
    }
    assert.equal(scopes.length, 0);
    assert.equal("exportComponentPdfPages" in first, false);
    assert.equal("invoke" in first, false);
    await first.exportPdfPages([page()], forgedOptions);
    await second.exportPdfPages([page()], forgedOptions);
  });
  assert.deepEqual(scopes, [
    { component_id: "yichen.pdf_export_test", instance_id: "first" },
    { component_id: "yichen.pdf_export_test", instance_id: "second" },
  ]);
  assert.equal(callbackCalls, 0);
});

function runtime(instanceId: string, featureSlices: string[]): ComponentAuthorRuntimePort {
  const value = {
    componentId: "yichen.pdf_export_test", instanceId,
  } as ComponentAuthorRuntimePort;
  return bindComponentStandardToolRequirements(value, value.componentId, [{
    packageId: "yichen.document_io", featureSlices,
  }]);
}

// Synthetic IHDR variants exercise local guards; full PNG decoding is native-owned.
function pngWithDimensions(width: number, height: number, byteLength = png.byteLength): Uint8Array {
  const bytes = new Uint8Array(byteLength);
  bytes.set(png);
  const header = new DataView(bytes.buffer);
  header.setUint32(16, width);
  header.setUint32(20, height);
  return bytes;
}
