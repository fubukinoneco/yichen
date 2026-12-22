import type { FlowData, PageSpec } from "../document-core/contracts.js";
import { DocumentIoError } from "./document-io.js";
import type { NativeExportLoss } from "./native-export-plan.js";

export interface DocxExportResult { blob: Blob; warnings: string[]; losses: NativeExportLoss[] }

export async function exportDocx(content: FlowData, page: PageSpec, title: string): Promise<DocxExportResult> {
  const { exportDocx: writeDocx } = await import("./native-docx-writer.js").catch((cause: unknown) => {
    throw new DocumentIoError("environment_unavailable", "The DOCX export tool could not be loaded.", { recoverable: true, cause });
  });
  return writeDocx(content, page, title);
}
