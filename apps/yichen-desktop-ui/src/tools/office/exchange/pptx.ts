import { XMLParser } from "fast-xml-parser";
import PptxGenJS from "pptxgenjs";
import { parse } from "pptxtojson/dist/index.js";
import type {
  DeckElement,
  DeckElementBase,
  DeckPage,
  DeckTextElement,
  NativeDeckDocument,
  OfficeConversionLoss,
  OfficeExchangeProfile,
  OfficeExportResult,
  OfficeImportResult,
} from "../contracts/index.js";
import {
  createDeckDocument,
  validateDeckDocument,
} from "../slides/controller.js";
import {
  assertNotAborted,
  ConversionLossList,
  copyName,
  type ExchangeOptions,
  inspectOfficePackage,
  list,
  loss,
  OfficeExchangeError,
  requireConsent,
  uniqueLosses,
} from "./common.js";

export const PPTX_PROFILE: OfficeExchangeProfile = Object.freeze({
  id: "yichen.pptx.finite-objects.v1",
  version: 1,
  format: "pptx",
  kind: "deck",
  description:
    "Finite pages with plain uniformly styled text, embedded PNG/JPEG/WebP and rectangle/ellipse/line objects. No masters, animation, groups, charts or exact font layout.",
});
const mime =
  "application/vnd.openxmlformats-officedocument.presentationml.presentation";
const hex = (value: unknown, fallback: string) =>
  typeof value === "string" && /^#?[a-f\d]{6}$/i.test(value)
    ? `#${value.replace(/^#/, "")}`
    : fallback;
const number = (value: unknown, fallback: number) =>
  typeof value === "number" && Number.isFinite(value) ? value : fallback;
const id = (prefix: string) => `${prefix}-${crypto.randomUUID()}`;

function inertTextHtml(html: string) {
  const nodes = new XMLParser({
    preserveOrder: true,
    ignoreAttributes: false,
    processEntities: true,
    htmlEntities: true,
    trimValues: false,
    unpairedTags: ["br", "img"],
  }).parse(html);
  let text = "",
    paragraphStyle = "";
  const spanStyles: string[] = [];
  let count = 0;
  const walk = (items: any[], depth: number) => {
    if (depth > 60)
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Slide text nesting exceeds the profile.",
      );
    for (const node of items) {
      if (++count > 50000)
        throw new OfficeExchangeError(
          "limit_exceeded",
          "Slide text structure exceeds the profile.",
        );
      if (node["#text"] !== undefined) text += String(node["#text"]);
      for (const [tag, children] of Object.entries(node)) {
        if (tag === "#text" || tag === ":@") continue;
        const style = String(node[":@"]?.["@_style"] ?? "");
        if (tag === "span") spanStyles.push(style);
        if (tag === "p" && !paragraphStyle) paragraphStyle = style;
        if (tag === "br") text += "\n";
        else if (Array.isArray(children)) walk(children, depth + 1);
        if (tag === "p") text += "\n";
      }
    }
  };
  walk(nodes, 0);
  return {
    text: text.endsWith("\n") ? text.slice(0, -1) : text,
    spanStyles,
    paragraphStyle,
  };
}
const plainText = (html: string) => inertTextHtml(html).text;

function textElement(
  raw: Record<string, any>,
  base: DeckElementBase,
  losses: OfficeConversionLoss[],
  location: string,
): DeckTextElement {
  const html = String(raw.content ?? ""),
    parsed = inertTextHtml(html),
    span = parsed.spanStyles[0] ?? "",
    paragraph = parsed.paragraphStyle;
  const style = new Map(
    span.split(";").map((pair) => {
      const at = pair.indexOf(":");
      return [
        pair.slice(0, at).trim().toLowerCase(),
        pair.slice(at + 1).trim(),
      ] as const;
    }),
  );
  const allStyles = parsed.spanStyles;
  if (
    new Set(allStyles).size > 1 ||
    /<(?:ul|ol|li)|(?:text-decoration:.*line-through|baseline|letter-spacing|text-shadow|gradient|href=)/i.test(
      html,
    )
  )
    losses.push(
      loss(
        "pptx.text.rich_runs",
        location,
        "Mixed text runs, lists, links, spacing and text effects are flattened to one editable text style.",
      ),
    );
  const font = style.get("font-family")?.replace(/["']/g, "") ?? "Arial",
    fontSize = Number.parseFloat(style.get("font-size") ?? "24");
  if (font !== "Arial")
    losses.push(
      loss(
        "pptx.font.local_fallback",
        location,
        `Font ${font} is retained by name only; it is not downloaded or embedded.`,
        "warning",
      ),
    );
  if (raw.isVertical || raw.autoFit || raw.textInset || raw.wrap === false)
    losses.push(
      loss(
        "pptx.text.layout",
        location,
        "Vertical text, autofit, insets and exact line wrapping are not retained.",
      ),
    );
  const alignMatch = paragraph.match(/text-align\s*:\s*(left|center|right)/i);
  return {
    ...base,
    id: id("text"),
    type: "text",
    text: parsed.text,
    fontFamily: font.slice(0, 128),
    fontSize: Math.min(
      400,
      Math.max(1, Number.isFinite(fontSize) ? fontSize : 24),
    ),
    color: hex(style.get("color"), "#223038"),
    bold: /^(bold|[6-9]00)$/.test(style.get("font-weight") ?? ""),
    italic: style.get("font-style") === "italic",
    underline: (style.get("text-decoration") ?? "").includes("underline"),
    align: (alignMatch?.[1]?.toLowerCase() ?? "left") as
      | "left"
      | "center"
      | "right",
    verticalAlign:
      raw.vAlign === "mid"
        ? "middle"
        : raw.vAlign === "bottom"
          ? "bottom"
          : "top",
  };
}

export async function importPptxCore(
  name: string,
  bytes: Uint8Array,
  options: ExchangeOptions = {},
): Promise<OfficeImportResult> {
  const archive = await inspectOfficePackage(bytes, "pptx", options),
    losses = new ConversionLossList();
  if (
    list(archive.xml.get("ppt/presentation.xml")?.presentation?.sldIdLst?.sldId)
      .length > 200
  )
    throw new OfficeExchangeError(
      "limit_exceeded",
      "Presentation exceeds the 200-page budget.",
    );
  for (const [path, xml] of archive.xml) {
    if (/ppt\/(charts|diagrams)\//.test(path))
      losses.push(
        loss(
          "pptx.chart_or_smartart",
          path,
          "Charts and SmartArt are outside the finite-object profile.",
        ),
      );
    if (/ppt\/slideMasters\//.test(path))
      losses.push(
        loss(
          "pptx.master.flattened",
          path,
          "Master and theme inheritance is not preserved. Recognized layout objects are flattened.",
          "warning",
        ),
      );
    if (/ppt\/slides\/slide\d+\.xml$/.test(path)) {
      if (xml.sld?.timing || xml.sld?.transition)
        losses.push(
          loss(
            "pptx.animation_or_transition",
            path,
            "Animation timelines and transitions are not imported.",
          ),
        );
      const tree = xml.sld?.cSld?.spTree;
      if (tree?.grpSp)
        losses.push(
          loss(
            "pptx.group",
            path,
            "Grouped objects are not part of this editable profile.",
          ),
        );
      if (tree?.graphicFrame)
        losses.push(
          loss(
            "pptx.graphic_frame",
            path,
            "Tables, charts, diagrams and embedded graphic frames are omitted.",
          ),
        );
      if (xml.sld?.extLst)
        losses.push(
          loss(
            "pptx.extension",
            path,
            "Unknown slide extension features are not retained.",
          ),
        );
    }
  }
  assertNotAborted(options.signal);
  const source = bytes.slice();
  let parsed: any;
  try {
    parsed = await parse(source.buffer, {
      imageMode: "base64",
      videoMode: "none",
      audioMode: "none",
    });
  } catch (cause) {
    throw new OfficeExchangeError(
      "invalid_file",
      `PPTX parser failed: ${cause instanceof Error ? cause.message : String(cause)}`,
    );
  }
  assertNotAborted(options.signal);
  if (!Array.isArray(parsed.slides) || !parsed.slides.length)
    throw new OfficeExchangeError(
      "invalid_file",
      "PPTX contains no finite slides.",
    );
  const document = createDeckDocument(id("deck"), name.replace(/\.pptx$/i, "")),
    assets: NativeDeckDocument["assets"][number][] = [],
    assetIds = new Map<string, string>(),
    pages: DeckPage[] = [];
  const width = number(parsed.size?.width, 960),
    height = number(parsed.size?.height, 540);
  for (const [pageIndex, rawPage] of parsed.slides.entries()) {
    const elements: DeckElement[] = [],
      pageLocation = `slide:${pageIndex + 1}`;
    const background =
      rawPage.fill?.type === "color"
        ? hex(rawPage.fill.value, "#ffffff")
        : "#ffffff";
    if (rawPage.fill?.type && rawPage.fill.type !== "color")
      losses.push(
        loss(
          "pptx.background",
          pageLocation,
          "Only solid page backgrounds are retained.",
        ),
      );
    const ordered = [
      ...[...(rawPage.layoutElements ?? [])].sort(
        (a, b) => number(a.order, 0) - number(b.order, 0),
      ),
      ...[...(rawPage.elements ?? [])].sort(
        (a, b) => number(a.order, 0) - number(b.order, 0),
      ),
    ];
    for (const [index, raw] of ordered.entries()) {
      const location = `${pageLocation}/object:${index + 1}`,
        base: DeckElementBase = {
          id: id("element"),
          x: number(raw.left, 0),
          y: number(raw.top, 0),
          width: Math.max(1, number(raw.width, 1)),
          height: Math.max(1, number(raw.height, 1)),
          rotation: number(raw.rotate, 0),
          opacity: 1,
        };
      if (
        raw.isFlipV ||
        raw.isFlipH ||
        raw.shadow ||
        raw.filters ||
        raw.link ||
        (raw.borderType && raw.borderType !== "solid")
      )
        losses.push(
          loss(
            "pptx.object.effects",
            location,
            "Flips, shadows, filters, links and non-solid borders are not retained.",
          ),
        );
      if (raw.type === "text")
        elements.push(textElement(raw, base, losses, location));
      else if (raw.type === "image") {
        const data: unknown = raw.base64 ?? raw.src,
          match =
            typeof data === "string"
              ? data.match(
                  /^data:(image\/(?:png|jpeg|jpg|webp));base64,([A-Za-z0-9+/=]+)$/,
                )
              : null;
        const matchedMime = match?.[1],
          dataBase64 = match?.[2];
        if (!matchedMime || !dataBase64) {
          losses.push(
            loss(
              "pptx.image.unsupported",
              location,
              "Only embedded PNG, JPEG and WebP raster pictures are imported.",
            ),
          );
          continue;
        }
        if (
          (raw.rect &&
            Object.values(raw.rect).some((value) => Number(value) !== 0)) ||
          (raw.geom && raw.geom !== "rect")
        )
          losses.push(
            loss(
              "pptx.image.crop",
              location,
              "Image crop paths and rectangles are not preserved.",
            ),
          );
        let assetId = assetIds.get(dataBase64);
        if (!assetId) {
          assetId = id("asset");
          assetIds.set(dataBase64, assetId);
          assets.push({
            id: assetId,
            mime: (matchedMime === "image/jpg" ? "image/jpeg" : matchedMime) as
              | "image/png"
              | "image/jpeg"
              | "image/webp",
            dataBase64,
            byteLength:
              Math.floor((dataBase64.length * 3) / 4) -
              (dataBase64.endsWith("==")
                ? 2
                : dataBase64.endsWith("=")
                  ? 1
                  : 0),
          });
        }
        elements.push({ ...base, type: "image", assetId, fit: "contain" });
      } else if (raw.type === "shape") {
        const shape = (
          { rect: "rectangle", ellipse: "ellipse", line: "line" } as const
        )[raw.shapType as "rect" | "ellipse" | "line"];
        if (!shape)
          losses.push(
            loss(
              "pptx.shape.unsupported",
              location,
              `Shape ${String(raw.shapType)} is omitted; its text remains editable.`,
            ),
          );
        else {
          if (raw.fill?.type && raw.fill.type !== "color")
            losses.push(
              loss(
                "pptx.shape.fill",
                location,
                "Only solid shape fills are retained.",
              ),
            );
          if (raw.fill || number(raw.borderWidth, 0) > 0 || !raw.content)
            elements.push({
              ...base,
              type: "shape",
              shape,
              fill:
                raw.fill?.type === "color"
                  ? hex(raw.fill.value, "transparent")
                  : "transparent",
              stroke: hex(raw.borderColor, "#223038"),
              strokeWidth: Math.max(
                0,
                Math.min(100, number(raw.borderWidth, 0)),
              ),
            });
        }
        if (raw.content && plainText(raw.content))
          elements.push(textElement(raw, base, losses, location));
      } else
        losses.push(
          loss(
            `pptx.object.${
              String(raw.type)
                .replace(/[^a-z_]/gi, "")
                .slice(0, 30) || "unknown"
            }`,
            location,
            `Object type ${String(raw.type)} is outside the finite-object profile.`,
          ),
        );
    }
    pages.push({
      id: id("page"),
      name: `Slide ${pageIndex + 1}`,
      background,
      notes: plainText(String(rawPage.note ?? "")),
      elements,
    });
  }
  const result: NativeDeckDocument = {
    ...document,
    assets,
    model: { width, height, pages },
  };
  validateDeckDocument(result);
  return {
    document: result,
    source: { name, mime, bytes: bytes.slice() },
    profile: PPTX_PROFILE,
    losses: uniqueLosses(losses),
    sourceUntouched: true,
  };
}

export function inspectPptxExport(
  document: NativeDeckDocument,
): OfficeConversionLoss[] {
  validateDeckDocument(document);
  const losses = new ConversionLossList();
  for (const [pi, page] of document.model.pages.entries())
    for (const el of page.elements) {
      if (el.type === "text" && el.fontFamily !== "Arial")
        losses.push(
          loss(
            "pptx.font.local_fallback",
            `slide:${pi + 1}/${el.id}`,
            `Font ${el.fontFamily} is named but not embedded; rendering depends on local fonts.`,
            "warning",
          ),
        );
      if (el.type === "image" && el.fit === "cover")
        losses.push(
          loss(
            "pptx.image.cover",
            `slide:${pi + 1}/${el.id}`,
            "PPTX copy uses a stretched editable image rather than native cover cropping.",
          ),
        );
    }
  return uniqueLosses(losses);
}

export async function exportPptxCore(
  document: NativeDeckDocument,
  options: ExchangeOptions = {},
): Promise<OfficeExportResult> {
  const losses = inspectPptxExport(document);
  requireConsent(losses, options.consent);
  assertNotAborted(options.signal);
  const pptx = new PptxGenJS();
  pptx.defineLayout({
    name: "YICHEN_FINITE",
    width: document.model.width / 72,
    height: document.model.height / 72,
  });
  pptx.layout = "YICHEN_FINITE";
  pptx.author = "Yichen";
  pptx.subject = "Editable finite-object copy";
  pptx.title = document.title;
  for (const page of document.model.pages) {
    const slide = pptx.addSlide();
    slide.background = { color: page.background.replace("#", "") };
    if (page.notes) slide.addNotes(page.notes);
    for (const el of page.elements) {
      const base = {
        x: el.x / 72,
        y: el.y / 72,
        w: el.width / 72,
        h: el.height / 72,
        rotate: el.rotation,
        transparency: (1 - el.opacity) * 100,
        objectName: el.id,
      };
      if (el.type === "text")
        slide.addText(el.text, {
          ...base,
          lang: "zh-CN",
          fontFace: el.fontFamily,
          fontSize: el.fontSize,
          color: el.color.replace("#", ""),
          bold: el.bold,
          italic: el.italic,
          underline: { style: el.underline ? "sng" : "none" },
          align: el.align,
          valign: el.verticalAlign,
          margin: 0,
          breakLine: false,
          fit: "resize",
        });
      else if (el.type === "shape")
        slide.addShape(
          el.shape === "rectangle"
            ? pptx.ShapeType.rect
            : el.shape === "ellipse"
              ? pptx.ShapeType.ellipse
              : pptx.ShapeType.line,
          {
            ...base,
            fill: {
              color:
                el.fill === "transparent" ? "FFFFFF" : el.fill.replace("#", ""),
              transparency:
                el.fill === "transparent" ? 100 : (1 - el.opacity) * 100,
            },
            line: {
              color:
                el.stroke === "transparent"
                  ? "FFFFFF"
                  : el.stroke.replace("#", ""),
              transparency:
                el.stroke === "transparent" ? 100 : (1 - el.opacity) * 100,
              width: el.strokeWidth,
            },
          },
        );
      else {
        const asset = document.assets.find((value) => value.id === el.assetId)!;
        slide.addImage({
          ...base,
          data: `data:${asset.mime};base64,${asset.dataBase64}`,
        });
      }
    }
  }
  const data = await pptx.write({
    outputType: "uint8array",
    compression: true,
  });
  assertNotAborted(options.signal);
  const bytes =
    data instanceof Uint8Array ? data : new Uint8Array(data as ArrayBuffer);
  return {
    bytes,
    mime,
    suggestedName: copyName(document.title, "pptx"),
    profile: PPTX_PROFILE,
    losses,
  };
}
