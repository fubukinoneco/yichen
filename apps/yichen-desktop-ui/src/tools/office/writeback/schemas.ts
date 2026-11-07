import { array, fail, object, text, type XmlObject } from "./util.js";

type Rule = Readonly<{
  attributes: readonly string[];
  children: Readonly<Record<string, Rule>>;
  text: boolean;
  multiple: boolean;
}>;
const rule = (
  attributes: readonly string[] = [],
  children: Record<string, Rule> = {},
  allowText = false,
): Rule => ({ attributes, children, text: allowText, multiple: false });
const many = (value: Rule): Rule => ({ ...value, multiple: true });
const leaf = rule([], {}, true);
const val = rule(["val"]);
const color = rule(["rgb", "theme"]);
const simpleText = rule(["xml:space"], {}, true);
const xf = rule(
  [
    "numFmtId",
    "fontId",
    "fillId",
    "borderId",
    "xfId",
    "applyNumberFormat",
    "applyAlignment",
    "applyFont",
    "applyFill",
    "applyBorder",
    "quotePrefix",
    "pivotButton",
  ],
  { alignment: rule(["horizontal", "vertical", "wrapText"]) },
);
const styleRules = rule(
  ["xmlns", "xmlns:mc", "xmlns:x14ac", "xmlns:x16r2", "mc:Ignorable"],
  {
    numFmts: rule(["count"], {
      numFmt: many(rule(["numFmtId", "formatCode"])),
    }),
    fonts: rule(["count", "x14ac:knownFonts"], {
      font: many(
        rule([], {
          color,
          family: val,
          charset: val,
          scheme: val,
          sz: val,
          name: val,
          b: val,
          i: val,
          u: val,
        }),
      ),
    }),
    fills: rule(["count"], {
      fill: many(
        rule([], {
          patternFill: rule(["patternType"], {
            fgColor: color,
            bgColor: color,
          }),
        }),
      ),
    }),
    borders: rule(["count"], {
      border: many(
        rule([], {
          left: rule(),
          right: rule(),
          top: rule(),
          bottom: rule(),
          diagonal: rule(),
        }),
      ),
    }),
    cellStyleXfs: rule(["count"], {
      xf: many(rule(["numFmtId", "fontId", "fillId", "borderId"])),
    }),
    cellXfs: rule(["count"], { xf: many(xf) }),
    cellStyles: rule(["count"], {
      cellStyle: many(rule(["name", "xfId", "builtinId"])),
    }),
    dxfs: rule(["count"]),
    tableStyles: rule(["count", "defaultTableStyle", "defaultPivotStyle"]),
    extLst: rule([], {
      ext: many(
        rule(["uri", "xmlns:x14", "xmlns:x15"], {
          "x14:slicerStyles": rule(["defaultSlicerStyle"]),
          "x15:timelineStyles": rule(["defaultTimelineStyle"]),
        }),
      ),
    }),
  },
);
const cell = rule(["r", "s", "t"], {
  v: leaf,
  is: rule([], { t: simpleText }),
});
const sheetRules = rule(
  ["xmlns", "xmlns:r", "xmlns:mc", "xmlns:x14ac", "mc:Ignorable"],
  {
    dimension: rule(["ref"]),
    sheetViews: rule([], {
      sheetView: many(
        rule(
          [
            "workbookViewId",
            "showGridLines",
            "showRowColHeaders",
            "zoomScale",
            "zoomScaleNormal",
            "rightToLeft",
            "tabSelected",
            "showFormulas",
            "view",
          ],
          {
            pane: rule([
              "xSplit",
              "ySplit",
              "topLeftCell",
              "activePane",
              "state",
            ]),
            selection: many(rule(["pane", "activeCell", "sqref"])),
          },
        ),
      ),
    }),
    sheetFormatPr: rule([
      "defaultRowHeight",
      "customHeight",
      "zeroHeight",
      "baseColWidth",
      "defaultColWidth",
      "outlineLevelRow",
      "outlineLevelCol",
      "x14ac:dyDescent",
    ]),
    cols: rule([], {
      col: many(
        rule([
          "min",
          "max",
          "width",
          "customWidth",
          "hidden",
          "bestFit",
          "style",
          "outlineLevel",
          "collapsed",
        ]),
      ),
    }),
    sheetData: rule([], {
      row: many(
        rule(
          [
            "r",
            "spans",
            "ht",
            "customHeight",
            "hidden",
            "x14ac:dyDescent",
            "s",
            "customFormat",
            "outlineLevel",
            "collapsed",
          ],
          { c: many(cell) },
        ),
      ),
    }),
    mergeCells: rule(["count"], { mergeCell: many(rule(["ref"])) }),
    autoFilter: rule(["ref"]),
    pageMargins: rule(["left", "right", "top", "bottom", "header", "footer"]),
    pageSetup: rule([
      "paperSize",
      "orientation",
      "horizontalDpi",
      "verticalDpi",
      "scale",
      "fitToWidth",
      "fitToHeight",
      "blackAndWhite",
      "draft",
      "cellComments",
      "errors",
      "pageOrder",
      "useFirstPageNumber",
      "firstPageNumber",
      "copies",
      "usePrinterDefaults",
    ]),
    printOptions: rule([
      "headings",
      "gridLines",
      "gridLinesSet",
      "horizontalCentered",
      "verticalCentered",
    ]),
  },
);
const workbookRules = rule(
  ["xmlns", "xmlns:r", "xmlns:mc", "xmlns:x15", "mc:Ignorable"],
  {
    fileVersion: rule(["appName", "lastEdited", "lowestEdited", "rupBuild"]),
    workbookPr: rule(["date1904", "defaultThemeVersion", "filterPrivacy"]),
    bookViews: rule([], {
      workbookView: many(
        rule([
          "activeTab",
          "firstSheet",
          "showHorizontalScroll",
          "showVerticalScroll",
          "showSheetTabs",
          "tabRatio",
          "xWindow",
          "yWindow",
          "windowHeight",
          "windowWidth",
          "visibility",
        ]),
      ),
    }),
    sheets: rule([], {
      sheet: many(rule(["name", "sheetId", "state", "r:id"])),
    }),
    calcPr: rule(["calcId", "calcMode", "fullCalcOnLoad", "forceFullCalc"]),
  },
);
const variant = rule([], { "vt:lpstr": leaf, "vt:i4": leaf });
const appRules = rule(["xmlns", "xmlns:vt"], {
  Application: leaf,
  DocSecurity: leaf,
  ScaleCrop: leaf,
  Company: leaf,
  Manager: leaf,
  LinksUpToDate: leaf,
  SharedDoc: leaf,
  HyperlinksChanged: leaf,
  AppVersion: leaf,
  HeadingPairs: rule([], {
    "vt:vector": rule(["size", "baseType"], { "vt:variant": many(variant) }),
  }),
  TitlesOfParts: rule([], {
    "vt:vector": rule(["size", "baseType"], { "vt:lpstr": many(leaf) }),
  }),
});
const coreRules = rule(
  ["xmlns:cp", "xmlns:dc", "xmlns:dcterms", "xmlns:dcmitype", "xmlns:xsi"],
  {
    "dc:creator": leaf,
    "dc:title": leaf,
    "dc:subject": leaf,
    "dc:description": leaf,
    "cp:keywords": leaf,
    "cp:category": leaf,
    "cp:lastModifiedBy": leaf,
    "dcterms:created": rule(["xsi:type"], {}, true),
    "dcterms:modified": rule(["xsi:type"], {}, true),
    "cp:revision": leaf,
    "dc:language": leaf,
    "cp:contentStatus": leaf,
    "cp:lastPrinted": leaf,
  },
);
const schemas: Record<string, Rule> = {
  workbook: workbookRules,
  worksheet: sheetRules,
  styleSheet: styleRules,
  sst: rule(["xmlns", "count", "uniqueCount"], {
    si: many(rule([], { t: simpleText })),
  }),
  Relationships: rule(["xmlns"], {
    Relationship: many(rule(["Id", "Type", "Target"])),
  }),
  Types: rule(["xmlns"], {
    Default: many(rule(["Extension", "ContentType"])),
    Override: many(rule(["PartName", "ContentType"])),
  }),
  Properties: appRules,
  "cp:coreProperties": coreRules,
};

function inspectNode(value: unknown, schema: Rule, location: string): void {
  if (Array.isArray(value)) {
    if (!schema.multiple)
      fail(
        "duplicate_xml_element",
        location,
        "应为单一元素的位置出现重复元素。",
      );
    for (const [at, child] of value.entries())
      inspectNode(child, { ...schema, multiple: false }, `${location}[${at}]`);
    return;
  }
  if (typeof value !== "object" || value === null) {
    if (!schema.text && String(value ?? "").trim())
      fail("unexpected_xml_text", location, "非文字节点包含未知内容。");
    return;
  }
  for (const [key, child] of Object.entries(value)) {
    if (key.startsWith("@_")) {
      if (!schema.attributes.includes(key.slice(2)))
        fail(
          "unknown_xml_attribute",
          `${location}/${key}`,
          "此属性不在原格式写回允许表内。",
        );
    } else if (key === "#text") {
      if (!schema.text && String(child).trim())
        fail("unexpected_xml_text", location, "结构节点包含未知文字。");
    } else {
      const next = schema.children[key];
      if (!next)
        fail(
          key === "f" ? "formula_not_supported" : "unknown_xml_feature",
          `${location}/${key}`,
          key === "f"
            ? "此首版写回 profile 不接受任何公式文件，请保存原生文档或导出副本。"
            : "检测到未证明的 XML 特征，不能覆盖原文件。",
        );
      inspectNode(child, next, `${location}/${key}`);
    }
  }
}
export function assertKnownXml(
  tree: XmlObject,
  root: string,
  location: string,
): XmlObject {
  const roots = Object.keys(tree).filter((key) => key !== "?xml");
  if (roots.length !== 1 || roots[0] !== root)
    fail("invalid_xml_root", location, "XML 根元素与部件类型不符。");
  const schema = schemas[root];
  if (!schema) fail("unknown_xml_root", location, "未登记的 XML 根元素。");
  if (tree["?xml"]) {
    const header = object(tree["?xml"]);
    inspectNode(
      header,
      rule(["version", "encoding", "standalone"]),
      `${location}/?xml`,
    );
    if (
      header["@_version"] !== "1.0" ||
      (header["@_encoding"] !== undefined &&
        String(header["@_encoding"]).toUpperCase() !== "UTF-8") ||
      (header["@_standalone"] !== undefined &&
        !["yes", "no"].includes(String(header["@_standalone"])))
    )
      fail(
        "xml_encoding_not_supported",
        location,
        "此 profile 仅支持 XML 1.0 / UTF-8。",
      );
  }
  inspectNode(tree[root], schema, `${location}/${root}`);
  return object(tree[root]);
}

export function assertKnownStyleExtensions(
  styles: XmlObject,
  location: string,
): void {
  const expected: Record<
    string,
    {
      tag: string;
      namespace: string;
      prefix: string;
      property: string;
      value: string;
    }
  > = {
    "{EB79DEF2-80B8-43e5-95BD-54CBDDF9020C}": {
      tag: "x14:slicerStyles",
      namespace:
        "http://schemas.microsoft.com/office/spreadsheetml/2009/9/main",
      prefix: "xmlns:x14",
      property: "defaultSlicerStyle",
      value: "SlicerStyleLight1",
    },
    "{9260A510-F301-46a8-8635-F512D64BE5F5}": {
      tag: "x15:timelineStyles",
      namespace:
        "http://schemas.microsoft.com/office/spreadsheetml/2010/11/main",
      prefix: "xmlns:x15",
      property: "defaultTimelineStyle",
      value: "TimeSlicerStyleLight1",
    },
  };
  const seen = new Set<string>();
  for (const extension of array<XmlObject>(styles.extLst?.ext)) {
    const key = String(extension["@_uri"] ?? ""),
      item = expected[key];
    if (
      !item ||
      seen.has(key) ||
      extension[`@_${item.prefix}`] !== item.namespace ||
      Object.keys(extension).some(
        (name) =>
          name.startsWith("@_") &&
          !["@_uri", `@_${item.prefix}`].includes(name),
      ) ||
      Object.keys(extension)
        .filter((name) => !name.startsWith("@_") && name !== "#text")
        .join() !== item.tag ||
      text(object(extension[item.tag])[`@_${item.property}`]) !== item.value
    )
      fail(
        "unknown_style_extension",
        location,
        "仅识别两个不含实际切片器/时间轴对象的默认样式声明；未知扩展拒绝写回。",
      );
    seen.add(key);
  }
}
