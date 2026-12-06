import {
  exportDocument,
  importDocumentBytes,
  type SafeRichDocument,
} from "../compat/document-io.js";
import type {
  OfficeConversionLoss,
  OfficeExchangeProfile,
  OfficeExportResult,
  OfficeTextImportResult,
} from "../contracts/index.js";
import {
  assertNotAborted,
  copyName,
  type ExchangeOptions,
  loss,
  requireConsent,
  uniqueLosses,
} from "./common.js";
import {
  assertBoundedDocxHtml,
  DOCX_MAX_HTML_BYTES,
  type InertDocxResult,
} from "./docx-core.js";
import { runOfficeConversion } from "./worker-client.js";

export const DOCX_PROFILE: OfficeExchangeProfile = Object.freeze({
  id: "yichen.docx.safe-structure.v1",
  version: 1,
  format: "docx",
  kind: "text",
  description:
    "Existing sanitized document-io DTO and editable paragraph/list/table/raster-image copy. Not exact Word pagination, package preservation, revisions, sections or fields.",
});
export { DOCX_MAX_HTML_BYTES };
export function inspectDocxDocument(
  document: SafeRichDocument,
): OfficeConversionLoss[] {
  return uniqueLosses([
    loss(
      "docx.package.rebuild",
      "document",
      "The copy is a rebuilt DOCX package, not an original-package round trip.",
      "warning",
    ),
    ...document.warnings.map((warning, index) =>
      loss(
        `docx.${warning.code}`,
        `warning:${index}`,
        warning.message,
        warning.code === "unsupported_feature" ? "unsupported" : "warning",
      ),
    ),
  ]);
}

export async function importDocx(
  name: string,
  bytes: Uint8Array,
  options: ExchangeOptions = {},
): Promise<OfficeTextImportResult> {
  const raw = await runOfficeConversion<InertDocxResult>(
    { action: "import-docx", name, bytes: bytes.slice() },
    options,
  );
  assertNotAborted(options.signal);
  assertBoundedDocxHtml(raw.html);
  // Nontrusted Worker HTML enters only the incumbent DOMPurify + safe text branch.
  const clean = await importDocumentBytes(
    {
      name: "converted.html",
      mimeType: "text/html",
      bytes: new TextEncoder().encode(raw.html),
    },
    {
      ...(options.signal ? { signal: options.signal } : {}),
      maxInputBytes: DOCX_MAX_HTML_BYTES,
    },
  );
  const warnings = [...raw.warnings, ...clean.warnings].slice(0, 32),
    document: SafeRichDocument = {
      contractVersion: clean.contractVersion,
      html: clean.html,
      text: clean.text,
      sourceFormat: "docx",
      fidelity: "basic_structure",
      warnings,
    };
  return {
    document,
    source: raw.source,
    profile: DOCX_PROFILE,
    losses: uniqueLosses([
      ...raw.losses,
      ...clean.warnings.map((warning, index) =>
        loss(
          `docx.${warning.code}`,
          `sanitation:${index}`,
          warning.message,
          "warning",
        ),
      ),
    ]),
    sourceUntouched: true,
  };
}

export async function exportDocxCopy(
  title: string,
  document: SafeRichDocument,
  options: ExchangeOptions = {},
): Promise<OfficeExportResult> {
  assertNotAborted(options.signal);
  assertBoundedDocxHtml(document.html);
  const losses = inspectDocxDocument(document);
  requireConsent(losses, options.consent);
  const result = await exportDocument(
    document,
    "docx",
    options.signal ? { signal: options.signal } : {},
  );
  assertNotAborted(options.signal);
  const outputLosses = uniqueLosses([
    ...losses,
    ...result.warnings.map((warning, index) =>
      loss(
        `docx.${warning.code}`,
        `export-warning:${index}`,
        warning.message,
        warning.code === "unsupported_feature" ? "unsupported" : "warning",
      ),
    ),
  ]);
  requireConsent(outputLosses, options.consent);
  return {
    bytes: result.bytes,
    suggestedName: copyName(title, "docx"),
    mime: result.mimeType,
    profile: DOCX_PROFILE,
    losses: outputLosses,
  };
}
