import type { StandardDocumentIoTool } from "./component-standard-tools/document-io.js";
import { createBoundedRpcByteTransfers } from "../tools/component-user-data/bounded-rpc-transfer.js";
import { PDF_EXPORT_MAX_BYTES, PDF_EXPORT_MAX_PAGES } from "../tools/document-io/pdf-page-contract.js";

const methods = new Set(["pdfExportBegin", "pdfExportChunk", "pdfExportCommit", "pdfExportRelease",
  "pdfExportResultRead", "pdfExportResultRelease"]);
const fail = (code = "component.port_request_invalid") => Object.assign(new Error(code), { code });
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw fail();
}

/** Transport only. The captured component's original document exporter remains the only sink. */
export function createLocalComponentStandardPdfHost(ports: Readonly<{
  documentIo: () => StandardDocumentIoTool;
  isCurrent: () => boolean;
}>) {
  const transfers = createBoundedRpcByteTransfers({ isCurrent: ports.isCurrent });
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      switch (method) {
        case "pdfExportBegin": {
          exact(input, ["call_id", "size_bytes", "sha256", "pages"]);
          if (!Array.isArray(input.pages) || input.pages.length < 1 || input.pages.length > PDF_EXPORT_MAX_PAGES
            || !natural(input.size_bytes) || input.size_bytes > PDF_EXPORT_MAX_BYTES) throw fail();
          let size = 0;
          const pages = Object.freeze(input.pages.map(page => {
            exact(page, ["byte_length", "width_points", "height_points"]);
            if (!natural(page.byte_length) || page.byte_length > PDF_EXPORT_MAX_BYTES
              || typeof page.width_points !== "number" || !Number.isFinite(page.width_points)
              || typeof page.height_points !== "number" || !Number.isFinite(page.height_points)) throw fail();
            size += page.byte_length;
            return Object.freeze({ byte_length: page.byte_length, width_points: page.width_points, height_points: page.height_points });
          }));
          if (size !== input.size_bytes) throw fail();
          const tool = ports.documentIo();
          if (!tool.featureSlices.includes("document.export")) throw fail("component.standard_tool_feature_not_authorized");
          // A repeated call keeps its first sink and page table; bytes retain the original transfer checks.
          return transfers.beginWrite({ call_id: input.call_id as string, size_bytes: input.size_bytes, sha256: input.sha256 as string },
            PDF_EXPORT_MAX_BYTES, "pdf", async body => {
              let offset = 0;
              const restored = pages.map(page => {
                const pngBytes = body.subarray(offset, offset + page.byte_length);
                offset += page.byte_length;
                return { pngBytes, widthPoints: page.width_points, heightPoints: page.height_points };
              });
              const result = await tool.exportPdfPages(restored);
              const bytes = await transfers.publishRead(result.bytes, PDF_EXPORT_MAX_BYTES);
              return { ...result, bytes };
            });
        }
        case "pdfExportChunk":
          exact(input, ["stage_ref", "offset", "bytes"]);
          return transfers.appendWrite(input.stage_ref as string, input.offset as number, input.bytes as readonly number[]);
        case "pdfExportCommit":
          exact(input, ["stage_ref"]);
          return transfers.commitWrite(input.stage_ref as string);
        case "pdfExportRelease":
          exact(input, ["stage_ref"]);
          transfers.releaseWrite(input.stage_ref as string); return null;
        case "pdfExportResultRead":
          exact(input, ["result_ref", "offset"]);
          return transfers.read(input.result_ref as string, input.offset as number);
        case "pdfExportResultRelease":
          exact(input, ["result_ref"]);
          transfers.releaseRead(input.result_ref as string); return null;
        default: throw fail("component.tool_unsupported");
      }
    },
    retire: transfers.retire,
  });
}
