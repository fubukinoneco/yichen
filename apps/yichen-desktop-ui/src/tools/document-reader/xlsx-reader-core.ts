import ExcelJS, { type CellValue } from "exceljs";
import { detectDocumentFormat } from "../document-capabilities/document-capabilities.js";
import { openRandomAccessZip } from "./random-access-zip.js";
import {
  XLSX_READER_MAX_CELLS,
  XLSX_READER_MAX_EXPANDED_BYTES,
  XLSX_READER_MAX_SECTION_CHARS,
  XLSX_READER_MAX_SECTIONS,
  XLSX_READER_MAX_SHEETS,
  XLSX_READER_MAX_SOURCE_BYTES,
  XLSX_READER_MAX_TEXT_CHARS,
  type XlsxReaderSection,
} from "./xlsx-reader-contract.js";

export async function parseXlsxReaderSections(
  name: string,
  bytes: Uint8Array,
  report: (completed: number, total: number) => void = () => undefined,
): Promise<ReadonlyArray<XlsxReaderSection>> {
  if (bytes.byteLength === 0 || bytes.byteLength > XLSX_READER_MAX_SOURCE_BYTES) {
    throw new Error("document_reader.xlsx_source_limit");
  }
  const archive = await openRandomAccessZip(
    {
      sizeBytes: bytes.byteLength,
      maxRangeBytes: 1_048_576,
      readRange: async (offset, length) => bytes.slice(offset, offset + length),
    },
    {
      maxEntries: 4_096,
      maxEntryBytes: 16 * 1024 * 1024,
      maxTotalBytes: XLSX_READER_MAX_EXPANDED_BYTES,
    },
  );
  await archive.close();
  const detection = await detectDocumentFormat({ name, bytes });
  if (!detection.verified || detection.format !== "xlsx") {
    throw new Error("document_reader.xlsx_package_invalid");
  }
  const workbook = new ExcelJS.Workbook();
  // Read cached values only. ExcelJS never evaluates formulas or follows links.
  await workbook.xlsx.load(bytes as unknown as Parameters<typeof workbook.xlsx.load>[0], {
    ignoreNodes: ["drawing", "picture", "extLst", "conditionalFormatting", "dataValidations"],
  });
  if (workbook.worksheets.length === 0 || workbook.worksheets.length > XLSX_READER_MAX_SHEETS) {
    throw new Error("document_reader.xlsx_sheet_limit");
  }
  const sections: XlsxReaderSection[] = [];
  let cellCount = 0;
  let textChars = 0;
  const append = (sheetName: string, text: string) => {
    textChars += text.length;
    if (textChars > XLSX_READER_MAX_TEXT_CHARS) {
      throw new Error("document_reader.xlsx_text_limit");
    }
    let offset = 0;
    let part = 1;
    do {
      let end = Math.min(offset + XLSX_READER_MAX_SECTION_CHARS, text.length);
      if (end < text.length) {
        const newline = text.lastIndexOf("\n", end);
        if (newline > offset) end = newline + 1;
        else if (end > offset && /[\uD800-\uDBFF]/u.test(text[end - 1] ?? "")) end -= 1;
      }
      sections.push({ title: part === 1 ? sheetName : `${sheetName} (${part})`, text: text.slice(offset, end) });
      if (sections.length > XLSX_READER_MAX_SECTIONS) throw new Error("document_reader.xlsx_section_limit");
      offset = end;
      part += 1;
    } while (offset < text.length);
  };
  for (const [index, sheet] of workbook.worksheets.entries()) {
    const lines: string[] = [];
    let sheetChars = 0;
    sheet.eachRow((row) => {
      row.eachCell((cell) => {
        if (cell.isMerged && cell.master.address !== cell.address) return;
        cellCount += 1;
        if (cellCount > XLSX_READER_MAX_CELLS) throw new Error("document_reader.xlsx_cell_limit");
        const value = cellText(cell.value);
        const formula = cell.formula;
        const line = `${cell.address}\t${formula ? `=${formula}\t[cached] ` : ""}${JSON.stringify(value)}`;
        sheetChars += line.length + 1;
        if (textChars + sheetChars > XLSX_READER_MAX_TEXT_CHARS) {
          throw new Error("document_reader.xlsx_text_limit");
        }
        lines.push(line);
      });
    });
    const merged = sheet.model.merges ?? [];
    const heading = `${sheet.name}${sheet.state === "visible" ? "" : ` [${sheet.state}]`}`;
    append(heading, [...merged.map((range) => `[merged ${range}]`), ...lines].join("\n"));
    report(index + 1, workbook.worksheets.length);
  }
  return sections;
}

function cellText(value: CellValue): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") return String(value);
  if (value instanceof Date) return Number.isFinite(value.getTime()) ? value.toISOString() : "";
  if ("richText" in value) return value.richText.map((run) => run.text).join("");
  if ("text" in value) return value.text;
  if ("error" in value) return value.error;
  if ("result" in value) return cellText(value.result);
  return "";
}
