import type { IWorkbookData, LocaleType } from "@univerjs/core";
import {
  type NativeWorkbookDocument,
  OFFICE_BUDGETS,
  OFFICE_FORMAT,
  OFFICE_FORMAT_VERSION,
  UNIVER_VERSION,
} from "../contracts/models.js";

export const WORKBOOK_FUNCTIONS = Object.freeze([
  "SUM",
  "AVERAGE",
  "COUNT",
  "COUNTA",
  "MIN",
  "MAX",
  "IF",
  "IFERROR",
  "AND",
  "OR",
  "NOT",
  "TRUE",
  "FALSE",
  "ROUND",
  "ABS",
  "CONCATENATE",
  "LEN",
  "LEFT",
  "RIGHT",
  "MID",
  "TRIM",
  "SUMIF",
  "COUNTIF",
  "VLOOKUP",
  "DATE",
  "YEAR",
  "MONTH",
  "DAY",
] as const);

export const WORKBOOK_RESOURCE_NAMES = Object.freeze([
  "SHEET_FILTER_PLUGIN",
] as const);

export const WORKBOOK_PROFILE = Object.freeze({
  id: "yichen.workbook.basic.v1",
  engineVersion: UNIVER_VERSION,
  functions: WORKBOOK_FUNCTIONS,
  limits: Object.freeze({
    ...OFFICE_BUDGETS,
    maxFormulaCharacters: 8_192,
    maxCellCharacters: 32_767,
    maxStyles: 10_000,
    maxMergesPerSheet: 10_000,
    maxSheetNameCharacters: 31,
  }),
  unsupported: Object.freeze([
    "macros",
    "external-links",
    "array-formulas",
    "pivot-tables",
    "charts",
    "collaboration",
    "cloud-storage",
    "iterative-calculation",
  ]),
});

export type WorkbookIssue = Readonly<{
  code: string;
  location: string;
  message: string;
}>;

export class WorkbookValidationError extends Error {
  readonly issues: readonly WorkbookIssue[];

  constructor(issues: readonly WorkbookIssue[]) {
    super(
      issues.map((issue) => `${issue.location}: ${issue.message}`).join("\n"),
    );
    this.name = "WorkbookValidationError";
    this.issues = issues;
  }
}

const allowedFunctions = new Set<string>(WORKBOOK_FUNCTIONS);
const record = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/** This only checks the bounded profile. Univer remains the formula parser and evaluator. */
export function validateWorkbookFormula(
  formula: string,
  location = "formula",
): WorkbookIssue[] {
  const issues: WorkbookIssue[] = [];
  const add = (code: string, message: string) =>
    issues.push({ code, location, message });
  if (
    !formula.startsWith("=") ||
    formula.length > WORKBOOK_PROFILE.limits.maxFormulaCharacters
  ) {
    add(
      "formula.invalid",
      "Formula must start with = and contain at most 8192 characters.",
    );
    return issues;
  }
  // Ignore string literals and quoted sheet names while inspecting function identifiers.
  const outsideStrings = formula.replace(/"(?:[^"]|"")*"/g, " ");
  const expression = outsideStrings.replace(/'(?:[^']|'')*'/g, " ");
  if (/[[\]{}]|(?:https?|file|ftp):|\\\\|\|/i.test(outsideStrings)) {
    add(
      "formula.external-or-array",
      "External workbook links and array formulas are not supported.",
    );
  }
  for (const match of expression.matchAll(/([A-Za-z_][A-Za-z0-9_.]*)\s*\(/g)) {
    const name = match[1]!.toUpperCase();
    if (!allowedFunctions.has(name)) {
      add(
        "formula.unsupported-function",
        `Function ${name} is outside the basic workbook profile.`,
      );
    }
  }
  return issues;
}

export function validateWorkbookDocument(value: unknown): WorkbookIssue[] {
  const issues: WorkbookIssue[] = [];
  const add = (code: string, location: string, message: string) => {
    if (issues.length < 100) issues.push({ code, location, message });
  };
  if (!record(value))
    return [
      {
        code: "document.invalid",
        location: "document",
        message: "Workbook must be an object.",
      },
    ];
  if (
    value.format !== OFFICE_FORMAT ||
    value.formatVersion !== OFFICE_FORMAT_VERSION ||
    value.kind !== "workbook"
  ) {
    add(
      "document.version",
      "document",
      "Unknown workbook kind or format version; original data must be preserved.",
    );
  }
  if (
    !record(value.engine) ||
    value.engine.id !== "univer.sheets" ||
    value.engine.version !== UNIVER_VERSION ||
    value.engine.snapshotVersion !== 1
  ) {
    add(
      "engine.version",
      "engine",
      "This workbook requires Univer Sheets 1.2.0 snapshot version 1.",
    );
  }
  if (
    typeof value.id !== "string" ||
    !value.id ||
    typeof value.title !== "string"
  ) {
    add("document.identity", "document", "Workbook id and title are required.");
  }
  if (!Array.isArray(value.assets) || value.assets.length !== 0) {
    add(
      "assets.unsupported",
      "assets",
      "The basic workbook profile does not include embedded images or assets.",
    );
  }
  let serialized: string;
  try {
    serialized = JSON.stringify(value);
  } catch {
    add(
      "document.invalid-json",
      "document",
      "Workbook must contain serializable, non-cyclic data.",
    );
    return issues;
  }
  if (
    new TextEncoder().encode(serialized).byteLength >
    OFFICE_BUDGETS.maxNativeBytes
  ) {
    add(
      "budget.document",
      "document",
      "Workbook exceeds the 32 MiB native document limit.",
    );
  }
  const model = value.model;
  if (
    !record(model) ||
    !record(model.sheets) ||
    !Array.isArray(model.sheetOrder) ||
    !record(model.styles)
  ) {
    add(
      "model.invalid",
      "model",
      "Workbook requires sheets, sheetOrder, and styles.",
    );
    return issues;
  }
  if (model.id !== value.id || typeof model.name !== "string") {
    add(
      "model.identity",
      "model",
      "Workbook model id must match the document id and have a name.",
    );
  }
  if (model.name !== value.title)
    add(
      "model.title",
      "model.name",
      "Workbook title and engine name must agree before editing.",
    );
  if (
    model.dateSystem !== undefined &&
    model.dateSystem !== "date1900" &&
    model.dateSystem !== "date1904"
  ) {
    add(
      "model.date-system",
      "model.dateSystem",
      "Only Excel 1900 and 1904 date serial systems are supported.",
    );
  }
  if (
    record(model.calculationSettings) &&
    model.calculationSettings.iterativeCalculation === true
  ) {
    add(
      "formula.iterative",
      "model.calculationSettings",
      "Iterative calculation is not part of this profile.",
    );
  }
  if (model.custom != null)
    add(
      "model.custom",
      "model.custom",
      "Unknown workbook extensions are not supported.",
    );
  if (Object.keys(model.styles).length > WORKBOOK_PROFILE.limits.maxStyles) {
    add("budget.styles", "model.styles", "Workbook exceeds 10000 styles.");
  }
  const order = model.sheetOrder;
  if (
    order.length < 1 ||
    order.length > OFFICE_BUDGETS.maxSheets ||
    new Set(order).size !== order.length ||
    Object.keys(model.sheets).length !== order.length
  ) {
    add(
      "budget.sheets",
      "model.sheetOrder",
      "Workbook must contain 1-32 uniquely ordered sheets.",
    );
  }
  const names = new Set<string>();
  let visibleSheets = 0;
  let populatedCells = 0;
  for (const sheetId of order) {
    if (typeof sheetId !== "string" || !record(model.sheets[sheetId])) {
      add(
        "sheet.missing",
        "model.sheetOrder",
        "Every ordered sheet must exist.",
      );
      continue;
    }
    const sheet = model.sheets[sheetId] as Record<string, unknown>;
    const path = `sheets.${sheetId}`;
    const name = sheet.name;
    if (
      typeof name !== "string" ||
      name.length < 1 ||
      name.length > 31 ||
      /[\\/?*[\]:]/.test(name) ||
      names.has(name.toLocaleLowerCase())
    ) {
      add(
        "sheet.name",
        `${path}.name`,
        "Sheet names must be unique, valid, and contain 1-31 characters.",
      );
    } else names.add(name.toLocaleLowerCase());
    if (sheet.hidden !== 1 && sheet.hidden !== 2) visibleSheets += 1;
    const rows = sheet.rowCount;
    const columns = sheet.columnCount;
    if (
      typeof rows !== "number" ||
      !Number.isInteger(rows) ||
      rows < 1 ||
      rows > OFFICE_BUDGETS.maxRowsPerSheet ||
      typeof columns !== "number" ||
      !Number.isInteger(columns) ||
      columns < 1 ||
      columns > OFFICE_BUDGETS.maxColumnsPerSheet
    ) {
      add(
        "budget.dimensions",
        path,
        "Each sheet requires 1-100000 rows and 1-1000 columns.",
      );
      continue;
    }
    if (sheet.backgroundImage != null || sheet.custom != null) {
      add(
        "sheet.extension",
        path,
        "Background images and unknown sheet extensions are not supported.",
      );
    }
    if (Array.isArray(sheet.mergeData)) {
      if (sheet.mergeData.length > WORKBOOK_PROFILE.limits.maxMergesPerSheet)
        add(
          "budget.merges",
          `${path}.mergeData`,
          "Sheet exceeds 10000 merged ranges.",
        );
      for (const range of sheet.mergeData) {
        if (!record(range) || !validRange(range, rows, columns))
          add(
            "sheet.merge",
            `${path}.mergeData`,
            "Merged range is outside the sheet.",
          );
      }
    }
    for (const [axis, maximum, key] of [
      ["rowData", rows, "h"],
      ["columnData", columns, "w"],
    ] as const) {
      if (!record(sheet[axis])) continue;
      for (const [index, dimension] of Object.entries(sheet[axis])) {
        if (!validIndex(index, maximum) || !record(dimension))
          add(
            "sheet.dimension",
            `${path}.${axis}.${index}`,
            "Invalid row or column metadata.",
          );
        else if (
          dimension[key] !== undefined &&
          (typeof dimension[key] !== "number" ||
            !Number.isFinite(dimension[key]) ||
            dimension[key] < 0 ||
            dimension[key] > 4096)
        )
          add(
            "sheet.dimension-size",
            `${path}.${axis}.${index}`,
            "Row and column size must be between 0 and 4096 pixels.",
          );
      }
    }
    if (!record(sheet.cellData)) continue;
    for (const [row, cells] of Object.entries(sheet.cellData)) {
      if (!validIndex(row, rows) || !record(cells)) {
        add(
          "cell.row",
          `${path}.cellData.${row}`,
          "Cell row is outside the sheet.",
        );
        continue;
      }
      for (const [column, cell] of Object.entries(cells)) {
        if (cell == null) continue;
        populatedCells += 1;
        const cellPath = `${path}.cellData.${row}.${column}`;
        if (!validIndex(column, columns) || !record(cell)) {
          add(
            "cell.invalid",
            cellPath,
            "Cell must be a typed object inside the sheet.",
          );
          continue;
        }
        if (
          cell.v != null &&
          !["number", "string", "boolean"].includes(typeof cell.v)
        )
          add(
            "cell.value",
            cellPath,
            "Cell values must be strings, finite numbers, or booleans.",
          );
        if (typeof cell.v === "number" && !Number.isFinite(cell.v))
          add("cell.value", cellPath, "Cell numbers must be finite.");
        if (
          typeof cell.v === "string" &&
          cell.v.length > WORKBOOK_PROFILE.limits.maxCellCharacters
        )
          add("budget.cell", cellPath, "Cell text exceeds 32767 characters.");
        if (cell.t != null && ![1, 2, 3, 4].includes(cell.t as number))
          add("cell.type", cellPath, "Unknown cell type.");
        if (
          (cell.ft != null && cell.ft !== 0 && cell.ft !== 1) ||
          cell.fd === 1 ||
          cell.ref != null
        )
          add(
            "formula.array",
            cellPath,
            "Array formulas and data tables are not supported.",
          );
        if (typeof cell.f === "string" && cell.f)
          issues.push(...validateWorkbookFormula(cell.f, cellPath));
        if (cell.custom != null)
          add(
            "cell.extension",
            cellPath,
            "Unknown cell extensions are not supported.",
          );
      }
    }
  }
  if (visibleSheets === 0)
    add(
      "sheet.visibility",
      "model.sheets",
      "At least one worksheet must remain visible.",
    );
  if (populatedCells > OFFICE_BUDGETS.maxPopulatedCells)
    add(
      "budget.cells",
      "model.sheets",
      "Workbook exceeds 250000 populated cells.",
    );
  if (Array.isArray(model.resources)) {
    for (const resource of model.resources) {
      if (
        !record(resource) ||
        !WORKBOOK_RESOURCE_NAMES.includes(
          resource.name as (typeof WORKBOOK_RESOURCE_NAMES)[number],
        )
      ) {
        add(
          "resource.unsupported",
          "model.resources",
          "Only registered local filter resources are supported.",
        );
      }
    }
  }
  return issues;
}

function validIndex(value: string, maximum: number): boolean {
  return /^(0|[1-9][0-9]*)$/.test(value) && Number(value) < maximum;
}

function validRange(
  range: Record<string, unknown>,
  rows: number,
  columns: number,
): boolean {
  const { startRow, endRow, startColumn, endColumn } = range;
  return (
    [startRow, endRow, startColumn, endColumn].every(Number.isInteger) &&
    (startRow as number) >= 0 &&
    (startColumn as number) >= 0 &&
    (endRow as number) >= (startRow as number) &&
    (endColumn as number) >= (startColumn as number) &&
    (endRow as number) < rows &&
    (endColumn as number) < columns
  );
}

export function assertWorkbookDocument(
  value: unknown,
): asserts value is NativeWorkbookDocument {
  const issues = validateWorkbookDocument(value);
  if (issues.length) throw new WorkbookValidationError(issues);
}

export function createWorkbookDocument(
  options: { id?: string; title?: string } = {},
): NativeWorkbookDocument {
  const id = options.id ?? `workbook-${crypto.randomUUID()}`;
  const title = options.title ?? "新工作簿";
  const sheetId = "sheet-1";
  const model: IWorkbookData = {
    id,
    name: title,
    appVersion: UNIVER_VERSION,
    locale: "zhCN" as LocaleType,
    styles: {},
    defaultStyle: { ff: "Microsoft YaHei", fs: 11 },
    sheetOrder: [sheetId],
    sheets: {
      [sheetId]: {
        id: sheetId,
        name: "工作表1",
        rowCount: 1000,
        columnCount: 26,
        defaultColumnWidth: 110,
        defaultRowHeight: 25,
        cellData: {},
      },
    },
  };
  return {
    format: OFFICE_FORMAT,
    formatVersion: OFFICE_FORMAT_VERSION,
    kind: "workbook",
    id,
    title,
    assets: [],
    engine: {
      id: "univer.sheets",
      version: UNIVER_VERSION,
      snapshotVersion: 1,
    },
    model,
  };
}
