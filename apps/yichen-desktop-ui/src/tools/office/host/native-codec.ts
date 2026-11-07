import {
  type NativeOfficeDocument,
  OFFICE_BUDGETS,
  OFFICE_FORMAT,
  OFFICE_FORMAT_VERSION,
  type OfficeRasterAsset,
  UNIVER_VERSION,
} from "../contracts/models.js";
import { inspectOfficeRasterAsset } from "./raster-assets.js";

export type OfficeNativeErrorCode =
  | "invalid_document"
  | "unsupported_version"
  | "unsupported_engine"
  | "unsupported_feature"
  | "budget_exceeded";

export class OfficeNativeFormatError extends Error {
  constructor(
    readonly code: OfficeNativeErrorCode,
    message: string,
  ) {
    super(message);
    this.name = "OfficeNativeFormatError";
  }
}

function fail(code: OfficeNativeErrorCode, message: string): never {
  throw new OfficeNativeFormatError(code, message);
}
const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const boundedString = (value: unknown, max: number, label: string): string => {
  if (typeof value !== "string" || value.length > max || value.includes("\0")) {
    return fail("invalid_document", `Invalid ${label}`);
  }
  return value;
};
const identifier = (value: unknown, label: string): string => {
  const text = boundedString(value, 128, label);
  if (
    !text ||
    /[\s/\\]/u.test(text) ||
    ["__proto__", "constructor", "prototype"].includes(text)
  ) {
    return fail("invalid_document", `Invalid ${label}`);
  }
  return text;
};
const finite = (
  value: unknown,
  min: number,
  max: number,
  label: string,
): number => {
  if (
    typeof value !== "number" ||
    !Number.isFinite(value) ||
    value < min ||
    value > max
  ) {
    return fail("invalid_document", `Invalid ${label}`);
  }
  return value;
};
const integer = (
  value: unknown,
  min: number,
  max: number,
  label: string,
): number => {
  const result = finite(value, min, max, label);
  if (!Number.isSafeInteger(result))
    return fail("invalid_document", `Invalid ${label}`);
  return result;
};

function validateJsonTree(value: unknown): void {
  let nodes = 0;
  const ancestors = new Set<object>();
  const visit = (node: unknown, depth: number): void => {
    if (++nodes > 1_500_000 || depth > 64)
      fail("budget_exceeded", "Native JSON complexity exceeded");
    if (node === null || typeof node === "boolean" || typeof node === "string")
      return;
    if (typeof node === "number") {
      if (!Number.isFinite(node)) fail("invalid_document", "Non-finite number");
      return;
    }
    if (typeof node !== "object") fail("invalid_document", "Non-JSON value");
    if (ancestors.has(node))
      fail("invalid_document", "Circular native document");
    ancestors.add(node);
    if (Array.isArray(node)) for (const child of node) visit(child, depth + 1);
    else {
      if (
        Object.getPrototypeOf(node) !== Object.prototype &&
        Object.getPrototypeOf(node) !== null
      ) {
        fail("invalid_document", "Non-plain JSON object");
      }
      for (const [key, child] of Object.entries(node)) {
        if (["__proto__", "prototype", "constructor"].includes(key))
          fail("invalid_document", "Unsafe native key");
        if (
          /^(?:url|href|src|imageSource|hyperlink|externalLink|externalTarget)$/iu.test(
            key,
          ) &&
          typeof child === "string" &&
          /^(?:https?:|file:|javascript:|data:text|\/\/)/iu.test(child.trim())
        ) {
          fail(
            "unsupported_feature",
            "Active or external native relationship is not supported",
          );
        }
        visit(child, depth + 1);
      }
    }
    ancestors.delete(node);
  };
  visit(value, 0);
}

function validateAsset(
  value: unknown,
): Readonly<{ asset: OfficeRasterAsset; width: number; height: number }> {
  if (!record(value)) fail("invalid_document", "Invalid raster asset");
  identifier(value.id, "asset id");
  if (!["image/png", "image/jpeg", "image/webp"].includes(String(value.mime))) {
    fail(
      "unsupported_feature",
      "Only embedded PNG, JPEG and WebP assets are supported",
    );
  }
  const asset = value as unknown as OfficeRasterAsset;
  try {
    const { width, height } = inspectOfficeRasterAsset(asset);
    return { asset, width, height };
  } catch (error) {
    return fail("invalid_document", String(error));
  }
}

const allowedWorkbookResources = new Set(["SHEET_FILTER_PLUGIN"]);
const unsafeFormula =
  /\[|(?:^|[^A-Z0-9_])(?:_XLFN\.)?(?:WEBSERVICE|HYPERLINK|IMPORTRANGE|IMPORTXML|IMPORTHTML|IMPORTDATA|RTD|DDE)\s*\(/iu;

function validateWorkbook(model: Record<string, unknown>): void {
  identifier(model.id, "workbook id");
  if (
    !Array.isArray(model.sheetOrder) ||
    model.sheetOrder.length < 1 ||
    model.sheetOrder.length > OFFICE_BUDGETS.maxSheets ||
    new Set(model.sheetOrder).size !== model.sheetOrder.length ||
    !record(model.sheets)
  ) {
    fail("invalid_document", "Workbook sheets/order are invalid");
  }
  if (Object.keys(model.sheets).length !== model.sheetOrder.length)
    fail("invalid_document", "Workbook sheet order is incomplete");
  let cells = 0;
  for (const sheetId of model.sheetOrder) {
    const id = identifier(sheetId, "sheet id");
    const sheet = model.sheets[id];
    if (!record(sheet) || sheet.id !== id)
      fail("invalid_document", "Sheet identity mismatch");
    const rows = integer(
      sheet.rowCount,
      1,
      OFFICE_BUDGETS.maxRowsPerSheet,
      "sheet row count",
    );
    const columns = integer(
      sheet.columnCount,
      1,
      OFFICE_BUDGETS.maxColumnsPerSheet,
      "sheet column count",
    );
    boundedString(sheet.name, 128, "sheet name");
    if (sheet.cellData !== undefined) {
      if (!record(sheet.cellData)) fail("invalid_document", "Invalid cells");
      for (const [rowKey, row] of Object.entries(sheet.cellData)) {
        const rowIndex = Number(rowKey);
        if (!/^\d+$/u.test(rowKey) || rowIndex >= rows || !record(row))
          fail("invalid_document", "Cell row out of range");
        for (const [columnKey, cell] of Object.entries(row)) {
          const columnIndex = Number(columnKey);
          if (
            !/^\d+$/u.test(columnKey) ||
            columnIndex >= columns ||
            (cell !== null && !record(cell))
          )
            fail("invalid_document", "Cell column out of range");
          if (cell === null) continue;
          if (++cells > OFFICE_BUDGETS.maxPopulatedCells)
            fail("budget_exceeded", "Populated cell budget exceeded");
          if (cell.f !== undefined && cell.f !== null) {
            const formula = boundedString(cell.f, 32_767, "formula");
            // This is only a safety scan. The workbook adapter uses the real engine grammar.
            const executableText = formula.replace(/"(?:[^"]|"")*"/gu, '""');
            if (unsafeFormula.test(executableText))
              fail(
                "unsupported_feature",
                "External or network formula is not supported",
              );
          }
          if (typeof cell.v === "string")
            boundedString(cell.v, 32_767, "cell text");
        }
      }
    }
  }
  if (model.resources !== undefined) {
    if (!Array.isArray(model.resources) || model.resources.length > 16)
      fail("invalid_document", "Invalid workbook resources");
    for (const resource of model.resources) {
      if (
        !record(resource) ||
        !allowedWorkbookResources.has(String(resource.name)) ||
        typeof resource.data !== "string"
      ) {
        fail("unsupported_feature", "Unknown workbook plugin resource");
      }
      let data: unknown;
      try {
        data = JSON.parse(resource.data);
      } catch {
        fail("invalid_document", "Invalid workbook plugin JSON");
      }
      validateJsonTree(data);
    }
  }
}

function validateDeck(
  model: Record<string, unknown>,
  assets: Set<string>,
): void {
  const width = finite(model.width, 100, 10_000, "deck width");
  const height = finite(model.height, 100, 10_000, "deck height");
  if (
    !Array.isArray(model.pages) ||
    !model.pages.length ||
    model.pages.length > OFFICE_BUDGETS.maxPages
  ) {
    fail("invalid_document", "Invalid deck pages");
  }
  const pageIds = new Set<string>();
  let characters = 0;
  for (const page of model.pages) {
    if (!record(page)) fail("invalid_document", "Invalid deck page");
    const pageId = identifier(page.id, "page id");
    if (pageIds.has(pageId)) fail("invalid_document", "Duplicate page id");
    pageIds.add(pageId);
    boundedString(page.name, 256, "page name");
    boundedString(page.background, 32, "page background");
    characters += boundedString(
      page.notes,
      OFFICE_BUDGETS.maxTextCharacters,
      "page notes",
    ).length;
    if (
      !Array.isArray(page.elements) ||
      page.elements.length > OFFICE_BUDGETS.maxElementsPerPage
    )
      fail("invalid_document", "Invalid page elements");
    const elementIds = new Set<string>();
    for (const element of page.elements) {
      if (!record(element)) fail("invalid_document", "Invalid deck element");
      const elementId = identifier(element.id, "element id");
      if (elementIds.has(elementId))
        fail("invalid_document", "Duplicate element id");
      elementIds.add(elementId);
      finite(element.x, -width * 4, width * 4, "element x");
      finite(element.y, -height * 4, height * 4, "element y");
      finite(element.width, 0.1, width * 8, "element width");
      finite(element.height, 0.1, height * 8, "element height");
      finite(element.rotation, -360_000, 360_000, "element rotation");
      finite(element.opacity, 0, 1, "element opacity");
      if (element.type === "text") {
        characters += boundedString(
          element.text,
          OFFICE_BUDGETS.maxTextCharacters,
          "element text",
        ).length;
        boundedString(element.fontFamily, 128, "font family");
        finite(element.fontSize, 1, 1_000, "font size");
        boundedString(element.color, 32, "text color");
        if (
          ![element.bold, element.italic, element.underline].every(
            (flag) => typeof flag === "boolean",
          ) ||
          !["left", "center", "right"].includes(String(element.align)) ||
          !["top", "middle", "bottom"].includes(String(element.verticalAlign))
        )
          fail("invalid_document", "Invalid text formatting");
      } else if (element.type === "image") {
        if (
          !assets.has(String(element.assetId)) ||
          !["contain", "cover"].includes(String(element.fit))
        )
          fail("invalid_document", "Invalid image asset reference");
      } else if (element.type === "shape") {
        if (!["rectangle", "ellipse", "line"].includes(String(element.shape)))
          fail("unsupported_feature", "Unknown shape");
        boundedString(element.fill, 32, "shape fill");
        boundedString(element.stroke, 32, "shape stroke");
        finite(element.strokeWidth, 0, 100, "shape stroke width");
      } else fail("unsupported_feature", "Unknown deck element");
    }
  }
  if (characters > OFFICE_BUDGETS.maxTextCharacters)
    fail("budget_exceeded", "Deck text budget exceeded");
}

export function validateNativeOfficeDocument(
  value: unknown,
): asserts value is NativeOfficeDocument {
  if (!record(value) || value.format !== OFFICE_FORMAT)
    fail("invalid_document", "Not a Yichen Office document");
  if (value.formatVersion !== OFFICE_FORMAT_VERSION)
    fail(
      "unsupported_version",
      "Unknown Office version; keep the original bytes",
    );
  validateJsonTree(value);
  identifier(value.id, "document id");
  boundedString(value.title, 256, "document title");
  if (
    !Array.isArray(value.assets) ||
    value.assets.length > OFFICE_BUDGETS.maxAssets
  )
    fail("invalid_document", "Invalid asset collection");
  const assets = new Set<string>();
  let assetBytes = 0,
    assetPixels = 0;
  for (const candidate of value.assets) {
    const { asset, width, height } = validateAsset(candidate);
    if (assets.has(asset.id))
      fail("invalid_document", "Duplicate asset identity");
    assets.add(asset.id);
    assetBytes += asset.byteLength;
    assetPixels += width * height;
  }
  if (assetBytes > OFFICE_BUDGETS.maxTotalAssetBytes)
    fail("budget_exceeded", "Asset byte budget exceeded");
  if (assetPixels > OFFICE_BUDGETS.maxTotalAssetPixels)
    fail("budget_exceeded", "Asset pixel budget exceeded");
  if (!record(value.engine) || !record(value.model))
    fail("invalid_document", "Missing engine/model");
  if (value.kind === "workbook") {
    if (
      value.engine.id !== "univer.sheets" ||
      value.engine.version !== UNIVER_VERSION ||
      value.engine.snapshotVersion !== 1
    ) {
      fail("unsupported_engine", "Unsupported workbook engine snapshot");
    }
    validateWorkbook(value.model);
  } else if (value.kind === "deck") {
    if (
      value.engine.id !== "yichen.finite-deck" ||
      value.engine.version !== "1.0.0" ||
      value.engine.snapshotVersion !== 1
    ) {
      fail("unsupported_engine", "Unsupported finite deck snapshot");
    }
    validateDeck(value.model, assets);
  } else fail("unsupported_feature", "Unknown Office document kind");
  if (
    new TextEncoder().encode(JSON.stringify(value)).byteLength >
    OFFICE_BUDGETS.maxNativeBytes
  ) {
    fail("budget_exceeded", "Native document byte budget exceeded");
  }
}

export function encodeNativeOfficeDocument(
  document: NativeOfficeDocument,
): Uint8Array {
  validateNativeOfficeDocument(document);
  return new TextEncoder().encode(JSON.stringify(document));
}

export type OfficeNativeReadResult =
  | Readonly<{ status: "opened"; document: NativeOfficeDocument }>
  | Readonly<{
      status: "rejected";
      error: OfficeNativeFormatError;
      originalBytes: Uint8Array;
    }>;

/** Rejected bytes are returned unchanged. Never substitute a new empty document. */
export function readNativeOfficeBytes(
  bytes: Uint8Array,
): OfficeNativeReadResult {
  try {
    if (bytes.byteLength > OFFICE_BUDGETS.maxNativeBytes)
      fail("budget_exceeded", "Native file exceeds the read budget");
    const value: unknown = JSON.parse(
      new TextDecoder("utf-8", { fatal: true }).decode(bytes),
    );
    validateNativeOfficeDocument(value);
    return { status: "opened", document: value };
  } catch (error) {
    return {
      status: "rejected",
      error:
        error instanceof OfficeNativeFormatError
          ? error
          : new OfficeNativeFormatError(
              "invalid_document",
              "Invalid native JSON/UTF-8",
            ),
      originalBytes: bytes.slice(),
    };
  }
}

export function cloneNativeOfficeDocument<T extends NativeOfficeDocument>(
  document: T,
): T {
  const result = readNativeOfficeBytes(encodeNativeOfficeDocument(document));
  if (result.status !== "opened") throw result.error;
  return result.document as T;
}
