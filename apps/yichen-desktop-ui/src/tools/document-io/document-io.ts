import {
  Document as DocxDocument,
  Table as DocxTable,
  ExternalHyperlink,
  HeadingLevel,
  ImageRun,
  LevelFormat,
  Packer,
  Paragraph,
  type ParagraphChild,
  TableCell,
  TableRow,
  TextRun,
} from "docx";
import createDOMPurify, { type Config } from "dompurify";
import mammoth from "mammoth";
import { marked } from "marked";
import TurndownService from "turndown";
import { detectDocumentFormat } from "../document-capabilities/document-capabilities.js";
import { decodeSourceText } from "../document-capabilities/source-text-codec.js";

import {
  sanitizeDocumentClassNames,
  sanitizeDocumentInlineStyle,
} from "./safe-document-style.js";

export const documentIoContractVersion = 1;
export const documentIoMaxInputBytes = 33_554_432;

export type DocumentSourceFormat =
  | "plain_text"
  | "html"
  | "markdown"
  | "docx"
  | "wps_ooxml"
  | "legacy_doc"
  | "legacy_wps";

export type DocumentFidelity =
  | "exact_text"
  | "sanitized_structure"
  | "basic_structure"
  | "plain_text_recovery";

export type DocumentIoWarning = Readonly<{
  code:
    | "encoding_fallback"
    | "format_mismatch"
    | "legacy_text_recovery"
    | "sanitized_content"
    | "unsupported_feature";
  message: string;
}>;

export type SafeRichDocument = Readonly<{
  contractVersion: typeof documentIoContractVersion;
  html: string;
  text: string;
  /** Original decoded source for text-backed formats. */
  sourceText?: string;
  sourceFormat: DocumentSourceFormat;
  fidelity: DocumentFidelity;
  warnings: ReadonlyArray<DocumentIoWarning>;
}>;

export type DocumentImportInput = Readonly<{
  name: string;
  mimeType?: string;
  bytes: ArrayBuffer | Uint8Array;
}>;

export type DocumentTextExportFormat = "plain_text" | "html" | "markdown";
export type DocumentExportFormat = DocumentTextExportFormat | "docx";

export type DocumentExportResult = Readonly<{
  format: DocumentExportFormat;
  bytes: Uint8Array;
  mimeType: string;
  fileExtension: "txt" | "html" | "md" | "docx";
  warnings: ReadonlyArray<DocumentIoWarning>;
}>;

export type DocumentIoErrorCode =
  | "aborted"
  | "converter_required"
  | "conversion_failed"
  | "environment_unavailable"
  | "file_too_large"
  | "invalid_document"
  | "unsupported_format";

export class DocumentIoError extends Error {
  readonly code: DocumentIoErrorCode;
  readonly sourceFormat: DocumentSourceFormat | null;
  readonly recoverable: boolean;

  constructor(
    code: DocumentIoErrorCode,
    message: string,
    options: Readonly<{
      sourceFormat?: DocumentSourceFormat | null;
      recoverable?: boolean;
      cause?: unknown;
    }> = {},
  ) {
    super(message, { cause: options.cause });
    this.name = "DocumentIoError";
    this.code = code;
    this.sourceFormat = options.sourceFormat ?? null;
    this.recoverable = options.recoverable ?? false;
  }

  toJSON(): Readonly<{
    code: DocumentIoErrorCode;
    message: string;
    sourceFormat: DocumentSourceFormat | null;
    recoverable: boolean;
  }> {
    return {
      code: this.code,
      message: this.message,
      sourceFormat: this.sourceFormat,
      recoverable: this.recoverable,
    };
  }
}

type HtmlSanitizer = (html: string) => string;

export type DocumentIoOptions = Readonly<{
  maxInputBytes?: number;
  signal?: AbortSignal;
  /** A platform-owned equivalent sanitizer may be supplied outside a DOM realm. */
  sanitizeHtml?: HtmlSanitizer;
}>;

const sanitizerConfig: Config = {
  USE_PROFILES: { html: true },
  ALLOW_DATA_ATTR: false,
  FORBID_TAGS: ["embed", "form", "iframe", "object", "script", "style"],
  ADD_TAGS: ["audio", "source", "video"],
  ADD_ATTR: [
    "controls",
    "height",
    "loop",
    "muted",
    "poster",
    "preload",
    "width",
  ],
  ADD_DATA_URI_TAGS: ["audio", "img", "source", "video"],
};

let browserSanitizer: HtmlSanitizer | null = null;

function domPurifySanitizer(): HtmlSanitizer {
  if (browserSanitizer !== null) return browserSanitizer;
  if (typeof window === "undefined" || typeof window.document === "undefined") {
    throw new DocumentIoError(
      "environment_unavailable",
      "Document conversion requires a browser DOM sanitizer.",
    );
  }
  const purifier = createDOMPurify(window);
  purifier.addHook("uponSanitizeAttribute", (element, hookEvent) => {
    if (hookEvent.attrName === "class") {
      const safeClasses = sanitizeDocumentClassNames(hookEvent.attrValue);
      if (safeClasses === null) hookEvent.keepAttr = false;
      else hookEvent.attrValue = safeClasses;
      return;
    }
    if (hookEvent.attrName === "style") {
      const safeStyle = sanitizeDocumentInlineStyle(
        element.ownerDocument,
        hookEvent.attrValue,
      );
      if (safeStyle === null) {
        hookEvent.keepAttr = false;
      } else {
        hookEvent.attrValue = safeStyle;
      }
      return;
    }
    if (
      ["poster", "src"].includes(hookEvent.attrName) &&
      !isPortableMediaUrl(hookEvent.attrValue)
    ) {
      hookEvent.keepAttr = false;
    }
  });
  browserSanitizer = (html) => purifier.sanitize(html, sanitizerConfig);
  return browserSanitizer;
}

function isPortableMediaUrl(value: string): boolean {
  return /^data:(?:audio\/(?:aac|flac|mp4|mpeg|ogg|wav|webm|x-m4a)|image\/(?:apng|avif|bmp|gif|jpeg|png|webp)|video\/(?:mp4|mpeg|ogg|quicktime|webm|x-m4v))(?:;[^,]*)?;base64,/i.test(
    value,
  );
}

function sanitizer(options: DocumentIoOptions): HtmlSanitizer {
  return options.sanitizeHtml ?? domPurifySanitizer();
}

export async function importDocumentFile(
  file: File,
  options: DocumentIoOptions = {},
): Promise<SafeRichDocument> {
  assertNotAborted(options.signal);
  return importDocumentBytes(
    {
      name: file.name,
      mimeType: file.type,
      bytes: await file.arrayBuffer(),
    },
    options,
  );
}

export async function importDocumentBytes(
  input: DocumentImportInput,
  options: DocumentIoOptions = {},
): Promise<SafeRichDocument> {
  assertNotAborted(options.signal);
  const bytes = asUint8Array(input.bytes);
  const maxInputBytes = options.maxInputBytes ?? documentIoMaxInputBytes;
  if (
    !Number.isSafeInteger(maxInputBytes) ||
    maxInputBytes < 1 ||
    maxInputBytes > documentIoMaxInputBytes ||
    bytes.byteLength > maxInputBytes
  ) {
    throw new DocumentIoError(
      "file_too_large",
      `Document exceeds the ${maxInputBytes}-byte conversion limit.`,
      { recoverable: true },
    );
  }
  const packageProbe = hasPrefix(bytes, [0x50, 0x4b, 0x03, 0x04]) || hasPrefix(bytes, [0x50, 0x4b, 0x05, 0x06])
    ? await detectDocumentFormat({ name: input.name, bytes, ...(input.mimeType ? { mimeType: input.mimeType } : {}), ...(options.signal ? { signal: options.signal } : {}) }) : null;
  let detected = packageProbe?.verified && (packageProbe.format === "docx" || packageProbe.format === "wps_ooxml")
    ? { format: packageProbe.format, warnings: [] as ReadonlyArray<DocumentIoWarning> }
    : detectSourceFormat(input.name, input.mimeType ?? "", bytes);
  if (detected.format === "docx" || detected.format === "wps_ooxml") {
    const verified = packageProbe ?? await detectDocumentFormat({ name: input.name, bytes, ...(input.mimeType ? { mimeType: input.mimeType } : {}), ...(options.signal ? { signal: options.signal } : {}) });
    if (!verified.verified || (verified.format !== "docx" && verified.format !== "wps_ooxml")) {
      throw new DocumentIoError("conversion_failed", "The selected container is not a verified word-processing document.", { sourceFormat: detected.format, recoverable: true });
    }
    detected = { format: verified.format, warnings: detected.warnings };
  }
  if (
    bytes.byteLength === 0 &&
    !["plain_text", "html", "markdown"].includes(detected.format)
  ) {
    throw new DocumentIoError("invalid_document", "Document is empty.", {
      sourceFormat: detected.format,
      recoverable: true,
    });
  }
  const warnings = [...detected.warnings];
  if (packageProbe?.features.includes("macros") && !/\.docm$/iu.test(input.name)) warnings.push({ code: "unsupported_feature", message: "Macros were detected in the actual package; they were not executed or imported." });
  if (/\.docm$/iu.test(input.name)) {
    warnings.push({
      code: "unsupported_feature",
      message:
        "Document macros were not executed or imported; only the safe document body is available.",
    });
  }
  if (/\.dotx$/iu.test(input.name)) {
    warnings.push({
      code: "unsupported_feature",
      message:
        "Template behavior is not imported; only the safe document body is available.",
    });
  }
  const clean = sanitizer(options);
  assertNotAborted(options.signal);

  switch (detected.format) {
    case "plain_text": {
      const decoded = decodeText(bytes);
      if (decoded.usedFallbackEncoding) {
        warnings.push({
          code: "encoding_fallback",
          message: `Text was decoded using ${decoded.encoding}.`,
        });
      }
      return createSafeDocument(
        plainTextToHtml(decoded.text),
        decoded.text,
        detected.format,
        "exact_text",
        warnings,
        clean,
        decoded.text,
      );
    }
    case "html": {
      const decoded = decodeText(bytes);
      if (decoded.usedFallbackEncoding) {
        warnings.push({
          code: "encoding_fallback",
          message: `HTML was decoded using ${decoded.encoding}.`,
        });
      }
      return createSafeDocument(
        decoded.text,
        null,
        detected.format,
        "sanitized_structure",
        warnings,
        clean,
        decoded.text,
      );
    }
    case "markdown": {
      const decoded = decodeText(bytes);
      if (decoded.usedFallbackEncoding) {
        warnings.push({
          code: "encoding_fallback",
          message: `Markdown was decoded using ${decoded.encoding}.`,
        });
      }
      const rendered = marked.parse(decoded.text, {
        async: false,
        gfm: true,
      }) as string;
      return createSafeDocument(
        rendered,
        null,
        detected.format,
        "basic_structure",
        warnings,
        clean,
        decoded.text,
      );
    }
    case "docx":
    case "wps_ooxml":
      return importOoxml(
        bytes,
        detected.format,
        warnings,
        clean,
        options.signal,
      );
    case "legacy_doc":
    case "legacy_wps": {
      const recovered = recoverLegacyText(bytes);
      if (recovered === null) {
        throw new DocumentIoError(
          "converter_required",
          "This legacy binary document needs an installed DOC/WPS converter.",
          {
            sourceFormat: detected.format,
            recoverable: true,
          },
        );
      }
      warnings.push({
        code: "legacy_text_recovery",
        message:
          "Only readable text could be recovered; original layout and embedded elements were not preserved.",
      });
      return createSafeDocument(
        plainTextToHtml(recovered),
        recovered,
        detected.format,
        "plain_text_recovery",
        warnings,
        clean,
        recovered,
      );
    }
  }
}

export function exportRichDocument(
  document: SafeRichDocument,
  format: DocumentTextExportFormat,
  options: DocumentIoOptions = {},
): DocumentExportResult {
  assertNotAborted(options.signal);
  validateSafeDocument(document);
  const clean = sanitizer(options);
  const sanitizedHtml = sanitizeAndTrack(document.html, clean).html;
  const warnings: DocumentIoWarning[] = [...document.warnings];
  if (sanitizedHtml !== document.html) {
    warnings.push({
      code: "sanitized_content",
      message: "Unsafe or unsupported HTML was removed during export.",
    });
  }
  let output: string;
  let mimeType: string;
  let fileExtension: DocumentExportResult["fileExtension"];

  switch (format) {
    case "plain_text":
      output = document.text;
      mimeType = "text/plain;charset=utf-8";
      fileExtension = "txt";
      break;
    case "html":
      output = `<!doctype html>\n<meta charset="utf-8">\n${sanitizedHtml}`;
      mimeType = "text/html;charset=utf-8";
      fileExtension = "html";
      break;
    case "markdown": {
      if (
        document.sourceFormat === "markdown" &&
        document.sourceText !== undefined
      ) {
        output = document.sourceText;
      } else {
        const turndown = new TurndownService({
          bulletListMarker: "-",
          codeBlockStyle: "fenced",
          emDelimiter: "*",
          headingStyle: "atx",
          strongDelimiter: "**",
        });
        output = turndown.turndown(sanitizedHtml);
      }
      mimeType = "text/markdown;charset=utf-8";
      fileExtension = "md";
      break;
    }
    default:
      throw new DocumentIoError(
        "unsupported_format",
        "Supported exports are TXT, HTML, and Markdown.",
        { recoverable: true },
      );
  }
  assertNotAborted(options.signal);
  return {
    format,
    bytes: new TextEncoder().encode(output),
    mimeType,
    fileExtension,
    warnings: warnings.slice(0, 32),
  };
}

export async function exportDocument(
  document: SafeRichDocument,
  format: DocumentExportFormat,
  options: DocumentIoOptions = {},
): Promise<DocumentExportResult> {
  if (format !== "docx") {
    return exportRichDocument(document, format, options);
  }
  assertNotAborted(options.signal);
  validateSafeDocument(document);
  const clean = sanitizer(options);
  const sanitized = sanitizeAndTrack(document.html, clean);
  const warnings: DocumentIoWarning[] = [...document.warnings];
  if (sanitized.changed) {
    warnings.push({
      code: "sanitized_content",
      message: "Unsafe or unsupported HTML was removed during export.",
    });
  }
  const file = new DocxDocument({
    creator: "YiChen",
    description: "Document exported from a local YiChen component.",
    numbering: {
      config: [
        {
          reference: "yichen-numbered-list",
          levels: [
            {
              level: 0,
              format: LevelFormat.DECIMAL,
              text: "%1.",
              style: { paragraph: { indent: { left: 720, hanging: 360 } } },
            },
          ],
        },
      ],
    },
    sections: [
      { children: docxBlocks(sanitized.html, document.text, warnings) },
    ],
  });
  const blob = await Packer.toBlob(file);
  assertNotAborted(options.signal);
  const bytes = new Uint8Array(await blob.arrayBuffer());
  if (bytes.byteLength > documentIoMaxInputBytes) {
    throw new DocumentIoError(
      "file_too_large",
      "Generated DOCX exceeds the document IO size limit.",
      { recoverable: true },
    );
  }
  return {
    format,
    bytes,
    mimeType:
      "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    fileExtension: "docx",
    warnings: warnings.slice(0, 32),
  };
}

function docxBlocks(
  html: string,
  fallbackText: string,
  warnings: DocumentIoWarning[],
): Array<Paragraph | DocxTable> {
  if (typeof DOMParser === "undefined") {
    return fallbackText.split("\n").map((text) => new Paragraph({ text }));
  }
  const body = new DOMParser().parseFromString(html, "text/html").body;
  const blocks: Array<Paragraph | DocxTable> = [];
  for (const child of body.children) {
    const block = docxBlock(child, warnings);
    if (Array.isArray(block)) blocks.push(...block);
    else if (block !== null) blocks.push(block);
  }
  if (blocks.length === 0) blocks.push(new Paragraph({ text: fallbackText }));
  return blocks;
}

function docxBlock(
  element: Element,
  warnings: DocumentIoWarning[],
): Paragraph | DocxTable | Array<Paragraph | DocxTable> | null {
  const tag = element.tagName.toLowerCase();
  if (tag === "table") return docxTable(element, warnings);
  if (tag === "ul" || tag === "ol") {
    return [...element.children]
      .filter((child) => child.tagName.toLowerCase() === "li")
      .map(
        (child) =>
          new Paragraph({
            children: docxInlineChildren(child, warnings),
            ...(tag === "ul"
              ? { bullet: { level: 0 } }
              : { numbering: { reference: "yichen-numbered-list", level: 0 } }),
          }),
      );
  }
  if (tag === "pre") {
    return new Paragraph({
      children: [
        new TextRun({ text: element.textContent ?? "", font: "Consolas" }),
      ],
      shading: { fill: "F2F4F7" },
      spacing: { before: 120, after: 120 },
    });
  }
  if (["audio", "video"].includes(tag)) {
    warnings.push({
      code: "unsupported_feature",
      message: `${tag} was exported as a text marker in DOCX.`,
    });
    return new Paragraph({ text: tag === "audio" ? "[Audio]" : "[Video]" });
  }
  const heading = headingLevel(tag);
  return new Paragraph({
    children: docxInlineChildren(element, warnings),
    ...(heading === null ? {} : { heading }),
    ...(tag === "blockquote"
      ? { indent: { left: 720 }, spacing: { before: 80, after: 80 } }
      : {}),
  });
}

function headingLevel(
  tag: string,
): (typeof HeadingLevel)[keyof typeof HeadingLevel] | null {
  switch (tag) {
    case "h1":
      return HeadingLevel.HEADING_1;
    case "h2":
      return HeadingLevel.HEADING_2;
    case "h3":
      return HeadingLevel.HEADING_3;
    case "h4":
      return HeadingLevel.HEADING_4;
    case "h5":
      return HeadingLevel.HEADING_5;
    case "h6":
      return HeadingLevel.HEADING_6;
    default:
      return null;
  }
}

type InlineStyle = Readonly<{
  bold?: boolean;
  italics?: boolean;
  strike?: boolean;
  underline?: boolean;
  font?: string;
}>;

function docxInlineChildren(
  parent: Element,
  warnings: DocumentIoWarning[],
  style: InlineStyle = {},
): ParagraphChild[] {
  const result: ParagraphChild[] = [];
  for (const node of parent.childNodes) {
    if (node.nodeType === Node.TEXT_NODE) {
      if (node.textContent !== null && node.textContent.length > 0) {
        const { underline, ...runStyle } = style;
        result.push(
          new TextRun({
            text: node.textContent,
            ...runStyle,
            ...(underline === true ? { underline: {} } : {}),
          }),
        );
      }
      continue;
    }
    if (!(node instanceof Element)) continue;
    const tag = node.tagName.toLowerCase();
    if (tag === "br") {
      result.push(new TextRun({ text: "", break: 1 }));
      continue;
    }
    if (tag === "img") {
      const image = docxImage(node, warnings);
      if (image !== null) result.push(image);
      continue;
    }
    const nextStyle: InlineStyle = {
      ...style,
      ...(["b", "strong"].includes(tag) ? { bold: true } : {}),
      ...(["em", "i"].includes(tag) ? { italics: true } : {}),
      ...(tag === "s" || tag === "del" ? { strike: true } : {}),
      ...(tag === "u" ? { underline: true } : {}),
      ...(tag === "code" ? { font: "Consolas" } : {}),
    };
    const children = docxInlineChildren(node, warnings, nextStyle);
    if (tag === "a") {
      const link = node.getAttribute("href");
      if (link !== null && /^(?:https?|mailto):/i.test(link)) {
        result.push(new ExternalHyperlink({ children, link }));
      } else {
        result.push(...children);
      }
    } else {
      result.push(...children);
    }
  }
  return result;
}

function docxImage(
  element: Element,
  warnings: DocumentIoWarning[],
): ImageRun | TextRun | null {
  const source = element.getAttribute("src") ?? "";
  const match =
    /^data:image\/(png|jpe?g|gif|bmp);base64,([A-Za-z0-9+/=]+)$/i.exec(source);
  if (match === null) {
    warnings.push({
      code: "unsupported_feature",
      message: "A non-portable image was exported as a text marker in DOCX.",
    });
    return new TextRun("[Image]");
  }
  try {
    const binary = globalThis.atob(match[2] ?? "");
    const data = Uint8Array.from(binary, (value) => value.charCodeAt(0));
    const width = boundedImageDimension(element.getAttribute("width"), 480);
    const height = boundedImageDimension(element.getAttribute("height"), 320);
    const sourceType = (match[1] ?? "png").toLowerCase();
    const type = sourceType === "jpeg" ? "jpg" : sourceType;
    if (!(["png", "jpg", "gif", "bmp"] as const).includes(type as never)) {
      return new TextRun("[Image]");
    }
    return new ImageRun({
      type: type as "png" | "jpg" | "gif" | "bmp",
      data,
      transformation: { width, height },
    });
  } catch {
    warnings.push({
      code: "unsupported_feature",
      message: "An invalid embedded image was omitted from DOCX.",
    });
    return null;
  }
}

function boundedImageDimension(value: string | null, fallback: number): number {
  const parsed = value === null ? Number.NaN : Number.parseInt(value, 10);
  return Number.isFinite(parsed)
    ? Math.max(24, Math.min(parsed, 720))
    : fallback;
}

function docxTable(element: Element, warnings: DocumentIoWarning[]): DocxTable {
  const rowElements = [
    ...element.querySelectorAll(
      ":scope > tbody > tr, :scope > thead > tr, :scope > tr",
    ),
  ];
  const rows = rowElements.map(
    (row) =>
      new TableRow({
        children: [...row.children]
          .filter((cell) => ["td", "th"].includes(cell.tagName.toLowerCase()))
          .map(
            (cell) =>
              new TableCell({
                children: [
                  new Paragraph({
                    children: docxInlineChildren(cell, warnings),
                  }),
                ],
              }),
          ),
      }),
  );
  return new DocxTable({
    rows:
      rows.length > 0
        ? rows
        : [
            new TableRow({
              children: [new TableCell({ children: [new Paragraph("")] })],
            }),
          ],
  });
}

async function importOoxml(
  bytes: Uint8Array,
  sourceFormat: "docx" | "wps_ooxml",
  initialWarnings: ReadonlyArray<DocumentIoWarning>,
  clean: HtmlSanitizer,
  signal: AbortSignal | undefined,
): Promise<SafeRichDocument> {
  assertNotAborted(signal);
  try {
    const arrayBuffer = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    ) as ArrayBuffer;
    const nodeBufferConstructor = (
      globalThis as typeof globalThis & {
        Buffer?: Readonly<{
          from(value: ArrayBuffer): unknown;
        }>;
      }
    ).Buffer;
    const mammothInput =
      nodeBufferConstructor === undefined
        ? { arrayBuffer }
        : { buffer: nodeBufferConstructor.from(arrayBuffer) };
    const result = await mammoth.convertToHtml(
      mammothInput as { arrayBuffer: ArrayBuffer },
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
    assertNotAborted(signal);
    const warnings: DocumentIoWarning[] = [...initialWarnings];
    for (const message of result.messages.slice(0, 32)) {
      warnings.push({
        code: "unsupported_feature",
        message: message.message,
      });
    }
    return createSafeDocument(
      result.value,
      null,
      sourceFormat,
      "basic_structure",
      warnings,
      clean,
    );
  } catch (error) {
    if (error instanceof DocumentIoError) throw error;
    throw new DocumentIoError(
      "conversion_failed",
      "The OOXML document could not be converted.",
      { sourceFormat, recoverable: true, cause: error },
    );
  }
}

function createSafeDocument(
  sourceHtml: string,
  knownText: string | null,
  sourceFormat: DocumentSourceFormat,
  fidelity: DocumentFidelity,
  initialWarnings: ReadonlyArray<DocumentIoWarning>,
  clean: HtmlSanitizer,
  sourceText?: string,
): SafeRichDocument {
  const sanitized = sanitizeAndTrack(sourceHtml, clean);
  const warnings = [...initialWarnings];
  if (sanitized.changed) {
    warnings.push({
      code: "sanitized_content",
      message: "Unsafe or unsupported HTML was removed during import.",
    });
  }
  return {
    contractVersion: documentIoContractVersion,
    html: sanitized.html,
    text: normalizeNewlines(knownText ?? safeHtmlToText(sanitized.html)),
    ...(sourceText === undefined
      ? {}
      : { sourceText }),
    sourceFormat,
    fidelity,
    warnings: warnings.slice(0, 32),
  };
}

function sanitizeAndTrack(
  html: string,
  clean: HtmlSanitizer,
): Readonly<{ html: string; changed: boolean }> {
  const sanitized = clean(html);
  if (typeof sanitized !== "string") {
    throw new DocumentIoError(
      "conversion_failed",
      "The HTML sanitizer returned an invalid result.",
    );
  }
  return { html: sanitized, changed: sanitized !== html };
}

function validateSafeDocument(document: SafeRichDocument): void {
  const sourceFormats: ReadonlyArray<DocumentSourceFormat> = [
    "plain_text",
    "html",
    "markdown",
    "docx",
    "wps_ooxml",
    "legacy_doc",
    "legacy_wps",
  ];
  const fidelities: ReadonlyArray<DocumentFidelity> = [
    "exact_text",
    "sanitized_structure",
    "basic_structure",
    "plain_text_recovery",
  ];
  if (
    document.contractVersion !== documentIoContractVersion ||
    !sourceFormats.includes(document.sourceFormat) ||
    !fidelities.includes(document.fidelity) ||
    document.html.includes("\0") ||
    document.text.includes("\0") ||
    document.sourceText?.includes("\0") === true ||
    document.warnings.length > 32 ||
    new TextEncoder().encode(document.html).byteLength +
      new TextEncoder().encode(document.text).byteLength >
      documentIoMaxInputBytes
  ) {
    throw new DocumentIoError(
      "invalid_document",
      "Rich document does not match the document IO contract.",
    );
  }
}

function detectSourceFormat(
  name: string,
  mimeType: string,
  bytes: Uint8Array,
): Readonly<{
  format: DocumentSourceFormat;
  warnings: ReadonlyArray<DocumentIoWarning>;
}> {
  const extension = fileExtension(name);
  const zip = hasPrefix(bytes, [0x50, 0x4b, 0x03, 0x04]);
  const ole = hasPrefix(
    bytes,
    [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1],
  );
  const warnings: DocumentIoWarning[] = [];

  if (
    extension === "docx" ||
    extension === "docm" ||
    extension === "dotx" ||
    extension === "wps" ||
    extension === "doc"
  ) {
    if (zip) {
      if (extension === "wps") return { format: "wps_ooxml", warnings };
      if (extension === "doc") {
        warnings.push({
          code: "format_mismatch",
          message: "The .doc file contains OOXML and was treated as DOCX.",
        });
      }
      return { format: "docx", warnings };
    }
    if (ole) {
      return {
        format: extension === "wps" ? "legacy_wps" : "legacy_doc",
        warnings,
      };
    }
    throw new DocumentIoError(
      "invalid_document",
      `The .${extension} file does not contain a recognized document container.`,
      { recoverable: true },
    );
  }

  if (extension === "html" || extension === "htm" || mimeType === "text/html") {
    return { format: "html", warnings };
  }
  if (
    extension === "md" ||
    extension === "markdown" ||
    mimeType === "text/markdown"
  ) {
    return { format: "markdown", warnings };
  }
  if (
    extension === "txt" ||
    extension === "text" ||
    mimeType.startsWith("text/plain")
  ) {
    return { format: "plain_text", warnings };
  }
  throw new DocumentIoError(
    "unsupported_format",
    "Supported imports are TXT, HTML, Markdown, DOCX, and OOXML-based WPS files.",
    { recoverable: true },
  );
}

function decodeText(bytes: Uint8Array): Readonly<{
  text: string;
  encoding: string;
  usedFallbackEncoding: boolean;
}> {
  try {
    const source = decodeSourceText(bytes);
    return { text: source.text, encoding: source.encoding, usedFallbackEncoding: source.inferredEncoding };
  } catch (cause) {
    throw new DocumentIoError("invalid_document", "The source is not valid supported text.", { recoverable: true, cause });
  }
}

function recoverLegacyText(bytes: Uint8Array): string | null {
  const candidates: string[] = [];
  for (const alignment of [0, 1]) {
    let run = "";
    for (let index = alignment; index + 1 < bytes.byteLength; index += 2) {
      const codeUnit = (bytes[index] ?? 0) | ((bytes[index + 1] ?? 0) << 8);
      if (isReadableCodeUnit(codeUnit)) {
        run += String.fromCharCode(codeUnit);
      } else {
        pushReadableRun(candidates, run, 12);
        run = "";
      }
    }
    pushReadableRun(candidates, run, 12);
  }
  const unique = [...new Set(candidates.map((value) => value.trim()))].filter(
    (value) => value.length >= 12 && !looksLikeOleMetadata(value),
  );
  const recovered = unique.join("\n").trim();
  return recovered.length >= 20 ? recovered : null;
}

function pushReadableRun(
  output: string[],
  value: string,
  minimum: number,
): void {
  const normalized = normalizeNewlines(value)
    .replace(/[\t ]+/g, " ")
    .trim();
  if (normalized.length >= minimum) output.push(normalized);
}

function isReadableCodeUnit(value: number): boolean {
  return (
    value === 9 ||
    value === 10 ||
    value === 13 ||
    (value >= 0x20 && value <= 0x7e) ||
    (value >= 0x3400 && value <= 0x9fff) ||
    (value >= 0x3040 && value <= 0x30ff) ||
    (value >= 0xac00 && value <= 0xd7af)
  );
}

function looksLikeOleMetadata(value: string): boolean {
  const normalized = value.toLowerCase();
  return [
    "compobj",
    "microsoft office word",
    "root entry",
    "summaryinformation",
    "word.document",
  ].some((marker) => normalized.includes(marker));
}

function plainTextToHtml(text: string): string {
  return normalizeNewlines(text)
    .split("\n\n")
    .map(
      (paragraph) => `<p>${escapeHtml(paragraph).replaceAll("\n", "<br>")}</p>`,
    )
    .join("\n");
}

function safeHtmlToText(html: string): string {
  if (typeof DOMParser !== "undefined") {
    const parsed = new DOMParser().parseFromString(html, "text/html");
    return parsed.body.innerText || parsed.body.textContent || "";
  }
  return decodeHtmlEntities(
    html
      .replace(/<\s*br\s*\/?\s*>/gi, "\n")
      .replace(/<\/(?:blockquote|div|h[1-6]|li|ol|p|pre|table|tr|ul)>/gi, "\n")
      .replace(/<[^>]*>/g, ""),
  )
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

function decodeHtmlEntities(value: string): string {
  const named: Readonly<Record<string, string>> = {
    amp: "&",
    apos: "'",
    gt: ">",
    lt: "<",
    nbsp: " ",
    quot: '"',
  };
  return value.replace(
    /&(#x[0-9a-f]+|#\d+|[a-z]+);/gi,
    (entity, code: string) => {
      if (code.startsWith("#x")) {
        return String.fromCodePoint(Number.parseInt(code.slice(2), 16));
      }
      if (code.startsWith("#")) {
        return String.fromCodePoint(Number.parseInt(code.slice(1), 10));
      }
      return named[code.toLowerCase()] ?? entity;
    },
  );
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function normalizeNewlines(value: string): string {
  return value.replace(/\r\n?/g, "\n").replaceAll("\0", "");
}

function asUint8Array(bytes: ArrayBuffer | Uint8Array): Uint8Array {
  return bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
}

function fileExtension(name: string): string {
  const leaf = name.replaceAll("\\", "/").split("/").at(-1) ?? "";
  const separator = leaf.lastIndexOf(".");
  return separator > 0 ? leaf.slice(separator + 1).toLowerCase() : "";
}

function hasPrefix(bytes: Uint8Array, prefix: ReadonlyArray<number>): boolean {
  return prefix.every((value, index) => bytes[index] === value);
}

function assertNotAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted) {
    throw new DocumentIoError("aborted", "Document conversion was cancelled.", {
      recoverable: true,
      cause: signal.reason,
    });
  }
}
