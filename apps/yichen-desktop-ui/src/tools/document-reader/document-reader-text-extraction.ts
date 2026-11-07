export type PdfTextGeometry = Readonly<{
  transform: readonly number[];
  width: number;
  height: number;
}>;
export const MAX_PDF_TEXT_GEOMETRY_RUNS = 4096;

export type DocumentReaderTextExtraction = Readonly<{
  version: 1;
  coordinateSpace: "unicode_code_points";
  rangeConvention: "half_open";
}> & (Readonly<{
  kind: "pdf";
  normalizationVersion: "pdfjs-normalized-whitespace-v1";
  pageIndex: number;
  complete: boolean;
  mappingComplete: boolean;
  runs: readonly Readonly<{ itemIndex: number; start: number; end: number; geometry: PdfTextGeometry | null }>[];
}> | Readonly<{
  kind: "epub";
  normalizationVersion: "sanitized-markup-text-v1";
  spineIndex: number;
  idref: string;
  href: string;
  sectionIndex: number;
}>);

export interface PdfTextItemRange {
  itemIndex: number;
  start: number;
  end: number;
  geometry: PdfTextGeometry | null;
}

export function pdfTextGeometry(item: object): PdfTextGeometry | null {
  const value = item as { transform?: unknown; width?: unknown; height?: unknown };
  if (!Array.isArray(value.transform) || value.transform.length !== 6 ||
    !value.transform.every(n => typeof n === "number" && Number.isFinite(n)) ||
    typeof value.width !== "number" || !Number.isFinite(value.width) || value.width < 0 ||
    typeof value.height !== "number" || !Number.isFinite(value.height) || value.height < 0) return null;
  return { transform: value.transform.slice(), width: value.width, height: value.height };
}

/** Maps retained TextItems, not encoded PDF bytes or individual glyph boxes. */
export function pdfTextExtraction(raw: string, ranges: readonly PdfTextItemRange[], pageIndex: number, complete: boolean): DocumentReaderTextExtraction {
  const offsets = new Uint32Array(raw.length + 1);
  let rawOffset = 0, outputOffset = 0, pendingSpace = false;
  for (const point of raw) {
    if (/\s/u.test(point)) pendingSpace = outputOffset > 0;
    else {
      if (pendingSpace) outputOffset += 1;
      pendingSpace = false;
      offsets[rawOffset] = outputOffset;
      outputOffset += 1;
    }
    for (let i = 1; i <= point.length; i++) offsets[rawOffset + i] = outputOffset;
    rawOffset += point.length;
  }
  return {
    version: 1, coordinateSpace: "unicode_code_points", rangeConvention: "half_open", kind: "pdf",
    normalizationVersion: "pdfjs-normalized-whitespace-v1", pageIndex, complete,
    mappingComplete: ranges.length <= MAX_PDF_TEXT_GEOMETRY_RUNS,
    runs: ranges.slice(0, MAX_PDF_TEXT_GEOMETRY_RUNS).flatMap(range => {
      const start = offsets[range.start]!, end = offsets[range.end]!;
      return end > start ? [{ itemIndex: range.itemIndex, start, end, geometry: range.geometry }] : [];
    }),
  };
}
