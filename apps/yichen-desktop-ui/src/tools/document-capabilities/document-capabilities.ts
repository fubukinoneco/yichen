import { decodeSourceText } from "./source-text-codec.js";
import type { OfficeByteFingerprint, XlsxWriteBackPrepared } from "../office/writeback/types.js";

export type DocumentFormat =
  | "native" | "native_office" | "plain_text" | "markdown" | "html"
  | "docx" | "wps_ooxml" | "legacy_doc" | "legacy_wps"
  | "xlsx" | "legacy_xls" | "pptx" | "legacy_ppt"
  | "pdf" | "epub" | "fb2" | "mobi" | "image" | "image_archive" | "unknown";

export type DocumentFeature = "macros" | "template" | "signature" | "protection" | "external_links" | "legacy_unverified";
export type DocumentDetection = Readonly<{
  format: DocumentFormat;
  container: "text" | "zip" | "ole" | "binary" | "unknown";
  verified: boolean;
  features: ReadonlyArray<DocumentFeature>;
  warnings: ReadonlyArray<string>;
}>;

export type DocumentCapabilityReason =
  | "format_unsupported" | "feature_not_roundtrippable" | "engine_unavailable"
  | "permission_denied" | "source_readonly" | "protected_document" | "source_changed"
  | "source_unavailable" | "reference_expired" | "readonly_projection"
  | "read_only_artifact" | "product_readonly";
export type DocumentAction = "read" | "edit" | "save" | "quick" | "full" | "nativeObjects" | "annotations" | "pageOperations" | "executeMacros";
export type DocumentActionCapability = Readonly<{ enabled: boolean; reason: DocumentCapabilityReason | null }>;
export type DocumentCapabilities = Readonly<{
  format: DocumentFormat;
  actions: Readonly<Record<DocumentAction, DocumentActionCapability>>;
}>;

export type DocumentSourcePermissions = Readonly<{
  readable: boolean;
  writeAuthorized: boolean;
  actualWritable: boolean;
  available?: boolean;
  referenceValid?: boolean;
  versionMatches?: boolean;
  artifact?: boolean;
  fingerprint?: OfficeByteFingerprint;
}>;

export type LocalOfficeSourceEvidence = Readonly<{
  format: "xlsx";
}> & Pick<XlsxWriteBackPrepared, "profileId" | "sourceFingerprint" | "proof">;

export type DocumentEngineEvidence = Readonly<{
  readerAvailable?: boolean;
  nativeOfficeAvailable?: boolean;
  localOfficeSource?: LocalOfficeSourceEvidence;
  officeAvailable?: boolean;
  officeFormat?: DocumentFormat;
  originalRoundTripValidated?: boolean;
  preservedFeatures?: ReadonlyArray<DocumentFeature>;
  officeQuickEditing?: boolean;
  officeReadonlyEnforced?: boolean;
}>;

const textFormats: ReadonlyArray<DocumentFormat> = ["plain_text", "markdown", "html"];
const builtinReaders: ReadonlyArray<DocumentFormat> = [...textFormats, "docx", "xlsx", "wps_ooxml", "legacy_doc", "legacy_wps", "pdf", "epub", "fb2", "mobi", "image", "image_archive"];
export const OFFICE_DOCUMENT_FORMATS: ReadonlyArray<DocumentFormat> = Object.freeze(["docx", "wps_ooxml", "legacy_doc", "legacy_wps", "xlsx", "legacy_xls", "pptx", "legacy_ppt"]);

export const DOCUMENT_FORMAT_CAPABILITIES = Object.freeze([
  { formats: textFormats, engine: "source_text", originalSave: "lossless_source", nativeObjects: false },
  { formats: OFFICE_DOCUMENT_FORMATS, engine: "controlled_office_service", originalSave: "certified_original_format", nativeObjects: false },
  { formats: ["xlsx"], engine: "local_office_editor", originalSave: "verified_scalar_cell_profile", nativeObjects: false },
  { formats: ["pdf"], engine: "standard_reader", originalSave: "never", nativeObjects: false },
  { formats: ["epub", "fb2", "mobi", "image", "image_archive"], engine: "standard_reader", originalSave: "never", nativeObjects: false },
  { formats: ["native"], engine: "standard_document_editor", originalSave: "native_codec", nativeObjects: true },
  { formats: ["native_office"], engine: "local_office_editor", originalSave: "native_codec", nativeObjects: false },
]);

export function isSourceTextFormat(format: DocumentFormat): format is "plain_text" | "markdown" | "html" {
  return textFormats.includes(format);
}

export function resolveDocumentCapabilities(input: Readonly<{
  detection: DocumentDetection;
  source: DocumentSourcePermissions;
  engines?: DocumentEngineEvidence;
  presentation?: "read" | "quick" | "full";
}>): DocumentCapabilities {
  const { detection, source } = input;
  const engines = input.engines ?? {};
  const format = detection.format;
  const office = OFFICE_DOCUMENT_FORMATS.includes(format);
  const nativeOffice = format === "native_office";
  const baseReason: DocumentCapabilityReason | null = !source.available && source.available !== undefined ? "source_unavailable"
    : source.referenceValid === false ? "reference_expired"
      : !source.readable ? "permission_denied"
        : !detection.verified || format === "unknown" ? "format_unsupported" : null;
  const officeReadable = office && engines.officeAvailable === true && engines.officeFormat === format;
  const nativeOfficeReadable = nativeOffice && engines.nativeOfficeAvailable === true;
  const localOfficeReadable = office && engines.nativeOfficeAvailable === true && engines.localOfficeSource?.format === format;
  const localOfficeVerified = localOfficeReadable && verifiesLocalOfficeSource(engines.localOfficeSource, source.fingerprint, detection);
  const readerAvailable = engines.readerAvailable ?? builtinReaders.includes(format);
  const readReason = baseReason ?? (!readerAvailable && !officeReadable && !nativeOfficeReadable && !localOfficeReadable ? "engine_unavailable" : null);
  const missingFeature = detection.features.some((feature) => !(engines.preservedFeatures ?? []).includes(feature));
  const writeReason: DocumentCapabilityReason | null = readReason
    ?? (source.artifact ? "read_only_artifact" : null)
    ?? (!source.writeAuthorized ? "permission_denied" : null)
    ?? (!source.actualWritable ? "source_readonly" : null)
    ?? (source.versionMatches === false ? "source_changed" : null)
    ?? (format === "pdf" ? "product_readonly" : null)
    ?? (!isSourceTextFormat(format) && format !== "native" && !nativeOffice && !office ? "format_unsupported" : null)
    ?? (nativeOffice && !nativeOfficeReadable ? "engine_unavailable" : null)
    ?? (office && !officeReadable && !localOfficeReadable ? "engine_unavailable" : null)
    ?? (office && !localOfficeVerified && (!officeReadable || engines.originalRoundTripValidated !== true || missingFeature) ? detection.features.includes("protection") ? "protected_document" : "feature_not_roundtrippable" : null);
  const projectionReason = input.presentation === "read" ? "readonly_projection" : null;
  const editReason = writeReason ?? projectionReason;
  const quickReason = writeReason ?? (office && (!officeReadable || engines.officeQuickEditing !== true) ? "feature_not_roundtrippable" : null);
  const nativeReason = editReason ?? (format !== "native" ? "feature_not_roundtrippable" : null);
  const officeObjectsReason = editReason ?? (!officeReadable ? "feature_not_roundtrippable" : null);
  const actions: Record<DocumentAction, DocumentActionCapability> = {
    read: capability(readReason), edit: capability(editReason), save: capability(writeReason),
    quick: capability(quickReason), full: capability(readReason), nativeObjects: capability(nativeReason),
    annotations: capability(format === "pdf" ? "product_readonly" : office ? officeObjectsReason : nativeReason),
    pageOperations: capability(format === "pdf" ? "product_readonly" : office ? officeObjectsReason : nativeReason),
    executeMacros: capability("feature_not_roundtrippable"),
  };
  for (const value of Object.values(actions)) Object.freeze(value);
  return Object.freeze({ format, actions: Object.freeze(actions) });
}

// This is UI evidence, not file authority. Each save still prepares the current model and uses the original source CAS.
function verifiesLocalOfficeSource(evidence: LocalOfficeSourceEvidence | undefined, fingerprint: OfficeByteFingerprint | undefined, detection: DocumentDetection): boolean {
  if (!evidence || evidence.format !== "xlsx" || detection.format !== "xlsx" || detection.features.length !== 0 ||
    evidence.profileId !== "yichen.xlsx.scalar-cell-writeback.v1" || !validFingerprint(fingerprint) ||
    !validFingerprint(evidence.sourceFingerprint) || evidence.sourceFingerprint.sha256 !== fingerprint.sha256 ||
    evidence.sourceFingerprint.byteLength !== fingerprint.byteLength) return false;
  const proof = evidence.proof;
  return proof != null && proof.validatorVersion === "1.0.0" && proof.engine === "univer.sheets@1.2.0/snapshot-1" &&
    validFingerprint(proof.noEditOutputFingerprint) &&
    [proof.noEditSemanticDigest, proof.editedSemanticDigest, proof.immutablePartsDigest, proof.readonlyLayoutDigest].every(validDigest) &&
    Array.isArray(proof.independentlyChecked) && proof.independentlyChecked.length === 3 &&
    proof.independentlyChecked[0] === "strict-opc-xml" && proof.independentlyChecked[1] === "exceljs-cell-values" &&
    proof.independentlyChecked[2] === "native-model-projection";
}

function validDigest(value: string): boolean {
  return typeof value === "string" && /^[a-f0-9]{64}$/u.test(value);
}

function validFingerprint(value: OfficeByteFingerprint | undefined): value is OfficeByteFingerprint {
  return value != null && validDigest(value.sha256) && Number.isSafeInteger(value.byteLength) && value.byteLength > 0;
}

export class DocumentCapabilityError extends Error {
  constructor(readonly reason: DocumentCapabilityReason, readonly action: DocumentAction) {
    super(`document.${action}.${reason}`);
    this.name = "DocumentCapabilityError";
  }
}

export function assertDocumentAction(capabilities: DocumentCapabilities, action: DocumentAction): void {
  const state = capabilities.actions[action];
  if (!state.enabled) throw new DocumentCapabilityError(state.reason ?? "format_unsupported", action);
}

export async function detectDocumentFormat(input: Readonly<{
  name: string; mimeType?: string; bytes: Uint8Array; signal?: AbortSignal;
  zipUseWebWorkers?: boolean;
}>): Promise<DocumentDetection> {
  if (input.signal?.aborted) throw input.signal.reason ?? new Error("document.detection_aborted");
  const { bytes } = input;
  const extension = sourceExtension(input.name);
  const warnings: string[] = [];
  const features: DocumentFeature[] = [];
  if (["docm", "dotm", "xlsm", "xltm", "pptm", "potm", "ppsm"].includes(extension)) features.push("macros");
  if (["dot", "dotx", "dotm", "xlt", "xltx", "xltm", "pot", "potx", "potm", "ppsx", "ppsm"].includes(extension)) features.push("template");
  const result = (format: DocumentFormat, container: DocumentDetection["container"], verified = true): DocumentDetection =>
    Object.freeze({ format, container, verified, features: Object.freeze([...new Set(features)]), warnings: Object.freeze([...warnings]) });
  if (startsWith(bytes, [0x25, 0x50, 0x44, 0x46, 0x2d])) return result("pdf", "binary");
  if (isImage(bytes)) return result("image", "binary");
  if (new TextDecoder("ascii").decode(bytes.subarray(60, 68)) === "BOOKMOBI") return result("mobi", "binary");
  if (startsWith(bytes, [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1])) {
    const directory = new TextDecoder("utf-16le").decode(bytes);
    features.push("legacy_unverified");
    if (directory.includes("EncryptedPackage") || directory.includes("EncryptionInfo")) features.push("protection");
    if (directory.includes("Workbook") || directory.includes("Book\0")) return result("legacy_xls", "ole");
    if (directory.includes("PowerPoint Document")) return result("legacy_ppt", "ole");
    if (directory.includes("WordDocument")) return result(extension === "wps" ? "legacy_wps" : "legacy_doc", "ole");
    if (features.includes("protection")) {
      const hinted = officeExtensionFormat(extension);
      return result(hinted ?? "unknown", "ole", hinted !== null);
    }
    // A container signature alone cannot certify which legacy application owns it.
    warnings.push("legacy_container_requires_engine_inspection");
    return result(officeExtensionFormat(extension) ?? "unknown", "ole", false);
  }
  if (startsWith(bytes, [0x50, 0x4b, 0x03, 0x04]) || startsWith(bytes, [0x50, 0x4b, 0x05, 0x06])) {
    try {
      const { openRandomAccessZip } = await import("../document-reader/random-access-zip.js");
      const archive = await openRandomAccessZip({
        sizeBytes: bytes.length,
        maxRangeBytes: 1_048_576,
        readRange: async (offset, length) => bytes.slice(offset, offset + length),
      }, {
        maxEntries: 4096, maxEntryBytes: 64 * 1024 * 1024, maxTotalBytes: 256 * 1024 * 1024,
        ...(input.signal ? { signal: input.signal } : {}),
        ...(input.zipUseWebWorkers === undefined ? {} : { useWebWorkers: input.zipUseWebWorkers }),
      });
      try {
        const paths = new Map(archive.entries.filter((entry) => !entry.directory).map((entry) => [entry.path, entry]));
        const readMetadata = async (path: string): Promise<string> => {
          const entry = paths.get(path);
          if (entry === undefined) return "";
          if (entry.uncompressedBytes > 2 * 1024 * 1024) throw new Error("document.package_metadata_too_large");
          const text = new TextDecoder("utf-8", { fatal: true }).decode(await archive.readEntry(entry.id));
          if (/<!DOCTYPE|<!ENTITY/iu.test(text)) throw new Error("document.package_active_xml");
          return text;
        };
        const types = await readMetadata("[Content_Types].xml");
        if ([...paths.keys()].some((path) => /(?:^|\/)vbaProject\.bin$/iu.test(path))) features.push("macros");
        if ([...paths.keys()].some((path) => path.startsWith("_xmlsignatures/"))) features.push("signature");
        if (types.includes("macroEnabled")) features.push("macros");
        if (types.includes("template") || types.includes("slideshow")) features.push("template");
        const word = paths.has("word/document.xml") && /wordprocessingml|ms-word/iu.test(types);
        const sheet = paths.has("xl/workbook.xml") && /spreadsheetml|ms-excel/iu.test(types);
        const slides = paths.has("ppt/presentation.xml") && /presentationml|ms-powerpoint/iu.test(types);
        if ([word, sheet, slides].filter(Boolean).length > 1) throw new Error("document.ambiguous_office_package");
        if (word || sheet || slides) {
          const settings = await readMetadata(word ? "word/settings.xml" : sheet ? "xl/workbook.xml" : "ppt/presentation.xml");
          if (/<(?:\w+:)?(?:documentProtection|workbookProtection|modifyVerifier)\b/iu.test(settings)) features.push("protection");
          if ([...paths.keys()].some((path) => path.startsWith("xl/externalLinks/"))) features.push("external_links");
          const format = word ? extension === "wps" ? "wps_ooxml" : "docx" : sheet ? "xlsx" : "pptx";
          const hinted = officeExtensionFormat(extension);
          if (hinted !== null && hinted !== format) warnings.push("filename_container_mismatch");
          return result(format, "zip");
        }
        if ((await readMetadata("mimetype")).trim() === "application/epub+zip" && paths.has("META-INF/container.xml")) return result("epub", "zip");
        const images = [...paths.keys()].filter((path) => !path.startsWith("__MACOSX/") && /\.(?:png|jpe?g|gif|webp|bmp|avif)$/iu.test(path));
        if (images.length && ["zip", "cbz"].includes(extension)) return result("image_archive", "zip");
        return result("unknown", "zip", false);
      } finally { await archive.close(); }
    } catch (cause) {
      if (input.signal?.aborted) throw input.signal.reason ?? cause;
      warnings.push("invalid_or_unsupported_archive");
      return result("unknown", "zip", false);
    }
  }
  try {
    const decoded = decodeSourceText(bytes);
    const beginning = decoded.text.trimStart().slice(0, 4096);
    if (extension === "ycoffice") {
      const envelope: unknown = JSON.parse(decoded.text);
      if (envelope !== null && typeof envelope === "object" && "format" in envelope && envelope.format === "yichen.office") {
        const versionSupported = "formatVersion" in envelope && envelope.formatVersion === 1 && "kind" in envelope && (envelope.kind === "workbook" || envelope.kind === "deck");
        if (!versionSupported) warnings.push("native_office_version_unsupported");
        // This identifies the container; the native Office codec still admits the full model.
        return result("native_office", "text", versionSupported);
      }
      return result("unknown", "text", false);
    }
    if (extension === "ycnote") {
      const envelope: unknown = JSON.parse(decoded.text);
      if (envelope !== null && typeof envelope === "object" && "format" in envelope && envelope.format === "yichen-notebook") {
        const versionSupported = "version" in envelope && envelope.version === 1 && "documentVersion" in envelope && envelope.documentVersion === 1 && "document" in envelope && envelope.document !== null && typeof envelope.document === "object";
        if (!versionSupported) warnings.push("native_core_version_unsupported");
        return result("native", "text", versionSupported);
      }
      return result("unknown", "text", false);
    }
    if (/<(?:[\w-]+:)?FictionBook(?:\s|>)/u.test(beginning)) return result("fb2", "text");
    if (/^(?:<!doctype\s+html\b|<html\b|<head\b|<body\b)/iu.test(beginning)) return result("html", "text");
    if (["html", "htm"].includes(extension) || input.mimeType?.split(";")[0]?.toLowerCase() === "text/html") return result("html", "text");
    if (["md", "markdown"].includes(extension) || input.mimeType?.split(";")[0]?.toLowerCase() === "text/markdown") return result("markdown", "text");
    if (["txt", "text", "log"].includes(extension) || input.mimeType?.toLowerCase().startsWith("text/plain")) return result("plain_text", "text");
  } catch { /* Binary or invalid source text is not granted text editing. */ }
  return result("unknown", "unknown", false);
}

function capability(reason: DocumentCapabilityReason | null): DocumentActionCapability {
  return { enabled: reason === null, reason };
}

function officeExtensionFormat(extension: string): DocumentFormat | null {
  if (["docx", "docm", "dotx", "dotm"].includes(extension)) return "docx";
  if (["doc", "dot"].includes(extension)) return "legacy_doc";
  if (extension === "wps") return "legacy_wps";
  if (["xlsx", "xlsm", "xltx", "xltm"].includes(extension)) return "xlsx";
  if (["xls", "xlt", "et"].includes(extension)) return "legacy_xls";
  if (["pptx", "pptm", "potx", "potm", "ppsx", "ppsm"].includes(extension)) return "pptx";
  if (["ppt", "pot", "pps", "dps"].includes(extension)) return "legacy_ppt";
  return null;
}

export function sourceExtension(name: string): string {
  const leaf = name.replaceAll("\\", "/").split("/").at(-1) ?? "";
  const dot = leaf.lastIndexOf(".");
  return dot > 0 ? leaf.slice(dot + 1).toLowerCase() : "";
}

function startsWith(bytes: Uint8Array, prefix: ReadonlyArray<number>): boolean {
  return prefix.every((value, index) => bytes[index] === value);
}

function isImage(bytes: Uint8Array): boolean {
  return startsWith(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) || startsWith(bytes, [0xff, 0xd8, 0xff]) ||
    startsWith(bytes, [0x47, 0x49, 0x46, 0x38]) || startsWith(bytes, [0x42, 0x4d]) || startsWith(bytes, [0, 0, 1, 0]) ||
    (startsWith(bytes, [0x52, 0x49, 0x46, 0x46]) && new TextDecoder("ascii").decode(bytes.subarray(8, 12)) === "WEBP") ||
    (new TextDecoder("ascii").decode(bytes.subarray(4, 8)) === "ftyp" && /avi[fs]/u.test(new TextDecoder("ascii").decode(bytes.subarray(8, 64))));
}
