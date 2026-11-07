import { resolvePartTarget } from "../exchange/common.js";
import {
  openRandomAccessZip,
  type SystemFileByteSource,
} from "../compat/zip.js";
import { assertKnownStyleExtensions, assertKnownXml } from "./schemas.js";
import {
  XLSX_SCALAR_WRITEBACK_PROFILE as PROFILE,
  type XlsxScalarValue,
  type XlsxWriteBackInventory,
} from "./types.js";
import {
  array,
  assertActive,
  assertPlainString,
  canonical,
  cellPosition,
  digestValue,
  fail,
  MAIN_NS,
  normalizeXml,
  object,
  PACKAGE_REL_NS,
  parseXml,
  REL_NS,
  text,
  type XmlObject,
} from "./util.js";

export const DEFAULT_THEME_DIGEST =
  "b9f979976289834acef85c9ef248936bfffbd27ec3f56578d07acd0ba294449c";
const KNOWN_NAMESPACES: Record<string, string> = {
  "xmlns:r": REL_NS,
  "xmlns:mc": "http://schemas.openxmlformats.org/markup-compatibility/2006",
  "xmlns:x14ac": "http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac",
  "xmlns:x16r2":
    "http://schemas.microsoft.com/office/spreadsheetml/2015/02/main",
  "xmlns:x15": "http://schemas.microsoft.com/office/spreadsheetml/2010/11/main",
  "xmlns:vt":
    "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes",
  "xmlns:cp":
    "http://schemas.openxmlformats.org/package/2006/metadata/core-properties",
  "xmlns:dc": "http://purl.org/dc/elements/1.1/",
  "xmlns:dcterms": "http://purl.org/dc/terms/",
  "xmlns:dcmitype": "http://purl.org/dc/dcmitype/",
  "xmlns:xsi": "http://www.w3.org/2001/XMLSchema-instance",
};
const bool = (value: unknown) => value === "1" || value === "true";
function integer(
  value: unknown,
  min: number,
  max: number,
  location: string,
): number {
  const number = Number(value);
  if (!Number.isSafeInteger(number) || number < min || number > max)
    fail("invalid_integer", location, "数字属性超出受测范围。");
  return number;
}
function namespaces(
  root: XmlObject,
  defaultNamespace: string | null,
  location: string,
): void {
  if (defaultNamespace !== null && root["@_xmlns"] !== defaultNamespace)
    fail("unknown_namespace", location, "主 XML 命名空间不在此 profile 内。");
  for (const [name, value] of Object.entries(root))
    if (
      name.startsWith("@_xmlns:") &&
      KNOWN_NAMESPACES[name.slice(2)] !== value
    )
      fail(
        "unknown_namespace",
        `${location}/${name}`,
        "存在未知或重绑定的命名空间。",
      );
  for (const prefix of String(root["@_mc:Ignorable"] ?? "")
    .split(/\s+/)
    .filter(Boolean))
    if (
      !["x14ac", "x16r2", "x15"].includes(prefix) ||
      root[`@_xmlns:${prefix}`] !== KNOWN_NAMESPACES[`xmlns:${prefix}`]
    )
      fail(
        "unknown_ignorable_namespace",
        location,
        "不能忽略未识别的扩展命名空间。",
      );
  if (
    root["@_mc:Ignorable"] !== undefined &&
    root["@_xmlns:mc"] !== KNOWN_NAMESPACES["xmlns:mc"]
  )
    fail("unknown_namespace", location, "扩展兼容属性缺少有效的 mc 命名空间。");
  const booleans = new Set([
    "date1904",
    "filterPrivacy",
    "showHorizontalScroll",
    "showVerticalScroll",
    "showSheetTabs",
    "showGridLines",
    "showRowColHeaders",
    "rightToLeft",
    "tabSelected",
    "showFormulas",
    "customWidth",
    "customHeight",
    "hidden",
    "bestFit",
    "collapsed",
    "zeroHeight",
    "customFormat",
    "applyNumberFormat",
    "applyAlignment",
    "applyFont",
    "applyFill",
    "applyBorder",
    "quotePrefix",
    "pivotButton",
    "wrapText",
    "fullCalcOnLoad",
    "forceFullCalc",
    "blackAndWhite",
    "draft",
    "useFirstPageNumber",
    "usePrinterDefaults",
    "headings",
    "gridLines",
    "gridLinesSet",
    "horizontalCentered",
    "verticalCentered",
  ]);
  const integers = new Set([
    "sheetId",
    "fontId",
    "fillId",
    "borderId",
    "numFmtId",
    "xfId",
    "count",
    "uniqueCount",
    "builtinId",
    "x14ac:knownFonts",
    "workbookViewId",
    "xSplit",
    "ySplit",
    "min",
    "max",
    "outlineLevel",
    "outlineLevelRow",
    "outlineLevelCol",
    "paperSize",
    "horizontalDpi",
    "verticalDpi",
    "scale",
    "fitToWidth",
    "fitToHeight",
    "firstPageNumber",
    "copies",
    "activeTab",
    "firstSheet",
    "tabRatio",
    "windowHeight",
    "windowWidth",
    "calcId",
    "defaultThemeVersion",
  ]);
  const decimals = new Set([
    "width",
    "ht",
    "defaultRowHeight",
    "defaultColWidth",
    "baseColWidth",
    "zoomScale",
    "zoomScaleNormal",
    "x14ac:dyDescent",
    "left",
    "right",
    "top",
    "bottom",
    "header",
    "footer",
  ]);
  const visit = (
    value: unknown,
    inherited: ReadonlyMap<string, string>,
  ): void => {
    if (Array.isArray(value)) {
      for (const child of value) visit(child, inherited);
      return;
    }
    if (!value || typeof value !== "object") return;
    const scope = new Map(inherited);
    for (const [key, child] of Object.entries(value))
      if (key.startsWith("@_xmlns:")) scope.set(key.slice(8), String(child));
    for (const [key, child] of Object.entries(value)) {
      if (key.startsWith("@_xmlns")) continue;
      const name = key.startsWith("@_") ? key.slice(2) : key,
        prefix = name.includes(":") ? name.split(":")[0]! : "";
      if (prefix && !scope.has(prefix))
        fail(
          "unbound_namespace",
          `${location}/${key}`,
          "XML 使用了未绑定的命名空间前缀。",
        );
      if (key.startsWith("@_")) {
        if (
          booleans.has(name) &&
          !["0", "1", "true", "false"].includes(String(child))
        )
          fail(
            "invalid_attribute_value",
            `${location}/${name}`,
            "布尔属性值不在允许范围内。",
          );
        if (
          integers.has(name) &&
          (!/^\d+$/.test(String(child)) ||
            !Number.isSafeInteger(Number(child)) ||
            Number(child) > 0xffffffff)
        )
          fail(
            "invalid_attribute_value",
            `${location}/${name}`,
            "整数属性值无效。",
          );
        if (
          decimals.has(name) &&
          (!/^\d+(?:\.\d+)?$/.test(String(child)) ||
            !Number.isFinite(Number(child)) ||
            Number(child) > 10000)
        )
          fail(
            "invalid_attribute_value",
            `${location}/${name}`,
            "尺寸或打印属性值无效。",
          );
      } else visit(child, scope);
    }
  };
  visit(root, new Map([["xml", "http://www.w3.org/XML/1998/namespace"]]));
}

export type SourceCell = Readonly<{
  address: string;
  styleIndex: number;
  value: XlsxScalarValue;
}>;
export type SourceSheet = Readonly<{
  name: string;
  part: string;
  hidden: boolean;
  cells: ReadonlyMap<string, SourceCell>;
  tree: XmlObject;
}>;
export type StrictXlsxSource = Readonly<{
  parts: Map<string, Uint8Array>;
  trees: Map<string, XmlObject>;
  sheets: readonly SourceSheet[];
  sharedStrings: readonly string[];
  date1904: boolean;
  layout: unknown;
  inventory: XlsxWriteBackInventory;
}>;

function validateStyles(styles: XmlObject, hasDefaultTheme: boolean): number {
  assertKnownStyleExtensions(styles, "xl/styles.xml");
  const fonts = array<XmlObject>(styles.fonts?.font),
    fills = array<XmlObject>(styles.fills?.fill),
    borders = array<XmlObject>(styles.borders?.border),
    xfs = array<XmlObject>(styles.cellXfs?.xf),
    styleXfs = array<XmlObject>(styles.cellStyleXfs?.xf);
  for (const [name, values] of [
    ["fonts", fonts],
    ["fills", fills],
    ["borders", borders],
    ["cellXfs", xfs],
    ["cellStyleXfs", styleXfs],
  ] as const) {
    if (
      !values.length ||
      values.length > 2048 ||
      Number(styles[name]?.["@_count"]) !== values.length
    )
      fail("style_count", `xl/styles.xml/${name}`, "样式数量不符或超过范围。");
  }
  for (const [index, font] of fonts.entries()) {
    const cl = object(font.color);
    if (
      cl["@_theme"] !== undefined &&
      (cl["@_theme"] !== "1" || !hasDefaultTheme)
    )
      fail(
        "theme_style_not_supported",
        `fonts/${index}`,
        "首版仅接受已验证默认主题的黑色字体引用。",
      );
    if (
      cl["@_rgb"] !== undefined &&
      !/^FF[\dA-F]{6}$/i.test(String(cl["@_rgb"]))
    )
      fail(
        "color_not_supported",
        `fonts/${index}`,
        "首版仅接受不透明 RGB 字体色。",
      );
    if (
      font.u !== undefined &&
      !["", "single"].includes(String(object(font.u)["@_val"] ?? ""))
    )
      fail("underline_not_supported", `fonts/${index}`, "仅接受普通单下划线。");
    if (
      !String(object(font.name)["@_val"] ?? "") ||
      String(object(font.name)["@_val"]).length > 128 ||
      !Number.isFinite(Number(object(font.sz)["@_val"])) ||
      Number(object(font.sz)["@_val"]) < 1 ||
      Number(object(font.sz)["@_val"]) > 400
    )
      fail(
        "font_not_supported",
        `fonts/${index}`,
        "字体必须有明确名称和受限字号。",
      );
  }
  for (const [index, fill] of fills.entries()) {
    const pattern = object(fill.patternFill),
      kind = String(pattern["@_patternType"] ?? "none");
    if (!["none", "gray125", "solid"].includes(kind))
      fail(
        "fill_not_supported",
        `fills/${index}`,
        "仅接受默认空填充和普通实色填充。",
      );
    for (const key of ["fgColor", "bgColor"])
      if (
        pattern[key] !== undefined &&
        (object(pattern[key])["@_theme"] !== undefined ||
          !/^FF[\dA-F]{6}$/i.test(String(object(pattern[key])["@_rgb"] ?? "")))
      )
        fail(
          "fill_color_not_supported",
          `fills/${index}/${key}`,
          "填充色必须是不透明 RGB。",
        );
  }
  const customFormats = new Map<number, string>();
  const formatPatterns = new Set([
    "General",
    "0",
    "0.00",
    "#,##0",
    "#,##0.00",
    "0%",
    "0.00%",
    "yyyy-mm-dd",
    "yyyy/mm/dd",
    "m/d/yy",
    "mm-dd-yy",
    "h:mm",
    "h:mm:ss",
    "yyyy-mm-dd hh:mm:ss",
    "@",
  ]);
  for (const format of array<XmlObject>(styles.numFmts?.numFmt)) {
    const key = integer(format["@_numFmtId"], 164, 65535, "numFmtId"),
      pattern = String(format["@_formatCode"] ?? "");
    if (customFormats.has(key) || !formatPatterns.has(pattern))
      fail(
        "number_format_not_supported",
        "xl/styles.xml/numFmts",
        "此数字格式不在首版写回受测清单内。",
      );
    customFormats.set(key, pattern);
  }
  if (
    styleXfs.length !== 1 ||
    Object.entries(styleXfs[0]!).some(
      ([key, value]) => key.startsWith("@_") && value !== "0",
    )
  )
    fail("named_style_not_supported", "cellStyleXfs", "不接受自定义样式继承。");
  const named = array<XmlObject>(styles.cellStyles?.cellStyle);
  if (
    named.length !== 1 ||
    named[0]?.["@_name"] !== "Normal" ||
    named[0]?.["@_xfId"] !== "0" ||
    named[0]?.["@_builtinId"] !== "0"
  )
    fail(
      "named_style_not_supported",
      "cellStyles",
      "仅接受普通 Normal 基础样式。",
    );
  if (
    Number(styles.dxfs?.["@_count"] ?? 0) !== 0 ||
    Number(styles.tableStyles?.["@_count"] ?? 0) !== 0
  )
    fail(
      "advanced_style_not_supported",
      "xl/styles.xml",
      "条件样式和自定义表/透视样式不在此 profile 内。",
    );
  const builtins = new Set([0, 1, 2, 3, 4, 9, 10, 14, 20, 21, 22, 49]);
  for (const [index, xf] of xfs.entries()) {
    integer(
      xf["@_fontId"] ?? "0",
      0,
      fonts.length - 1,
      `cellXfs/${index}/fontId`,
    );
    const fillId = integer(
      xf["@_fillId"] ?? "0",
      0,
      fills.length - 1,
      `cellXfs/${index}/fillId`,
    );
    integer(
      xf["@_borderId"] ?? "0",
      0,
      borders.length - 1,
      `cellXfs/${index}/borderId`,
    );
    const format = integer(
      xf["@_numFmtId"] ?? "0",
      0,
      65535,
      `cellXfs/${index}/numFmtId`,
    );
    if (
      (!builtins.has(format) && !customFormats.has(format)) ||
      String(xf["@_xfId"] ?? "0") !== "0" ||
      bool(xf["@_pivotButton"])
    )
      fail(
        "cell_style_not_supported",
        `cellXfs/${index}`,
        "样式继承、数字格式或透视按钮未被证明。",
      );
    if (
      String(object(fills[fillId]).patternFill?.["@_patternType"] ?? "none") ===
      "gray125"
    )
      fail(
        "fill_not_supported",
        `cellXfs/${index}`,
        "灰度占位填充不能用于实际单元格。",
      );
    const alignment = object(xf.alignment);
    if (
      (alignment["@_horizontal"] !== undefined &&
        !["left", "center", "right", "general"].includes(
          String(alignment["@_horizontal"]),
        )) ||
      (alignment["@_vertical"] !== undefined &&
        !["top", "center", "bottom"].includes(String(alignment["@_vertical"])))
    )
      fail(
        "alignment_not_supported",
        `cellXfs/${index}`,
        "此对齐方式不在范围内。",
      );
  }
  return xfs.length;
}

function scalar(
  cell: XmlObject,
  strings: readonly string[],
  location: string,
): XlsxScalarValue {
  const kind = String(cell["@_t"] ?? "n");
  if (cell.f !== undefined)
    fail(
      "formula_not_supported",
      location,
      "所有公式文件仍只能使用副本或原生存储，不能按此 profile 覆盖。",
    );
  if (!["n", "s", "inlineStr", "b"].includes(kind))
    fail(
      "cell_type_not_supported",
      location,
      "错误、ISO 日期及未知单元格类型不在此 profile 内。",
    );
  if (kind === "inlineStr") {
    if (cell.v !== undefined || cell.is === undefined)
      fail(
        "invalid_inline_string",
        location,
        "inlineStr 必须且只能使用 is 子元素。",
      );
    const value = text(object(cell.is).t);
    assertPlainString(value, location);
    return { kind: "string", value };
  }
  if (cell.is !== undefined)
    fail("invalid_cell_value", location, "非 inlineStr 单元格出现 is。");
  if (cell.v === undefined) return { kind: "blank" };
  const raw = text(cell.v);
  if (kind === "s") {
    const index = integer(raw, 0, strings.length - 1, location);
    return { kind: "string", value: strings[index]! };
  }
  if (kind === "b") {
    if (!["0", "1"].includes(raw))
      fail("invalid_boolean", location, "布尔值必须是 0 或 1。");
    return { kind: "boolean", value: raw === "1" };
  }
  if (!/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[Ee][+-]?\d+)?$/.test(raw))
    fail("invalid_number", location, "数字单元格格式无效。");
  const value = Number(raw);
  if (
    !Number.isFinite(value) ||
    (Number.isInteger(value) && !Number.isSafeInteger(value))
  )
    fail(
      "number_outside_profile",
      location,
      "数值非有限值或整数超过精确安全范围。",
    );
  return { kind: "number", value };
}

function rangeBounds(ref: string): {
  r1: number;
  c1: number;
  r2: number;
  c2: number;
} {
  const bits = ref.split(":"),
    a = cellPosition(bits[0] ?? ""),
    b = cellPosition(bits[1] ?? bits[0] ?? "");
  if (
    bits.length > 2 ||
    a.row > b.row ||
    a.column > b.column ||
    b.row >= PROFILE.maxRows ||
    b.column >= PROFILE.maxColumns
  )
    return fail(
      "range_outside_profile",
      ref,
      "区域超出此写回 profile 的范围。",
    );
  return { r1: a.row, c1: a.column, r2: b.row, c2: b.column };
}

export async function readStrictXlsx(
  bytes: Uint8Array,
  signal?: AbortSignal,
): Promise<StrictXlsxSource> {
  assertActive(signal);
  if (typeof document !== "undefined")
    fail(
      "worker_required",
      "runtime",
      "原格式包验真必须在专属 Worker 中执行。",
    );
  if (!bytes.length || bytes.length > PROFILE.maxSourceBytes)
    fail("source_budget", "package", "此首版写回仅接受不超过 8 MiB 的 XLSX。");
  const byteSource: SystemFileByteSource = {
    sizeBytes: bytes.length,
    maxRangeBytes: 1048576,
    readRange: async (offset, length, request) => {
      assertActive(request?.signal);
      return bytes.slice(offset, offset + length);
    },
  };
  const archive = await openRandomAccessZip(byteSource, {
    maxEntries: PROFILE.maxParts,
    maxEntryBytes: 4 * 1024 * 1024,
    maxTotalBytes: PROFILE.maxExpandedBytes,
    maxCompressionRatio: 200,
    useWebWorkers: false,
    ...(signal ? { signal } : {}),
  });
  const parts = new Map<string, Uint8Array>();
  try {
    for (const entry of archive.entries) {
      assertActive(signal);
      if (entry.directory) continue;
      if (![0, 8].includes(entry.compressionMethod))
        fail(
          "compression_not_supported",
          entry.path,
          "仅支持标准 Stored / Deflate 部件。",
        );
      const known =
        [
          "[Content_Types].xml",
          "_rels/.rels",
          "docProps/core.xml",
          "docProps/app.xml",
          "xl/_rels/workbook.xml.rels",
          "xl/workbook.xml",
          "xl/styles.xml",
          "xl/sharedStrings.xml",
          "xl/theme/theme1.xml",
        ].includes(entry.path) ||
        /^xl\/worksheets\/[A-Za-z0-9_-]+\.xml$/.test(entry.path);
      if (!known) fail("unknown_part", entry.path, "未知部件不能原格式覆盖。");
      parts.set(
        entry.path,
        await archive.readEntry(entry.id, signal ? { signal } : {}),
      );
    }
  } finally {
    await archive.close();
  }
  const trees = new Map<string, XmlObject>();
  const parsed = (
    part: string,
    root: string,
    namespace: string | null,
  ): XmlObject => {
    const data = parts.get(part);
    if (!data) return fail("missing_part", part, "缺少必需的 OOXML 部件。");
    const tree = parseXml(data, part);
    trees.set(part, tree);
    const result = assertKnownXml(tree, root, part);
    namespaces(result, namespace, part);
    if (
      root.includes(":") &&
      result[`@_xmlns:${root.split(":")[0]}`] !==
        KNOWN_NAMESPACES[`xmlns:${root.split(":")[0]}`]
    )
      fail("unbound_namespace", part, "根元素缺少已登记的命名空间绑定。");
    return result;
  };
  const types = parsed(
    "[Content_Types].xml",
    "Types",
    "http://schemas.openxmlformats.org/package/2006/content-types",
  );
  const packageRelationships = parsed(
      "_rels/.rels",
      "Relationships",
      PACKAGE_REL_NS,
    ),
    workbookRelationships = parsed(
      "xl/_rels/workbook.xml.rels",
      "Relationships",
      PACKAGE_REL_NS,
    ),
    workbook = parsed("xl/workbook.xml", "workbook", MAIN_NS);
  if (workbook["@_xmlns:r"] !== REL_NS)
    fail("unknown_namespace", "xl/workbook.xml", "工作簿关系命名空间无效。");
  for (const view of array<XmlObject>(workbook.bookViews?.workbookView))
    if (
      view["@_visibility"] !== undefined &&
      view["@_visibility"] !== "visible"
    )
      fail(
        "hidden_workbook_window",
        "xl/workbook.xml",
        "隐藏工作簿窗口不在此首版 profile 内。",
      );
  const rootTargets = new Set<string>(),
    rootTypeTargets: Record<string, string> = {
      [`${REL_NS}/officeDocument`]: "xl/workbook.xml",
      "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties":
        "docProps/core.xml",
      [`${REL_NS}/extended-properties`]: "docProps/app.xml",
    };
  const rootIds = new Set<string>();
  for (const rel of array<XmlObject>(packageRelationships.Relationship)) {
    const target = resolvePartTarget("", String(rel["@_Target"] ?? "")),
      type = String(rel["@_Type"] ?? ""),
      rid = String(rel["@_Id"] ?? "");
    if (
      !rid ||
      rootIds.has(rid) ||
      rootTypeTargets[type] !== target ||
      rootTargets.has(target)
    )
      fail(
        "relationship_not_supported",
        "_rels/.rels",
        "根关系包含未知类型或重复目标。",
      );
    rootIds.add(rid);
    rootTargets.add(target);
  }
  if (!rootTargets.has("xl/workbook.xml"))
    fail("missing_relationship", "_rels/.rels", "缺少工作簿根关系。");
  const rels = new Map<string, { target: string; type: string }>(),
    targetSet = new Set<string>();
  for (const rel of array<XmlObject>(workbookRelationships.Relationship)) {
    const rid = String(rel["@_Id"] ?? ""),
      target = resolvePartTarget(
        "xl/workbook.xml",
        String(rel["@_Target"] ?? ""),
      ),
      type = String(rel["@_Type"] ?? "");
    const valid =
      (type === `${REL_NS}/worksheet` &&
        /^xl\/worksheets\/[A-Za-z0-9_-]+\.xml$/.test(target)) ||
      (type === `${REL_NS}/styles` && target === "xl/styles.xml") ||
      (type === `${REL_NS}/sharedStrings` &&
        target === "xl/sharedStrings.xml") ||
      (type === `${REL_NS}/theme` && target === "xl/theme/theme1.xml");
    if (!rid || rels.has(rid) || targetSet.has(target) || !valid)
      fail(
        "relationship_not_supported",
        "xl/_rels/workbook.xml.rels",
        "未知、重复或未支持的工作簿关系。",
      );
    rels.set(rid, { target, type });
    targetSet.add(target);
  }
  if (!targetSet.has("xl/styles.xml"))
    fail(
      "missing_relationship",
      "xl/_rels/workbook.xml.rels",
      "首版要求显式样式部件。",
    );
  if (parts.has("docProps/core.xml")) {
    if (!rootTargets.has("docProps/core.xml"))
      fail("orphan_part", "docProps/core.xml", "发现未引用部件。");
    parsed("docProps/core.xml", "cp:coreProperties", null);
  }
  if (parts.has("docProps/app.xml")) {
    if (!rootTargets.has("docProps/app.xml"))
      fail("orphan_part", "docProps/app.xml", "发现未引用部件。");
    const app = parsed(
      "docProps/app.xml",
      "Properties",
      "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties",
    );
    if (
      Number(text(app.DocSecurity)) !== 0 ||
      !["", "false", "0"].includes(text(app.SharedDoc))
    )
      fail(
        "protected_or_shared",
        "docProps/app.xml",
        "受保护或共享工作簿不能按此 profile 覆盖。",
      );
  }
  let hasDefaultTheme = false;
  if (parts.has("xl/theme/theme1.xml")) {
    if (!targetSet.has("xl/theme/theme1.xml"))
      fail("orphan_part", "xl/theme/theme1.xml", "主题未被工作簿引用。");
    const theme = parseXml(
      parts.get("xl/theme/theme1.xml")!,
      "xl/theme/theme1.xml",
    );
    trees.set("xl/theme/theme1.xml", theme);
    if ((await digestValue(normalizeXml(theme))) !== DEFAULT_THEME_DIGEST)
      fail(
        "theme_not_supported",
        "xl/theme/theme1.xml",
        "仅识别经固定版本核对的默认主题，其他主题请保留原件并编辑副本。",
      );
    hasDefaultTheme = true;
  }
  const styles = parsed("xl/styles.xml", "styleSheet", MAIN_NS),
    styleCount = validateStyles(styles, hasDefaultTheme),
    sharedStrings: string[] = [];
  if (parts.has("xl/sharedStrings.xml")) {
    if (!targetSet.has("xl/sharedStrings.xml"))
      fail("orphan_part", "xl/sharedStrings.xml", "字符串表未被引用。");
    const table = parsed("xl/sharedStrings.xml", "sst", MAIN_NS),
      entries = array<XmlObject>(table.si);
    if (entries.length > PROFILE.maxCells)
      fail("string_budget", "xl/sharedStrings.xml", "字符串表超限。");
    for (const [index, item] of entries.entries()) {
      const value = text(item.t);
      assertPlainString(value, `sharedStrings/${index}`);
      sharedStrings.push(value);
    }
    if (
      table["@_uniqueCount"] !== undefined &&
      (Number(table["@_uniqueCount"]) !== entries.length ||
        table["@_count"] === undefined)
    )
      fail(
        "string_count",
        "xl/sharedStrings.xml",
        "字符串表 uniqueCount/count 无效。",
      );
  }
  const sourceSheets = array<XmlObject>(workbook.sheets?.sheet),
    names = new Set<string>(),
    sheetIds = new Set<string>(),
    consumed = new Set<string>(),
    sheets: SourceSheet[] = [];
  let count = 0;
  if (!sourceSheets.length || sourceSheets.length > PROFILE.maxSheets)
    fail(
      "sheet_budget",
      "xl/workbook.xml",
      "此 profile 接受 1 至 8 张工作表。",
    );
  for (const entry of sourceSheets) {
    const name = String(entry["@_name"] ?? ""),
      rid = String(entry["@_r:id"] ?? ""),
      relation = rels.get(rid),
      sheetId = String(entry["@_sheetId"] ?? ""),
      state = String(entry["@_state"] ?? "visible");
    if (
      !name ||
      name.length > 31 ||
      /[\\/?*\[\]:]/.test(name) ||
      names.has(name.toLocaleLowerCase()) ||
      !relation ||
      relation.type !== `${REL_NS}/worksheet` ||
      consumed.has(rid) ||
      sheetIds.has(sheetId) ||
      !/^[1-9]\d*$/.test(sheetId) ||
      !["visible", "hidden"].includes(state)
    )
      fail(
        "sheet_not_supported",
        name || "sheets",
        "工作表身份、名称、隐藏状态或关系不被支持。",
      );
    names.add(name.toLocaleLowerCase());
    consumed.add(rid);
    sheetIds.add(sheetId);
    const part = relation.target,
      worksheet = parsed(part, "worksheet", MAIN_NS),
      cells = new Map<string, SourceCell>(),
      merged = array<XmlObject>(worksheet.mergeCells?.mergeCell).map((item) =>
        rangeBounds(String(item["@_ref"] ?? "")),
      );
    if (worksheet.dimension)
      rangeBounds(String(object(worksheet.dimension)["@_ref"] ?? ""));
    if (
      worksheet.mergeCells &&
      Number(object(worksheet.mergeCells)["@_count"]) !== merged.length
    )
      fail("merge_count", part, "合并区域计数无效。");
    if (merged.length > 1000) fail("merge_budget", part, "合并区域过多。");
    for (let a = 0; a < merged.length; a++)
      for (let b = a + 1; b < merged.length; b++) {
        const x = merged[a]!,
          y = merged[b]!;
        if (x.r1 <= y.r2 && y.r1 <= x.r2 && x.c1 <= y.c2 && y.c1 <= x.c2)
          fail("overlapping_merge", part, "合并区域交叠。");
      }
    for (const col of array<XmlObject>(worksheet.cols?.col)) {
      integer(col["@_min"], 1, PROFILE.maxColumns, `${part}/cols`);
      integer(
        col["@_max"],
        Number(col["@_min"]),
        PROFILE.maxColumns,
        `${part}/cols`,
      );
      if (
        Number(col["@_style"] ?? 0) ||
        Number(col["@_outlineLevel"] ?? 0) ||
        bool(col["@_collapsed"])
      )
        fail(
          "column_feature_not_supported",
          part,
          "列默认样式、折叠和分组不在此 profile 内。",
        );
    }
    const format = object(worksheet.sheetFormatPr);
    if (
      bool(format["@_zeroHeight"]) ||
      Number(format["@_outlineLevelRow"] ?? 0) ||
      Number(format["@_outlineLevelCol"] ?? 0)
    )
      fail(
        "sheet_format_not_supported",
        part,
        "默认隐藏或分组不在此 profile 内。",
      );
    for (const view of array<XmlObject>(worksheet.sheetViews?.sheetView))
      if (
        view.pane &&
        !["frozen", "frozenSplit"].includes(
          String(object(view.pane)["@_state"]),
        )
      )
        fail(
          "split_pane_not_supported",
          part,
          "仅支持固定冻结窗格，不能处理任意拆分窗格。",
        );
    if (worksheet.autoFilter)
      rangeBounds(String(object(worksheet.autoFilter)["@_ref"] ?? ""));
    let lastRow = 0;
    for (const row of array<XmlObject>(worksheet.sheetData?.row)) {
      const rowNumber = integer(row["@_r"], 1, PROFILE.maxRows, `${part}/row`);
      if (rowNumber <= lastRow)
        fail("duplicate_or_unsorted_row", part, "行地址重复或未排序。");
      lastRow = rowNumber;
      if (
        Number(row["@_s"] ?? 0) ||
        Number(row["@_outlineLevel"] ?? 0) ||
        bool(row["@_collapsed"])
      )
        fail(
          "row_feature_not_supported",
          part,
          "行默认样式、折叠和分组不在此 profile 内。",
        );
      let lastColumn = -1;
      for (const cell of array<XmlObject>(row.c)) {
        const address = String(cell["@_r"] ?? ""),
          position = cellPosition(address);
        if (
          position.row !== rowNumber - 1 ||
          position.column <= lastColumn ||
          position.column >= PROFILE.maxColumns ||
          ++count > PROFILE.maxCells
        )
          fail(
            "cell_budget_or_reference",
            `${part}/${address}`,
            "单元格重复、未排序、地址不符或超过预算。",
          );
        lastColumn = position.column;
        const styleIndex = integer(
            cell["@_s"] ?? "0",
            0,
            styleCount - 1,
            `${part}/${address}/style`,
          ),
          value = scalar(cell, sharedStrings, `${name}!${address}`);
        const inMerge = merged.find(
          (range) =>
            position.row >= range.r1 &&
            position.row <= range.r2 &&
            position.column >= range.c1 &&
            position.column <= range.c2,
        );
        if (
          inMerge &&
          (position.row !== inMerge.r1 || position.column !== inMerge.c1) &&
          value.kind !== "blank"
        )
          fail(
            "merged_slave_data",
            `${name}!${address}`,
            "合并区域的从属单元格含隐藏值，不能安全编辑。",
          );
        cells.set(address, { address, styleIndex, value });
      }
    }
    sheets.push({
      name,
      part,
      hidden: state === "hidden",
      cells,
      tree: trees.get(part)!,
    });
  }
  if (sheets.every((sheet) => sheet.hidden))
    fail("no_visible_sheet", "workbook", "至少需要一张可见工作表。");
  for (const [rid, rel] of rels)
    if (rel.type === `${REL_NS}/worksheet` && !consumed.has(rid))
      fail("orphan_relationship", rid, "发现未列入工作簿的工作表关系。");
  const allowedParts = new Set([
    "[Content_Types].xml",
    "_rels/.rels",
    "xl/_rels/workbook.xml.rels",
    "xl/workbook.xml",
    ...rootTargets,
    ...targetSet,
  ]);
  for (const part of parts.keys())
    if (!allowedParts.has(part))
      fail("unknown_part", part, "未知部件不能靠原样复制获得安全写回资格。");
  const expectedTypes: Record<string, string> = {
    "xl/workbook.xml":
      "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
    "xl/styles.xml":
      "application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml",
    "xl/sharedStrings.xml":
      "application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml",
    "xl/theme/theme1.xml":
      "application/vnd.openxmlformats-officedocument.theme+xml",
    "docProps/core.xml":
      "application/vnd.openxmlformats-package.core-properties+xml",
    "docProps/app.xml":
      "application/vnd.openxmlformats-officedocument.extended-properties+xml",
  };
  for (const sheet of sheets)
    expectedTypes[sheet.part] =
      "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";
  const overrides = new Set<string>();
  for (const entry of array<XmlObject>(types.Override)) {
    const name = String(entry["@_PartName"] ?? "").replace(/^\//, "");
    if (
      !parts.has(name) ||
      overrides.has(name) ||
      expectedTypes[name] !== entry["@_ContentType"]
    )
      fail("unknown_content_type", name, "内容类型声明未知、重复或不匹配。");
    overrides.add(name);
  }
  for (const [part] of parts)
    if (
      !part.endsWith(".rels") &&
      part !== "[Content_Types].xml" &&
      !overrides.has(part)
    )
      fail("missing_content_type", part, "缺少显式内容类型。");
  const defaults: Record<string, string> = {
      xml: "application/xml",
      rels: "application/vnd.openxmlformats-package.relationships+xml",
      vml: "application/vnd.openxmlformats-officedocument.vmlDrawing",
    },
    seenDefaults = new Set<string>();
  for (const entry of array<XmlObject>(types.Default)) {
    const extension = String(entry["@_Extension"] ?? "");
    if (
      seenDefaults.has(extension) ||
      defaults[extension] !== entry["@_ContentType"]
    )
      fail("unknown_content_type", extension, "未知或重复的默认内容类型。");
    seenDefaults.add(extension);
  }
  const layout = sheets.map((sheet) => {
    const tree = structuredClone(sheet.tree);
    for (const row of array<XmlObject>(tree.worksheet?.sheetData?.row))
      for (const cell of array<XmlObject>(row.c)) {
        delete cell.v;
        delete cell.is;
        delete cell["@_t"];
      }
    return { name: sheet.name, part: sheet.part, tree: normalizeXml(tree) };
  });
  const inventory: XlsxWriteBackInventory = {
    parts: [...parts.keys()].sort(),
    sheets: sheets.map((sheet) => ({
      name: sheet.name,
      part: sheet.part,
      cells: sheet.cells.size,
      hidden: sheet.hidden,
    })),
    recognizedFeatures: [
      "typed-scalar-cells",
      "simple-cell-styles-immutable",
      "row-column-layout-immutable",
      "merges-immutable",
      "frozen-panes-immutable",
      "ordinary-hidden-sheets-immutable",
      "bare-auto-filter-range-immutable",
      "known-print-metadata-immutable",
      "known-empty-default-style-extensions",
      "source-document-properties-immutable",
    ],
    immutablePartCount:
      parts.size - sheets.length - (parts.has("xl/sharedStrings.xml") ? 1 : 0),
    retainedSharedStrings: parts.has("xl/sharedStrings.xml"),
  };
  assertActive(signal);
  return {
    parts,
    trees,
    sheets,
    sharedStrings,
    date1904: bool(workbook.workbookPr?.["@_date1904"]),
    layout,
    inventory,
  };
}

export function sourceValues(source: StrictXlsxSource): unknown {
  return {
    date1904: source.date1904,
    sheets: source.sheets.map((sheet) => ({
      name: sheet.name,
      cells: [...sheet.cells]
        .map(([address, cell]) => ({
          address,
          style: cell.styleIndex,
          value: cell.value,
        }))
        .sort((a, b) => a.address.localeCompare(b.address)),
    })),
  };
}
export function sharedStringEntries(source: StrictXlsxSource): unknown {
  return normalizeXml(source.trees.get("xl/sharedStrings.xml")?.sst?.si ?? []);
}
export const same = (left: unknown, right: unknown) =>
  canonical(left) === canonical(right);
