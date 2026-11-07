import {
  clone,
  defaultPage,
  emptyFlow,
  uid,
  type ElementData,
  type FlowData,
  type NotebookDocument,
  type LeafDocument,
  type LeafAnchor,
  type LeafReferenceLocation,
  type NativeSnapshot,
  type PageSpec,
  type PageTemplate,
  type SurfaceKind,
} from "./contracts.js";
import { hasLeafReferences } from "./objects.js";
import {
  assertSemanticConstruction,
  compileSemanticConstruction,
} from "./semantic-construction.js";
import { assertPageUnitBoundaries } from "./page-units.js";
import { assertInkObject, type InkObject } from "./ink-object.js";

export const snapshotLimits = Object.freeze({
  bytes: 32 * 1024 * 1024,
  elements: 100000,
  depth: 20,
  leaves: 500,
  references: 10000,
  assets: 1000,
  assetBytes: 16 * 1024 * 1024,
});

export class SnapshotValidationError extends Error {
  readonly code = "INVALID_SNAPSHOT";
  constructor(message: string) {
    super(message);
    this.name = "SnapshotValidationError";
  }
}

export class SnapshotRevisionError extends Error {
  readonly code = "REVISION_MISMATCH";
  constructor(
    readonly expectedRevision: number,
    readonly actualRevision: number,
  ) {
    super(
      `Snapshot revision mismatch: expected ${expectedRevision}, found ${actualRevision}.`,
    );
    this.name = "SnapshotRevisionError";
  }
}

type RecordValue = Record<string, unknown>;
function fail(message: string): never {
  throw new SnapshotValidationError(message);
}
const object = (value: unknown): value is RecordValue =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const own = (value: RecordValue, name: string): boolean =>
  Object.hasOwn(value, name);
const text = (value: unknown, path: string): string =>
  typeof value === "string" ? value : fail(`${path} must be a string.`);
const identifier = (value: unknown, path: string): string => {
  const result = text(value, path);
  if (
    !result ||
    result.trim() !== result ||
    // biome-ignore lint/suspicious/noControlCharactersInRegex: Native identities intentionally reject ASCII controls, spaces and DEL.
    /[\u0000-\u0020\u007f]/.test(result)
  )
    fail(`${path} is not a valid identifier.`);
  return result;
};
const revision = (value: unknown): number => {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0)
    fail("Document revision must be a non-negative safe integer.");
  return value;
};
const date = (value: unknown, path: string): void => {
  if (
    typeof value !== "string" ||
    !/^\d{4}-\d{2}-\d{2}T/.test(value) ||
    !Number.isFinite(Date.parse(value))
  )
    fail(`${path} must be an ISO timestamp.`);
};

function assertJsonTree(
  root: unknown,
  maximumDepth: number = snapshotLimits.depth,
): void {
  const active = new Set<object>();
  const stack: { value: unknown; depth: number; leaving?: boolean }[] = [
    { value: root, depth: 0 },
  ];
  let bytes = 0;
  const account = (serialized: string): void => {
    bytes += new TextEncoder().encode(serialized).byteLength;
    if (bytes > snapshotLimits.bytes)
      fail("Snapshot exceeds the 32 MiB limit.");
  };
  while (stack.length) {
    const { value, depth, leaving } = stack.pop()!;
    if (depth > maximumDepth) fail(`Snapshot nesting exceeds ${maximumDepth}.`);
    if (
      value === null ||
      typeof value === "string" ||
      typeof value === "boolean"
    ) {
      account(JSON.stringify(value));
      continue;
    }
    if (typeof value === "number") {
      if (!Number.isFinite(value))
        fail("Snapshot contains a non-finite number.");
      account(JSON.stringify(value));
      continue;
    }
    if (typeof value !== "object")
      fail("Snapshot contains a value that cannot be preserved in JSON.");
    if (leaving) {
      active.delete(value);
      continue;
    }
    if (active.has(value)) fail("Snapshot contains a cycle.");
    const prototype = Object.getPrototypeOf(value);
    if (
      Array.isArray(value)
        ? prototype !== Array.prototype
        : prototype !== Object.prototype && prototype !== null
    )
      fail("Snapshot contains a non-JSON object.");
    if (Reflect.ownKeys(value).some((key) => typeof key === "symbol"))
      fail("Snapshot contains a symbol property.");
    active.add(value);
    stack.push({ value, depth, leaving: true });
    if (Array.isArray(value)) {
      if (Reflect.ownKeys(value).length !== value.length + 1)
        fail("Array custom properties cannot be preserved in JSON.");
      account("[]");
      bytes += Math.max(0, value.length - 1);
      for (let i = value.length - 1; i >= 0; i--) {
        if (!Object.hasOwn(value, i))
          fail("Sparse arrays cannot be preserved in a snapshot.");
        const descriptor = Object.getOwnPropertyDescriptor(value, i)!;
        if (!Object.hasOwn(descriptor, "value"))
          fail("Snapshot contains an accessor property.");
        stack.push({ value: descriptor.value, depth: depth + 1 });
      }
    } else {
      const keys = Object.keys(value);
      if (Reflect.ownKeys(value).length !== keys.length)
        fail("Non-enumerable properties cannot be preserved in JSON.");
      account("{}");
      bytes += Math.max(0, keys.length - 1);
      for (const key of keys) {
        const descriptor = Object.getOwnPropertyDescriptor(value, key)!;
        if (!Object.hasOwn(descriptor, "value"))
          fail("Snapshot contains an accessor property.");
        account(`${JSON.stringify(key)}:`);
        stack.push({ value: descriptor.value, depth: depth + 1 });
      }
    }
  }
}

function assertSize(value: unknown): void {
  const serialized = JSON.stringify(value);
  if (
    serialized.length > snapshotLimits.bytes ||
    new TextEncoder().encode(serialized).byteLength > snapshotLimits.bytes
  )
    fail("Snapshot exceeds the 32 MiB limit.");
}

function assertPage(value: unknown, path: string): asserts value is PageSpec {
  if (!object(value)) fail(`${path} must be a page specification.`);
  if (
    !["A4", "A5", "B5", "Letter"].includes(value.paper as string) ||
    typeof value.landscape !== "boolean"
  )
    fail(`${path} has an unsupported paper or direction.`);
  if (
    !Array.isArray(value.margins) ||
    value.margins.length !== 4 ||
    value.margins.some(
      (n) => typeof n !== "number" || !Number.isFinite(n) || n < 0,
    )
  )
    fail(`${path}.margins must contain four non-negative millimetre values.`);
  const sizes: Record<PageSpec["paper"], [number, number]> = {
    A4: [210, 297],
    A5: [148, 210],
    B5: [176, 250],
    Letter: [215.9, 279.4],
  };
  let [width, height] = sizes[value.paper as keyof typeof sizes];
  if (value.landscape) [width, height] = [height, width];
  const [top, right, bottom, left] = value.margins as PageSpec["margins"];
  if (left + right >= width || top + bottom >= height)
    fail(`${path}.margins leave no printable page area.`);
}

const svgTags = new Set(
  "svg g defs rect circle ellipse line polyline polygon path text tspan image lineargradient radialgradient stop clippath mask pattern title desc".split(
    " ",
  ),
);
const svgAttributes = new Set(
  "xmlns id viewbox width height x y x1 x2 y1 y2 cx cy r rx ry d points fill stroke stroke-width opacity fill-opacity stroke-opacity stroke-linecap stroke-linejoin stroke-dasharray stroke-dashoffset fill-rule clip-rule transform font-family font-size font-weight font-style text-anchor dominant-baseline letter-spacing dx dy rotate textlength lengthadjust preserveaspectratio gradientunits gradienttransform offset stop-color stop-opacity clip-path clippathunits maskunits maskcontentunits patternunits patterncontentunits patterntransform spreadmethod xml:space href".split(
    " ",
  ),
);

function assertSafeSvg(svg: string): void {
  if (/<!|<\?|\\/.test(svg))
    fail("SVG declarations, instructions and escapes are not allowed.");
  const tokens = svg.match(/<[^<>]*>/g) ?? [];
  let cursor = 0;
  let rootSeen = false;
  const stack: string[] = [];
  for (const token of tokens) {
    const offset = svg.indexOf(token, cursor);
    const between = svg.slice(cursor, offset);
    if (/[<>]/.test(between) || (!stack.length && between.trim()))
      fail("Malformed SVG content.");
    cursor = offset + token.length;
    const match = /^<(\/?)([A-Za-z][A-Za-z0-9-]*)([\s\S]*?)(\/?)>$/.exec(token);
    if (!match) fail("Malformed SVG tag.");
    const [, closing, rawName, rawAttributes, selfClosing] =
      match as unknown as [string, string, string, string, string];
    const name = rawName.toLowerCase();
    if (!svgTags.has(name)) fail(`SVG element ${rawName} is not allowed.`);
    if (closing) {
      if (rawAttributes.trim() || selfClosing || stack.pop() !== name)
        fail("Malformed SVG closing tag.");
      continue;
    }
    if (!stack.length) {
      if (rootSeen || name !== "svg") fail("SVG must have one svg root.");
      rootSeen = true;
    }
    const attributes = /\s+([A-Za-z][A-Za-z0-9:-]*)\s*=\s*(["'])([\s\S]*?)\2/gy;
    const names = new Set<string>();
    let position = 0;
    while (
      position < rawAttributes.length &&
      rawAttributes.slice(position).trim()
    ) {
      attributes.lastIndex = position;
      const attribute = attributes.exec(rawAttributes);
      if (!attribute) fail("Malformed SVG attribute.");
      const attributeName = attribute[1]!.toLowerCase();
      const attributeValue = attribute[3]!;
      if (!svgAttributes.has(attributeName) || names.has(attributeName))
        fail(`SVG attribute ${attribute[1]} is not allowed.`);
      names.add(attributeName);
      if (
        attributeName === "xmlns" &&
        attributeValue !== "http://www.w3.org/2000/svg"
      )
        fail("SVG namespace is not allowed.");
      if (
        attributeName === "xml:space" &&
        !["default", "preserve"].includes(attributeValue)
      )
        fail("SVG text whitespace mode is invalid.");
      if (attributeName === "href") {
        if (
          name !== "image" ||
          !/^data:image\/(?:png|jpeg|webp);base64,[A-Za-z0-9+/]+={0,2}$/i.test(
            attributeValue,
          )
        )
          fail("SVG image references must be embedded raster data.");
      } else if (
        attributeName !== "xmlns" &&
        /(?:https?:|data:|javascript:|vbscript:|file:|&|\\)/i.test(
          attributeValue,
        )
      )
        fail("SVG external references and entities are not allowed.");
      if (
        /url\s*\(/i.test(attributeValue) &&
        !/^url\(#[A-Za-z_][\w.-]*\)$/.test(attributeValue)
      )
        fail("SVG may reference only local paint definitions.");
      position = attributes.lastIndex;
    }
    if (!selfClosing) stack.push(name);
  }
  if (!rootSeen || stack.length || svg.slice(cursor).trim())
    fail("Malformed SVG document.");
}

function assertImageUrl(value: string): void {
  if (
    /^data:image\/(?:png|jpeg|webp);base64,[A-Za-z0-9+/]+={0,2}$/i.test(value)
  )
    return;
  const svg =
    /^data:image\/svg\+xml(?:;charset=utf-8)?(;base64)?,([\s\S]*)$/i.exec(
      value,
    );
  if (!svg)
    fail("Images must use embedded PNG, JPEG, WebP or safe SVG data URLs.");
  let decoded: string;
  try {
    decoded = svg[1]
      ? new TextDecoder("utf-8", { fatal: true }).decode(
          Uint8Array.from(atob(svg[2]!), (c) => c.charCodeAt(0)),
        )
      : decodeURIComponent(svg[2]!);
  } catch {
    fail("Invalid SVG data URL.");
  }
  assertSafeSvg(decoded!);
}

function assertHyperlink(value: unknown): void {
  const url = text(value, "Element URL");
  if (/^yichen-leaf:(?:\/\/)?[^\s/?#]+$/.test(url)) return;
  // biome-ignore lint/suspicious/noControlCharactersInRegex: Reject hidden URL control characters before the URL parser can normalize them.
  if (/[\u0000-\u0020\u007f]/.test(url))
    fail("Hyperlink contains whitespace or control characters.");
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    fail("Invalid hyperlink.");
  }
  if (!["https:", "http:", "mailto:"].includes(parsed!.protocol))
    fail("Hyperlink protocol is not allowed.");
  if (parsed!.username || parsed!.password)
    fail("Hyperlink credentials are not allowed.");
}

function assertPassiveControl(
  value: unknown,
): asserts value is RecordValue & { value: ElementData[] | null } {
  if (!object(value) || value.type !== "text")
    fail("Only passive text controls are supported by this review snapshot.");
  if (
    !own(value, "value") ||
    (value.value !== null && !Array.isArray(value.value))
  )
    fail("Text control value must be an element array or null.");
  for (const key of [
    "placeholder",
    "conceptId",
    "groupId",
    "prefix",
    "postfix",
    "preText",
    "postText",
    "font",
    "highlight",
    "activeBackgroundColor",
    "disabledBackgroundColor",
    "existValueBackgroundColor",
    "noValueBackgroundColor",
  ]) {
    if (own(value, key)) text(value[key], `Text control ${key}`);
  }
  for (const key of [
    "underline",
    "border",
    "deletable",
    "disabled",
    "pasteDisabled",
    "hide",
    "required",
    "bold",
    "italic",
    "strikeout",
  ]) {
    if (own(value, key) && typeof value[key] !== "boolean")
      fail(`Text control ${key} must be a boolean.`);
  }
  for (const key of ["minWidth", "size"]) {
    const number = value[key];
    if (
      own(value, key) &&
      (typeof number !== "number" ||
        !Number.isFinite(number) ||
        (key === "size" ? number <= 0 : number < 0))
    )
      fail(`Text control ${key} must be a valid non-negative dimension.`);
  }
  if (
    own(value, "indentation") &&
    !["rowStart", "valueStart"].includes(value.indentation as string)
  )
    fail("Unsupported text control indentation.");
  if (
    own(value, "rowFlex") &&
    !["left", "center", "right", "alignment", "justify"].includes(
      value.rowFlex as string,
    )
  )
    fail("Unsupported text control row alignment.");
  for (const key of [
    "cascade",
    "validation",
    "compute",
    "code",
    "valueSets",
    "isMultiSelect",
    "multiSelectDelimiter",
    "selectExclusiveOptions",
    "flexDirection",
    "dateFormat",
    "numberExclusiveOptions",
    "min",
    "max",
  ]) {
    if (own(value, key))
      fail(
        `Interactive text control option ${key} is not supported by this review snapshot.`,
      );
  }
}

type TableCell = RecordValue & {
  colspan: number;
  rowspan: number;
  value: unknown[];
};
type TableRow = RecordValue & { tdList: TableCell[] };
const tableLimits = Object.freeze({
  rows: 500,
  columns: 100,
  slots: 10000,
  width: 10000,
  height: 100000,
});

function assertDimension(value: unknown, path: string, maximum: number): void {
  if (
    typeof value !== "number" ||
    !Number.isFinite(value) ||
    value <= 0 ||
    value > maximum
  )
    fail(`${path} must be positive, finite and no greater than ${maximum}.`);
}

function checkedTableRows(table: RecordValue): TableRow[] {
  if (
    !Array.isArray(table.trList) ||
    !table.trList.length ||
    table.trList.length > tableLimits.rows
  )
    fail(`Table must contain between 1 and ${tableLimits.rows} rows.`);
  for (const row of table.trList) {
    if (!object(row) || !Array.isArray(row.tdList))
      fail("Table row must contain a tdList.");
    if (own(row, "id")) identifier(row.id, "Table row id");
    for (const key of ["height", "minHeight"])
      if (own(row, key)) assertDimension(row[key], `Table row ${key}`, 10000);
    for (const cell of row.tdList) {
      if (!object(cell) || !Array.isArray(cell.value))
        fail("Table cell must contain an element value array.");
      if (own(cell, "id")) identifier(cell.id, "Table cell id");
      for (const key of ["colspan", "rowspan"])
        if (!Number.isSafeInteger(cell[key]) || (cell[key] as number) <= 0)
          fail(`Table cell ${key} must be a positive integer.`);
      if (own(cell, "width"))
        assertDimension(cell.width, "Table cell width", tableLimits.width);
      if (own(cell, "height"))
        assertDimension(cell.height, "Table cell height", tableLimits.height);
    }
  }
  const rows = table.trList as TableRow[];
  let columns: number;
  if (own(table, "colgroup")) {
    if (!Array.isArray(table.colgroup))
      fail("Table colgroup must be an array.");
    if (table.colgroup.length > tableLimits.columns)
      fail(`Table exceeds ${tableLimits.columns} columns.`);
    for (const column of table.colgroup) {
      if (!object(column)) fail("Table column must be an object.");
      assertDimension(column.width, "Table column width", tableLimits.width);
    }
    const width = table.colgroup.reduce(
      (sum: number, column: unknown) =>
        sum + (column as { width: number }).width,
      0,
    );
    if (width > tableLimits.width)
      fail(`Table total width exceeds ${tableLimits.width}.`);
    columns = table.colgroup.length;
  } else columns = 0;
  if (!columns)
    columns = rows[0]!.tdList.reduce((sum, cell) => sum + cell.colspan, 0);
  if (
    !Number.isSafeInteger(columns) ||
    columns < 1 ||
    columns > tableLimits.columns ||
    rows.length * columns > tableLimits.slots
  )
    fail(
      `Table grid exceeds ${tableLimits.columns} columns or ${tableLimits.slots} slots.`,
    );
  for (const key of ["width", "height"] as const)
    if (own(table, key))
      assertDimension(table[key], `Table ${key}`, tableLimits[key]);
  for (const key of ["height", "minHeight"]) {
    const total = rows.reduce(
      (sum, row) =>
        sum + (typeof row[key] === "number" ? (row[key] as number) : 0),
      0,
    );
    if (total > tableLimits.height)
      fail(`Table total row ${key} exceeds ${tableLimits.height}.`);
  }
  // Each slot records the first row where it becomes free, matching the engine's span placement.
  const occupiedUntil = Array<number>(columns).fill(0);
  for (let rowIndex = 0; rowIndex < rows.length; rowIndex++) {
    let columnIndex = 0;
    for (const cell of rows[rowIndex]!.tdList) {
      while (columnIndex < columns && occupiedUntil[columnIndex]! > rowIndex)
        columnIndex++;
      const endColumn = columnIndex + cell.colspan;
      const endRow = rowIndex + cell.rowspan;
      if (endColumn > columns || endRow > rows.length)
        fail("Table cell span extends outside its grid.");
      for (let column = columnIndex; column < endColumn; column++) {
        if (occupiedUntil[column]! > rowIndex)
          fail("Table cell spans overlap.");
        occupiedUntil[column] = endRow;
      }
      columnIndex = endColumn;
    }
    if (occupiedUntil.some((until) => until <= rowIndex))
      fail("Table row leaves an uncovered grid slot.");
  }
  return rows;
}

function visitElements(
  flow: FlowData,
  visit: (element: ElementData) => void,
): void {
  const visitList = (elements: ElementData[]) => {
    for (const element of elements) {
      visit(element);
      if (Array.isArray(element.valueList))
        visitList(element.valueList as ElementData[]);
      if (object(element.control) && Array.isArray(element.control.value))
        visitList(element.control.value as ElementData[]);
      if (Array.isArray(element.trList))
        for (const row of element.trList as RecordValue[]) {
          if (Array.isArray(row.tdList))
            for (const cell of row.tdList as RecordValue[])
              if (Array.isArray(cell.value))
                visitList(cell.value as ElementData[]);
        }
      if (
        object(element.extension) &&
        element.extension.kind === "yichen.semantic" &&
        element.extension.version === 1 &&
        Array.isArray(element.extension.children)
      )
        visitList(element.extension.children as ElementData[]);
    }
  };
  visitList(flow.header);
  visitList(flow.main);
  visitList(flow.footer);
}

function assertFlow(
  value: unknown,
  path: string,
  counter: { count: number },
): asserts value is FlowData {
  if (
    !object(value) ||
    !Array.isArray(value.header) ||
    !Array.isArray(value.main) ||
    !Array.isArray(value.footer)
  )
    fail(`${path} must include header, main and footer element arrays.`);
  const assertList = (elements: unknown[], elementPath: string): void => {
    for (const raw of elements) {
      if (++counter.count > snapshotLimits.elements)
        fail(`Snapshot exceeds ${snapshotLimits.elements} elements.`);
      if (!object(raw) || typeof raw.value !== "string")
        fail(`${elementPath} contains an invalid element.`);
      if (own(raw, "id")) identifier(raw.id, `${elementPath}.id`);
      if (own(raw, "groupIds")) {
        if (!Array.isArray(raw.groupIds) || raw.groupIds.length > 1000)
          fail("Element groupIds must be a bounded array.");
        for (const id of raw.groupIds) identifier(id, "Element group id");
        if (new Set(raw.groupIds).size !== raw.groupIds.length)
          fail("Element groupIds must be unique.");
      }
      if (own(raw, "type") && typeof raw.type !== "string")
        fail(`${elementPath}.type must be a string.`);
      if (raw.type === "block")
        fail(
          "Embedded iframe and video blocks are not supported by this review snapshot.",
        );
      if (raw.type === "image") assertImageUrl(raw.value);
      if (own(raw, "url")) assertHyperlink(raw.url);
      if (own(raw, "laTexSVG")) {
        const latex = text(raw.laTexSVG, `${elementPath}.laTexSVG`);
        if (latex.startsWith("data:")) assertImageUrl(latex);
        else assertSafeSvg(latex);
      }
      if (own(raw, "valueList")) {
        if (!Array.isArray(raw.valueList))
          fail(`${elementPath}.valueList must be an element array.`);
        assertList(raw.valueList, `${elementPath}.valueList`);
      }
      if (raw.type === "control" && !own(raw, "control"))
        fail("Control element is missing its control payload.");
      if (own(raw, "control")) {
        assertPassiveControl(raw.control);
        if (raw.control.value !== null)
          assertList(raw.control.value, `${elementPath}.control.value`);
      }
      if (own(raw, "controlId"))
        identifier(raw.controlId, `${elementPath}.controlId`);
      if (
        own(raw, "controlComponent") &&
        (!own(raw, "control") ||
          ![
            "prefix",
            "postfix",
            "preText",
            "postText",
            "placeholder",
            "value",
          ].includes(raw.controlComponent as string))
      )
        fail("Unsupported or unbound text control component.");
      if (raw.type === "table" || own(raw, "trList") || own(raw, "colgroup")) {
        for (const row of checkedTableRows(raw))
          for (const cell of row.tdList)
            assertList(cell.value, `${elementPath}.tableCell`);
      }
      const extension = raw.extension;
      if (
        object(extension) &&
        extension.kind === "yichen.ink" &&
        extension.version === 1
      ) {
        try {
          assertInkObject(extension);
        } catch (error) {
          fail(error instanceof Error ? error.message : "Invalid ink object.");
        }
        if (extension.background) assertImageUrl(extension.background.dataUrl);
      }
      if (
        object(extension) &&
        extension.version === 1 &&
        ["yichen.leaf-reference", "yichen.semantic", "yichen.symbol"].includes(
          extension.kind as string,
        )
      ) {
        if (extension.kind === "yichen.leaf-reference") {
          identifier(extension.leafId, "Leaf reference leafId");
          identifier(extension.anchorId, "Leaf reference anchorId");
          if (own(extension, "referenceId"))
            identifier(extension.referenceId, "Leaf reference location id");
        } else {
          identifier(extension.objectId, "Object extension objectId");
          if (extension.kind === "yichen.semantic") {
            text(extension.title, "Semantic extension title");
            if (
              !["branch", "chain", "compare", "stack"].includes(
                extension.layout as string,
              )
            )
              fail("Semantic extension layout is not supported.");
            if (
              !Array.isArray(extension.labels) ||
              extension.labels.some((label) => typeof label !== "string")
            )
              fail("Semantic extension labels must be a string array.");
            text(extension.output, "Semantic extension output");
            text(extension.fallbackText, "Semantic extension fallbackText");
            if (own(extension, "sourceTemplate"))
              text(
                extension.sourceTemplate,
                "Semantic extension sourceTemplate",
              );
            if (!Array.isArray(extension.children))
              fail("Semantic extension must contain children.");
            assertList(extension.children, `${elementPath}.semanticChildren`);
            if (own(extension, "construction")) {
              const construction = extension.construction;
              if (object(construction) && construction.version === 1) {
                try {
                  assertSemanticConstruction(
                    construction,
                    extension.children as ElementData[],
                  );
                } catch (error) {
                  fail(
                    error instanceof Error
                      ? error.message
                      : "Invalid semantic construction.",
                  );
                }
                for (const node of construction.nodes)
                  if (node.imageUrl) assertImageUrl(node.imageUrl);
                const compiled = compileSemanticConstruction(
                  construction,
                  extension.children as ElementData[],
                );
                if (compiled.diagnostics.length)
                  fail(
                    "Semantic construction has unresolved output references.",
                  );
                if (
                  extension.output !== compiled.output ||
                  extension.fallbackText !== compiled.output
                )
                  fail(
                    "Semantic output and fallback text must match the compiled construction.",
                  );
              }
            }
          } else {
            text(extension.symbol, "Symbol extension symbol");
            text(extension.definition, "Symbol extension definition");
          }
        }
      }
    }
  };
  for (const zone of ["header", "main", "footer"] as const)
    assertList(value[zone] as unknown[], `${path}.${zone}`);
}

function assertLeafAnchor(value: unknown): asserts value is LeafAnchor {
  if (
    !object(value) ||
    !["text", "marker", "object"].includes(value.kind as string)
  )
    fail("Invalid leaf reference anchor.");
  if (own(value, "nodeId"))
    identifier(value.nodeId, "Leaf anchor canvas node id");
  if (value.kind === "text") {
    identifier(value.id, "Leaf text anchor id");
    const quote = text(value.quote, "Leaf text anchor quote");
    if (!quote.trim() || quote.length > 4000)
      fail("Leaf text anchor quote must contain 1 to 4000 characters.");
  } else identifier(value.elementId, "Leaf anchor element id");
}

export function validateDocument(input: unknown): NotebookDocument {
  assertJsonTree(input);
  if (!object(input)) fail("Document must be an object.");
  identifier(input.id, "Document id");
  text(input.title, "Document title");
  revision(input.revision);
  date(input.updatedAt, "Document updatedAt");
  if (own(input, "extensions") && !object(input.extensions))
    fail("Document extensions must be a JSON object keyed by extension id.");
  if (own(input, "assets")) {
    if (
      !Array.isArray(input.assets) ||
      input.assets.length > snapshotLimits.assets
    )
      fail("Document assets exceed the native asset count limit.");
    const ids = new Set<string>();
    let totalBytes = 0;
    for (const asset of input.assets) {
      if (!object(asset)) fail("Asset must be an embedded byte record.");
      const assetId = identifier(asset.id, "Asset id");
      if (ids.has(assetId)) fail("Asset ids must be unique.");
      ids.add(assetId);
      if (
        typeof asset.mediaType !== "string" ||
        !/^[a-z0-9][a-z0-9!#$&^_.+-]*\/[a-z0-9][a-z0-9!#$&^_.+-]*$/i.test(
          asset.mediaType,
        )
      )
        fail("Asset mediaType is invalid.");
      if (
        asset.encoding !== "base64" ||
        typeof asset.data !== "string" ||
        asset.data.length % 4 !== 0 ||
        !/^[A-Za-z0-9+/]*={0,2}$/.test(asset.data)
      )
        fail("Asset must contain canonical base64 bytes.");
      const byteLength =
        (asset.data.length / 4) * 3 -
        (asset.data.endsWith("==") ? 2 : asset.data.endsWith("=") ? 1 : 0);
      if (
        !Number.isSafeInteger(asset.byteLength) ||
        asset.byteLength !== byteLength ||
        byteLength > snapshotLimits.assetBytes
      )
        fail(
          "Asset byte length is invalid or exceeds the native asset budget.",
        );
      // Unused padding bits must be zero so each byte sequence has one encoding.
      try {
        if (asset.data && btoa(atob(asset.data)) !== asset.data)
          fail("Asset base64 padding is not canonical.");
      } catch {
        fail("Asset base64 padding is not canonical.");
      }
      totalBytes += byteLength;
      if (totalBytes > snapshotLimits.assetBytes)
        fail("Document embedded assets exceed the native byte budget.");
      if (
        own(asset, "filename") &&
        (typeof asset.filename !== "string" ||
          !asset.filename ||
          asset.filename.length > 255 ||
          // biome-ignore lint/suspicious/noControlCharactersInRegex: Asset filenames reject path separators and control bytes rather than silently rewriting them.
          /[\\/:\u0000-\u001f\u007f]/.test(asset.filename) ||
          asset.filename === "." ||
          asset.filename === "..")
      )
        fail("Asset filename must be a basename, not a filesystem path.");
      for (const key of ["path", "sourcePath", "originalPath", "url"])
        if (own(asset, key))
          fail("Assets cannot contain source paths or external locators.");
    }
  }
  const counter = { count: 0 };
  const assertUnit = (unit: unknown) => {
    if (
      !object(unit) ||
      unit.version !== 1 ||
      !Array.isArray(unit.pages) ||
      !unit.pages.length ||
      unit.pages.length > 16
    )
      fail("A page unit must contain 1 to 16 physical pages.");
    text(unit.name, "Page unit name");
    if (own(unit, "sourceId")) identifier(unit.sourceId, "Page unit source");
    for (const page of unit.pages) {
      assertFlow(page, "Page unit content", counter);
      if (hasLeafReferences(page))
        fail("Page units cannot copy links without their target documents.");
    }
    try {
      assertPageUnitBoundaries(unit.pages as FlowData[]);
    } catch (error) {
      fail(
        error instanceof Error
          ? error.message
          : "Invalid page unit boundaries.",
      );
    }
  };
  const assertSurface = (surface: RecordValue, path: string): void => {
    assertPage(surface.page, `${path} page`);
    assertFlow(surface.content, `${path} content`, counter);
    if (
      own(surface, "kind") &&
      !["paged", "canvas"].includes(surface.kind as string)
    )
      fail(`Unsupported ${path.toLowerCase()} kind.`);
    if (surface.kind === "canvas") {
      const canvas = surface.canvas;
      if (
        !object(canvas) ||
        canvas.version !== 1 ||
        canvas.templateId !== "official.infinite-canvas" ||
        !Array.isArray(canvas.nodes) ||
        canvas.nodes.length > 1000
      )
        fail("Invalid independent canvas.");
      if (
        own(surface, "pageUnit") ||
        surface.content.header.length ||
        surface.content.footer.length ||
        surface.content.main.some(
          (el) =>
            Object.keys(el).some((key) => key !== "value") || el.value.trim(),
        )
      )
        fail("Canvas and physical pages cannot be mixed.");
      const ids = new Set<string>();
      for (const node of canvas.nodes) {
        if (!object(node)) fail("Invalid canvas node.");
        const id = identifier(node.id, "Canvas node id");
        if (ids.has(id)) fail("Duplicate canvas node identity.");
        ids.add(id);
        for (const key of ["x", "y"])
          if (
            typeof node[key] !== "number" ||
            !Number.isFinite(node[key]) ||
            node[key] < 0 ||
            node[key] > 100000
          )
            fail("Canvas position exceeds the review limit.");
        for (const key of ["width", "height"])
          assertDimension(node[key], `Canvas node ${key}`, 10000);
        assertFlow(
          { header: [], main: [node.content], footer: [] },
          "Canvas node content",
          counter,
        );
      }
    } else {
      if (own(surface, "canvas"))
        fail("Physical documents cannot contain a canvas.");
      if (own(surface, "pageUnit")) assertUnit(surface.pageUnit);
    }
  };
  assertSurface(input, "Document");
  if (
    !Array.isArray(input.leaves) ||
    input.leaves.length > snapshotLimits.leaves
  )
    fail("Document must contain at most 500 leaves.");
  const parents = new Map<string, string>();
  const surfaces = new Map<string, RecordValue>([["main", input]]);
  const referenceIds = new Set<string>();
  for (const leaf of input.leaves) {
    if (!object(leaf)) fail("Leaf must be an object.");
    const id = identifier(leaf.id, "Leaf id");
    if (id === "main" || parents.has(id))
      fail("Leaf ids must be unique and cannot be main.");
    text(leaf.title, "Leaf title");
    parents.set(id, identifier(leaf.parentFlowId, "Leaf parentFlowId"));
    surfaces.set(id, leaf);
    identifier(leaf.anchorElementId, "Leaf anchorElementId");
    if (own(leaf, "anchor")) assertLeafAnchor(leaf.anchor);
    if (own(leaf, "createdAt")) date(leaf.createdAt, "Leaf createdAt");
    if (own(leaf, "updatedAt")) date(leaf.updatedAt, "Leaf updatedAt");
    if (own(leaf, "resolved") && typeof leaf.resolved !== "boolean")
      fail("Leaf resolved must be boolean.");
    assertSurface(leaf, "Leaf");
    if (own(leaf, "references")) {
      if (!Array.isArray(leaf.references))
        fail("Leaf references must be an array.");
      for (const reference of leaf.references) {
        if (!object(reference))
          fail("Leaf reference location must be an object.");
        const referenceId = identifier(
          reference.id,
          "Leaf reference location id",
        );
        if (referenceIds.has(referenceId))
          fail("Leaf reference location ids must be unique.");
        referenceIds.add(referenceId);
        if (referenceIds.size > snapshotLimits.references)
          fail("Document exceeds the leaf reference location limit.");
        identifier(reference.sourceFlowId, "Leaf reference sourceFlowId");
        assertLeafAnchor(reference.anchor);
        if (own(reference, "createdAt"))
          date(reference.createdAt, "Leaf reference createdAt");
      }
    }
  }
  for (const leaf of input.leaves)
    if (own(leaf, "references")) {
      for (const reference of leaf.references as RecordValue[])
        if (!surfaces.has(reference.sourceFlowId as string))
          fail("Leaf reference source flow does not exist.");
    }
  // Only legacy parent links describe ownership. Explicit locations form a graph,
  // including back-links, and never imply recursive content ownership.
  for (const id of parents.keys()) {
    const chain = new Set<string>();
    let current = id;
    while (current !== "main") {
      if (chain.has(current)) fail("Leaf parent links contain a cycle.");
      chain.add(current);
      if (own(surfaces.get(current)!, "references")) break;
      const parent = parents.get(current);
      if (!parent || !surfaces.has(parent))
        fail("Leaf parent flow does not exist.");
      current = parent;
    }
  }
  if (own(input, "templateStamp")) {
    const stamp = input.templateStamp;
    if (!object(stamp)) fail("Invalid template stamp.");
    identifier(stamp.sourceId, "Template sourceId");
    text(stamp.name, "Template name");
    date(stamp.createdAt, "Template createdAt");
  }
  if (own(input, "notes")) {
    if (!Array.isArray(input.notes) || input.notes.length > 1000)
      fail("Document must contain at most 1000 notes.");
    const ids = new Set<string>(),
      anchors = new Set<string>();
    for (const note of input.notes) {
      if (!object(note)) fail("Note must be an object.");
      const id = identifier(note.id, "Note id");
      if (ids.has(id)) fail("Note ids must be unique.");
      ids.add(id);
      if (!["journal", "comment", "annotation"].includes(note.kind as string))
        fail("Unknown note kind.");
      const body = text(note.text, "Note text");
      if (!body.trim() || body.length > 20000)
        fail("Note text must contain 1 to 20000 characters.");
      date(note.createdAt, "Note createdAt");
      date(note.updatedAt, "Note updatedAt");
      const flowId = identifier(note.flowId, "Note flowId");
      if (flowId !== "main" && !parents.has(flowId))
        fail("Note flow does not exist.");
      if (own(note, "resolved") && typeof note.resolved !== "boolean")
        fail("Note resolved must be boolean.");
      if (note.kind === "annotation") {
        if (surfaces.get(flowId)?.kind === "canvas")
          fail("Text-range annotations are not canvas coordinates.");
        if (!object(note.anchor)) fail("Annotation must have a text anchor.");
        const anchor = identifier(note.anchor.id, "Annotation anchor id");
        if (anchors.has(anchor)) fail("Annotation anchor ids must be unique.");
        anchors.add(anchor);
        const quote = text(note.anchor.quote, "Annotation quote");
        if (!quote.trim() || quote.length > 4000)
          fail("Annotation quote must contain 1 to 4000 characters.");
      } else if (own(note, "anchor"))
        fail("Only annotations may carry a text anchor.");
    }
  }
  assertSize(input);
  return clone(input as unknown as NotebookDocument);
}

export function validateTemplate(input: unknown): PageTemplate {
  assertJsonTree(input);
  if (!object(input)) fail("Template must be an object.");
  identifier(input.id, "Template id");
  text(input.name, "Template name");
  date(input.createdAt, "Template createdAt");
  assertPage(input.page, "Template page");
  assertFlow(input.content, "Template content", { count: 0 });
  if (hasLeafReferences(input.content))
    fail(
      "Content templates cannot contain loose-leaf references without their target documents.",
    );
  if (own(input, "unit")) {
    validateDocument({
      id: "template-validation",
      title: "",
      revision: 0,
      updatedAt: input.createdAt,
      page: input.page,
      content: input.content,
      leaves: [],
      pageUnit: input.unit,
    });
  }
  assertSize(input);
  return clone(input as unknown as PageTemplate);
}

export function newDocument(
  title: string,
  content: FlowData = emptyFlow(),
  page: PageSpec = defaultPage(),
): NotebookDocument {
  return validateDocument({
    id: uid("doc"),
    title,
    revision: 0,
    updatedAt: new Date().toISOString(),
    page,
    content,
    leaves: [],
  });
}

export function newLeaf(
  title: string,
  parentFlowId: string,
  anchorElementId: string,
  page: PageSpec,
  options: {
    kind?: SurfaceKind;
    anchor?: LeafAnchor;
    references?: LeafReferenceLocation[];
  } = {},
): LeafDocument {
  identifier(parentFlowId, "Leaf parentFlowId");
  identifier(anchorElementId, "Leaf anchorElementId");
  text(title, "Leaf title");
  assertPage(page, "Leaf page");
  if (options.kind !== undefined && !["paged", "canvas"].includes(options.kind))
    fail("Unsupported leaf kind.");
  if (options.anchor) assertLeafAnchor(options.anchor);
  return {
    id: uid("leaf"),
    title,
    parentFlowId,
    anchorElementId,
    page: clone(page),
    content: emptyFlow(),
    ...(options.kind ? { kind: options.kind } : {}),
    ...(options.anchor ? { anchor: clone(options.anchor) } : {}),
    ...(options.references !== undefined
      ? { references: clone(options.references) }
      : {}),
    ...(options.kind === "canvas"
      ? {
          canvas: {
            version: 1,
            templateId: "official.infinite-canvas",
            nodes: [],
          },
        }
      : {}),
  };
}

export function cloneDocument(
  source: NotebookDocument,
  newTitle: string,
): NotebookDocument {
  const result = validateDocument(source);
  const leafIds = new Map(result.leaves.map((leaf) => [leaf.id, uid("leaf")]));
  const elementIds = new Map<string, string>();
  const referenceIds = new Map(
    result.leaves.flatMap((leaf) =>
      (leaf.references || []).map(
        (reference) => [reference.id, uid("reference")] as const,
      ),
    ),
  );
  const mapId = (id: string): string => {
    let mapped = elementIds.get(id);
    if (!mapped) {
      mapped = uid("element");
      elementIds.set(id, mapped);
    }
    return mapped;
  };
  const remap = (element: ElementData): void => {
    if (element.id) element.id = mapId(element.id);
    for (const key of [
      "tableId",
      "trId",
      "tdId",
      "hyperlinkId",
      "titleId",
      "listId",
      "controlId",
      "dateId",
      "areaId",
      "labelId",
    ]) {
      if (typeof element[key] === "string")
        element[key] = mapId(element[key] as string);
    }
    if (Array.isArray(element.groupIds))
      element.groupIds = element.groupIds.map((id) =>
        typeof id === "string" ? mapId(id) : id,
      );
    if (object(element.control) && typeof element.control.groupId === "string")
      element.control.groupId = mapId(element.control.groupId);
    if (Array.isArray(element.trList))
      for (const row of element.trList as RecordValue[]) {
        if (typeof row.id === "string") row.id = mapId(row.id);
        if (Array.isArray(row.tdList))
          for (const cell of row.tdList as RecordValue[])
            if (typeof cell.id === "string") cell.id = mapId(cell.id);
      }
    if (typeof element.url === "string")
      element.url = element.url.replace(
        /^(yichen-leaf:(?:\/\/)?)([^\s/?#]+)$/,
        (url, prefix: string, id: string) =>
          leafIds.has(id) ? `${prefix}${leafIds.get(id)}` : url,
      );
    const extension = element.extension;
    if (object(extension) && extension.version === 1) {
      if (extension.kind === "yichen.leaf-reference") {
        extension.leafId =
          leafIds.get(extension.leafId as string) ?? extension.leafId;
        extension.anchorId = mapId(extension.anchorId as string);
        if (typeof extension.referenceId === "string") {
          if (!referenceIds.has(extension.referenceId))
            referenceIds.set(extension.referenceId, uid("reference"));
          extension.referenceId = referenceIds.get(extension.referenceId)!;
        }
      } else if (
        extension.kind === "yichen.semantic" ||
        extension.kind === "yichen.symbol"
      )
        extension.objectId = mapId(extension.objectId as string);
      else if (extension.kind === "yichen.ink") {
        const ink = extension as unknown as InkObject;
        ink.objectId = mapId(ink.objectId);
        for (const stroke of ink.strokes) stroke.id = mapId(stroke.id);
        for (const slot of ink.slots) slot.id = mapId(slot.id);
      }
    }
  };
  const remapAnchor = (anchor: LeafAnchor): void => {
    if (anchor.kind === "text") anchor.id = mapId(anchor.id);
    else anchor.elementId = mapId(anchor.elementId);
    if (anchor.nodeId) anchor.nodeId = mapId(anchor.nodeId);
  };
  const remapSurface = (surface: NotebookDocument | LeafDocument): void => {
    visitElements(surface.content, remap);
    if (surface.canvas)
      for (const node of surface.canvas.nodes) {
        node.id = mapId(node.id);
        visitElements({ header: [], main: [node.content], footer: [] }, remap);
      }
  };
  remapSurface(result);
  for (const leaf of result.leaves) {
    leaf.id = leafIds.get(leaf.id)!;
    leaf.parentFlowId =
      leaf.parentFlowId === "main"
        ? "main"
        : (leafIds.get(leaf.parentFlowId) ?? leaf.parentFlowId);
    leaf.anchorElementId = mapId(leaf.anchorElementId);
    if (leaf.anchor) remapAnchor(leaf.anchor);
    for (const reference of leaf.references || []) {
      reference.id = referenceIds.get(reference.id)!;
      reference.sourceFlowId =
        reference.sourceFlowId === "main"
          ? "main"
          : leafIds.get(reference.sourceFlowId)!;
      remapAnchor(reference.anchor);
    }
    remapSurface(leaf);
  }
  for (const note of result.notes || []) {
    note.id = uid("note");
    note.flowId = note.flowId === "main" ? "main" : leafIds.get(note.flowId)!;
    if (note.anchor) note.anchor.id = mapId(note.anchor.id);
  }
  result.id = uid("doc");
  result.title = newTitle;
  result.revision = 0;
  result.updatedAt = new Date().toISOString();
  return validateDocument(result);
}

export function getFullSnapshot(
  document: NotebookDocument,
  expectedRevision: number,
): NativeSnapshot {
  revision(expectedRevision);
  if (document.revision !== expectedRevision)
    throw new SnapshotRevisionError(expectedRevision, document.revision);
  return {
    format: "yichen-notebook",
    version: 1,
    documentVersion: 1,
    document: validateDocument(document),
  };
}

export function encodeNative(document: NotebookDocument): string {
  return encodeNativeSnapshot(getFullSnapshot(document, document.revision));
}

function parseSnapshot(serialized: string): unknown {
  if (
    typeof serialized !== "string" ||
    serialized.length > snapshotLimits.bytes ||
    new TextEncoder().encode(serialized).byteLength > snapshotLimits.bytes
  )
    fail("Snapshot exceeds the 32 MiB limit.");
  try {
    return JSON.parse(serialized);
  } catch {
    fail("Snapshot is not valid JSON.");
  }
}

export function validateNativeSnapshot(input: unknown): NativeSnapshot {
  // The package wrapper adds one level; the document has the same budget as direct edits.
  assertJsonTree(input, snapshotLimits.depth + 1);
  if (
    !object(input) ||
    input.format !== "yichen-notebook" ||
    input.version !== 1 ||
    input.documentVersion !== 1
  )
    fail("Unsupported native notebook format or version.");
  const document = validateDocument(input.document);
  assertSize(input);
  return { ...clone(input), document } as NativeSnapshot;
}

export function encodeNativeSnapshot(snapshot: NativeSnapshot): string {
  return JSON.stringify(validateNativeSnapshot(snapshot));
}

export function decodeNativeSnapshot(serialized: string): NativeSnapshot {
  return validateNativeSnapshot(parseSnapshot(serialized));
}

export function decodeNative(serialized: string): NotebookDocument {
  const snapshot = decodeNativeSnapshot(serialized);
  // A document-only caller cannot retain envelope extensions. Never discard them silently.
  if (
    Object.keys(snapshot).some(
      (key) =>
        !["format", "version", "documentVersion", "document"].includes(key),
    )
  )
    fail(
      "Native envelope contains opaque fields; use decodeNativeSnapshot and encodeNativeSnapshot to preserve them.",
    );
  return snapshot.document;
}

export interface ExperimentalImportReport {
  document: NotebookDocument;
  sourceFormat: "yichen-notebook-review";
  sourceVersion: 2;
  sourceEngine: "canvas-editor@1.0.5";
  warnings: string[];
  original: string;
}

export function inspectExperimentalSnapshot(
  serialized: string,
): ExperimentalImportReport {
  const snapshot = parseSnapshot(serialized);
  assertJsonTree(snapshot, snapshotLimits.depth + 1);
  if (
    !object(snapshot) ||
    snapshot.format !== "yichen-notebook-review" ||
    snapshot.version !== 2 ||
    snapshot.engine !== "canvas-editor@1.0.5"
  )
    fail("Unsupported experimental review snapshot format, version or engine.");
  return {
    document: validateDocument(snapshot.document),
    sourceFormat: snapshot.format,
    sourceVersion: 2,
    sourceEngine: snapshot.engine,
    original: serialized,
    warnings: [
      "Explicit experimental import; source bytes are not changed and the native format has no engine dependency.",
    ],
  };
}

export function importExperimentalSnapshot(
  serialized: string,
): NotebookDocument {
  const report = inspectExperimentalSnapshot(serialized);
  const document = cloneDocument(report.document, report.document.title);
  // Keep the exact source bytes, including unknown envelope fields, in the independent copy.
  const bytes = new TextEncoder().encode(report.original);
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 8192)
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  document.assets = [
    ...(document.assets || []),
    {
      id: uid("import"),
      mediaType: "application/json",
      encoding: "base64",
      data: btoa(binary),
      byteLength: bytes.length,
      filename: "experimental-review.json",
    },
  ];
  return validateDocument(document);
}

export class DocumentHistory {
  private undoStack: NotebookDocument[] = [];
  private redoStack: NotebookDocument[] = [];
  private documentId: string | null = null;
  private groupKey: string | undefined;
  private groupTime = -Infinity;
  constructor(
    private readonly limit = 50,
    private readonly groupWindowMs = 700,
  ) {
    if (
      !Number.isInteger(limit) ||
      limit < 1 ||
      limit > 50 ||
      !Number.isFinite(groupWindowMs) ||
      groupWindowMs < 0
    )
      throw new RangeError("Invalid history limits.");
  }
  get canUndo(): boolean {
    return this.undoStack.length > 0;
  }
  get canRedo(): boolean {
    return this.redoStack.length > 0;
  }
  private bind(document: NotebookDocument): void {
    if (this.documentId !== null && this.documentId !== document.id)
      throw new Error("History belongs to another document.");
    this.documentId = document.id;
  }
  record(before: NotebookDocument, groupKey?: string, time = Date.now()): void {
    const snapshot = validateDocument(before);
    if (!Number.isFinite(time))
      throw new RangeError("History time must be finite.");
    this.bind(snapshot);
    if (
      !(
        groupKey &&
        groupKey === this.groupKey &&
        time >= this.groupTime &&
        time - this.groupTime <= this.groupWindowMs
      )
    ) {
      this.undoStack.push(snapshot);
      if (this.undoStack.length > this.limit) this.undoStack.shift();
    }
    this.redoStack = [];
    this.groupKey = groupKey;
    this.groupTime = time;
  }
  private restore(
    current: NotebookDocument,
    from: NotebookDocument[],
    to: NotebookDocument[],
  ): NotebookDocument | null {
    const snapshot = validateDocument(current);
    this.bind(snapshot);
    const previous = from.pop();
    if (!previous) return null;
    to.push(snapshot);
    if (to.length > this.limit) to.shift();
    previous.revision = current.revision;
    previous.updatedAt = current.updatedAt;
    this.groupKey = undefined;
    this.groupTime = -Infinity;
    return clone(previous);
  }
  undo(current: NotebookDocument): NotebookDocument | null {
    return this.restore(current, this.undoStack, this.redoStack);
  }
  redo(current: NotebookDocument): NotebookDocument | null {
    return this.restore(current, this.redoStack, this.undoStack);
  }
  transact(
    current: NotebookDocument,
    change: (draft: NotebookDocument) => void,
    groupKey?: string,
    time = Date.now(),
  ): NotebookDocument {
    const draft = validateDocument(current);
    if (this.documentId !== null && this.documentId !== current.id)
      throw new Error("History belongs to another document.");
    change(draft);
    const next = validateDocument(draft);
    if (next.id !== current.id || next.revision !== current.revision)
      throw new SnapshotValidationError(
        "An edit transaction cannot change document identity or persistence revision.",
      );
    if (JSON.stringify(next) === JSON.stringify(current)) return clone(current);
    this.record(current, groupKey, time);
    return next;
  }
  clear(): void {
    this.undoStack = [];
    this.redoStack = [];
    this.documentId = null;
    this.groupKey = undefined;
    this.groupTime = -Infinity;
  }
}
