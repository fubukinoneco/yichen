import { getElementListByHTML } from "@hufe921/canvas-editor";
import {
  defaultPage,
  emptyFlow,
  type NotebookDocument,
  type PageSpec,
  paperSizes,
} from "../../document-core/contracts.js";
import {
  newDocument,
  validateDocument,
} from "../../document-core/document-model.js";
import { importDocumentBytes } from "../../document-io/document-io.js";
import {
  OFFICE_BUDGETS,
  type OfficeConversionLoss,
  type OfficeExchangeProfile,
  type OfficeImportedSource,
  type OfficeRasterAsset,
  type OfficeTextImportResult,
} from "../contracts/index.js";
import { inspectOfficeRasterAsset } from "../host/raster-assets.js";
import {
  assertNotAborted,
  loss,
  OfficeExchangeError,
  uniqueLosses,
} from "./common.js";
import {
  assertBoundedDocxHtml,
  DOCX_MAX_HTML_BYTES,
  DOCX_MAX_HTML_NODES,
} from "./docx-core.js";

export const DOCX_PAGED_PROFILE: OfficeExchangeProfile = Object.freeze({
  id: "yichen.docx.paged-copy.v1",
  version: 1,
  format: "docx",
  kind: "text",
  description:
    "Sanitized structural DOCX text, tables and embedded raster images become a new paged Notebook copy. Word pagination and package metadata are not preserved.",
});

export type OfficePagedImportOptions = Readonly<{
  id?: string;
  title?: string;
  page?: PageSpec;
  signal?: AbortSignal;
}>;
export type OfficePagedImportResult = Readonly<{
  document: NotebookDocument;
  source: OfficeImportedSource;
  profile: OfficeExchangeProfile;
  losses: readonly OfficeConversionLoss[];
  sourceUntouched: true;
}>;

const tags = new Set([
  "p",
  "div",
  "span",
  "br",
  "hr",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "strong",
  "b",
  "em",
  "i",
  "u",
  "s",
  "del",
  "sub",
  "sup",
  "ul",
  "ol",
  "li",
  "blockquote",
  "pre",
  "code",
  "a",
  "table",
  "thead",
  "tbody",
  "tfoot",
  "tr",
  "th",
  "td",
  "colgroup",
  "col",
  "img",
]);

function prepareHtml(
  html: string,
  innerWidth: number,
  losses: OfficeConversionLoss[],
) {
  assertBoundedDocxHtml(html);
  const template = document.createElement("template");
  // Template contents are inert; validate all resources before the upstream measuring DOM is attached.
  template.innerHTML = html;
  const elements = [...template.content.querySelectorAll("*")];
  if (elements.length > DOCX_MAX_HTML_NODES)
    throw new OfficeExchangeError(
      "limit_exceeded",
      "Paged import exceeds the HTML node budget.",
    );
  let totalBytes = 0,
    totalPixels = 0,
    images = 0;
  for (const element of elements) {
    const tag = element.localName;
    if (
      element.namespaceURI !== "http://www.w3.org/1999/xhtml" ||
      !tags.has(tag)
    ) {
      throw new OfficeExchangeError(
        "unsupported_structure",
        `HTML element ${tag} is outside the paged copy profile.`,
        [
          loss(
            "paged.element.unsupported",
            tag,
            "Unsupported structure is not silently flattened.",
          ),
        ],
      );
    }
    if (
      element.hasAttribute("srcset") ||
      element.hasAttribute("onload") ||
      element.hasAttribute("onerror")
    )
      throw new OfficeExchangeError(
        "unsupported_asset",
        "Active or responsive resources are not admitted.",
      );
    if (
      element instanceof HTMLElement &&
      (element.style.backgroundImage || element.style.listStyleImage)
    )
      throw new OfficeExchangeError(
        "unsupported_asset",
        "CSS resources are not loaded by paged conversion.",
      );
    if (tag === "table" && element.parentElement?.closest("table"))
      throw new OfficeExchangeError(
        "unsupported_structure",
        "Nested tables require a separate mapping profile.",
      );
    if (element.hasAttribute("style") || element.hasAttribute("class"))
      losses.push(
        loss(
          "paged.style.approximation",
          tag,
          "Only the incumbent Canvas Editor's basic inline styling is mapped; CSS/class layout is not preserved.",
          "warning",
        ),
      );
    if (tag === "a") {
      const href = element.getAttribute("href") ?? "";
      if (href && !/^(https?:|mailto:)/iu.test(href)) {
        losses.push(
          loss(
            "paged.link.target",
            "a",
            "Relative and bookmark targets become text instead of a link to the current app.",
          ),
        );
        element.replaceWith(...element.childNodes);
      }
    }
    if (tag !== "img") continue;
    const source = element.getAttribute("src") ?? "";
    const match =
      /^data:(image\/(?:png|jpeg|jpg|webp));base64,([A-Za-z0-9+/=]+)$/iu.exec(
        source,
      );
    const mime = match?.[1]?.toLowerCase(),
      dataBase64 = match?.[2];
    if (!mime || !dataBase64)
      throw new OfficeExchangeError(
        "unsupported_asset",
        "Paged import accepts embedded PNG, JPEG and WebP images only; external resources are not fetched.",
      );
    if (++images > OFFICE_BUDGETS.maxAssets)
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Paged image count exceeds the asset budget.",
      );
    const asset: OfficeRasterAsset = {
      id: `paged-image-${images}`,
      mime: (mime === "image/jpg"
        ? "image/jpeg"
        : mime) as OfficeRasterAsset["mime"],
      dataBase64,
      byteLength:
        Math.floor((dataBase64.length * 3) / 4) -
        (dataBase64.endsWith("==") ? 2 : dataBase64.endsWith("=") ? 1 : 0),
    };
    const dimensions = inspectOfficeRasterAsset(asset);
    totalBytes += asset.byteLength;
    totalPixels += dimensions.width * dimensions.height;
    if (
      totalBytes > OFFICE_BUDGETS.maxTotalAssetBytes ||
      totalPixels > OFFICE_BUDGETS.maxTotalAssetPixels
    )
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Paged images exceed the combined asset budget.",
      );
    const statedWidth = Number(element.getAttribute("width")),
      statedHeight = Number(element.getAttribute("height"));
    const width =
      statedWidth > 0 && Number.isFinite(statedWidth)
        ? statedWidth
        : dimensions.width;
    const height =
      statedHeight > 0 && Number.isFinite(statedHeight)
        ? statedHeight
        : dimensions.height;
    const scale = Math.min(1, innerWidth / width, 4_096 / height);
    element.setAttribute(
      "width",
      String(Math.max(1, Math.round(width * scale))),
    );
    element.setAttribute(
      "height",
      String(Math.max(1, Math.round(height * scale))),
    );
    if (scale < 1)
      losses.push(
        loss(
          "paged.image.size",
          `image:${images}`,
          "The image is scaled to fit the paged import bounds.",
          "warning",
        ),
      );
  }
  return {
    html: template.innerHTML,
    images,
    tables: elements.filter((element) => element.localName === "table").length,
  };
}

function countMappedObjects(value: unknown, kind: string): number {
  if (Array.isArray(value))
    return value.reduce(
      (count, child) => count + countMappedObjects(child, kind),
      0,
    );
  if (!value || typeof value !== "object") return 0;
  const object = value as Record<string, unknown>;
  return (
    (object.type === kind ? 1 : 0) +
    Object.values(object).reduce<number>(
      (count, child) => count + countMappedObjects(child, kind),
      0,
    )
  );
}

/** Produces a candidate only. The caller must review all losses before owner persistence. */
export async function createPagedDocumentFromOfficeText(
  imported: OfficeTextImportResult,
  options: OfficePagedImportOptions = {},
): Promise<OfficePagedImportResult> {
  assertNotAborted(options.signal);
  if (typeof document === "undefined" || !document.body)
    throw new OfficeExchangeError(
      "environment_unavailable",
      "Paged structural conversion requires the existing browser document environment.",
    );
  if (
    imported.profile.format !== "docx" ||
    imported.document.contractVersion !== 1 ||
    imported.document.sourceFormat !== "docx" ||
    !imported.source.bytes.byteLength ||
    imported.source.bytes.byteLength > 32 * 1024 * 1024
  )
    throw new OfficeExchangeError(
      "invalid_source",
      "A bounded DOCX text import with retained source bytes is required.",
    );
  const base = newDocument(
    options.title ?? imported.source.name.replace(/\.docx$/iu, ""),
    emptyFlow(),
    options.page ?? defaultPage(),
  );
  const page = base.page,
    size = paperSizes[page.paper],
    widthMm = page.landscape ? size[1] : size[0];
  const innerWidth =
    ((widthMm - page.margins[1] - page.margins[3]) * 96) / 25.4;
  if (!Number.isFinite(innerWidth) || innerWidth < 1)
    throw new OfficeExchangeError(
      "invalid_source",
      "Invalid page content width.",
    );
  const losses: OfficeConversionLoss[] = [
    ...imported.losses,
    loss(
      "paged.structure.basic",
      "document",
      "The paged copy uses structural paragraphs, tables and raster images, not Word pagination or source-package preservation.",
      "warning",
    ),
  ];
  const inertHtml = prepareHtml(imported.document.html, innerWidth, losses);
  const clean = await importDocumentBytes(
    {
      name: "paged-copy.html",
      mimeType: "text/html",
      bytes: new TextEncoder().encode(inertHtml.html),
    },
    {
      maxInputBytes: DOCX_MAX_HTML_BYTES,
      ...(options.signal ? { signal: options.signal } : {}),
    },
  );
  assertNotAborted(options.signal);
  const safeHtml = prepareHtml(clean.html, innerWidth, losses);
  const elements = getElementListByHTML(safeHtml.html, { innerWidth });
  assertNotAborted(options.signal);
  if (!elements.length && (clean.text.trim() || safeHtml.images))
    throw new OfficeExchangeError(
      "conversion_failed",
      "The paged mapping did not preserve nonempty content.",
    );
  const native = validateDocument({
    ...base,
    ...(options.id ? { id: options.id } : {}),
    content: {
      header: [],
      main: elements.length ? elements : [{ value: "" }],
      footer: [],
    },
  });
  if (
    countMappedObjects(native.content, "image") !== safeHtml.images ||
    countMappedObjects(native.content, "table") !== safeHtml.tables
  )
    throw new OfficeExchangeError(
      "conversion_failed",
      "The paged mapping did not preserve every admitted table and image.",
    );
  losses.push(
    ...clean.warnings.map((warning, index) =>
      loss(
        `paged.${warning.code}`,
        `sanitation:${index}`,
        warning.message,
        "warning",
      ),
    ),
  );
  return {
    document: native,
    source: { ...imported.source, bytes: imported.source.bytes.slice() },
    profile: DOCX_PAGED_PROFILE,
    losses: uniqueLosses(losses),
    sourceUntouched: true,
  };
}
