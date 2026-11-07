import assert from "node:assert/strict";
import test from "node:test";
import ExcelJS from "exceljs";

import {
  exportSpreadsheetXlsx,
  SpreadsheetIoError,
} from "../src/tools/spreadsheet-io/index.js";

test("spreadsheet writer creates an in-memory XLSX with ordered columns", async () => {
  const { bytes } = await exportSpreadsheetXlsx({
    sheetName: "角色/灵感",
    columns: [
      { key: "name", label: "名字" },
      { key: "culture", label: "文化" },
    ],
    rows: [{ cells: ["云岫", "山海民俗"] }, { cells: ["澄砚", "海港商旅"] }],
  });

  assert.deepEqual([...bytes.subarray(0, 2)], [0x50, 0x4b]);
  const workbook = new ExcelJS.Workbook();
  await workbook.xlsx.load(Uint8Array.from(bytes).buffer);
  const sheet = workbook.worksheets[0];
  assert.equal(sheet?.name, "角色_灵感");
  assert.equal(sheet?.getCell("A1").value, "名字");
  assert.equal(sheet?.getCell("B3").value, "海港商旅");
  assert.equal(sheet?.views[0]?.state, "frozen");
});

test("spreadsheet writer rejects malformed row widths", async () => {
  await assert.rejects(
    exportSpreadsheetXlsx({
      sheetName: "Sheet",
      columns: [{ key: "name", label: "名字" }],
      rows: [{ cells: [] }],
    }),
    (error: unknown) =>
      error instanceof SpreadsheetIoError && error.code === "invalid_request",
  );
});
