import { XMLParser } from "fast-xml-parser";
import type { DocumentIoWarning } from "../compat/document-io.js";
import type {
  OfficeConversionLoss,
  OfficeImportedSource,
} from "../contracts/index.js";
import {
  assertNotAborted,
  ConversionLossList,
  type ExchangeOptions,
  inspectOfficePackage,
  loss,
  OfficeExchangeError,
  uniqueLosses,
} from "./common.js";

export const DOCX_MAX_HTML_BYTES = 8 * 1024 * 1024;
export const DOCX_MAX_HTML_NODES = 20000;
export type InertDocxResult = {
  html: string;
  warnings: DocumentIoWarning[];
  losses: OfficeConversionLoss[];
  source: OfficeImportedSource;
};
export function assertBoundedDocxHtml(html: string) {
  if (new TextEncoder().encode(html).length > DOCX_MAX_HTML_BYTES)
    throw new OfficeExchangeError(
      "limit_exceeded",
      "Converted HTML exceeds the 8 MiB DOM sanitation budget.",
    );
  const parsed = new XMLParser({
    preserveOrder: true,
    ignoreAttributes: false,
    unpairedTags: ["br", "img", "hr"],
    processEntities: false,
  }).parse(html);
  let nodes = 0;
  const walk = (value: unknown, depth: number) => {
    if (++nodes > DOCX_MAX_HTML_NODES || depth > 60)
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Converted HTML exceeds the structural DOM budget.",
      );
    if (value && typeof value === "object")
      for (const child of Object.values(value)) walk(child, depth + 1);
  };
  walk(parsed, 0);
}

export async function importDocxRawCore(
  name: string,
  bytes: Uint8Array,
  options: ExchangeOptions = {},
): Promise<InertDocxResult> {
  const archive = await inspectOfficePackage(bytes, "docx", options),
    losses = new ConversionLossList();
  losses.push(
    loss(
      "docx.layout.basic_structure",
      "document",
      "Word layout, pagination and package-level metadata are not retained by structural conversion.",
      "warning",
    ),
  );
  for (const [path, xml] of archive.xml) {
    if (
      /word\/(footnotes|endnotes|comments|header\d+|footer\d+)\.xml/.test(path)
    )
      losses.push(
        loss(
          "docx.notes_headers_comments",
          path,
          "Footnotes, endnotes, comments and page headers/footers are outside this copy profile.",
        ),
      );
    const scan = (value: any, location: string) => {
      if (!value || typeof value !== "object") return;
      for (const [key, entry] of Object.entries(value)) {
        if (
          [
            "ins",
            "del",
            "moveFrom",
            "moveTo",
            "rPrChange",
            "pPrChange",
            "tblPrChange",
          ].includes(key)
        )
          losses.push(
            loss(
              "docx.revisions",
              location,
              "Tracked changes and revision history are not preserved.",
            ),
          );
        if (["fldSimple", "fldChar", "instrText"].includes(key))
          losses.push(
            loss(
              "docx.fields",
              location,
              "Word fields and field instructions are not preserved.",
            ),
          );
        if (
          [
            "sectPr",
            "drawing",
            "pict",
            "smartTag",
            "sdt",
            "altChunk",
            "customXml",
            "oMath",
          ].includes(key)
        )
          losses.push(
            loss(
              `docx.${key}`,
              location,
              `Word feature ${key} may be flattened or omitted by structural conversion.`,
            ),
          );
        scan(entry, `${location}/${key}`);
      }
    };
    scan(xml, path);
  }
  assertNotAborted(options.signal);
  const buffer = bytes.slice().buffer;
  const nodeBuffer = (
    globalThis as typeof globalThis & {
      Buffer?: { from(value: ArrayBuffer): unknown };
    }
  ).Buffer;
  // These options match the incumbent document-io importOoxml adapter.
  const { default: mammoth } = await import("mammoth");
  assertNotAborted(options.signal);
  const converted = await mammoth.convertToHtml(
    (nodeBuffer
      ? { buffer: nodeBuffer.from(buffer) }
      : { arrayBuffer: buffer }) as { arrayBuffer: ArrayBuffer },
    {
      convertImage: mammoth.images.dataUri,
      externalFileAccess: false,
      includeDefaultStyleMap: true,
      includeEmbeddedStyleMap: true,
      styleMap: [
        "p[style-name='Title'] => h1.yc-doc-title:fresh",
        "p[style-name='Subtitle'] => p.yc-doc-subtitle:fresh",
        "p[style-name='Quote'] => blockquote.yc-doc-quote:fresh",
        "p[style-name='Intense Quote'] => blockquote.yc-doc-quote:fresh",
        "p[style-name='Caption'] => p.yc-doc-caption:fresh",
        "u => u",
      ],
    },
  );
  assertBoundedDocxHtml(converted.value);
  assertNotAborted(options.signal);
  const warnings: DocumentIoWarning[] = converted.messages
    .slice(0, 32)
    .map((message) => ({
      code: "unsupported_feature",
      message: message.message,
    }));
  losses.push(
    ...warnings.map((warning, index) =>
      loss(`docx.${warning.code}`, `warning:${index}`, warning.message),
    ),
  );
  return {
    html: converted.value,
    warnings,
    losses: uniqueLosses(losses),
    source: {
      name,
      mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
      bytes: bytes.slice(),
    },
  };
}
