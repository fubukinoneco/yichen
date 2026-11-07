import { XMLBuilder, XMLParser, XMLValidator } from "fast-xml-parser";
import { XlsxWriteBackError, type OfficeByteFingerprint } from "./types.js";

export type XmlObject = Record<string, any>;
export const MAIN_NS =
  "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
export const REL_NS =
  "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
export const PACKAGE_REL_NS =
  "http://schemas.openxmlformats.org/package/2006/relationships";
export function fail(code: string, location: string, message: string): never {
  throw new XlsxWriteBackError(code, location, message);
}
export function assertActive(signal?: AbortSignal): void {
  if (signal?.aborted)
    fail("aborted", "conversion", "已取消原格式验真，未生成可写入回执。");
}
export const array = <T>(value: T | T[] | undefined): T[] =>
  value === undefined ? [] : Array.isArray(value) ? value : [value];
export function object(value: unknown): XmlObject {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as XmlObject)
    : {};
}
export function text(value: unknown): string {
  return value === undefined
    ? ""
    : typeof value === "object" && value !== null
      ? String(object(value)["#text"] ?? "")
      : String(value);
}
export function canonical(value: unknown): string {
  const visit = (item: unknown): unknown =>
    Array.isArray(item)
      ? item.map(visit)
      : item && typeof item === "object"
        ? Object.fromEntries(
            Object.keys(item)
              .sort()
              .filter((key) => (item as XmlObject)[key] !== undefined)
              .map((key) => [key, visit((item as XmlObject)[key])]),
          )
        : item;
  return JSON.stringify(visit(value));
}
export function normalizeXml(value: unknown, parent = ""): unknown {
  if (Array.isArray(value))
    return value.map((child) => normalizeXml(child, parent));
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.entries(value)
      .filter(
        ([key, child]) =>
          key !== "?xml" &&
          !(
            key === "#text" &&
            !["t", "v"].includes(parent) &&
            typeof child === "string" &&
            !child.trim()
          ),
      )
      .map(([key, child]) => [key, normalizeXml(child, key)]),
  );
}
export async function fingerprint(
  bytes: Uint8Array,
): Promise<OfficeByteFingerprint> {
  const digest = await crypto.subtle.digest(
    "SHA-256",
    bytes as Uint8Array<ArrayBuffer>,
  );
  return {
    sha256: Array.from(new Uint8Array(digest), (value) =>
      value.toString(16).padStart(2, "0"),
    ).join(""),
    byteLength: bytes.length,
  };
}
export const digestValue = async (value: unknown) =>
  (await fingerprint(new TextEncoder().encode(canonical(value)))).sha256;
export function assertFingerprint(
  actual: OfficeByteFingerprint,
  expected: OfficeByteFingerprint,
  location: string,
): void {
  if (
    !Number.isSafeInteger(expected.byteLength) ||
    expected.byteLength < 1 ||
    !/^[a-f0-9]{64}$/.test(expected.sha256) ||
    actual.byteLength !== expected.byteLength ||
    actual.sha256 !== expected.sha256
  )
    fail(
      "source_fingerprint_mismatch",
      location,
      "原始字节与已确认的源基线不符，请重新读取源文件。",
    );
}
export function parseXml(bytes: Uint8Array, location: string): XmlObject {
  if (bytes.length > 4 * 1024 * 1024)
    fail(
      "xml_budget",
      location,
      "单个 XML 部件超过此写回 profile 的 4 MiB 预算。",
    );
  const source = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  if (source.includes("<!--"))
    fail(
      "xml_comment_not_supported",
      location,
      "首版不重写带未建模 XML 注释的源部件，请导出副本。",
    );
  if (
    /<!DOCTYPE|<!ENTITY/i.test(source) ||
    /&(?!(?:amp|lt|gt|quot|apos|#\d+|#x[\da-f]+);)/i.test(source) ||
    XMLValidator.validate(source) !== true
  )
    fail("invalid_xml", location, "XML 含不允许的声明、实体或无效结构。");
  const parsed = new XMLParser({
    ignoreAttributes: false,
    attributeNamePrefix: "@_",
    parseTagValue: false,
    parseAttributeValue: false,
    trimValues: false,
    processEntities: true,
  }).parse(source) as XmlObject;
  let count = 0;
  const visit = (value: unknown, depth: number): void => {
    if (++count > 500000 || depth > 50)
      fail("xml_budget", location, "XML 嵌套或节点数量超过写回预算。");
    if (value && typeof value === "object")
      for (const child of Object.values(value)) visit(child, depth + 1);
  };
  visit(parsed, 0);
  return parsed;
}
export function buildXml(tree: XmlObject): Uint8Array {
  return new TextEncoder().encode(
    new XMLBuilder({
      ignoreAttributes: false,
      attributeNamePrefix: "@_",
      format: false,
      suppressEmptyNode: true,
      processEntities: true,
    }).build(tree),
  );
}
export function cellPosition(
  address: string,
): Readonly<{ row: number; column: number }> {
  const matched = /^([A-Z]{1,3})([1-9]\d*)$/.exec(address);
  if (!matched)
    return fail("invalid_cell_reference", address, "单元格地址无效。");
  let column = 0;
  for (const character of matched[1]!)
    column = column * 26 + character.charCodeAt(0) - 64;
  return { row: Number(matched[2]) - 1, column: column - 1 };
}
export function cellAddress(row: number, column: number): string {
  let at = column + 1,
    letters = "";
  while (at) {
    letters = String.fromCharCode(65 + ((at - 1) % 26)) + letters;
    at = Math.floor((at - 1) / 26);
  }
  return `${letters}${row + 1}`;
}
export function assertPlainString(value: string, location: string): void {
  if (value.length > 32767 || /_x[0-9a-f]{4}_/i.test(value))
    fail(
      "text_outside_profile",
      location,
      "文字过长或含此首版尚未证明的 OOXML 转义序列，请导出副本。",
    );
  for (const character of value) {
    const point = character.codePointAt(0)!;
    if (
      (point < 32 && ![9, 10, 13].includes(point)) ||
      (point >= 0xd800 && point <= 0xdfff) ||
      point === 0xfffe ||
      point === 0xffff
    )
      fail("text_outside_profile", location, "文字含不能安全写入 XML 的字符。");
  }
}
