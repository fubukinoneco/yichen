import type { NotebookDocument } from "../../src/tools/document-core/contracts.js";
import type { DocumentPdfPageInput, DocumentPdfExportResult } from "../../src/tools/document-io/pdf-page-export.js";
import type {
  NativeDocumentExportResult,
  NativeExportFormat,
  NativeExportLoss,
  NativeExportPlan,
} from "../../src/tools/document-io/native-export-plan.js";

type ExportCall = {
  documentId: string;
  revision: number;
  flowId: string;
  format: NativeExportFormat;
};

const calls: ExportCall[] = [];
let includeAdditionalLoss = false;
let pdfCalls = 0;

function report(
  document: NotebookDocument,
  format: NativeExportFormat,
  flowId: string,
  additional = false,
): NativeExportPlan {
  const losses: NativeExportLoss[] = [
    {
      objectId: document.id,
      field: "metadata.author",
      disposition: "removed",
      reason: `${flowId}:${format}:base-loss`,
    },
  ];
  if (additional) {
    losses.push({
      objectId: document.id,
      field: "content.main[0].extension.payload.completeAdditionalField",
      disposition: "converted",
      reason: `${flowId}:${format}:additional-loss-visible-in-full-report`,
    });
  }
  return Object.freeze({
    format,
    flowId,
    available: true,
    reason: null,
    losses: Object.freeze(losses),
    summary: Object.freeze({
      affectedObjects: 1,
      convertedFields: additional ? 1 : 0,
      removedFields: 1,
    }),
  });
}

const tool = {
  async exportPdfPages(pages: readonly DocumentPdfPageInput[]): Promise<DocumentPdfExportResult> {
    pdfCalls++;
    return { format: "pdf", bytes: new TextEncoder().encode("%PDF-ui-fixture"), mimeType: "application/pdf", fileExtension: "pdf", pageCount: pages.length };
  },
  inspectNativeExport(
    document: NotebookDocument,
    format: NativeExportFormat,
    flowId = "main",
  ): NativeExportPlan {
    return report(document, format, flowId);
  },
  async exportNativeDocument(
    document: NotebookDocument,
    format: NativeExportFormat,
    options: { flowId?: string } = {},
  ): Promise<NativeDocumentExportResult> {
    const flowId = options.flowId ?? "main";
    const call = {
      documentId: document.id,
      revision: document.revision,
      flowId,
      format,
    };
    calls.push(call);
    return {
      bytes: new TextEncoder().encode(JSON.stringify(call)),
      fileExtension:
        format === "plain_text" ? "txt" : format === "markdown" ? "md" : format,
      mimeType: "application/octet-stream",
      lossReport: report(document, format, flowId, includeAdditionalLoss),
    };
  },
};

export function requireStandardDocumentIoTool() {
  return tool;
}

export const exporterFixture = {
  pdfCalls: () => pdfCalls,
  setAdditionalLoss(value: boolean) {
    includeAdditionalLoss = value;
  },
  calls() {
    return calls.map((call) => ({ ...call }));
  },
  reset() {
    includeAdditionalLoss = false;
    calls.length = 0;
    pdfCalls = 0;
  },
};
