import ExcelJS from "exceljs";
import JSZip from "jszip";
import { XMLBuilder, XMLParser } from "fast-xml-parser";
import { importXlsxCore } from "../../src/tools/office/exchange/xlsx.js";
import type { NativeWorkbookDocument } from "../../src/tools/office/contracts/models.js";

export async function scalarFixture(
  date1904 = false,
): Promise<{ bytes: Uint8Array; document: NativeWorkbookDocument }> {
  const workbook = new ExcelJS.Workbook();
  workbook.creator = "Yichen synthetic profile fixture";
  workbook.title = "Scalar fixture";
  workbook.properties.date1904 = date1904;
  const sheet = workbook.addWorksheet("数据");
  sheet.getCell("A1").value = " 姓名 & <test> ";
  sheet.getCell("B1").value = 12.5;
  sheet.getCell("C1").value = true;
  sheet.getCell("D1").value = date1904 ? 0 : 60;
  sheet.getCell("D1").numFmt = "yyyy-mm-dd";
  sheet.getCell("A1").font = {
    name: "Calibri",
    size: 11,
    bold: true,
    color: { argb: "FF123456" },
  };
  sheet.getCell("A1").fill = {
    type: "pattern",
    pattern: "solid",
    fgColor: { argb: "FFE1ECE6" },
  };
  sheet.getCell("A1").alignment = {
    horizontal: "left",
    vertical: "top",
    wrapText: true,
  };
  sheet.getCell("A2").value = "旧文字";
  sheet.getCell("B2").value = 0;
  sheet.getCell("C2").value = false;
  sheet.getRow(2).hidden = true;
  sheet.mergeCells("A4:B4");
  sheet.getCell("A4").value = "合并主格";
  for (const [index, width] of [20, 12, 10, 16].entries())
    sheet.getColumn(index + 1).width = width;
  sheet.getRow(1).height = 24;
  sheet.views = [{ state: "frozen", xSplit: 1, ySplit: 1 }];
  sheet.autoFilter = "A1:D2";
  const hidden = workbook.addWorksheet("归档", { state: "hidden" });
  hidden.getCell("A1").value = "保留";
  const bytes = new Uint8Array(await workbook.xlsx.writeBuffer()),
    imported = await importXlsxCore("fixture.xlsx", bytes);
  if (imported.document.kind !== "workbook")
    throw new Error("Invalid fixture model");
  return { bytes, document: imported.document };
}

export async function mutateXml(
  bytes: Uint8Array,
  part: string,
  mutate: (tree: Record<string, any>) => void,
): Promise<Uint8Array> {
  const zip = await JSZip.loadAsync(bytes),
    file = zip.file(part);
  if (!file) throw new Error(`Missing fixture part ${part}`);
  const tree = new XMLParser({
    ignoreAttributes: false,
    parseTagValue: false,
    parseAttributeValue: false,
    trimValues: false,
  }).parse(await file.async("string"));
  mutate(tree);
  zip.file(
    part,
    new XMLBuilder({ ignoreAttributes: false, suppressEmptyNode: true }).build(
      tree,
    ),
  );
  return zip.generateAsync({ type: "uint8array", compression: "DEFLATE" });
}
export async function addPart(
  bytes: Uint8Array,
  name: string,
  data = "<unknown/>",
): Promise<Uint8Array> {
  const zip = await JSZip.loadAsync(bytes);
  zip.file(name, data);
  return zip.generateAsync({ type: "uint8array", compression: "DEFLATE" });
}
