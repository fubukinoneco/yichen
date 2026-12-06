import { exportSpreadsheetXlsx } from "../spreadsheet-io/index.js";
import type { StandardSpreadsheetIoTool } from "./types.js";

export const standardSpreadsheetIoTool: StandardSpreadsheetIoTool =
  Object.freeze({
    kind: "spreadsheet_writer",
    packageId: "yichen.spreadsheet_io",
    toolIds: Object.freeze(["yichen.spreadsheet_io.export_xlsx"]),
    version: "0.1.0",
    featureSlices: Object.freeze(["spreadsheet.export.xlsx"]),
    exportXlsx: exportSpreadsheetXlsx,
  });

export function requireStandardSpreadsheetIoTool(): StandardSpreadsheetIoTool {
  return standardSpreadsheetIoTool;
}

export type { StandardSpreadsheetIoTool } from "./types.js";
