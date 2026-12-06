export const XLSX_READER_MAX_SOURCE_BYTES = 33_554_432;
export const XLSX_READER_MAX_EXPANDED_BYTES = 64 * 1024 * 1024;
export const XLSX_READER_MAX_SHEETS = 256;
export const XLSX_READER_MAX_CELLS = 250_000;
export const XLSX_READER_MAX_TEXT_CHARS = 16_000_000;
export const XLSX_READER_MAX_SECTION_CHARS = 64_000;
export const XLSX_READER_MAX_SECTIONS = 2_000;

export type XlsxReaderSection = Readonly<{
  title: string;
  text: string;
}>;

export type XlsxReaderWorkerRequest = Readonly<{
  operation: "parse";
  sourceName: string;
  sourceBytes: ArrayBuffer;
}>;

export type XlsxReaderWorkerResponse =
  | Readonly<{ status: "progress"; completed: number; total: number }>
  | Readonly<{ status: "complete"; sections: ReadonlyArray<XlsxReaderSection> }>
  | Readonly<{ status: "failed"; message: string }>;
