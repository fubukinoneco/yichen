export const PDF_EXPORT_MAX_PAGES = 256;
export const PDF_EXPORT_MAX_BYTES = 33_554_432;

export type DocumentPdfPageInput = Readonly<{
  pngBytes: Uint8Array;
  widthPoints: number;
  heightPoints: number;
}>;

export type DocumentPdfExportOptions = Readonly<{
  signal?: AbortSignal;
}>;

export type DocumentPdfExportResult = Readonly<{
  format: "pdf";
  bytes: Uint8Array;
  mimeType: "application/pdf";
  fileExtension: "pdf";
  pageCount: number;
}>;
