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
import type { DocumentIoWarning } from "./document-io.js";

export function packRichDocumentDocx(
  html: string,
  text: string,
  warnings: DocumentIoWarning[],
): Promise<Blob> {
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
      { children: docxBlocks(html, text, warnings) },
    ],
  });
  return Packer.toBlob(file);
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
