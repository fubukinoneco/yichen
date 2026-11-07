import type { ICellData, IStyleData, IWorksheetData } from "@univerjs/core";
import { validateNativeOfficeDocument } from "../host/native-codec.js";
import { assertWorkbookDocument } from "../workbook/model.js";
import type { NativeWorkbookDocument } from "../contracts/models.js";
import type { XlsxScalarValue } from "./types.js";
import {
  assertPlainString,
  canonical,
  cellAddress,
  fail,
  object,
} from "./util.js";

const isEmptyResource = (value: unknown): boolean =>
  !!value &&
  typeof value === "object" &&
  Object.values(value).every((child) => isEmptyResource(child));
export function assertScalarModel(document: NativeWorkbookDocument): void {
  validateNativeOfficeDocument(document);
  assertWorkbookDocument(document);
  const modelKeys = new Set([
    "id",
    "name",
    "appVersion",
    "locale",
    "dateSystem",
    "styles",
    "sheetOrder",
    "sheets",
    "resources",
    "rev",
    "defaultStyle",
    "calculationSettings",
    "custom",
  ]);
  if (Object.keys(document.model).some((key) => !modelKeys.has(key)))
    fail("unknown_model_field", "workbook", "模型含未登记的工作簿字段。");
  if (
    document.model.calculationSettings &&
    (Object.keys(document.model.calculationSettings).some(
      (key) =>
        !["iterativeCalculation", "maxIterations", "maxChange"].includes(key),
    ) ||
      document.model.calculationSettings.iterativeCalculation ||
      document.model.calculationSettings.maxIterations !== 100 ||
      document.model.calculationSettings.maxChange !== 0.001)
  )
    fail(
      "calculation_settings_changed",
      "workbook",
      "此无公式 profile 不接受非默认计算设置。",
    );
  if (
    document.model.dateSystem !== undefined &&
    !["date1900", "date1904"].includes(document.model.dateSystem)
  )
    fail("model_version", "model.dateSystem", "日期系统不受支持。");
  for (const resource of document.model.resources ?? []) {
    let data: unknown;
    try {
      data = resource.data === "" ? {} : JSON.parse(resource.data);
    } catch {
      fail("resource_not_supported", resource.name, "无法识别工作簿资源。");
    }
    if (resource.name !== "SHEET_FILTER_PLUGIN" || !isEmptyResource(data))
      fail(
        "resource_not_supported",
        resource.name,
        "此写回 profile 不接受活动筛选或其他插件资源。",
      );
  }
  for (const [sid, sheet] of Object.entries(document.model.sheets)) {
    const sheetKeys = new Set([
      "id",
      "name",
      "tabColor",
      "hidden",
      "freeze",
      "rowCount",
      "columnCount",
      "zoomRatio",
      "scrollTop",
      "scrollLeft",
      "defaultColumnWidth",
      "defaultRowHeight",
      "mergeData",
      "cellData",
      "rowData",
      "columnData",
      "defaultStyle",
      "rowHeader",
      "columnHeader",
      "showGridlines",
      "gridlinesColor",
      "rightToLeft",
      "backgroundImage",
      "custom",
    ]);
    if (Object.keys(sheet).some((key) => !sheetKeys.has(key)))
      fail("unknown_model_field", sid, "模型含未登记的工作表字段。");
    for (const [axis, keys] of [
      ["rowData", ["h", "hd", "ia", "ah", "s", "custom"]],
      ["columnData", ["w", "hd", "s", "custom"]],
    ] as const) {
      const accepted = new Set<string>(keys);
      for (const [index, metadata] of Object.entries(sheet[axis] ?? {}))
        if (
          Object.keys(metadata).some((key) => !accepted.has(key)) ||
          object(metadata).custom != null
        )
          fail(
            "unknown_model_dimension_field",
            `${sid}/${axis}/${index}`,
            "行列元数据含未登记字段。",
          );
    }
    for (const [row, entries] of Object.entries(sheet.cellData ?? {}))
      for (const [column, value] of Object.entries(entries ?? {})) {
        const cell = value as ICellData | null | undefined;
        if (!cell) continue;
        const location = `${sid}!${cellAddress(Number(row), Number(column))}`;
        const allowed = new Set([
          "v",
          "t",
          "s",
          "f",
          "p",
          "si",
          "ft",
          "fd",
          "ref",
          "xf",
          "custom",
        ]);
        if (Object.keys(cell).some((key) => !allowed.has(key)))
          fail(
            "unknown_model_cell_field",
            location,
            "单元格存在未登记字段，不能静默丢弃后写回。",
          );
        if (
          cell.f ||
          cell.si ||
          cell.ref ||
          cell.xf ||
          cell.ft ||
          cell.fd ||
          cell.p ||
          cell.custom
        )
          fail(
            "formula_or_rich_cell_not_supported",
            location,
            "公式、富文本和扩展单元格只能保存为副本或原生文档。",
          );
        scalarFromModel(cell, location);
      }
  }
}

export function scalarFromModel(
  cell: ICellData | null | undefined,
  location: string,
): XlsxScalarValue {
  const value = cell?.v;
  if (value === undefined || value === null) return { kind: "blank" };
  if (
    cell?.t === 1 ||
    cell?.t === 4 ||
    (cell?.t == null && typeof value === "string")
  ) {
    const str = String(value);
    assertPlainString(str, location);
    return { kind: "string", value: str };
  }
  if (cell?.t === 3 || (cell?.t == null && typeof value === "boolean")) {
    if (![true, false, 0, 1].includes(value as boolean | number))
      fail(
        "invalid_model_boolean",
        location,
        "布尔单元格必须是 true/false 或 0/1。",
      );
    return { kind: "boolean", value: Boolean(value) };
  }
  if (cell?.t === 2 || (cell?.t == null && typeof value === "number")) {
    if (
      typeof value !== "number" ||
      !Number.isFinite(value) ||
      (Number.isInteger(value) && !Number.isSafeInteger(value))
    )
      fail(
        "number_outside_profile",
        location,
        "数值非有限值或超过精确整数范围。",
      );
    return { kind: "number", value };
  }
  return fail(
    "cell_type_not_supported",
    location,
    "当前单元格类型未通过原格式写回准入。",
  );
}

export function modelCells(
  sheet: Partial<IWorksheetData>,
): Map<string, ICellData> {
  const values = new Map<string, ICellData>();
  for (const [row, entries] of Object.entries(sheet.cellData ?? {}))
    for (const [column, cell] of Object.entries(entries ?? {}))
      if (cell)
        values.set(cellAddress(Number(row), Number(column)), cell as ICellData);
  return values;
}
function style(
  document: NativeWorkbookDocument,
  value: ICellData["s"],
): unknown {
  const raw = typeof value === "string" ? document.model.styles[value] : value;
  if (typeof value === "string" && !raw)
    fail("unknown_style_reference", value, "单元格引用不存在的样式。");
  const result = { ...object(raw) };
  for (const key of ["bl", "it"]) if (result[key] === 0) delete result[key];
  if (result.ul && object(result.ul).s === 0) delete result.ul;
  return result;
}
function dimensions(
  document: NativeWorkbookDocument,
  entries: unknown,
  dimension: "h" | "w",
  fallback: number,
): unknown {
  return Object.entries(object(entries))
    .map(([index, raw]) => {
      const value = object(raw),
        normalized = {
          size: value[dimension] ?? fallback,
          hidden: value.hd ?? 0,
          auto: value.ia ?? 0,
          style: style(document, value.s as IStyleData | string | undefined),
        };
      return { index: Number(index), ...normalized };
    })
    .filter(
      (value) =>
        value.size !== fallback ||
        value.hidden !== 0 ||
        value.auto !== 0 ||
        canonical(value.style) !== "{}",
    )
    .sort((a, b) => a.index - b.index);
}
export function assertModelChangesAreValuesOnly(
  baseline: NativeWorkbookDocument,
  current: NativeWorkbookDocument,
): void {
  assertScalarModel(baseline);
  assertScalarModel(current);
  if (
    (baseline.model.dateSystem ?? "date1900") !==
      (current.model.dateSystem ?? "date1900") ||
    baseline.model.sheetOrder.length !== current.model.sheetOrder.length
  )
    fail(
      "model_structure_changed",
      "workbook",
      "日期系统或工作表数量已改变，请导出副本。",
    );
  if (
    canonical(style(baseline, baseline.model.defaultStyle)) !==
    canonical(style(current, current.model.defaultStyle))
  )
    fail(
      "model_style_changed",
      "workbook.defaultStyle",
      "默认样式改变后不能按只改值 profile 写回。",
    );
  for (const [index, sourceId] of baseline.model.sheetOrder.entries()) {
    const before = baseline.model.sheets[sourceId]!,
      targetId = current.model.sheetOrder[index]!,
      after = current.model.sheets[targetId]!;
    if (!after || before.name !== after.name)
      fail(
        "model_structure_changed",
        `sheet:${index}`,
        "工作表名称或顺序已改变。",
      );
    const project = (
      doc: NativeWorkbookDocument,
      sheet: Partial<IWorksheetData>,
    ) => ({
      name: sheet.name,
      tabColor: sheet.tabColor ?? "",
      rightToLeft: sheet.rightToLeft ?? 0,
      hidden: sheet.hidden ?? 0,
      rows: sheet.rowCount,
      columns: sheet.columnCount,
      defaultRowHeight: sheet.defaultRowHeight ?? 20,
      defaultColumnWidth: sheet.defaultColumnWidth ?? 88,
      defaultStyle: style(doc, sheet.defaultStyle),
      merges: [...(sheet.mergeData ?? [])].sort((a, b) =>
        canonical(a).localeCompare(canonical(b)),
      ),
      freeze: {
        rows: sheet.freeze?.ySplit ?? 0,
        columns: sheet.freeze?.xSplit ?? 0,
      },
      rowData: dimensions(
        doc,
        sheet.rowData,
        "h",
        sheet.defaultRowHeight ?? 20,
      ),
      columnData: dimensions(
        doc,
        sheet.columnData,
        "w",
        sheet.defaultColumnWidth ?? 88,
      ),
    });
    if (
      canonical(project(baseline, before)) !==
      canonical(project(current, after))
    )
      fail(
        "model_layout_changed",
        String(before.name),
        "原工作表结构、尺寸、合并、隐藏或冻结已改变；此 profile 只允许改单元格值。",
      );
    const oldCells = modelCells(before),
      newCells = modelCells(after);
    for (const [address, cell] of newCells)
      if (
        !oldCells.has(address) &&
        (scalarFromModel(cell, address).kind !== "blank" ||
          canonical(style(current, cell.s)) !== "{}")
      )
        fail(
          "new_cell_not_supported",
          `${before.name}!${address}`,
          "此首版仅修改原有非公式单元格，新增单元格请导出副本。",
        );
    for (const [address, cell] of oldCells)
      if (
        canonical(style(baseline, cell.s)) !==
        canonical(style(current, newCells.get(address)?.s))
      )
        fail(
          "model_style_changed",
          `${before.name}!${address}`,
          "单元格样式已改变，不能按只改值 profile 覆盖源文件。",
        );
  }
}
