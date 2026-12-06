import { XMLParser, XMLValidator } from "fast-xml-parser";
import {
  openRandomAccessZip,
  type SystemFileByteSource,
} from "../compat/zip.js";
import type {
  OfficeConversionLoss,
  OfficeExchangeFormat,
  OfficeLossConsent,
  OfficeWriteBackEligibility,
} from "../contracts/index.js";

export const EXCHANGE_LIMITS = Object.freeze({
  maxInputBytes: 32 * 1024 * 1024,
  maxExpandedBytes: 96 * 1024 * 1024,
  maxEntryBytes: 16 * 1024 * 1024,
  maxXmlBytes: 8 * 1024 * 1024,
  maxEntries: 2048,
  timeoutMs: 30000,
});
export const OFFICE_SOURCE_DETECTION_MAX_BYTES = 64 * 1024 * 1024;
export class OfficeExchangeError extends Error {
  constructor(
    readonly code:
      | "aborted"
      | "invalid_file"
      | "limit_exceeded"
      | "external_relationship"
      | "active_content"
      | "consent_required"
      | "worker_unavailable"
      | "unsupported_structure"
      | "unsupported_asset"
      | "environment_unavailable"
      | "invalid_source"
      | "conversion_failed"
      | "timeout",
    message: string,
    readonly losses: readonly OfficeConversionLoss[] = [],
  ) {
    super(message);
    this.name = "OfficeExchangeError";
  }
}
export type ExchangeOptions = Readonly<{
  signal?: AbortSignal;
  consent?: OfficeLossConsent;
  workerUrl?: URL | string;
  onProgress?: (phase: "package-inspected") => void;
}>;
export class ConversionLossList extends Array<OfficeConversionLoss> {
  omitted = 0;
  private seenKeys = new Set<string>();
  private codes = new Set<string>();
  override push(...items: OfficeConversionLoss[]) {
    for (const item of items) {
      const key = `${item.code}\0${item.location}`;
      if (this.seenKeys.has(key)) continue;
      if (this.length >= 1000 && this.codes.has(item.code)) {
        this.omitted++;
        continue;
      }
      this.seenKeys.add(key);
      this.codes.add(item.code);
      super.push(item);
    }
    return this.length;
  }
}
export function assertNotAborted(signal?: AbortSignal) {
  if (signal?.aborted)
    throw new OfficeExchangeError("aborted", "Conversion was cancelled.");
}
export function loss(
  code: string,
  location: string,
  message: string,
  severity: OfficeConversionLoss["severity"] = "unsupported",
): OfficeConversionLoss {
  return { code, location, message, severity };
}
export function requireConsent(
  losses: readonly OfficeConversionLoss[],
  consent?: OfficeLossConsent,
) {
  const missing = losses.filter(
    (item) => !consent?.acceptedLossCodes.includes(item.code),
  );
  if (missing.length)
    throw new OfficeExchangeError(
      "consent_required",
      "Review conversion losses before exporting a copy.",
      missing,
    );
}
export function uniqueLosses(losses: readonly OfficeConversionLoss[]) {
  const seen = new Set<string>(),
    result: OfficeConversionLoss[] = [];
  for (const item of losses) {
    const key = `${item.code}\0${item.location}`;
    if (!seen.has(key)) {
      seen.add(key);
      result.push(item);
    }
  }
  if (losses instanceof ConversionLossList && losses.omitted)
    result.push(
      loss(
        "conversion.locations_truncated",
        "document",
        `${losses.omitted} further feature occurrences were omitted from the location list; every detected feature category remains listed.`,
        "warning",
      ),
    );
  return result;
}
export function copyName(title: string, extension: string) {
  const name = Array.from(title, (character) =>
    character.charCodeAt(0) < 32 || '\\/:*?"<>|'.includes(character)
      ? "_"
      : character,
  ).join("");
  return `${name.slice(0, 100) || "Document"}-copy.${extension}`;
}
export function xmlParse(text: string): Record<string, any> {
  if (
    text.length > EXCHANGE_LIMITS.maxXmlBytes ||
    /<!DOCTYPE|<!ENTITY/i.test(text)
  )
    throw new OfficeExchangeError(
      "invalid_file",
      "DTD and entity declarations are not accepted.",
    );
  if (XMLValidator.validate(text) !== true)
    throw new OfficeExchangeError("invalid_file", "Malformed Office XML.");
  const parsed = new XMLParser({
    ignoreAttributes: false,
    attributeNamePrefix: "@_",
    removeNSPrefix: true,
    parseTagValue: false,
    parseAttributeValue: false,
    trimValues: false,
    processEntities: false,
    allowBooleanAttributes: false,
  }).parse(text);
  let nodes = 0;
  const walk = (value: unknown, depth: number) => {
    if (++nodes > 600000 || depth > 100)
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Office XML is too deeply nested or complex.",
      );
    if (value && typeof value === "object")
      for (const entry of Object.values(value)) walk(entry, depth + 1);
  };
  walk(parsed, 0);
  return parsed;
}
export function list<T>(value: T | T[] | null | undefined): T[] {
  return value === undefined || value === null
    ? []
    : Array.isArray(value)
      ? value
      : [value];
}
export function xmlText(value: any): string {
  return typeof value === "string" ? value : (value?.["#text"] ?? "");
}
export function resolvePartTarget(sourcePart: string, target: string): string {
  let decoded: string;
  try {
    decoded = decodeURIComponent(target);
  } catch {
    throw new OfficeExchangeError(
      "invalid_file",
      "Malformed relationship target encoding.",
    );
  }
  if (
    !decoded ||
    decoded.trim() !== decoded ||
    /[\\?#]|^[a-z][a-z\d+.-]*:/i.test(decoded) ||
    Array.from(decoded).some((character) => character.charCodeAt(0) < 32) ||
    decoded.startsWith("//")
  )
    throw new OfficeExchangeError(
      "external_relationship",
      "Only in-package relationship targets are accepted.",
    );
  const parts = decoded.startsWith("/")
    ? []
    : sourcePart.split("/").slice(0, -1);
  for (const segment of decoded.split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (!parts.length)
        throw new OfficeExchangeError(
          "invalid_file",
          "Relationship target escapes the package.",
        );
      parts.pop();
    } else parts.push(segment);
  }
  return parts.join("/");
}

export type OfficePackage = {
  parts: Map<string, Uint8Array>;
  xml: Map<string, Record<string, any>>;
  losses: OfficeConversionLoss[];
};
export async function inspectOfficePackage(
  bytes: Uint8Array,
  format: OfficeExchangeFormat,
  options: ExchangeOptions = {},
): Promise<OfficePackage> {
  assertNotAborted(options.signal);
  if (!bytes.length || bytes.length > EXCHANGE_LIMITS.maxInputBytes)
    throw new OfficeExchangeError(
      "limit_exceeded",
      "Office input must be nonempty and at most 32 MiB.",
    );
  const source: SystemFileByteSource = {
    sizeBytes: bytes.length,
    maxRangeBytes: 1048576,
    readRange: async (offset, length, request) => {
      assertNotAborted(request?.signal);
      return bytes.slice(offset, offset + length);
    },
  };
  const abortOptions = options.signal ? { signal: options.signal } : {};
  const archive = await openRandomAccessZip(source, {
    maxEntries: EXCHANGE_LIMITS.maxEntries,
    maxEntryBytes: EXCHANGE_LIMITS.maxEntryBytes,
    maxTotalBytes: EXCHANGE_LIMITS.maxExpandedBytes,
    maxCompressionRatio: 200,
    useWebWorkers: typeof document !== "undefined",
    ...abortOptions,
  });
  const parts = new Map<string, Uint8Array>(),
    xml = new Map<string, Record<string, any>>(),
    losses: OfficeConversionLoss[] = [];
  try {
    for (const entry of archive.entries) {
      assertNotAborted(options.signal);
      if (entry.directory) continue;
      if (![0, 8].includes(entry.compressionMethod))
        throw new OfficeExchangeError(
          "invalid_file",
          "Office packages support stored or deflated ZIP entries only.",
        );
      if (
        /vbaProject|activeX|embeddings\/|\.bin$|_xmlsignatures\//i.test(
          entry.path,
        )
      )
        throw new OfficeExchangeError(
          "active_content",
          `Active or embedded package content is outside this profile: ${entry.path}`,
        );
      const data = await archive.readEntry(entry.id, abortOptions);
      parts.set(entry.path, data);
      if (/\.(xml|rels)$/i.test(entry.path)) {
        const parsed = xmlParse(
          new TextDecoder("utf-8", { fatal: true }).decode(data),
        );
        xml.set(entry.path, parsed);
        if (entry.path.endsWith(".rels"))
          for (const rel of list<any>(parsed.Relationships?.Relationship))
            if (
              rel["@_TargetMode"]?.toLowerCase() === "external" ||
              /^[a-z][a-z\d+.-]*:/i.test((rel["@_Target"] ?? "").trim())
            )
              throw new OfficeExchangeError(
                "external_relationship",
                `External relationships are not followed: ${entry.path}`,
              );
      }
    }
    for (const [path, parsed] of xml)
      if (path.endsWith(".rels")) {
        const sourcePart =
          path === "_rels/.rels"
            ? ""
            : path.replace(/_rels\/([^/]+)\.rels$/, "$1");
        for (const relationship of list<any>(
          parsed.Relationships?.Relationship,
        )) {
          const target = resolvePartTarget(
            sourcePart,
            relationship["@_Target"] ?? "",
          );
          if (!parts.has(target))
            throw new OfficeExchangeError(
              "invalid_file",
              `Relationship references a missing package part: ${target}`,
            );
        }
      }
    const expected =
      format === "pptx"
        ? "ppt/presentation.xml"
        : format === "xlsx"
          ? "xl/workbook.xml"
          : "word/document.xml";
    if (
      !parts.has("[Content_Types].xml") ||
      !parts.has("_rels/.rels") ||
      !parts.has(expected)
    )
      throw new OfficeExchangeError(
        "invalid_file",
        `This is not a supported ${format.toUpperCase()} package.`,
      );
    const contentTypes = list<any>(
      xml.get("[Content_Types].xml")?.Types?.Override,
    );
    const expectedType =
      format === "pptx"
        ? "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"
        : format === "xlsx"
          ? "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"
          : "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
    if (
      !contentTypes.some(
        (item) =>
          item["@_PartName"] === `/${expected}` &&
          item["@_ContentType"] === expectedType,
      )
    )
      throw new OfficeExchangeError(
        "invalid_file",
        "Office main content type is missing or mismatched.",
      );
    options.onProgress?.("package-inspected");
    return { parts, xml, losses };
  } finally {
    await archive.close();
  }
}

/** Conversion never authorizes a source writer. Original application round trips remain a separate gate. */
export function getWriteBackEligibility(
  profileId: string,
): OfficeWriteBackEligibility {
  return {
    allowed: false,
    profileId,
    reasons: [
      "Editable-copy conversion profile only.",
      "This converter alone does not validate original-format zero-edit and edited round trips.",
      "Use a separately admitted write-back profile and the original owner/source CAS writer.",
    ],
  };
}
