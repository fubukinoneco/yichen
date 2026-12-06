import {
  AlignmentType, BorderStyle, Document, ExternalHyperlink, Footer, Header,
  HeadingLevel, HeightRule, ImageRun, LevelFormat, LineRuleType, Packer,
  PageBreak, PageOrientation, Paragraph, ShadingType, Table, TableCell,
  TableLayoutType, TableRow, TextRun, UnderlineType, VerticalAlign, WidthType,
  type ILevelsOptions, type IParagraphOptions, type IRunOptions, type ParagraphChild,
} from 'docx';
import { paperSizes, type ElementData, type FlowData, type PageSpec } from '../document-core/contracts.js';
import { controlElements, elementText } from '../document-core/objects.js';
import type { NativeExportLoss } from './native-export-plan.js';

export interface DocxExportResult { blob: Blob; warnings: string[]; losses: NativeExportLoss[] }
type Block = Paragraph | Table;
type Style = Partial<ElementData> & { listKey?: string };
type Raster = { data: Uint8Array; type: 'png' | 'jpg' | 'gif' | 'bmp'; width: number; height: number };
const mmToTwip = (mm: number) => Math.round(mm * 1440 / 25.4);
const pxToTwip = (px: number) => Math.round(px * 15);
const bounded = (value: unknown, fallback: number, max = 5000): number =>
  typeof value === 'number' && Number.isFinite(value) && value > 0 ? Math.min(max, value) : fallback;

function color(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const hex = value.trim().replace(/^#/, '');
  if (/^[\da-f]{6}$/i.test(hex)) return hex.toUpperCase();
  if (/^[\da-f]{3}$/i.test(hex)) return hex.split('').map(c => c + c).join('').toUpperCase();
  const rgb = value.match(/^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)(?:\s*,\s*[\d.]+)?\s*\)$/i);
  return rgb ? rgb.slice(1, 4).map(n => Math.max(0, Math.min(255, Number(n))).toString(16).padStart(2, '0')).join('').toUpperCase() : undefined;
}

function runOptions(style: Style): IRunOptions {
  const highlight = color(style.highlight);
  const runColor = color(style.color);
  const headingSizes: Record<string, number> = { first: 26, second: 24, third: 21, fourth: 20, fifth: 18, sixth: 16 };
  return {
    bold: style.bold === undefined ? Boolean(style.level) : style.bold === true,
    italics: style.italic === true, strike: style.strikeout === true,
    ...(style.underline ? { underline: { type: UnderlineType.SINGLE } } : {}),
    ...(runColor ? { color: runColor } : {}), font: typeof style.font === 'string' ? style.font : 'Microsoft YaHei',
    size: Math.round(bounded(style.size, headingSizes[String(style.level)] || 16, 160) * 1.5),
    ...(highlight ? { shading: { fill: highlight, type: ShadingType.CLEAR } } : {}),
    superScript: style.type === 'superscript', subScript: style.type === 'subscript',
  };
}

const headingMap: Record<string, typeof HeadingLevel[keyof typeof HeadingLevel]> = {
  first: HeadingLevel.HEADING_1, second: HeadingLevel.HEADING_2, third: HeadingLevel.HEADING_3,
  fourth: HeadingLevel.HEADING_4, fifth: HeadingLevel.HEADING_5, sixth: HeadingLevel.HEADING_6,
};
const alignMap: Record<string, typeof AlignmentType[keyof typeof AlignmentType]> = {
  left: AlignmentType.LEFT, center: AlignmentType.CENTER, right: AlignmentType.RIGHT,
  justify: AlignmentType.JUSTIFIED, alignment: AlignmentType.DISTRIBUTE,
};

function fallbackText(element: ElementData): string {
  if (element.type === 'latex') return typeof element.hint === 'string' && element.hint ? element.hint : '[Formula]';
  return elementText([element]) || '[Image]';
}

function decodeDataUrl(url: string): { mime: string; bytes: Uint8Array; text?: string } {
  if (url.length > 30_000_000) throw new Error('Image data exceeds the export limit.');
  const match = /^data:(image\/[a-z0-9.+-]+)(;[^,]*)?,([\s\S]*)$/i.exec(url);
  if (!match) throw new Error('Only embedded image data can be exported.');
  const mime = match[1]!.toLowerCase();
  const base64 = /;base64(?:;|$)/i.test(match[2] || '');
  const data = base64 ? atob(match[3]!.replace(/\s/g, '')) : decodeURIComponent(match[3]!);
  const bytes = base64 ? Uint8Array.from(data, c => c.charCodeAt(0)) : new TextEncoder().encode(data);
  return { mime, bytes, ...(mime === 'image/svg+xml' ? { text: new TextDecoder().decode(bytes) } : {}) };
}

function safeSvg(svg: string): string {
  if (typeof DOMParser === 'undefined' || typeof XMLSerializer === 'undefined') throw new Error('SVG rasterization requires a browser.');
  if (svg.length > 2_000_000 || /<!DOCTYPE|<!ENTITY/i.test(svg)) throw new Error('Unsafe SVG declaration.');
  const doc = new DOMParser().parseFromString(svg, 'image/svg+xml');
  if (doc.querySelector('parsererror') || doc.documentElement.localName !== 'svg') throw new Error('Invalid SVG image.');
  const tags = new Set(['svg', 'g', 'path', 'text', 'tspan', 'rect', 'line', 'polyline', 'polygon', 'circle', 'ellipse', 'title', 'desc']);
  const attributes = new Set(['xmlns', 'width', 'height', 'viewBox', 'x', 'y', 'x1', 'y1', 'x2', 'y2',
    'cx', 'cy', 'r', 'rx', 'ry', 'd', 'points', 'fill', 'fill-opacity', 'fill-rule', 'stroke', 'stroke-width',
    'stroke-opacity', 'stroke-linecap', 'stroke-linejoin', 'stroke-dasharray', 'opacity', 'transform',
    'font-family', 'font-size', 'font-weight', 'font-style', 'text-anchor', 'dominant-baseline', 'dx', 'dy',
    'textLength', 'lengthAdjust', 'preserveAspectRatio', 'xml:space']);
  for (const node of [doc.documentElement, ...doc.documentElement.querySelectorAll('*')]) {
    if (node.namespaceURI !== 'http://www.w3.org/2000/svg' || !tags.has(node.localName)) throw new Error('Unsafe SVG element.');
    for (const attribute of node.attributes) {
      if (!attributes.has(attribute.name) || /url\s*\(|javascript:|https?:|file:|data:/i.test(attribute.value) && attribute.name !== 'xmlns') {
        throw new Error('SVG resources or active attributes are not permitted.');
      }
    }
  }
  return new XMLSerializer().serializeToString(doc.documentElement);
}

async function rasterize(url: string, width: number, height: number): Promise<Uint8Array> {
  if (typeof document === 'undefined' || typeof Image === 'undefined') throw new Error('Image rasterization requires a browser.');
  const image = new Image();
  await new Promise<void>((resolve, reject) => {
    const timeout = setTimeout(() => { image.src = ''; reject(new Error('Image rasterization timed out.')); }, 10_000);
    image.onload = () => { clearTimeout(timeout); resolve(); };
    image.onerror = () => { clearTimeout(timeout); reject(new Error('Embedded image could not be decoded.')); };
    image.src = url;
  });
  const canvas = document.createElement('canvas');
  const ratio = Math.min(2, 4096 / Math.max(width, height));
  canvas.width = Math.max(1, Math.round(width * ratio));
  canvas.height = Math.max(1, Math.round(height * ratio));
  const context = canvas.getContext('2d');
  if (!context) throw new Error('Canvas is unavailable.');
  context.drawImage(image, 0, 0, canvas.width, canvas.height);
  return decodeDataUrl(canvas.toDataURL('image/png')).bytes;
}

async function imageData(element: ElementData, maxWidth: number): Promise<Raster> {
  const width = bounded(element.width, Math.min(320, maxWidth));
  const height = bounded(element.height, width * 0.6);
  const scale = Math.min(1, maxWidth / width);
  const parsed = decodeDataUrl(element.value);
  const size = { width: Math.max(1, width * scale), height: Math.max(1, height * scale) };
  if (parsed.mime === 'image/svg+xml') {
    const svg = safeSvg(parsed.text || '');
    return { data: await rasterize(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`, width, height), type: 'png', ...size };
  }
  const types: Record<string, Raster['type']> = { 'image/png': 'png', 'image/jpeg': 'jpg', 'image/jpg': 'jpg', 'image/gif': 'gif', 'image/bmp': 'bmp' };
  const rasterType = types[parsed.mime];
  if (rasterType) return { data: parsed.bytes, type: rasterType, ...size };
  if (parsed.mime === 'image/webp') return { data: await rasterize(element.value, width, height), type: 'png', ...size };
  throw new Error(`Unsupported embedded image type: ${parsed.mime}`);
}

class DocxBuilder {
  readonly warnings = new Set<string>();
  readonly losses: NativeExportLoss[] = [];
  readonly numbering: { reference: string; levels: ILevelsOptions[] }[] = [];
  private readonly listReferences = new Map<string, string>();
  private listCounter = 0;

  private paragraphOptions(style: Style): IParagraphOptions {
    const listType = style.listType;
    const heading = headingMap[String(style.level)];
    const alignment = alignMap[String(style.rowFlex)];
    const options: IParagraphOptions = {
      ...(heading ? { heading } : {}), ...(alignment ? { alignment } : {}),
      spacing: { line: Math.round(bounded(style.rowMargin, 1.35, 5) * 240), lineRule: LineRuleType.AUTO, after: 0 },
      keepNext: Boolean(style.level), widowControl: true,
    };
    if (listType !== 'ul' && listType !== 'ol') return options;
    const key = style.listKey || String(style.listId || `${listType}-default`);
    let reference = this.listReferences.get(key);
    if (!reference) {
      reference = `yichen-list-${++this.listCounter}`;
      this.listReferences.set(key, reference);
      const styleName = String(style.listStyle || (listType === 'ol' ? 'decimal' : 'disc'));
      const bullet = styleName === 'circle' ? '\u25cb' : styleName === 'square' ? '\u25a0' : styleName === 'checkbox' ? '\u2610' : '\u2022';
      this.numbering.push({ reference, levels: Array.from({ length: 9 }, (_, level) => ({
        level, format: listType === 'ol' ? LevelFormat.DECIMAL : LevelFormat.BULLET,
        text: listType === 'ol' ? `%${level + 1}.` : bullet, start: 1,
        alignment: AlignmentType.LEFT,
        style: { paragraph: { indent: { left: 360 + level * 360, hanging: 240 } },
          run: { font: listType === 'ol' ? 'Microsoft YaHei' : 'Segoe UI Symbol' } },
      })) });
    }
    return { ...options, numbering: { reference, level: Math.max(0, Math.min(8, Number(style.listLevel) || 0)) } };
  }

  async blocks(elements: ElementData[], maxWidth: number): Promise<Block[]> {
    const blocks: Block[] = [];
    let children: ParagraphChild[] = [];
    let style: Style = {};
    let styleKey = '';
    const flush = (force = false) => {
      if (children.length || force) blocks.push(new Paragraph({ ...this.paragraphOptions(style), children }));
      children = [];
      styleKey = '';
    };
    const setStyle = (next: Style) => {
      const nextKey = JSON.stringify([next.level, next.rowFlex, next.rowMargin, next.listType, next.listStyle, next.listKey, next.listLevel]);
      if (children.length && styleKey !== nextKey) flush();
      style = next;
      styleKey = nextKey;
    };
    const appendText = (text: string, next: Style, hyperlink?: string) => {
      const parts = text.replace(/\u200b/g, '').split('\n');
      for (let i = 0; i < parts.length; i++) {
        // A newline following a title terminates that title. It must not first
        // flush on the incoming plain-text style and add an extra blank line.
        if (parts[i] || !children.length) setStyle(next);
        if (parts[i]) {
          const run = new TextRun({ ...runOptions(next), text: parts[i]! });
          children.push(hyperlink ? new ExternalHyperlink({ link: hyperlink, children: [run] }) : run);
        }
        if (i < parts.length - 1) flush(true);
      }
    };
    const walk = async (items: ElementData[], inherited: Style = {}, hyperlink?: string): Promise<void> => {
      for (const element of items) {
        if (element.hide) continue;
        const next: Style = { ...inherited, ...element };
        const controlled = controlElements(element);
        if (controlled !== undefined) {
          const control = element.control as Partial<ElementData>;
          if (!control.hide) await walk(controlled, {...inherited, ...control, ...element}, hyperlink);
          continue;
        }
        if (element.type === 'list') next.listKey = String(element.listId || `wrapper-${++this.listCounter}`);
        if (element.type === 'table' && Array.isArray(element.trList)) {
          flush(); blocks.push(await this.table(element, maxWidth)); continue;
        }
        if (element.type === 'pageBreak') {
          flush(); blocks.push(new Paragraph({ children: [new PageBreak()] })); continue;
        }
        if (element.type === 'separator') {
          flush(); blocks.push(new Paragraph({ border: { bottom: { color: color(element.color) || '9CA9A2', style: BorderStyle.SINGLE, size: 6 } } })); continue;
        }
        if (element.type === 'image' || element.type === 'latex') {
          const blockImage = element.imgDisplay && element.imgDisplay !== 'inline';
          if (blockImage) flush();
          setStyle(next);
          try {
            const image = await imageData(element, maxWidth);
            children.push(new ImageRun({ data: image.data, type: image.type,
              transformation: { width: image.width, height: image.height },
              altText: { name: String(element.id || 'image'), description: fallbackText(element), title: String(element.hint || '') } }));
            const extension = element.extension as { kind?: string } | undefined;
            if (extension?.kind?.startsWith('yichen.')) this.warnings.add('Semantic diagrams and symbols are exported as PNG images; their editable payload stays in the native snapshot.');
          } catch (error) {
            appendText(fallbackText(element), next);
            this.losses.push({ objectId: element.id || 'unidentified-image', field: 'value', disposition: 'converted', reason: 'image_decode_failed_text_fallback' });
            this.warnings.add(`An image was replaced by its text fallback: ${error instanceof Error ? error.message : String(error)}`);
          }
          if (blockImage) flush();
          continue;
        }
        if (Array.isArray(element.valueList)) {
          let link = hyperlink;
          if (element.type === 'hyperlink') {
            const url = String(element.url || '');
            link = /^(https?:|mailto:)/i.test(url) ? url : undefined;
            if (url.startsWith('yichen-leaf:')) this.warnings.add('Loose-leaf references retain their labels only; export a leaf separately to include its content.');
          }
          await walk(element.valueList as ElementData[], next, link);
          continue;
        }
        if (element.type === 'tab') appendText('\t', next, hyperlink);
        else if (element.type === 'checkbox') appendText((element.checkbox as { value?: boolean } | undefined)?.value ? '\u2611' : '\u2610', next, hyperlink);
        else if (element.type === 'block') {
          appendText(fallbackText(element), next);
          this.warnings.add('An embedded block was replaced by its text fallback.');
        } else appendText(element.value || '', next, hyperlink);
      }
    };
    await walk(elements);
    flush();
    if (!blocks.length || blocks.at(-1) instanceof Table) blocks.push(new Paragraph(''));
    return blocks;
  }

  private async table(element: ElementData, maxWidth: number): Promise<Table> {
    const sourceRows = element.trList as { height?: number; minHeight?: number; pagingRepeat?: boolean; tdList: { value: ElementData[]; colspan?: number; rowspan?: number; backgroundColor?: string; verticalAlign?: string }[] }[];
    if (!sourceRows.length) return new Table({ rows: [new TableRow({ children: [new TableCell({ children: [new Paragraph('')] })] })] });
    const sourceColumns = Array.isArray(element.colgroup) ? element.colgroup as { width: number }[] : [];
    const occupiedUntil: number[] = [];
    let columnCount = Math.max(1, sourceColumns.length);
    const cellColumns = sourceRows.map((row, rowIndex) => {
      let cursor = 0;
      return row.tdList.map(cell => {
        while ((occupiedUntil[cursor] || 0) > rowIndex) cursor++;
        const start = cursor;
        const span = Math.floor(bounded(cell.colspan, 1, 100));
        const rowSpan = Math.floor(bounded(cell.rowspan, 1, sourceRows.length));
        for (let offset = 0; offset < span; offset++) occupiedUntil[cursor + offset] = rowIndex + rowSpan;
        cursor += span;
        columnCount = Math.max(columnCount, cursor);
        return start;
      });
    });
    const widths = Array.from({ length: columnCount }, (_, i) => bounded(sourceColumns[i]?.width, maxWidth / columnCount));
    const sourceWidth = widths.reduce((sum, width) => sum + width, 0);
    const scale = Math.min(1, maxWidth / sourceWidth);
    const columns = widths.map(width => pxToTwip(width * scale));
    const rows: TableRow[] = [];
    for (const [rowIndex, row] of sourceRows.entries()) {
      const cells: TableCell[] = [];
      for (const [cellIndex, cell] of row.tdList.entries()) {
        const span = Math.max(1, Math.min(columnCount, Math.floor(Number(cell.colspan) || 1)));
        const columnIndex = cellColumns[rowIndex]![cellIndex]!;
        const width = columns.slice(columnIndex, columnIndex + span).reduce((sum, n) => sum + n, 0);
        const cellBlocks = await this.blocks(cell.value || [], Math.max(20, width / 15 - 12));
        const cellColor = color(cell.backgroundColor);
        cells.push(new TableCell({ children: cellBlocks, width: { size: width, type: WidthType.DXA },
          ...(span > 1 ? { columnSpan: span } : {}), ...(Number(cell.rowspan) > 1 ? { rowSpan: Math.floor(Number(cell.rowspan)) } : {}),
          ...(cellColor ? { shading: { fill: cellColor, type: ShadingType.CLEAR } } : {}),
          verticalAlign: cell.verticalAlign === 'middle' ? VerticalAlign.CENTER : cell.verticalAlign === 'bottom' ? VerticalAlign.BOTTOM : VerticalAlign.TOP,
          margins: { top: 60, right: 90, bottom: 60, left: 90 } }));
      }
      if (!cells.length) cells.push(new TableCell({ children: [new Paragraph('')] }));
      rows.push(new TableRow({ children: cells, tableHeader: Boolean(row.pagingRepeat),
        ...(row.height || row.minHeight ? { height: { value: pxToTwip(bounded(row.height || row.minHeight, 24)), rule: HeightRule.ATLEAST } } : {}) }));
    }
    const hidden = element.borderType === 'empty';
    const border = { color: color(element.borderColor) || 'B8C5BE', size: 4,
      style: hidden ? BorderStyle.NONE : element.borderType === 'dash' ? BorderStyle.DASHED : BorderStyle.SINGLE };
    const none = { color: 'FFFFFF', size: 0, style: BorderStyle.NONE };
    const inner = element.borderType === 'external' ? none : border;
    const outer = element.borderType === 'internal' ? none : border;
    return new Table({ rows, columnWidths: columns, width: { size: columns.reduce((sum, n) => sum + n, 0), type: WidthType.DXA },
      layout: TableLayoutType.FIXED,
      borders: { top: outer, right: outer, bottom: outer, left: outer, insideHorizontal: inner, insideVertical: inner } });
  }
}

export async function exportDocx(content: FlowData, page: PageSpec, title: string): Promise<DocxExportResult> {
  const builder = new DocxBuilder();
  const [paperWidth, paperHeight] = paperSizes[page.paper];
  const width = page.landscape ? paperHeight : paperWidth;
  const innerWidth = Math.max(20, (width - page.margins[1] - page.margins[3]) * 96 / 25.4);
  const main = await builder.blocks(content.main, innerWidth);
  const header = content.header.length ? new Header({ children: await builder.blocks(content.header, innerWidth) }) : undefined;
  const footer = content.footer.length ? new Footer({ children: await builder.blocks(content.footer, innerWidth) }) : undefined;
  const doc = new Document({ title, creator: 'Yichen Notebook',
    styles: { default: { document: { run: { font: 'Microsoft YaHei', size: 24, language: { value: 'zh-CN', eastAsia: 'zh-CN' } },
      paragraph: { spacing: { line: 324, lineRule: LineRuleType.AUTO, after: 0 } } } } },
    numbering: { config: builder.numbering },
    // docx applies the landscape swap itself; passing already swapped values
    // would produce portrait geometry with a landscape flag.
    sections: [{ properties: { page: { size: { width: mmToTwip(paperWidth), height: mmToTwip(paperHeight),
      orientation: page.landscape ? PageOrientation.LANDSCAPE : PageOrientation.PORTRAIT },
      margin: { top: mmToTwip(page.margins[0]), right: mmToTwip(page.margins[1]), bottom: mmToTwip(page.margins[2]), left: mmToTwip(page.margins[3]) } } },
      ...(header ? { headers: { default: header } } : {}), ...(footer ? { footers: { default: footer } } : {}), children: main }] });
  return { blob: await Packer.toBlob(doc), warnings: [...builder.warnings], losses: builder.losses };
}
