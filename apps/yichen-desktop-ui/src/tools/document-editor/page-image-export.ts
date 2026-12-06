import { paperSizes, type PageSpec } from "../document-core/contracts.js";
import {
  PDF_EXPORT_MAX_BYTES,
  PDF_EXPORT_MAX_PAGES,
  type DocumentPdfPageInput,
} from "../document-io/pdf-page-contract.js";

const PNG_PREFIX = "data:image/png;base64,";
const PNG_SIGNATURE = [137, 80, 78, 71, 13, 10, 26, 10];

export function documentPdfPagesFromImages(
  images: readonly string[],
  page: PageSpec,
): readonly DocumentPdfPageInput[] {
  if (!images.length || images.length > PDF_EXPORT_MAX_PAGES) {
    throw new Error("text_editor.pdf_page_limit");
  }
  let totalBytes = 0;
  return images.map((image) => {
    if (!image.startsWith(PNG_PREFIX)) {
      throw new Error("text_editor.pdf_page_invalid");
    }
    const encoded = image.slice(PNG_PREFIX.length);
    if (encoded.length > Math.ceil((PDF_EXPORT_MAX_BYTES - totalBytes) / 3) * 4) {
      throw new Error("text_editor.pdf_image_limit");
    }
    let binary: string;
    try {
      binary = atob(encoded);
    } catch {
      throw new Error("text_editor.pdf_page_invalid");
    }
    totalBytes += binary.length;
    if (totalBytes > PDF_EXPORT_MAX_BYTES) {
      throw new Error("text_editor.pdf_image_limit");
    }
    const pngBytes = Uint8Array.from(binary, (value) => value.charCodeAt(0));
    if (
      pngBytes.length < 24 ||
      PNG_SIGNATURE.some((value, index) => pngBytes[index] !== value) ||
      String.fromCharCode(...pngBytes.subarray(12, 16)) !== "IHDR"
    ) {
      throw new Error("text_editor.pdf_page_invalid");
    }
    const header = new DataView(pngBytes.buffer);
    const width = header.getUint32(16), height = header.getUint32(20);
    if (!width || !height) throw new Error("text_editor.pdf_page_invalid");
    const millimetres = paperSizes[page.paper];
    const landscape = width > height;
    const widthPoints = millimetres[landscape ? 1 : 0] * 72 / 25.4;
    const heightPoints = millimetres[landscape ? 0 : 1] * 72 / 25.4;
    // Raster rounding may differ by a pixel; zoom and DPR never set paper size.
    if (Math.abs(width * heightPoints - height * widthPoints) > 2 * heightPoints) {
      throw new Error("text_editor.pdf_page_aspect_mismatch");
    }
    return { pngBytes, widthPoints, heightPoints };
  });
}
