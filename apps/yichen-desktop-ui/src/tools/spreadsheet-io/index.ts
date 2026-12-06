import ExcelJS from "exceljs";

export const SPREADSHEET_XLSX_MAX_COLUMNS = 256;
export const SPREADSHEET_XLSX_MAX_ROWS = 50_000;
export const SPREADSHEET_XLSX_MAX_CELLS = 1_000_000;
export const SPREADSHEET_XLSX_MAX_CELL_CHARS = 32_767;
export const SPREADSHEET_XLSX_MAX_INPUT_CHARS = 8_388_608;
export const SPREADSHEET_XLSX_MAX_OUTPUT_BYTES = 33_554_432;

export type SpreadsheetColumn = Readonly<{
  key: string;
  label: string;
}>;

export type SpreadsheetExportRow = Readonly<{
  cells: ReadonlyArray<string>;
}>;

export type SpreadsheetExportXlsxRequest = Readonly<{
  sheetName: string;
  columns: ReadonlyArray<SpreadsheetColumn>;
  rows: ReadonlyArray<SpreadsheetExportRow>;
}>;

export type SpreadsheetExportXlsxResult = Readonly<{
  bytes: Uint8Array;
}>;

export class SpreadsheetIoError extends Error {
  readonly code: "invalid_request" | "output_too_large";

  constructor(code: SpreadsheetIoError["code"], message: string) {
    super(message);
    this.name = "SpreadsheetIoError";
    this.code = code;
  }
}

function invalid(message: string): never {
  throw new SpreadsheetIoError("invalid_request", message);
}

function requireBoundedText(
  value: unknown,
  label: string,
  maxChars: number,
): string {
  if (
    typeof value !== "string" ||
    value.length === 0 ||
    value.length > maxChars ||
    value.includes("\0")
  ) {
    invalid(`${label} must contain between 1 and ${maxChars} characters.`);
  }
  return value;
}

function normalizedSheetName(value: string): string {
  const normalized = value.replace(/[\\/*?:[\]]/gu, "_").trim();
  return (normalized || "Sheet1").slice(0, 31);
}

function validateRequest(request: SpreadsheetExportXlsxRequest): void {
  if (typeof request !== "object" || request === null)
    invalid("request must be an object.");
  requireBoundedText(request.sheetName, "sheetName", 256);
  if (!Array.isArray(request.columns) || request.columns.length === 0) {
    invalid("columns must contain at least one column.");
  }
  if (request.columns.length > SPREADSHEET_XLSX_MAX_COLUMNS) {
    invalid(`columns must not exceed ${SPREADSHEET_XLSX_MAX_COLUMNS}.`);
  }
  if (
    !Array.isArray(request.rows) ||
    request.rows.length > SPREADSHEET_XLSX_MAX_ROWS
  ) {
    invalid(
      `rows must be an array with at most ${SPREADSHEET_XLSX_MAX_ROWS} entries.`,
    );
  }
  if (
    request.rows.length * request.columns.length >
    SPREADSHEET_XLSX_MAX_CELLS
  ) {
    invalid(`workbook cells must not exceed ${SPREADSHEET_XLSX_MAX_CELLS}.`);
  }
  const keys = new Set<string>();
  let inputChars = request.sheetName.length;
  for (const column of request.columns) {
    if (typeof column !== "object" || column === null)
      invalid("each column must be an object.");
    const key = requireBoundedText(column.key, "column.key", 256);
    const label = requireBoundedText(
      column.label,
      "column.label",
      SPREADSHEET_XLSX_MAX_CELL_CHARS,
    );
    inputChars += key.length + label.length;
    if (keys.has(key)) invalid("column keys must be unique.");
    keys.add(key);
  }
  for (const row of request.rows) {
    if (typeof row !== "object" || row === null || !Array.isArray(row.cells)) {
      invalid("each row must contain a cells array.");
    }
    if (row.cells.length !== request.columns.length) {
      invalid("each row must contain exactly one cell for every column.");
    }
    for (const cell of row.cells) {
      if (
        typeof cell !== "string" ||
        cell.length > SPREADSHEET_XLSX_MAX_CELL_CHARS ||
        cell.includes("\0")
      ) {
        invalid(
          `each cell must be a string of at most ${SPREADSHEET_XLSX_MAX_CELL_CHARS} characters.`,
        );
      }
      inputChars += cell.length;
      if (inputChars > SPREADSHEET_XLSX_MAX_INPUT_CHARS) {
        invalid(
          `workbook text must not exceed ${SPREADSHEET_XLSX_MAX_INPUT_CHARS} characters.`,
        );
      }
    }
  }
}

export async function exportSpreadsheetXlsx(
  request: SpreadsheetExportXlsxRequest,
): Promise<SpreadsheetExportXlsxResult> {
  validateRequest(request);
  const workbook = new ExcelJS.Workbook();
  workbook.creator = "Yichen";
  workbook.created = new Date(0);
  workbook.modified = new Date(0);
  const worksheet = workbook.addWorksheet(
    normalizedSheetName(request.sheetName),
  );
  worksheet.addRow(request.columns.map((column) => column.label));
  for (const row of request.rows) worksheet.addRow([...row.cells]);
  worksheet.views = [{ state: "frozen", ySplit: 1 }];
  worksheet.autoFilter = {
    from: { row: 1, column: 1 },
    to: { row: 1, column: request.columns.length },
  };
  const header = worksheet.getRow(1);
  header.font = { bold: true };
  header.commit();
  const buffer = await workbook.xlsx.writeBuffer({ useStyles: true });
  const bytes = new Uint8Array(buffer);
  if (bytes.byteLength > SPREADSHEET_XLSX_MAX_OUTPUT_BYTES) {
    throw new SpreadsheetIoError(
      "output_too_large",
      `generated workbook exceeds ${SPREADSHEET_XLSX_MAX_OUTPUT_BYTES} bytes.`,
    );
  }
  return Object.freeze({ bytes });
}
