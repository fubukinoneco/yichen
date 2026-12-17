import JSZip from "jszip";
import type PptxGenJS from "pptxgenjs";
import { designTextPalette } from "../../../ai/conversation-design-color.js";
import { OFFICE_BUDGETS } from "../../../tools/office/contracts/models.js";
import { inlineText, type CopyChart, type CopyInline, type CopyMedia, type CopyTable } from "./design-export-content.js";
import { copyError } from "./design-export-errors.js";
import { type CopyMaterial, type CopyMaterials, type CopyVideo, copyMaterialDataUrl, copyVideos,
  designCopyVideoMime, fitCopyImage, requireCopyMaterial } from "./design-export-material.js";
import { officeRuns, type OfficeRun } from "./design-export-math.js";
import { diagramPng, officeBlocks, type CopyPage, xmlText } from "./design-export-office.js";
import { addPptxVideoParts, bindPptxSlideVideos, type CopyXmlNode, copyXmlBuilder, copyXmlChild, copyXmlParser }
  from "./design-export-office-video.js";

const width = 960;
const height = 540;
const left = 46;
const top = 38;
const bottom = height - top;
const contentWidth = width - left * 2;
const chartHeight = 238;
const bodySize = 17;
const tableSize = 12;
const face = "Microsoft YaHei";
const ink = "202A29";
const inch = (points: number) => points / 72;
const lineHeight = (size: number) => size * 1.42;

function glyphWidth(character: string): number {
  if (character === "\t") return 1.9;
  if (character === " ") return .38;
  if (/\p{Mark}/u.test(character)) return 0;
  if (/^[A-Za-z0-9]$/u.test(character)) return /[MWmw]/u.test(character) ? .98 : .71;
  return character.codePointAt(0)! > 255 ? 1.1 : .72;
}

// Use the same continuation geometry for text boxes and table cells, retaining
// inline styles as the authored text crosses a line or a slide boundary.
function wrapped(source: readonly CopyInline[], available: number, size: number): OfficeRun[][] {
  const runs = officeRuns(source);
  const columns = available * .91 / size;
  const paragraphs: { value: string; index: number }[][] = [[]];
  for (const [index, run] of runs.entries()) {
    for (const value of xmlText(run.text).replace(/\r\n?/gu, "\n")) {
      if (value === "\n") paragraphs.push([]);
      else paragraphs.at(-1)!.push({ value, index });
    }
  }
  return paragraphs.flatMap(letters => {
    if (!letters.length) return [[{ text: "" }]];
    const result: OfficeRun[][] = [];
    let start = 0;
    while (start < letters.length) {
      let end = start, used = 0, space = -1;
      while (end < letters.length) {
        const { value } = letters[end]!;
        const advance = glyphWidth(value);
        if (used + advance > columns && end > start) break;
        if (value === " " && used > columns * .55) space = end;
        used += advance;
        end++;
      }
      if (end < letters.length && space >= 0) end = space + 1;
      const line: OfficeRun[] = [];
      for (let offset = start; offset < end;) {
        const { index } = letters[offset]!;
        let text = "";
        do { text += letters[offset++]!.value; } while (offset < end && letters[offset]!.index === index);
        line.push({ ...runs[index]!, text });
      }
      result.push(line);
      start = end;
    }
    return result;
  });
}

function textRuns(lines: readonly (readonly OfficeRun[])[], bold = false): PptxGenJS.TextProps[] {
  return (lines.length ? lines : [[{ text: "" }]]).flatMap((line, index) => line.map((run, fragment) => ({
    text: run.text || " ",
    options: {
      ...(bold || run.bold ? { bold: true } : {}), ...(run.italic ? { italic: true } : {}),
      ...(run.tone ? { color: designTextPalette[run.tone].light.slice(1) } : {}),
      ...(run.strike ? { strike: true } : {}),
      ...(run.code ? { fontFace: "Consolas" } : run.formula ? { fontFace: "Cambria Math" } : {}),
      ...(run.script === "sup" ? { superscript: true } : run.script === "sub" ? { subscript: true } : {}),
      ...(fragment === line.length - 1 && index < lines.length - 1 ? { breakLine: true } : {}),
    },
  })));
}

function normalizeParagraphs(nodes: readonly CopyXmlNode[]): boolean {
  let changed = false;
  for (const node of nodes) for (const [tag, value] of Object.entries(node)) {
    if (!Array.isArray(value)) continue;
    let children = value as CopyXmlNode[];
    if (tag === "a:p") {
      const properties = children.filter(child => "a:pPr" in child);
      if (properties.length > 1 || (properties.length === 1 && properties[0] !== children[0])) {
        children = [properties[0]!, ...children.filter(child => !("a:pPr" in child))];
        node[tag] = children;
        changed = true;
      }
    }
    if (normalizeParagraphs(children)) changed = true;
  }
  return changed;
}

function normalizeChartAxes(tree: readonly CopyXmlNode[]): boolean {
  // The same generator appends a 3D series axis reference to bar/line plots.
  // Remove only undeclared references from that producer's 2D charts.
  const plot = copyXmlChild(copyXmlChild(copyXmlChild(tree, "c:chartSpace"), "c:chart"), "c:plotArea");
  if (!plot) return false;
  const axisTags = ["c:catAx", "c:dateAx", "c:valAx", "c:serAx"];
  const axisId = (node: CopyXmlNode) => (node[":@"] as Record<string, string> | undefined)?.["@_val"];
  const declared = new Set(plot.flatMap(axis => axisTags.flatMap(tag =>
    (copyXmlChild([axis], tag) ?? []).filter(item => "c:axId" in item).map(axisId))));
  let changed = false;
  for (const node of plot) for (const tag of ["c:barChart", "c:lineChart"]) {
    const chart = copyXmlChild([node], tag);
    if (!chart) continue;
    const refs = chart.filter(item => "c:axId" in item);
    const dangling = new Set(refs.filter(item => !declared.has(axisId(item))));
    if (!dangling.size) continue;
    if (new Set(refs.filter(item => !dangling.has(item)).map(axisId)).size !== 2) {
      throw copyError("chartAxes");
    }
    node[tag] = chart.filter(item => !dangling.has(item));
    changed = true;
  }
  return changed;
}

async function normalizeDesignParts(bytes: Uint8Array, videos: readonly CopyVideo[],
  videoSlides: ReadonlyMap<number, readonly CopyVideo[]>): Promise<Uint8Array> {
  // PptxGenJS 4.0.1 writes paragraph properties per run. Retain the first
  // (which includes numbering/alignment) in each generated slide paragraph.
  const archive = await JSZip.loadAsync(bytes);
  let changed = false;
  let boundSlides = 0;
  for (const part of archive.file(/^ppt\/(?:slides\/slide|charts\/chart)\d+\.xml$/u)) {
    const tree = copyXmlParser.parse(await part.async("string")) as CopyXmlNode[];
    const slide = /^ppt\/slides\/slide(\d+)\.xml$/u.exec(part.name);
    const repaired = slide ? normalizeParagraphs(tree) : normalizeChartAxes(tree);
    const clips = slide ? videoSlides.get(Number(slide[1])) : undefined;
    if (clips) {
      await bindPptxSlideVideos(archive, Number(slide![1]), tree, clips);
      boundSlides++;
    } else if (!repaired) continue;
    archive.file(part.name, copyXmlBuilder.build(tree));
    changed = true;
  }
  if (boundSlides !== videoSlides.size) throw copyError("mediaPackage");
  if (videos.length) addPptxVideoParts(archive, videos);
  return changed ? archive.generateAsync({ type: "uint8array", compression: "DEFLATE" }) : bytes;
}

export async function writeDesignPptx(title: string, pages: readonly CopyPage[], materials: CopyMaterials): Promise<Uint8Array> {
  const { default: Presentation } = await import("pptxgenjs");
  const pptx = new Presentation();
  pptx.defineLayout({ name: "YICHEN_DESIGN", width: inch(width), height: inch(height) });
  pptx.layout = "YICHEN_DESIGN";
  pptx.author = "Yichen";
  pptx.title = xmlText(title);
  pptx.subject = "Editable design copy";
  let slide!: PptxGenJS.Slide;
  let slideCount = 0;
  const videoSlides = new Map<number, CopyVideo[]>();
  let elements = 0;
  let y = top;
  let imageChars = 0;
  const startSlide = () => {
    if (++slideCount > OFFICE_BUDGETS.maxPages) throw copyError("slideLimit");
    slide = pptx.addSlide();
    slide.background = { color: "FFFFFF" };
    elements = 0;
    y = top;
  };
  const reserve = (h: number) => {
    if (y + h > bottom || elements >= OFFICE_BUDGETS.maxElementsPerPage) startSlide();
  };
  const position = (x: number, at: number, w: number, h: number) => ({ x: inch(x), y: inch(at), w: inch(w), h: inch(h) });
  const putText = (runs: readonly CopyInline[], size: number, bold = false, indent = 0, bullet?: PptxGenJS.TextPropsOptions["bullet"]) => {
    const hanging = bullet ? 22 : 0;
    const lh = lineHeight(size);
    const lines = wrapped(runs, contentWidth - indent - hanging, size);
    for (let offset = 0; offset < lines.length;) {
      reserve(lh);
      const useBullet = offset === 0 && bullet;
      const inset = indent + (useBullet ? 0 : hanging);
      const count = useBullet ? 1 : Math.min(lines.length - offset, Math.max(1, Math.floor((bottom - y) / lh)));
      const h = count * lh;
      slide.addText(textRuns(lines.slice(offset, offset + count), bold), {
        ...position(left + inset, y, contentWidth - inset, h), lang: "zh-CN", fontFace: face, fontSize: size,
        color: ink, lineSpacing: lh, valign: "top", margin: 0, wrap: false, ...(useBullet ? { bullet } : {}),
      });
      elements++;
      offset += count;
      y += h;
    }
    y += 7;
  };
  const putTable = (table: CopyTable) => {
    const columns = table.header.length;
    const w = contentWidth / columns;
    const lh = lineHeight(tableSize);
    const pad = 5;
    const rowHeight = (lines: number) => lines * lh + pad * 2;
    const wrapRow = (cells: readonly (readonly CopyInline[])[]) => cells.map(cell => wrapped(cell, w - pad * 2, tableSize));
    const header = columns <= 12 ? wrapRow(table.header) : [];
    const headerHeight = rowHeight(Math.max(1, ...header.map(cell => cell.length)));
    if (!header.length || headerHeight > (bottom - top) / 3) {
      // Preserve all cells even when the source is too wide to read as one slide table.
      const labels = table.header.map(inlineText);
      putText([{ text: labels.join(" · ") }], tableSize, true);
      for (const row of table.rows) {
        putText(row.flatMap((cell, column) => [{ text: `${column ? "  |  " : ""}${labels[column]}: ` }, ...cell]), tableSize);
      }
      return;
    }
    const nativeRow = (cells: ReturnType<typeof wrapRow>, offset: number, count: number, heading = false): PptxGenJS.TableRow =>
      cells.map((cell, column) => {
        const lines = cell.slice(offset, offset + count);
        if (offset > 0 && column === 0 && !lines.length) lines.push([{ text: "续", italic: true }]);
        return { text: textRuns(lines, heading), options: {
          align: table.align[column] ?? "left", ...(heading ? { fill: { color: "EAF0EE" } } : {}),
        } };
      });
    const headerRow = () => nativeRow(header, 0, Number.MAX_SAFE_INTEGER, true);
    const heights: number[] = [];
    let rows: PptxGenJS.TableRow[] = [];
    let at = y;
    const begin = () => {
      at = y;
      rows = [headerRow()];
      heights.push(headerHeight);
      y += headerHeight;
    };
    const emit = () => {
      slide.addTable(rows, {
        ...position(left, at, contentWidth, y - at), autoPage: false,
        colW: Array.from({ length: columns }, () => inch(w)), rowH: heights.map(inch),
        color: ink, fontFace: face, fontSize: tableSize, margin: inch(pad), valign: "top",
        border: { type: "solid", color: "BDCCC7", pt: .7 },
      });
      elements++;
      heights.length = 0;
    };
    const nextPage = () => { emit(); startSlide(); begin(); };
    const append = (cells: ReturnType<typeof wrapRow>, offset: number, count: number) => {
      rows.push(nativeRow(cells, offset, count));
      const h = rowHeight(count);
      heights.push(h);
      y += h;
    };
    const linesIn = (cells: ReturnType<typeof wrapRow>) => Math.max(1, ...cells.map(cell => cell.length));
    const freshRoom = bottom - top - headerHeight;
    const first = table.rows[0] ? wrapRow(table.rows[0]) : null;
    const firstHeight = first ? rowHeight(linesIn(first)) : 0;
    reserve(headerHeight + (firstHeight <= freshRoom ? firstHeight : rowHeight(1)));
    begin();
    for (const [index, row] of table.rows.entries()) {
      const cells = (index === 0 && first) || wrapRow(row);
      const lines = linesIn(cells);
      const fullHeight = rowHeight(lines);
      if (fullHeight <= freshRoom) {
        if (y + fullHeight > bottom) nextPage();
        append(cells, 0, lines);
        continue;
      }
      // Only a row taller than a fresh slide is split into continuation rows.
      for (let offset = 0; offset < lines;) {
        if (y + rowHeight(1) > bottom) nextPage();
        const count = Math.min(lines - offset, Math.max(1, Math.floor((bottom - y - pad * 2) / lh)));
        append(cells, offset, count);
        offset += count;
      }
    }
    emit();
    y += 10;
  };
  const putChart = (chart: CopyChart) => {
    const { type, rows, xLabel, yLabel, colors } = chart;
    const labels = rows.map(row => xmlText(row.name));
    const values = rows.map(row => row.y);
    const pie = type === "pie";
    const scatter = type === "scatter";
    reserve(chartHeight);
    slide.addChart(pptx.ChartType[type], scatter
      ? [{ name: xmlText(xLabel), values: rows.map(row => row.x) }, { name: xmlText(yLabel), values }]
      : [{ name: xmlText(yLabel), labels, values }], {
      ...position(left, y, contentWidth, chartHeight), chartColors: colors.map(color => color.slice(1)), lang: "zh-CN",
      catAxisTitle: xmlText(xLabel), valAxisTitle: xmlText(yLabel), showCatAxisTitle: !pie, showValAxisTitle: !pie,
      catAxisLabelFontFace: face, valAxisLabelFontFace: face, catAxisLabelFontSize: 11, valAxisLabelFontSize: 11,
      catAxisLabelPos: "low", catAxisLabelFrequency: String(Math.max(1, Math.ceil(rows.length / 12))),
      ...(type === "bar" ? { barDir: "col" } : {}),
      ...(scatter ? { lineSize: 0, lineDataSymbol: "circle" } : {}),
      showLegend: pie, legendPos: "r", legendFontFace: face, showPercent: pie && rows.length < 8,
      showValue: !pie && !scatter && rows.length < 9,
    });
    elements++;
    y += chartHeight + 8;
  };
  const putMedia = (block: CopyMedia, media: CopyMaterial) => {
    const video = media.mime === designCopyVideoMime ? media : undefined;
    const paired = !!block.narrative;
    const right = paired && block.side === "right";
    const pane = paired ? Math.floor(contentWidth * .42) : contentWidth;
    const textWidth = contentWidth - pane - 20;
    const visualX = right ? left + contentWidth - pane : left;
    const textX = right ? left : left + pane + 20;
    const labelSize = 14;
    const label = video ? wrapped([{ text: `视频：${video.name}` }], pane, labelSize) : [];
    const caption = block.caption ? wrapped([{ text: block.caption }], pane, labelSize) : [];
    const narrative = block.narrative ? wrapped(block.narrative, textWidth, bodySize) : [];
    const frameWidth = Math.min(pane, 384);
    const frame = media.mime === designCopyVideoMime ? { width: frameWidth, height: frameWidth * 9 / 16 }
      : fitCopyImage(media, pane, paired ? 224 : 275);
    const labelHeight = label.length ? label.length * lineHeight(labelSize) + 5 : 0;
    const captionHeight = caption.length ? caption.length * lineHeight(labelSize) + 5 : 0;
    const visualHeight = frame.height + labelHeight + captionHeight;
    const required = 1 + Number(label.length > 0) + Number(caption.length > 0) + Number(narrative.length > 0);
    if (elements + required > OFFICE_BUDGETS.maxElementsPerPage) startSlide();
    reserve(Math.max(visualHeight, Math.min(narrative.length, 5) * lineHeight(bodySize)));
    const putBox = (lines: readonly (readonly OfficeRun[])[], size: number, x: number, at: number, w: number, bold = false) => {
      if (!lines.length) return;
      const lh = lineHeight(size);
      slide.addText(textRuns(lines, bold), { ...position(x, at, w, lh * lines.length), lang: "zh-CN", fontFace: face,
        fontSize: size, color: ink, lineSpacing: lh, valign: "top", margin: 0, wrap: false });
      elements++;
    };
    putBox(label, labelSize, visualX, y, pane, true);
    const at = y + labelHeight;
    const mediaX = paired ? visualX + (pane - frame.width) / 2 : visualX;
    const geometry = position(mediaX, at, frame.width, frame.height);
    if (video) {
      // PptxGenJS makes the native player and poster; bind to the one shared part after writing.
      slide.addMedia({ ...geometry, type: "video", extn: "mp4", data: "video/mp4;base64,AA==", objectName: xmlText(video.name) });
      const clips = videoSlides.get(slideCount);
      if (clips) clips.push(video);
      else videoSlides.set(slideCount, [video]);
    } else {
      slide.addImage({ ...geometry, data: copyMaterialDataUrl(media), altText: xmlText(block.caption ?? media.name) });
    }
    elements++;
    putBox(caption, labelSize, visualX, at + frame.height + 5, pane, true);
    const shown = Math.min(narrative.length, Math.floor((bottom - y) / lineHeight(bodySize)));
    putBox(narrative.slice(0, shown), bodySize, textX, y, textWidth);
    y += Math.max(visualHeight, shown * lineHeight(bodySize)) + 8;
    if (shown < narrative.length) {
      const remainder = narrative.slice(shown).flatMap((line, index) => index ? [{ text: "\n" }, ...line] : line);
      putText(remainder, bodySize);
    }
    if (media.source) putText([{ text: `来源：${media.source}` }], 11);
  };

  for (const page of pages) {
    startSlide();
    if (page.title) putText([{ text: page.title }], 29, true);
    const blocks = officeBlocks(page.blocks);
    for (const [index, block] of blocks.entries()) {
      if (block.kind === "table") putTable(block);
      else if (block.kind === "chart") {
        putChart(block.chart);
        // The numeric scatter workbook has two series but does not carry arbitrary point names.
        if (block.chart.type === "scatter") putTable(block.data);
      } else if (block.kind === "diagram") {
        const picture = await diagramPng(block);
        if (picture) {
          imageChars += picture.data.length;
          if (imageChars * .75 > OFFICE_BUDGETS.maxNativeBytes) throw copyError("copyLimit");
          const w = Math.min(contentWidth, chartHeight * picture.width / picture.height);
          const h = w * picture.height / picture.width;
          reserve(h);
          slide.addImage({ ...position(left, y, w, h), data: picture.data, altText: xmlText(block.summary) });
          elements++;
          y += h + 8;
        }
        if (block.data) putTable(block.data);
        else if (!picture) putText([{ text: block.summary }], bodySize);
      } else if (block.kind === "media") putMedia(block, requireCopyMaterial(materials, block.ref));
      else if (block.kind === "rule") {
        reserve(16);
        slide.addShape(pptx.ShapeType.rect, {
          ...position(left, y + 4, contentWidth, 1), fill: { color: "BDCCC7" }, line: { transparency: 100 },
        });
        elements++;
        y += 16;
      } else {
        const next = blocks[index + 1]?.kind;
        if (block.heading && (next === "chart" || next === "diagram" || next === "media")) reserve(chartHeight + 70);
        const item = block.item;
        const indent = Math.min(6, item?.depth ?? 0) * 16;
        const size = block.heading ? (block.heading <= 2 ? 23 : 20) : block.runs.every(run => run.code) ? 14 : bodySize;
        const bullet = item && (!item.ordered || (item.ordinal >= 1 && item.ordinal <= 32767))
          ? item.ordered ? { type: "number" as const, numberType: "arabicPeriod" as const, numberStartAt: item.ordinal, indent: 22 }
            : { indent: 22 } : undefined;
        putText(item && !bullet ? [{ text: item.label }, ...block.runs] : block.runs, size, Boolean(block.heading), indent, bullet);
      }
    }
  }
  const data = await pptx.write({ outputType: "uint8array", compression: true });
  const bytes = data instanceof Uint8Array ? data : new Uint8Array(data as ArrayBuffer);
  return normalizeDesignParts(bytes, copyVideos(materials), videoSlides);
}
