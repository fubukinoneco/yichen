import ExcelJS from "exceljs";
import type { NativeWorkbookDocument } from "../contracts/models.js";
import type { XlsxScalarValue } from "./types.js";
import type { StrictXlsxSource } from "./source.js";
import { same } from "./source.js";
import { modelCells, scalarFromModel } from "./model.js";
import {
  array,
  assertActive,
  canonical,
  cellPosition,
  fail,
  object,
} from "./util.js";

function fromConsumer(
  value: ExcelJS.CellValue,
  date1904: boolean,
  location: string,
): XlsxScalarValue {
  if (value === null || value === undefined) return { kind: "blank" };
  if (value instanceof Date)
    return {
      kind: "number",
      value: value.getTime() / 86_400_000 + 25569 - (date1904 ? 1462 : 0),
    };
  if (typeof value === "string") return { kind: "string", value };
  if (typeof value === "number") return { kind: "number", value };
  if (typeof value === "boolean") return { kind: "boolean", value };
  return fail(
    "consumer_value_not_supported",
    location,
    "独立读取器返回了非标量值。",
  );
}
export function assertXmlMatchesNative(
  source: StrictXlsxSource,
  document: NativeWorkbookDocument,
): void {
  if (
    source.date1904 !== (document.model.dateSystem === "date1904") ||
    source.sheets.length !== document.model.sheetOrder.length
  )
    fail(
      "native_projection_mismatch",
      "workbook",
      "原始 XML 与受控原生模型的日期系统或工作表数量不符。",
    );
  for (const [index, sourceSheet] of source.sheets.entries()) {
    const sheet = document.model.sheets[document.model.sheetOrder[index]!]!;
    if (!sheet || sourceSheet.name !== sheet.name)
      fail(
        "native_projection_mismatch",
        `sheet:${index}`,
        "原始 XML 与原生模型的工作表顺序不符。",
      );
    const cells = modelCells(sheet);
    for (const [address, raw] of sourceSheet.cells)
      if (
        !same(
          raw.value,
          scalarFromModel(cells.get(address), `${sourceSheet.name}!${address}`),
        )
      )
        fail(
          "native_projection_mismatch",
          `${sourceSheet.name}!${address}`,
          "原始 XML 与原生模型的值或类型不符。",
        );
    for (const [address, cell] of cells)
      if (
        !sourceSheet.cells.has(address) &&
        scalarFromModel(cell, address).kind !== "blank"
      )
        fail(
          "native_projection_mismatch",
          `${sourceSheet.name}!${address}`,
          "原生模型多出原始 XML 没有的非空单元格。",
        );
  }
}

/** Independent OOXML consumer; it never uses the exchange importer's reconstructed data. */
export async function readConsumerEvidence(
  bytes: Uint8Array,
  source: StrictXlsxSource,
  signal?: AbortSignal,
): Promise<unknown> {
  assertActive(signal);
  const workbook = new ExcelJS.Workbook();
  await workbook.xlsx.load(
    bytes as unknown as Parameters<typeof workbook.xlsx.load>[0],
  );
  assertActive(signal);
  if (
    Boolean(workbook.properties.date1904) !== source.date1904 ||
    workbook.worksheets.length !== source.sheets.length
  )
    fail(
      "consumer_structure_mismatch",
      "workbook",
      "独立读取器与原 XML 的工作簿结构不一致。",
    );
  const sheets = source.sheets.map((rawSheet, index) => {
    const sheet = workbook.worksheets[index]!;
    if (
      !sheet ||
      sheet.name !== rawSheet.name ||
      (sheet.state === "hidden") !== rawSheet.hidden ||
      sheet.state === "veryHidden"
    )
      fail(
        "consumer_structure_mismatch",
        rawSheet.name,
        "独立读取器与原 XML 的工作表身份或隐藏状态不符。",
      );
    for (const [address, raw] of rawSheet.cells) {
      const cell = sheet.getCell(address);
      if (cell.isMerged && cell.master.address !== cell.address) {
        if (raw.value.kind !== "blank")
          fail(
            "merged_slave_data",
            address,
            "合并从属单元格含不受支持的数据。",
          );
        continue;
      }
      const actual = fromConsumer(
        cell.value,
        source.date1904,
        `${sheet.name}!${address}`,
      );
      const dateTolerance =
        cell.value instanceof Date &&
        actual.kind === "number" &&
        raw.value.kind === "number" &&
        Math.abs(actual.value - raw.value.value) < 1e-8;
      if (!dateTolerance && !same(actual, raw.value))
        fail(
          "consumer_value_mismatch",
          `${sheet.name}!${address}`,
          "独立读取器与 XML 的单元格类型或值不符。",
        );
    }
    const rowNumbers = array<Record<string, unknown>>(
      rawSheet.tree.worksheet?.sheetData?.row,
    ).map((row) => Number(row["@_r"]));
    const columnNumbers = new Set<number>();
    for (const address of rawSheet.cells.keys())
      columnNumbers.add(cellPosition(address).column + 1);
    for (const col of array<Record<string, unknown>>(
      rawSheet.tree.worksheet?.cols?.col,
    ))
      for (let at = Number(col["@_min"]); at <= Number(col["@_max"]); at++)
        columnNumbers.add(at);
    return {
      name: sheet.name,
      state: sheet.state,
      properties: sheet.properties,
      views: sheet.views ?? [],
      merges: sheet.model.merges ?? [],
      pageSetup: sheet.pageSetup,
      headerFooter: sheet.headerFooter,
      autoFilter: sheet.autoFilter,
      rows: rowNumbers.map((number) => {
        const row = sheet.getRow(number);
        return {
          number,
          height: row.height ?? null,
          hidden: row.hidden ?? false,
          outlineLevel: row.outlineLevel ?? 0,
        };
      }),
      columns: [...columnNumbers]
        .sort((a, b) => a - b)
        .map((number) => {
          const col = sheet.getColumn(number);
          return {
            number,
            width: col.width ?? null,
            hidden: col.hidden ?? false,
            outlineLevel: col.outlineLevel ?? 0,
            style: col.style,
          };
        }),
      cellStyles: [...rawSheet.cells.keys()]
        .sort()
        .map((address) => ({ address, style: sheet.getCell(address).style })),
    };
  });
  return { date1904: source.date1904, sheets };
}

export function assertSameConsumerLayout(
  before: unknown,
  after: unknown,
): void {
  if (canonical(before) !== canonical(after))
    fail(
      "consumer_layout_mismatch",
      "workbook",
      "独立读取器发现样式、布局或元数据变化，拒绝原处写回。",
    );
}

export function assertSameOriginalEnvelope(
  before: StrictXlsxSource,
  after: StrictXlsxSource,
  changedParts: ReadonlySet<string>,
): void {
  if (canonical(before.inventory.parts) !== canonical(after.inventory.parts))
    fail("part_inventory_changed", "package", "候选部件清单发生变化。");
  for (const [name, bytes] of before.parts) {
    if (changedParts.has(name)) continue;
    const candidate = after.parts.get(name)!;
    if (
      bytes.length !== candidate.length ||
      !bytes.every((value, index) => value === candidate[index])
    )
      fail("immutable_part_changed", name, "不允许修改的原部件发生字节变化。");
  }
  if (canonical(before.layout) !== canonical(after.layout))
    fail(
      "readonly_xml_layout_changed",
      "worksheets",
      "原 XML 的样式引用或只读布局结构发生变化。",
    );
  const oldTable = object(before.trees.get("xl/sharedStrings.xml")?.sst),
    newTable = object(after.trees.get("xl/sharedStrings.xml")?.sst);
  const immutableSst = (value: Record<string, unknown>) =>
    Object.fromEntries(
      Object.entries(value).filter(
        ([key]) => key !== "@_count" && key !== "@_uniqueCount",
      ),
    );
  if (canonical(immutableSst(oldTable)) !== canonical(immutableSst(newTable)))
    fail(
      "shared_string_payload_changed",
      "xl/sharedStrings.xml",
      "原 SST 条目或索引发生变化。",
    );
}
