import { designTextPalette } from "../../../ai/conversation-design-color.js";
import { defaultPage, paperSizes, type ElementData } from "../../../tools/document-core/contracts.js";
import { OFFICE_BUDGETS } from "../../../tools/office/contracts/models.js";
import { type CopyBlock, type CopyChart, type CopyInline, type CopyMedia, type CopyPicture, type CopyTable, inlineText } from "./design-export-content.js";
import { copyError } from "./design-export-errors.js";
import { type CopyMaterial, type CopyMaterials, copyMaterialDataUrl, copyVideos, designCopyVideoMime, fitCopyImage, requireCopyMaterial }
  from "./design-export-material.js";
import { officeRuns } from "./design-export-math.js";
import { addDocxVideoParts, wordVideoPath } from "./design-export-office-video.js";

export type CopyPage = Readonly<{ title: string; blocks: readonly CopyBlock[] }>;
type ItemNumber = Readonly<{ id: string; depth: number; ordered: boolean; start: number; ordinal: number; label: string }>;
type Line = Readonly<{ kind: "line"; runs: readonly CopyInline[]; heading?: number; item?: ItemNumber }>;
type Chart = Readonly<{ kind: "chart"; data: CopyTable; chart: CopyChart; summary: string }>;
type Diagram = Readonly<{ kind: "diagram"; data: CopyTable | null; picture: () => Promise<CopyPicture | null>; summary: string }>;
export type OfficeBlock = Line | CopyTable | Chart | Diagram | CopyMedia | Readonly<{ kind: "rule" }>;
const paragraph = (text: string, heading?: number): Line => ({ kind: "line", runs: [{ text }], ...(heading === undefined ? {} : { heading }) });

export function officeBlocks(blocks: readonly CopyBlock[]): OfficeBlock[] {
  let number = 0;
  const walk = (values: readonly CopyBlock[], depth: number): OfficeBlock[] => values.flatMap((block): OfficeBlock[] => {
    switch (block.kind) {
      case "text": return [{ kind: "line", runs: block.runs, heading: block.heading }];
      case "rule":
      case "media":
      case "table": return [block];
      case "quote": return walk(block.blocks, depth).map(line => line.kind === "line"
        ? { ...line, runs: [{ text: "│ " }, ...line.runs.map(run => ({ ...run, italic: true }))] } : line);
      case "code": return [...(block.language ? [paragraph(block.language)] : []), { kind: "line", runs: [{ text: block.text, code: true }] }];
      case "list": {
        const id = `list-${++number}`;
        return block.items.flatMap((item, index) => {
          const lines = walk(item, depth + 1);
          const marker = { id, depth, ordered: block.ordered, start: block.start, ordinal: block.start + index,
            label: block.ordered ? `${block.start + index}. ` : "• " };
          const first = lines[0];
          if (!first || first.kind !== "line" || first.item) return [{ ...paragraph(""), item: marker }, ...lines];
          return [{ ...first, item: marker }, ...lines.slice(1)];
        });
      }
      case "expression": return [...(block.title ? [paragraph(block.title, 3)] : []),
        ...block.views.map((view): OfficeBlock => view.chart && view.data
          ? { kind: "chart", chart: view.chart, data: view.data, summary: view.summary }
          : view.picture
            ? { kind: "diagram", data: view.data, picture: view.picture, summary: view.summary }
            : view.data ?? paragraph(view.summary))];
    }
  });
  return walk(blocks, 0);
}

const levels = ["first", "second", "third", "fourth", "fifth", "sixth"] as const;
export const xmlText = (text: string) => text.replace(/[^\x09\x0a\x0d\x20-\ud7ff\ue000-\ufffd\u{10000}-\u{10ffff}]/gu, "\ufffd");

export async function diagramPng(block: Diagram): Promise<CopyPicture | null> {
  const image = await block.picture();
  if (!image) return null;
  const size = image.data.length * .75;
  const isSide = (value: number) => Number.isSafeInteger(value) && value > 0 && value <= 4_096;
  if (size > 8 * 1024 * 1024 || !isSide(image.width) || !isSide(image.height)
      || !/^data:image\/png;base64,[A-Za-z0-9+/]+={0,2}$/u.test(image.data)) return null;
  return image;
}

function wordRuns(runs: readonly CopyInline[], style: Partial<ElementData> = {}): ElementData[] {
  return officeRuns(runs).map(run => ({ ...style, value: xmlText(run.text),
    ...(run.bold ? { bold: true } : {}), ...(run.italic ? { italic: true } : {}),
    ...(run.tone ? { color: designTextPalette[run.tone].light } : {}),
    ...(run.strike ? { strikeout: true } : {}), ...(run.code ? { font: "Consolas", size: 14 } : {}),
    ...(run.formula ? { font: "Cambria Math" } : {}),
    ...(run.script === "sup" ? { type: "superscript" } : run.script === "sub" ? { type: "subscript" } : {}),
  }));
}

function wordTable(table: CopyTable, width: number): ElementData {
  const cols = table.header.length;
  return { type: "table", value: "", colgroup: Array.from({ length: cols }, () => ({ width: width / cols })),
    trList: [table.header, ...table.rows].map((row, index) => ({ pagingRepeat: index === 0,
      tdList: row.map((runs, column) => ({ value: wordRuns(runs, {
        ...(index === 0 ? { bold: true } : {}), ...(table.align[column] ? { rowFlex: table.align[column] } : {}),
      }), ...(index === 0 ? { backgroundColor: "#EAF0EE" } : {}) })),
    })),
  };
}

function wordMedia(block: CopyMedia, asset: CopyMaterial, width: number, id: string): ElementData[] {
  const paired = !!block.narrative;
  const mediaWidth = paired ? Math.round(width * .42) : width;
  const caption = block.caption ? [{ value: `${xmlText(block.caption)}\n`, bold: true }] : [];
  const visual: ElementData[] = asset.mime === designCopyVideoMime
    ? [{ value: `视频：${xmlText(asset.name)}\n`, bold: true }, ...caption,
      { value: `原视频已内置。Word 中不播放；请用压缩工具打开原导出的 DOCX，提取 ${wordVideoPath(asset)} 后播放。\n` }]
    : [{ type: "image", id, value: copyMaterialDataUrl(asset), ...fitCopyImage(asset, mediaWidth - (paired ? 14 : 0), paired ? 255 : 360),
      imgDisplay: "block", hint: xmlText(block.caption ?? asset.name) }, ...caption];
  const text: ElementData[] = block.narrative ? [...wordRuns(block.narrative), { value: "\n" }] : [];
  const source: ElementData[] = asset.source ? [{ value: `来源：${xmlText(asset.source)}\n`, size: 13, color: "495B57" }] : [];
  if (!paired) return [...visual, ...source];
  // A native borderless table keeps the explanation editable in the adjacent
  // column and lets Word flow longer paragraphs across a page boundary.
  const visualCell = { value: visual };
  const textCell = { value: text };
  const right = block.side === "right";
  return [{ type: "table", value: "", borderType: "empty",
    colgroup: (right ? [width - mediaWidth, mediaWidth] : [mediaWidth, width - mediaWidth]).map(col => ({ width: col })),
    trList: [{ tdList: right ? [textCell, visualCell] : [visualCell, textCell] }],
  }, ...source];
}

export async function writeDesignDocx(title: string, pages: readonly CopyPage[], materials: CopyMaterials): Promise<Uint8Array> {
  const { exportDocx } = await import("../../../tools/document-io/native-document-export.js");
  const setup = defaultPage();
  const width = (paperSizes[setup.paper][0] - setup.margins[1] - setup.margins[3]) * 96 / 25.4;
  const main: ElementData[] = [];
  let mediaCounter = 0;
  let imageChars = 0;
  const putImage = (picture: CopyPicture, summary: string) => {
    imageChars += picture.data.length;
    if (imageChars * .75 > OFFICE_BUDGETS.maxNativeBytes) throw copyError("copyLimit");
    const displayWidth = Math.min(width, 330 * picture.width / picture.height);
    main.push({ type: "image", value: picture.data, width: displayWidth, height: displayWidth * picture.height / picture.width,
      imgDisplay: "block", hint: xmlText(summary) });
  };
  for (const [pageIndex, page] of pages.entries()) {
    if (pageIndex) main.push({ type: "pageBreak", value: "" });
    const lines = page.title ? [paragraph(page.title, 1), ...officeBlocks(page.blocks)] : officeBlocks(page.blocks);
    const textLists = new Set<string>();
    for (const block of lines) {
      if (block.kind !== "line" || !block.item) continue;
      const value = inlineText(block.runs);
      // Native numbering restarts when an item is omitted; keep each group in a single representation.
      if ((block.item.ordered && block.item.start !== 1) || !value || value.includes("\n")) textLists.add(block.item.id);
    }
    for (const block of lines) {
      if (block.kind === "table") main.push(wordTable(block, width));
      else if (block.kind === "chart" || block.kind === "diagram") {
        const picture = block.kind === "diagram" ? await diagramPng(block)
          : await (await import("./design-export-word-chart.js")).wordChartPng(block.chart);
        if (picture) putImage(picture, block.summary);
        if (block.data) main.push(wordTable(block.data, width));
        else if (!picture) main.push({ value: xmlText(block.summary) + "\n" });
      } else if (block.kind === "media") {
        main.push(...wordMedia(block, requireCopyMaterial(materials, block.ref), width, `design-media-${++mediaCounter}`));
      } else if (block.kind === "rule") main.push({ type: "separator", value: "" });
      else {
        const nativeList = block.item && !textLists.has(block.item.id);
        const level = block.heading ? levels[block.heading - 1] : undefined;
        const style = { ...(level ? { level } : {}), ...(nativeList ? {
          listId: `${pageIndex}-${block.item!.id}`, listLevel: block.item!.depth, listType: block.item!.ordered ? "ol" : "ul",
        } : {}) };
        if (block.item && !nativeList) main.push({ ...style, value: `${"  ".repeat(block.item.depth)}${block.item.label}` });
        main.push(...wordRuns(block.runs, style), { ...style, value: "\n" });
      }
    }
  }
  const out = await exportDocx({ header: [], main, footer: [] }, setup, xmlText(title));
  if (out.losses.some(loss => loss.objectId.startsWith("design-media-"))) throw copyError("mediaPackage");
  const bytes = new Uint8Array(await out.blob.arrayBuffer());
  const videos = copyVideos(materials);
  return videos.length ? addDocxVideoParts(bytes, videos) : bytes;
}

