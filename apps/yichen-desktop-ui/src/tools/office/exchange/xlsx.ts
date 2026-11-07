import {
  BooleanNumber,
  CellValueType,
  DateSystem,
  HorizontalAlign,
  type ICellData,
  type IStyleData,
  type IWorkbookData,
  type IWorksheetData,
  VerticalAlign,
  WrapStrategy,
} from "@univerjs/core";
import ExcelJS from "exceljs";
import type {
  NativeWorkbookDocument,
  OfficeConversionLoss,
  OfficeExchangeProfile,
  OfficeExportResult,
  OfficeImportResult,
} from "../contracts/index.js";
import { OFFICE_BUDGETS } from "../contracts/models.js";
import { validateParsedWorkbookFormula } from "../workbook/formula.js";
import { assertWorkbookDocument } from "../workbook/model.js";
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
  resolvePartTarget,
  uniqueLosses,
  xmlText,
} from "./common.js";

export const XLSX_PROFILE: OfficeExchangeProfile = Object.freeze({
  id: "yichen.xlsx.basic-workbook.v1",
  version: 1,
  format: "xlsx",
  kind: "workbook",
  description:
    "Multiple sheets; typed strings/numbers/booleans/errors, date-system serials and number formats; scalar local formulas, basic styles, dimensions, merges and frozen panes. No macros, external relationships, arrays, charts, pivots, validation or conditional formatting.",
});
const mime =
  "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const MAX_R = OFFICE_BUDGETS.maxRowsPerSheet,
  MAX_C = OFFICE_BUDGETS.maxColumnsPerSheet;

export function validateExchangeFormula(formula: string): boolean {
  return validateParsedWorkbookFormula(formula).length === 0;
}

function color(
  value: Partial<ExcelJS.Color> | undefined,
  location: string,
  losses: OfficeConversionLoss[],
) {
  if (!value) return undefined;
  if (value.argb) return { rgb: `#${value.argb.slice(-6)}` };
  losses.push(
    loss(
      "xlsx.theme_color",
      location,
      "Theme/indexed/tinted colors are not preserved as theme inheritance.",
    ),
  );
  return undefined;
}
function styleIn(
  cell: ExcelJS.Cell,
  location: string,
  losses: OfficeConversionLoss[],
): IStyleData {
  const value = cell.style,
    alignment = value.alignment,
    font = value.font;
  const result: IStyleData = {};
  if (font?.name) result.ff = font.name;
  if (font?.size) result.fs = font.size;
  if (font?.bold !== undefined)
    result.bl = font.bold ? BooleanNumber.TRUE : BooleanNumber.FALSE;
  if (font?.italic !== undefined)
    result.it = font.italic ? BooleanNumber.TRUE : BooleanNumber.FALSE;
  if (font?.underline) result.ul = { s: BooleanNumber.TRUE };
  const fontColor = color(font?.color, location, losses);
  if (fontColor) result.cl = fontColor;
  if (value.fill?.type === "pattern" && value.fill.pattern === "solid") {
    const fill = color(value.fill.fgColor, location, losses);
    if (fill) result.bg = fill;
  } else if (
    (value.fill && value.fill.type !== "pattern") ||
    (value.fill?.type === "pattern" &&
      !["none", "solid"].includes(value.fill.pattern))
  )
    losses.push(
      loss(
        "xlsx.fill",
        location,
        "Gradient and patterned fills are not retained.",
      ),
    );
  if (value.numFmt) result.n = { pattern: value.numFmt };
  if (alignment?.horizontal)
    result.ht =
      alignment.horizontal === "center"
        ? HorizontalAlign.CENTER
        : alignment.horizontal === "right"
          ? HorizontalAlign.RIGHT
          : HorizontalAlign.LEFT;
  if (alignment?.vertical)
    result.vt =
      alignment.vertical === "middle"
        ? VerticalAlign.MIDDLE
        : alignment.vertical === "bottom"
          ? VerticalAlign.BOTTOM
          : VerticalAlign.TOP;
  if (alignment?.wrapText) result.tb = WrapStrategy.WRAP;
  if (
    alignment?.textRotation ||
    alignment?.indent ||
    alignment?.shrinkToFit ||
    alignment?.readingOrder ||
    (alignment?.horizontal &&
      !["left", "center", "right"].includes(alignment.horizontal))
  )
    losses.push(
      loss(
        "xlsx.alignment",
        location,
        "Text rotation, indentation, reading order, shrink-to-fit and special alignments are not retained.",
      ),
    );
  if (value.border && Object.keys(value.border).length)
    losses.push(
      loss(
        "xlsx.borders",
        location,
        "Cell borders are not in the initial exchange mapping.",
      ),
    );
  if (font?.strike || font?.vertAlign || font?.outline)
    losses.push(
      loss(
        "xlsx.font_effect",
        location,
        "Strikethrough, superscript/subscript and other font effects are not retained.",
      ),
    );
  if (cell.note)
    losses.push(
      loss("xlsx.comment", location, "Cell comments are not retained."),
    );
  return result;
}

function styleOut(
  style: IStyleData | undefined,
  location: string,
  losses: OfficeConversionLoss[],
): Partial<ExcelJS.Style> {
  if (!style) return {};
  const s: Partial<ExcelJS.Style> = {};
  s.font = {
    name: style.ff ?? "Arial",
    size: style.fs ?? 11,
    bold: style.bl === BooleanNumber.TRUE,
    italic: style.it === BooleanNumber.TRUE,
    underline: style.ul?.s === BooleanNumber.TRUE,
    ...(style.cl?.rgb
      ? { color: { argb: `FF${style.cl.rgb.replace("#", "")}` } }
      : {}),
  };
  if (style.bg?.rgb)
    s.fill = {
      type: "pattern",
      pattern: "solid",
      fgColor: { argb: `FF${style.bg.rgb.replace("#", "")}` },
    };
  if (style.n?.pattern) s.numFmt = style.n.pattern;
  s.alignment = {
    horizontal:
      style.ht === HorizontalAlign.CENTER
        ? "center"
        : style.ht === HorizontalAlign.RIGHT
          ? "right"
          : "left",
    vertical:
      style.vt === VerticalAlign.MIDDLE
        ? "middle"
        : style.vt === VerticalAlign.BOTTOM
          ? "bottom"
          : "top",
    wrapText: style.tb === WrapStrategy.WRAP,
  };
  const supported = new Set([
    "ff",
    "fs",
    "bl",
    "it",
    "ul",
    "cl",
    "bg",
    "n",
    "ht",
    "vt",
    "tb",
  ]);
  for (const key of Object.keys(style))
    if (!supported.has(key))
      losses.push(
        loss(
          `xlsx.style.${key}`,
          location,
          `Style field ${key} is not exported by this profile.`,
        ),
      );
  return s;
}

function cellValue(
  value: ExcelJS.CellValue,
  location: string,
  losses: OfficeConversionLoss[],
  rawSerial: string | undefined,
  date1904: boolean,
  formulaCache = false,
): ICellData {
  if (value === null || value === undefined) return {};
  if (typeof value === "string") return { v: value, t: CellValueType.STRING };
  if (typeof value === "number") return { v: value, t: CellValueType.NUMBER };
  if (typeof value === "boolean")
    return { v: value ? 1 : 0, t: CellValueType.BOOLEAN };
  if (value instanceof Date) {
    const serial =
      rawSerial !== undefined && Number.isFinite(Number(rawSerial))
        ? Number(rawSerial)
        : value.getTime() / 86400000 + 25569 - (date1904 ? 1462 : 0);
    return { v: serial, t: CellValueType.NUMBER };
  }
  if ("error" in value) {
    if (!formulaCache)
      losses.push(
        loss(
          "xlsx.literal_error",
          location,
          "Literal Excel error cells become editable text; the native core has no standalone error cell type.",
        ),
      );
    return { v: value.error, t: CellValueType.STRING };
  }
  if ("richText" in value) {
    losses.push(
      loss(
        "xlsx.rich_text",
        location,
        "Mixed cell text runs are flattened to editable text.",
      ),
    );
    return {
      v: value.richText.map((run) => run.text).join(""),
      t: CellValueType.STRING,
    };
  }
  if ("hyperlink" in value) {
    losses.push(
      loss("xlsx.hyperlink", location, "Hyperlink targets are not retained."),
    );
    return { v: value.text, t: CellValueType.STRING };
  }
  if ("formula" in value || "sharedFormula" in value) {
    const formula = "formula" in value ? `=${value.formula}` : "";
    const cached = cellValue(
      value.result as ExcelJS.CellValue,
      location,
      losses,
      rawSerial,
      date1904,
      true,
    );
    if (
      !validateExchangeFormula(formula) ||
      ("shareType" in value && value.shareType === "array")
    ) {
      losses.push(
        loss(
          "xlsx.formula.unsupported",
          location,
          "External, array, dynamic or unsupported formulas become their cached scalar value.",
        ),
      );
      return cached;
    }
    return { ...cached, f: formula };
  }
  losses.push(
    loss(
      "xlsx.cell.unknown",
      location,
      "An unrecognized cell value was omitted.",
    ),
  );
  return {};
}

export async function importXlsxCore(
  name: string,
  bytes: Uint8Array,
  options: ExchangeOptions = {},
): Promise<OfficeImportResult> {
  const archive = await inspectOfficePackage(bytes, "xlsx", options),
    losses = new ConversionLossList();
  for (const [path, xml] of archive.xml) {
    if (
      /xl\/(charts|drawings|pivotTables|pivotCache|tables|slicers|queryTables|connections|externalLinks)\//i.test(
        path,
      )
    )
      losses.push(
        loss(
          "xlsx.package.unsupported",
          path,
          "Charts, drawings, pivots, table metadata and data connections are not retained.",
        ),
      );
    if (/xl\/worksheets\/sheet\d+\.xml$/.test(path))
      for (const feature of [
        "conditionalFormatting",
        "dataValidations",
        "sheetProtection",
        "autoFilter",
        "extLst",
        "drawing",
        "tableParts",
        "printOptions",
        "pageMargins",
        "pageSetup",
        "headerFooter",
        "rowBreaks",
        "colBreaks",
      ])
        if (xml.worksheet?.[feature])
          losses.push(
            loss(
              `xlsx.${feature}`,
              path,
              `Worksheet feature ${feature} is not retained by this profile.`,
            ),
          );
    if (path === "xl/workbook.xml")
      for (const feature of [
        "definedNames",
        "externalReferences",
        "pivotCaches",
        "workbookProtection",
        "extLst",
      ])
        if (xml.workbook?.[feature])
          losses.push(
            loss(
              `xlsx.${feature}`,
              path,
              `Workbook feature ${feature} is not retained by this profile.`,
            ),
          );
  }
  const workbook = new ExcelJS.Workbook();
  assertNotAborted(options.signal);
  await workbook.xlsx.load(
    bytes.slice() as unknown as Parameters<typeof workbook.xlsx.load>[0],
  );
  assertNotAborted(options.signal);
  if (
    !workbook.worksheets.length ||
    workbook.worksheets.length > OFFICE_BUDGETS.maxSheets
  )
    throw new OfficeExchangeError(
      "limit_exceeded",
      "Workbook sheet count is outside the profile budget.",
    );
  const date1904 = workbook.properties.date1904 === true,
    styles: Record<string, IStyleData> = {},
    styleIds = new Map<string, string>(),
    sheets: Record<string, Partial<IWorksheetData>> = {},
    sheetOrder: string[] = [];
  let count = 0;
  const workbookSheets = list<any>(
      archive.xml.get("xl/workbook.xml")?.workbook?.sheets?.sheet,
    ),
    relationships = list<any>(
      archive.xml.get("xl/_rels/workbook.xml.rels")?.Relationships
        ?.Relationship,
    );
  for (const [sheetIndex, sheet] of workbook.worksheets.entries()) {
    if (sheet.rowCount > MAX_R || sheet.columnCount > MAX_C)
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Worksheet dimensions exceed the supported budget.",
      );
    const relationshipId = workbookSheets.find(
        (item) => item["@_name"] === sheet.name,
      )?.["@_id"],
      target = relationships.find((item) => item["@_Id"] === relationshipId)?.[
        "@_Target"
      ];
    if (!target)
      throw new OfficeExchangeError(
        "invalid_file",
        "Worksheet relationship is missing.",
      );
    const sid = `sheet-${sheetIndex + 1}`,
      rawSheet = archive.xml.get(
        resolvePartTarget("xl/workbook.xml", target),
      )?.worksheet,
      rawValues = new Map<string, string>();
    for (const row of list<any>(rawSheet?.sheetData?.row))
      for (const cell of list<any>(row.c))
        if (cell.v !== undefined) rawValues.set(cell["@_r"], xmlText(cell.v));
    const cellData: NonNullable<IWorksheetData["cellData"]> = {},
      rowData: NonNullable<IWorksheetData["rowData"]> = {},
      columnData: NonNullable<IWorksheetData["columnData"]> = {};
    sheet.eachRow({ includeEmpty: true }, (row) => {
      if (row.height || row.hidden)
        rowData[row.number - 1] = {
          ...(row.height ? { h: (row.height * 96) / 72 } : {}),
          ...(row.hidden ? { hd: BooleanNumber.TRUE } : {}),
        };
      row.eachCell({ includeEmpty: false }, (cell) => {
        if (cell.isMerged && cell.master.address !== cell.address) return;
        if (++count > OFFICE_BUDGETS.maxPopulatedCells)
          throw new OfficeExchangeError(
            "limit_exceeded",
            "Workbook populated-cell budget exceeded.",
          );
        const original = cell.value,
          normalized =
            original &&
            typeof original === "object" &&
            "sharedFormula" in original &&
            cell.formula
              ? { ...original, formula: cell.formula }
              : original;
        const location = `${sheet.name}!${cell.address}`,
          style = styleIn(cell, location, losses),
          mapped = cellValue(
            normalized,
            location,
            losses,
            rawValues.get(cell.address),
            date1904,
          );
        if (cell.type === ExcelJS.ValueType.Formula && cell.formula) {
          const full = `=${cell.formula}`;
          if (
            validateExchangeFormula(full) &&
            !(
              cell.value &&
              typeof cell.value === "object" &&
              "shareType" in cell.value &&
              cell.value.shareType === "array"
            )
          )
            mapped.f = full;
        }
        if (Object.keys(style).length) {
          const signature = JSON.stringify(style);
          let key = styleIds.get(signature);
          if (!key) {
            key = `s${styleIds.size}`;
            styles[key] = style;
            styleIds.set(signature, key);
          }
          mapped.s = key;
        }
        const rowCells = cellData[row.number - 1] ?? {};
        rowCells[Number(cell.col) - 1] = mapped;
        cellData[row.number - 1] = rowCells;
      });
    });
    for (let col = 1; col <= sheet.columnCount; col++) {
      const value = sheet.getColumn(col);
      if (value.width || value.hidden)
        columnData[col - 1] = {
          ...(value.width ? { w: value.width * 7 + 5 } : {}),
          ...(value.hidden ? { hd: BooleanNumber.TRUE } : {}),
        };
    }
    const mergeData = (sheet.model.merges ?? []).map((range) => {
      const [a, second] = range.split(":");
      if (!a)
        throw new OfficeExchangeError(
          "invalid_file",
          "Invalid merged-cell range.",
        );
      const left = sheet.getCell(a),
        right = sheet.getCell(second ?? a);
      return {
        startRow: Number(left.row) - 1,
        endRow: Number(right.row) - 1,
        startColumn: Number(left.col) - 1,
        endColumn: Number(right.col) - 1,
      };
    });
    const frozen = (sheet.views ?? []).find(
      (view) => view.state === "frozen",
    ) as ExcelJS.WorksheetViewFrozen | undefined;
    if ((sheet.views ?? []).some((view) => view.state === "split"))
      losses.push(
        loss(
          "xlsx.split_view",
          sheet.name,
          "Split panes are not imported as frozen panes.",
        ),
      );
    sheets[sid] = {
      id: sid,
      name: sheet.name,
      rowCount: Math.max(100, sheet.rowCount),
      columnCount: Math.max(26, sheet.columnCount),
      cellData,
      rowData,
      columnData,
      mergeData,
      hidden:
        sheet.state === "visible" ? BooleanNumber.FALSE : BooleanNumber.TRUE,
      defaultRowHeight: 20,
      defaultColumnWidth: 88,
      freeze: {
        xSplit: frozen?.xSplit ?? 0,
        ySplit: frozen?.ySplit ?? 0,
        startRow: frozen?.ySplit ? frozen.ySplit : -1,
        startColumn: frozen?.xSplit ? frozen.xSplit : -1,
      },
    };
    if (sheet.state === "veryHidden")
      losses.push(
        loss(
          "xlsx.very_hidden",
          sheet.name,
          "Very-hidden sheet state becomes an ordinary hidden sheet.",
        ),
      );
    sheetOrder.push(sid);
  }
  const model: IWorkbookData = {
    id: `workbook-${crypto.randomUUID()}`,
    name: name.replace(/\.xlsx$/i, ""),
    appVersion: "1.2.0",
    locale: "zhCN" as IWorkbookData["locale"],
    styles,
    sheets,
    sheetOrder,
    dateSystem: date1904 ? DateSystem.Date1904 : DateSystem.Date1900,
  };
  const document: NativeWorkbookDocument = {
    format: "yichen.office",
    formatVersion: 1,
    kind: "workbook",
    id: model.id,
    title: model.name ?? "Workbook",
    assets: [],
    engine: { id: "univer.sheets", version: "1.2.0", snapshotVersion: 1 },
    model,
  };
  assertWorkbookDocument(document);
  return {
    document,
    source: { name, mime, bytes: bytes.slice() },
    profile: XLSX_PROFILE,
    losses: uniqueLosses(losses),
    sourceUntouched: true,
  };
}

export function inspectXlsxExport(
  document: NativeWorkbookDocument,
): OfficeConversionLoss[] {
  assertWorkbookDocument(document);
  const losses = new ConversionLossList(),
    styles = document.model.styles ?? {};
  let count = 0;
  if (document.model.resources?.length)
    for (const resource of document.model.resources)
      losses.push(
        loss(
          "xlsx.plugin_resource",
          `resource:${resource.name}`,
          "Plugin resources such as filters, custom functions and drawings are not exported.",
        ),
      );
  if (document.assets.length)
    losses.push(
      loss(
        "xlsx.assets",
        "workbook",
        "Workbook drawing assets are not exported.",
      ),
    );
  for (const sid of document.model.sheetOrder) {
    const sheet = document.model.sheets[sid];
    if (!sheet)
      throw new OfficeExchangeError(
        "invalid_file",
        "Workbook sheet order references a missing sheet.",
      );
    for (const [r, row] of Object.entries(sheet.cellData ?? {}))
      for (const [c, cell] of Object.entries(
        (row ?? {}) as Record<string, ICellData | null | undefined>,
      )) {
        if (!cell) continue;
        if (
          ++count > OFFICE_BUDGETS.maxPopulatedCells ||
          Number(r) >= MAX_R ||
          Number(c) >= MAX_C
        )
          throw new OfficeExchangeError(
            "limit_exceeded",
            "Workbook data exceeds the exchange budget.",
          );
        const location = `${sheet.name}!R${Number(r) + 1}C${Number(c) + 1}`;
        if (cell.f && !validateExchangeFormula(cell.f))
          losses.push(
            loss(
              "xlsx.formula.unsupported",
              location,
              "Unsupported formulas export cached values only.",
            ),
          );
        if (cell.p)
          losses.push(
            loss(
              "xlsx.rich_text",
              location,
              "Rich-text document cells export their plain data value only.",
            ),
          );
        if (cell.si || cell.ref || cell.custom)
          losses.push(
            loss(
              "xlsx.cell.metadata",
              location,
              "Shared/array formula and custom cell metadata are not retained.",
            ),
          );
        styleOut(
          (typeof cell.s === "string" ? styles[cell.s] : cell.s) ?? undefined,
          location,
          losses,
        );
      }
  }
  return uniqueLosses(losses);
}

export async function exportXlsxCore(
  document: NativeWorkbookDocument,
  options: ExchangeOptions = {},
): Promise<OfficeExportResult> {
  const losses = inspectXlsxExport(document);
  requireConsent(losses, options.consent);
  assertNotAborted(options.signal);
  const workbook = new ExcelJS.Workbook();
  workbook.creator = "Yichen";
  workbook.properties.date1904 =
    document.model.dateSystem === DateSystem.Date1904;
  workbook.calcProperties.fullCalcOnLoad = true;
  for (const sid of document.model.sheetOrder) {
    const data = document.model.sheets[sid]!,
      sheet = workbook.addWorksheet(data.name || "Sheet", {
        state: data.hidden === BooleanNumber.TRUE ? "hidden" : "visible",
      });
    for (const [r, row] of Object.entries(data.cellData ?? {}))
      for (const [c, value] of Object.entries(
        (row ?? {}) as Record<string, ICellData | null | undefined>,
      )) {
        if (!value) continue;
        const target = sheet.getCell(Number(r) + 1, Number(c) + 1);
        const scalar: ExcelJS.CellValue =
          value.v === undefined || value.v === null
            ? null
            : value.t === CellValueType.STRING ||
                value.t === CellValueType.FORCE_STRING
              ? String(value.v)
              : value.t === CellValueType.BOOLEAN ||
                  typeof value.v === "boolean"
                ? !!value.v
                : typeof value.v === "number"
                  ? value.v
                  : String(value.v);
        if (value.f && validateExchangeFormula(value.f)) {
          const formula: ExcelJS.CellFormulaValue = {
            formula: value.f.slice(1),
          };
          if (
            typeof scalar === "string" ||
            typeof scalar === "number" ||
            typeof scalar === "boolean"
          )
            formula.result = scalar;
          target.value = formula;
        } else target.value = scalar;
        target.style = styleOut(
          (typeof value.s === "string"
            ? document.model.styles?.[value.s]
            : value.s) ?? undefined,
          `${data.name}!${target.address}`,
          [],
        );
      }
    for (const [r, value] of Object.entries(data.rowData ?? {}))
      if (value) {
        const target = sheet.getRow(Number(r) + 1);
        if (value.h) target.height = (value.h * 72) / 96;
        target.hidden = value.hd === BooleanNumber.TRUE;
      }
    for (const [c, value] of Object.entries(data.columnData ?? {}))
      if (value) {
        const target = sheet.getColumn(Number(c) + 1);
        if (value.w) target.width = Math.max(1, (value.w - 5) / 7);
        target.hidden = value.hd === BooleanNumber.TRUE;
      }
    for (const merge of data.mergeData ?? [])
      sheet.mergeCells(
        merge.startRow + 1,
        merge.startColumn + 1,
        merge.endRow + 1,
        merge.endColumn + 1,
      );
    if (data.freeze?.xSplit || data.freeze?.ySplit)
      sheet.views = [
        {
          state: "frozen",
          xSplit: data.freeze.xSplit,
          ySplit: data.freeze.ySplit,
        },
      ];
  }
  const bytes = new Uint8Array(await workbook.xlsx.writeBuffer());
  assertNotAborted(options.signal);
  return {
    bytes,
    suggestedName: copyName(document.title, "xlsx"),
    mime,
    profile: XLSX_PROFILE,
    losses,
  };
}
