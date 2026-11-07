import assert from "node:assert/strict";
import test from "node:test";
import { documentPdfPagesFromImages } from "../src/tools/document-editor/page-image-export.js";
import { defaultPage, paperSizes } from "../src/tools/document-core/contracts.js";
import { PDF_EXPORT_MAX_PAGES } from "../src/tools/document-io/pdf-page-export.js";

// Header-only fixtures test layout metadata, not PNG decoding or PDF generation.
function headerImage(width: number, height: number): string {
  const bytes = new Uint8Array(24);
  bytes.set([137, 80, 78, 71, 13, 10, 26, 10]);
  bytes.set([73, 72, 68, 82], 12);
  const header = new DataView(bytes.buffer);
  header.setUint32(16, width);
  header.setUint32(20, height);
  return `data:image/png;base64,${Buffer.from(bytes).toString("base64")}`;
}

test("PDF page images preserve page order and physical paper dimensions across raster scales", () => {
  for (const paper of ["A4", "A5", "B5", "Letter"] as const) {
    const [width, height] = paperSizes[paper];
    const images = [1, 1.5, 3].flatMap((scale) => [
      headerImage(Math.round(width * 96 / 25.4 * scale), Math.round(height * 96 / 25.4 * scale)),
      headerImage(Math.round(height * 96 / 25.4 * scale), Math.round(width * 96 / 25.4 * scale)),
    ]);
    const pages = documentPdfPagesFromImages(images, { ...defaultPage(), paper });
    for (let index = 0; index < pages.length; index++) {
      assert.equal(pages[index]!.widthPoints, (index % 2 ? height : width) * 72 / 25.4);
      assert.equal(pages[index]!.heightPoints, (index % 2 ? width : height) * 72 / 25.4);
      assert.equal(Buffer.from(pages[index]!.pngBytes).toString("base64"), images[index]!.split(",")[1]);
    }
  }
});

test("PDF page capture rejects empty, excessive, non-PNG and mismatched pages instead of distorting them", () => {
  const page = defaultPage();
  assert.throws(() => documentPdfPagesFromImages([], page), /pdf_page_limit/);
  assert.throws(() => documentPdfPagesFromImages(Array(PDF_EXPORT_MAX_PAGES + 1).fill(headerImage(794, 1123)), page), /pdf_page_limit/);
  for (const invalid of ["https://example.invalid/page.png", "data:image/jpeg;base64,AA==", "data:image/png;base64,%%%", headerImage(0, 10)]) {
    assert.throws(() => documentPdfPagesFromImages([invalid], page), /pdf_page_invalid/);
  }
  assert.throws(() => documentPdfPagesFromImages([headerImage(100, 100)], page), /pdf_page_aspect_mismatch/);
});
