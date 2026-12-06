import type { NativeWorkbookDocument } from "../contracts/models.js";

export const XLSX_SCALAR_WRITEBACK_PROFILE = Object.freeze({
  id: "yichen.xlsx.scalar-cell-writeback.v1",
  version: 1 as const,
  validatorVersion: "1.0.0",
  workbookEngine: "univer.sheets@1.2.0/snapshot-1",
  cellSerializer: "exceljs@4.4.0",
  maxSourceBytes: 8 * 1024 * 1024,
  maxExpandedBytes: 32 * 1024 * 1024,
  maxParts: 32,
  maxSheets: 8,
  maxRows: 10_000,
  maxColumns: 256,
  maxCells: 50_000,
  maxTextCharacters: 32_767,
  description:
    "仅修改已有非公式单元格的值；保留已识别的原始结构、样式和布局。所有公式及未知特征均不在此写回范围。",
});

export type OfficeByteFingerprint = Readonly<{
  sha256: string;
  byteLength: number;
}>;
export type XlsxWriteBackProgress = "source-inspected" | "no-edit-verified";
type RuntimeOptions = Readonly<{
  signal?: AbortSignal;
  workerUrl?: URL | string;
  onProgress?: (phase: XlsxWriteBackProgress) => void;
}>;
export type XlsxSourceInspectRequest = RuntimeOptions &
  Readonly<{ sourceBytes: Uint8Array }>;
export type XlsxWriteBackIssue = Readonly<{
  code: string;
  location: string;
  message: string;
}>;
export class XlsxWriteBackError extends Error {
  readonly issues: readonly XlsxWriteBackIssue[];
  constructor(
    readonly code: string,
    location: string,
    message: string,
  ) {
    super(message);
    this.name = "XlsxWriteBackError";
    this.issues = [{ code, location, message }];
  }
}

export type XlsxScalarValue =
  | Readonly<{ kind: "blank" }>
  | Readonly<{ kind: "string"; value: string }>
  | Readonly<{ kind: "number"; value: number }>
  | Readonly<{ kind: "boolean"; value: boolean }>;

export type XlsxWriteBackInventory = Readonly<{
  parts: readonly string[];
  sheets: readonly Readonly<{
    name: string;
    part: string;
    cells: number;
    hidden: boolean;
  }>[];
  recognizedFeatures: readonly string[];
  immutablePartCount: number;
  retainedSharedStrings: boolean;
}>;
export type XlsxSourceInspection =
  | Readonly<{
      status: "supported";
      profileId: typeof XLSX_SCALAR_WRITEBACK_PROFILE.id;
      sourceFingerprint: OfficeByteFingerprint;
      inventory: XlsxWriteBackInventory;
      warnings: readonly string[];
    }>
  | Readonly<{
      status: "rejected";
      profileId: typeof XLSX_SCALAR_WRITEBACK_PROFILE.id;
      sourceFingerprint: OfficeByteFingerprint;
      issues: readonly XlsxWriteBackIssue[];
    }>;

export type XlsxWriteBackPrepareRequest = RuntimeOptions &
  Readonly<{
    sourceBytes: Uint8Array;
    expectedSourceFingerprint: OfficeByteFingerprint;
    document: NativeWorkbookDocument;
    generation?: number;
  }>;
export type XlsxWriteBackPrepared = Readonly<{
  profileId: typeof XLSX_SCALAR_WRITEBACK_PROFILE.id;
  bytes: Uint8Array;
  sourceFingerprint: OfficeByteFingerprint;
  outputFingerprint: OfficeByteFingerprint;
  modelFingerprint: OfficeByteFingerprint;
  generation: number | null;
  inventory: XlsxWriteBackInventory;
  warnings: readonly string[];
  proof: Readonly<{
    validatorVersion: string;
    engine: string;
    noEditOutputFingerprint: OfficeByteFingerprint;
    noEditSemanticDigest: string;
    editedSemanticDigest: string;
    immutablePartsDigest: string;
    readonlyLayoutDigest: string;
    changedCells: readonly Readonly<{ sheet: string; address: string }>[];
    independentlyChecked: readonly [
      "strict-opc-xml",
      "exceljs-cell-values",
      "native-model-projection",
    ];
  }>;
}>;
