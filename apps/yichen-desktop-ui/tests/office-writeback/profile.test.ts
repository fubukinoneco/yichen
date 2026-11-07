import assert from "node:assert/strict";
import test from "node:test";
import ExcelJS from "exceljs";
import JSZip from "jszip";
import { XMLParser } from "fast-xml-parser";
import { DesktopLogService, LogLevel, Workbook } from "@univerjs/core";
import {
  inspectXlsxWriteBackSource,
  prepareXlsxWriteBack,
  XlsxWriteBackError,
} from "../../src/tools/office/writeback/index.js";
import { fingerprint } from "../../src/tools/office/writeback/util.js";
import { addPart, mutateXml, scalarFixture } from "./fixtures.js";
import type { NativeWorkbookDocument } from "../../src/tools/office/contracts/models.js";

const getSheet = (document: NativeWorkbookDocument) =>
  document.model.sheets[document.model.sheetOrder[0]!]!;
const rowCells = (tree: Record<string, any>, index = 0) =>
  tree.worksheet.sheetData.row[index].c as Record<string, any>[];
const rejected = async (bytes: Uint8Array, code?: string) => {
  const result = await inspectXlsxWriteBackSource({ sourceBytes: bytes });
  assert.equal(result.status, "rejected");
  if (result.status === "rejected" && code)
    assert.equal(result.issues[0]?.code, code, JSON.stringify(result.issues));
  return result;
};
const assertCode = (code: string) => (error: unknown) =>
  error instanceof XlsxWriteBackError && error.code === code;

test("strict XLSX admits a known no-formula source and proves a no-edit package through XML plus ExcelJS", async () => {
  const fixture = await scalarFixture(),
    source = fixture.bytes.slice(),
    inspection = await inspectXlsxWriteBackSource({
      sourceBytes: fixture.bytes,
    });
  assert.equal(inspection.status, "supported");
  if (inspection.status !== "supported") return;
  assert.equal(inspection.inventory.sheets.length, 2);
  assert.equal(inspection.inventory.sheets[1]?.hidden, true);
  const prepared = await prepareXlsxWriteBack({
    sourceBytes: fixture.bytes,
    expectedSourceFingerprint: inspection.sourceFingerprint,
    document: fixture.document,
    generation: 7,
  });
  assert.equal(prepared.profileId, "yichen.xlsx.scalar-cell-writeback.v1");
  assert.equal(prepared.generation, 7);
  assert.equal(prepared.proof.changedCells.length, 0);
  assert.deepEqual(prepared.proof.independentlyChecked, [
    "strict-opc-xml",
    "exceljs-cell-values",
    "native-model-projection",
  ]);
  assert.deepEqual(fixture.bytes, source);
  assert.deepEqual(
    await fingerprint(prepared.bytes),
    prepared.outputFingerprint,
  );
  const oldZip = await JSZip.loadAsync(source),
    newZip = await JSZip.loadAsync(prepared.bytes);
  for (const [part, file] of Object.entries(oldZip.files))
    if (!file.dir)
      assert.deepEqual(
        await newZip.file(part)!.async("uint8array"),
        await file.async("uint8array"),
        part,
      );
});

for (const date1904 of [false, true])
  test(`value edits preserve exact original styles/layout/parts and independently reopen (${date1904 ? "1904" : "1900/serial60"})`, async () => {
    const fixture = await scalarFixture(date1904),
      source = fixture.bytes.slice(),
      model = structuredClone(fixture.document),
      cells = getSheet(model).cellData!;
    cells[0]![0] = { ...cells[0]![0], v: ' 中文更新 & < > " \t\n ', t: 1 };
    cells[0]![1] = { ...cells[0]![1], v: 23.25, t: 2 };
    cells[0]![2] = { ...cells[0]![2], v: 0, t: 3 };
    cells[0]![3] = { ...cells[0]![3], v: date1904 ? 1 : 61, t: 2 };
    cells[1]![0] = { ...cells[1]![0], v: null, t: null };
    const prepared = await prepareXlsxWriteBack({
      sourceBytes: source,
      expectedSourceFingerprint: await fingerprint(source),
      document: model,
    });
    assert.equal(prepared.proof.changedCells.length, 5);
    assert.ok(prepared.warnings.some((value) => value.includes("安全擦除")));
    const reopened = new ExcelJS.Workbook();
    await reopened.xlsx.load(
      prepared.bytes as unknown as Parameters<typeof reopened.xlsx.load>[0],
    );
    const sheet = reopened.worksheets[0]!;
    assert.equal(sheet.getCell("A1").value, ' 中文更新 & < > " \t\n ');
    assert.equal(sheet.getCell("B1").value, 23.25);
    assert.equal(sheet.getCell("C1").value, false);
    assert.equal(sheet.getCell("A2").value, null);
    assert.equal(Boolean(reopened.properties.date1904), date1904);
    assert.equal(sheet.getCell("D1").numFmt, "yyyy-mm-dd");
    assert.equal(sheet.getColumn(1).width, 20);
    assert.equal(sheet.getRow(1).height, 24);
    assert.equal(sheet.getRow(2).hidden, true);
    assert.equal(reopened.worksheets[1]?.state, "hidden");
    assert.equal(sheet.views[0]?.state, "frozen");
    assert.deepEqual(sheet.model.merges, ["A4:B4"]);
    const oldZip = await JSZip.loadAsync(source),
      zip = await JSZip.loadAsync(prepared.bytes),
      parser = new XMLParser({ ignoreAttributes: false, parseTagValue: false });
    const xml = parser.parse(
      await zip.file("xl/worksheets/sheet1.xml")!.async("string"),
    );
    assert.equal(xml.worksheet.sheetData.row[0].c[0]["@_t"], "inlineStr");
    assert.equal(xml.worksheet.sheetData.row[0].c[0].v, undefined);
    assert.equal(
      xml.worksheet.sheetData.row[0].c[3].v,
      String(date1904 ? 1 : 61),
    );
    assert.match(
      await zip.file("xl/sharedStrings.xml")!.async("string"),
      /旧文字/,
    );
    assert.equal(
      parser.parse(await zip.file("xl/sharedStrings.xml")!.async("string")).sst[
        "@_count"
      ],
      undefined,
    );
    for (const part of [
      "[Content_Types].xml",
      "_rels/.rels",
      "xl/_rels/workbook.xml.rels",
      "xl/workbook.xml",
      "xl/styles.xml",
      "xl/theme/theme1.xml",
      "docProps/core.xml",
      "docProps/app.xml",
      "xl/worksheets/sheet2.xml",
    ])
      assert.deepEqual(
        await zip.file(part)!.async("uint8array"),
        await oldZip.file(part)!.async("uint8array"),
        part,
      );
    assert.deepEqual(fixture.bytes, source);
  });

test("ordinary literal text that looks like a formula stays a typed inline string", async () => {
  const fixture = await scalarFixture(),
    document = structuredClone(fixture.document);
  getSheet(document).cellData![0]![0] = {
    ...getSheet(document).cellData![0]![0],
    v: "=1+2",
    t: 4,
  };
  const output = await prepareXlsxWriteBack({
    sourceBytes: fixture.bytes,
    expectedSourceFingerprint: await fingerprint(fixture.bytes),
    document,
  });
  const workbook = new ExcelJS.Workbook();
  await workbook.xlsx.load(output.bytes as never);
  assert.equal(workbook.worksheets[0]?.getCell("A1").value, "=1+2");
  assert.equal(workbook.worksheets[0]?.getCell("A1").formula, undefined);
});

test("the actual pinned Univer core snapshot normalization remains eligible rather than making this profile always false", async () => {
  const fixture = await scalarFixture(),
    logger = new DesktopLogService();
  logger.setLogLevel(LogLevel.SILENT);
  const workbook = new Workbook(
    structuredClone(fixture.document.model),
    logger,
  );
  try {
    const model = JSON.parse(
      JSON.stringify(workbook.save()),
    ) as NativeWorkbookDocument["model"];
    model.resources = [{ name: "SHEET_FILTER_PLUGIN", data: "{}" }];
    const document = { ...fixture.document, model },
      output = await prepareXlsxWriteBack({
        sourceBytes: fixture.bytes,
        expectedSourceFingerprint: await fingerprint(fixture.bytes),
        document,
      });
    assert.equal(output.proof.changedCells.length, 0);
    assert.equal(model.calculationSettings?.iterativeCalculation, false);
  } finally {
    workbook.dispose();
    logger.dispose();
  }
});

test("source fingerprint, fixed model version and async input mutation are not replaceable by a boolean permit", async () => {
  const fixture = await scalarFixture(),
    sourceFingerprint = await fingerprint(fixture.bytes);
  await assert.rejects(
    prepareXlsxWriteBack({
      sourceBytes: fixture.bytes,
      expectedSourceFingerprint: {
        ...sourceFingerprint,
        sha256: "0".repeat(64),
      },
      document: fixture.document,
    }),
    assertCode("source_fingerprint_mismatch"),
  );
  await assert.rejects(
    prepareXlsxWriteBack({
      sourceBytes: fixture.bytes,
      expectedSourceFingerprint: sourceFingerprint,
      document: {
        ...fixture.document,
        engine: { ...fixture.document.engine, version: "9.9.9" },
      } as never,
    }),
  );
  const changingModel = structuredClone(fixture.document),
    task = prepareXlsxWriteBack({
      sourceBytes: fixture.bytes,
      expectedSourceFingerprint: sourceFingerprint,
      document: changingModel,
    });
  getSheet(changingModel).cellData![0]![1] = {
    ...getSheet(changingModel).cellData![0]![1],
    v: 99,
  };
  await assert.rejects(task, assertCode("model_changed_during_prepare"));
  const changingBytes = fixture.bytes.slice(),
    bytesTask = prepareXlsxWriteBack({
      sourceBytes: changingBytes,
      expectedSourceFingerprint: sourceFingerprint,
      document: fixture.document,
    });
  changingBytes[changingBytes.length - 1] =
    changingBytes[changingBytes.length - 1]! ^ 1;
  await assert.rejects(bytesTask, assertCode("source_changed_during_prepare"));
});

test("style, layout, sheet, formula, plugin and new-cell edits refuse writeback instead of silently dropping them", async () => {
  const fixture = await scalarFixture(),
    expectedSourceFingerprint = await fingerprint(fixture.bytes);
  const cases: [string, (doc: NativeWorkbookDocument) => void, string][] = [
    [
      "style",
      (doc) => {
        const sheet = getSheet(doc),
          cell = sheet.cellData![0]![0]!,
          old = typeof cell.s === "string" ? doc.model.styles[cell.s] : cell.s;
        doc.model.styles.changed = { ...old, fs: 20 };
        cell.s = "changed";
      },
      "model_style_changed",
    ],
    [
      "layout",
      (doc) => {
        getSheet(doc).columnData![0] = { w: 500 };
      },
      "model_layout_changed",
    ],
    [
      "sheet",
      (doc) => {
        getSheet(doc).name = "Changed";
      },
      "model_structure_changed",
    ],
    [
      "formula",
      (doc) => {
        getSheet(doc).cellData![0]![1] = { v: 3, t: 2, f: "=SUM(1,2)" };
      },
      "formula_or_rich_cell_not_supported",
    ],
    [
      "new cell",
      (doc) => {
        getSheet(doc).cellData![8] = { 0: { v: "new", t: 1 } };
      },
      "new_cell_not_supported",
    ],
    [
      "resource",
      (doc) => {
        doc.model.resources = [
          {
            name: "SHEET_FILTER_PLUGIN",
            data: '{"sheet-1":{"ref":{"startRow":0}}}',
          },
        ];
      },
      "resource_not_supported",
    ],
  ];
  for (const [label, mutate, code] of cases) {
    const document = structuredClone(fixture.document);
    mutate(document);
    await assert.rejects(
      prepareXlsxWriteBack({
        sourceBytes: fixture.bytes,
        expectedSourceFingerprint,
        document,
      }),
      assertCode(code),
      label,
    );
  }
});

test("source profile has a fail-closed part/relationship/XML allowlist including known extension structure", async () => {
  const { bytes } = await scalarFixture();
  await rejected(await addPart(bytes, "customXml/item1.xml"), "unknown_part");
  await rejected(await addPart(bytes, "docProps/custom.xml"), "unknown_part");
  await rejected(
    await addPart(bytes, "xl/pivotTables/pivotTable1.xml"),
    "unknown_part",
  );
  await rejected(await addPart(bytes, "xl/vbaProject.bin", "binary"));
  await rejected(await addPart(bytes, "_xmlsignatures/sig1.xml"));
  await rejected(
    await mutateXml(bytes, "xl/worksheets/sheet1.xml", (tree) => {
      rowCells(tree)[1]!.f = "SUM(A1:A2)";
    }),
    "formula_not_supported",
  );
  await rejected(
    await mutateXml(bytes, "xl/workbook.xml", (tree) => {
      tree.workbook.extLst = { ext: { "@_uri": "unknown" } };
    }),
    "unknown_xml_feature",
  );
  await rejected(
    await mutateXml(bytes, "xl/styles.xml", (tree) => {
      tree.styleSheet.extLst.ext[0]["@_uri"] = "unknown";
    }),
    "unknown_style_extension",
  );
  await rejected(
    await mutateXml(bytes, "xl/_rels/workbook.xml.rels", (tree) => {
      tree.Relationships.Relationship.push({
        "@_Id": "external",
        "@_Type":
          "http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink",
        "@_TargetMode": "External",
        "@_Target": "https://example.invalid/link",
      });
    }),
  );
  await rejected(
    await mutateXml(bytes, "xl/worksheets/sheet1.xml", (tree) => {
      tree.worksheet.dataValidations = { "@_count": "1" };
    }),
    "unknown_xml_feature",
  );
  await rejected(
    await mutateXml(bytes, "xl/worksheets/sheet1.xml", (tree) => {
      rowCells(tree)[0]!["@_cm"] = "1";
    }),
    "unknown_xml_attribute",
  );
  await rejected(
    await mutateXml(bytes, "xl/worksheets/sheet1.xml", (tree) => {
      tree.worksheet.sheetData.row[2].c[1].v = "42";
    }),
    "merged_slave_data",
  );
  await rejected(
    await mutateXml(bytes, "xl/workbook.xml", (tree) => {
      tree.workbook.sheets.sheet[1]["@_state"] = "veryHidden";
    }),
    "sheet_not_supported",
  );
  await rejected(
    await mutateXml(bytes, "xl/workbook.xml", (tree) => {
      tree.workbook.workbookPr["@_date1904"] = "maybe";
    }),
    "invalid_attribute_value",
  );
  await rejected(
    await mutateXml(bytes, "docProps/app.xml", (tree) => {
      tree.Properties.SharedDoc = "1";
    }),
    "protected_or_shared",
  );
  await rejected(
    await mutateXml(bytes, "xl/sharedStrings.xml", (tree) => {
      tree.sst.si[0] = { r: { t: "rich" } };
    }),
    "unknown_xml_feature",
  );
  const original = await JSZip.loadAsync(bytes);
  const sheetXml = await original
    .file("xl/worksheets/sheet1.xml")!
    .async("string");
  await rejected(
    await addPart(
      bytes,
      "xl/worksheets/sheet1.xml",
      sheetXml.replace(
        "</worksheet>",
        "<!--unmodeled annotation--></worksheet>",
      ),
    ),
    "xml_comment_not_supported",
  );
});

test("cancellation, bad ZIP, unknown namespace and budget rejection do not create any write authority", async () => {
  const fixture = await scalarFixture();
  await assert.rejects(
    prepareXlsxWriteBack({
      sourceBytes: fixture.bytes,
      expectedSourceFingerprint: await fingerprint(fixture.bytes),
      document: fixture.document,
      signal: AbortSignal.abort(),
    }),
    assertCode("aborted"),
  );
  await rejected(new Uint8Array([1, 2, 3]));
  await rejected(
    await mutateXml(fixture.bytes, "xl/worksheets/sheet1.xml", (tree) => {
      tree.worksheet["@_xmlns:evil"] = "https://example.invalid/schema";
    }),
    "unknown_xml_attribute",
  );
  await assert.rejects(
    inspectXlsxWriteBackSource({
      sourceBytes: new Uint8Array(8 * 1024 * 1024 + 1),
    }),
    assertCode("source_budget"),
  );
});
