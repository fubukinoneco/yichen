import type { SafeRichDocument } from "../compat/document-io.js";
import type { NativeOfficeDocument, OfficeDocumentKind } from "./models.js";

export type OfficeExchangeFormat = "docx" | "xlsx" | "pptx";

export type OfficeConversionLoss = Readonly<{
  code: string;
  severity: "warning" | "unsupported";
  location: string;
  message: string;
}>;

export type OfficeExchangeProfile = Readonly<{
  id: string;
  version: 1;
  format: OfficeExchangeFormat;
  kind: OfficeDocumentKind | "text";
  description: string;
}>;

export type OfficeImportedSource = Readonly<{
  name: string;
  mime: string;
  bytes: Uint8Array;
}>;

export type OfficeImportResult = Readonly<{
  document: NativeOfficeDocument;
  source: OfficeImportedSource;
  profile: OfficeExchangeProfile;
  losses: readonly OfficeConversionLoss[];
  sourceUntouched: true;
}>;

/** Text conversion keeps its original DTO; it is not a workbook/deck variant. */
export type OfficeTextImportResult = Readonly<{
  document: SafeRichDocument;
  source: OfficeImportedSource;
  profile: OfficeExchangeProfile;
  losses: readonly OfficeConversionLoss[];
  sourceUntouched: true;
}>;

export type OfficeExportResult = Readonly<{
  bytes: Uint8Array;
  suggestedName: string;
  mime: string;
  profile: OfficeExchangeProfile;
  losses: readonly OfficeConversionLoss[];
}>;

export type OfficeLossConsent = Readonly<{
  acceptedLossCodes: readonly string[];
}>;

/** A converter cannot grant write-back authority or write a file itself. */
export type OfficeWriteBackEligibility = Readonly<{
  allowed: boolean;
  profileId: string;
  reasons: readonly string[];
}>;
