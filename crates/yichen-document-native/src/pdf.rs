use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{DocumentMaterialError, DocumentMaterialErrorKind, DocumentMaterialWorker};

pub const DOCUMENT_PDF_MAX_PAGES: usize = 256;
pub const DOCUMENT_PDF_MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const DOCUMENT_PDF_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const DOCUMENT_PDF_MAX_PAGE_PIXELS: u64 = 16_000_000;
pub const DOCUMENT_PDF_MAX_TOTAL_PIXELS: u64 = 128_000_000;
pub const DOCUMENT_PDF_MAX_PAGE_POINTS: f64 = 14_400.0;
pub const DOCUMENT_PDF_TIMEOUT: Duration = Duration::from_secs(120);

// Base64 for 32 MiB plus the bounded page metadata fits within this envelope.
const MAX_WIRE_BYTES: usize = 48 * 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// One already-rasterized page, including its physical PDF page dimensions.
///
/// No URL, file path, title, document ownership or save destination is accepted.
/// The full PNG is placed on the full page without cropping or OCR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentPdfPageImage {
    pub png_base64: String,
    pub width_points: f64,
    pub height_points: f64,
}

/// A bounded, in-memory PDF copy. Saving it is a separate authorized operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentPdfExport {
    pub pdf_base64: String,
    pub byte_length: u32,
    pub page_count: u32,
}

impl DocumentMaterialWorker {
    pub fn export_pdf_pages(
        &self,
        pages: &[DocumentPdfPageImage],
    ) -> Result<DocumentPdfExport, DocumentMaterialError> {
        self.export_pdf_pages_controlled(pages, || Ok(()))
    }

    /// Convert page PNG bytes in a short-lived worker, without any file access.
    ///
    /// `control` may interrupt the child during stdin delivery and execution.
    /// It does not grant file access or alter Workbench task/control semantics.
    pub fn export_pdf_pages_controlled(
        &self,
        pages: &[DocumentPdfPageImage],
        mut control: impl FnMut() -> Result<(), String>,
    ) -> Result<DocumentPdfExport, DocumentMaterialError> {
        validate_pages(pages)?;
        let response = self
            .exchange_bounded_controlled(
                &json!({
                    "protocol": super::MATERIAL_WORKER_PROTOCOL,
                    "operation": "export_pdf_pages",
                    "pages": pages,
                }),
                DOCUMENT_PDF_TIMEOUT,
                MAX_WIRE_BYTES,
                MAX_WIRE_BYTES,
                &mut control,
            )
            .map_err(map_transport_error)?;
        parse_export(response, pages.len())
    }
}

fn failure(kind: DocumentMaterialErrorKind, code: &str, detail: &str) -> DocumentMaterialError {
    DocumentMaterialError::new(kind, code, detail)
}

fn invalid_page(detail: &str) -> DocumentMaterialError {
    failure(
        DocumentMaterialErrorKind::InvalidRequest,
        "document.pdf.invalid_page",
        detail,
    )
}

fn input_too_large() -> DocumentMaterialError {
    failure(
        DocumentMaterialErrorKind::InvalidRequest,
        "document.pdf.input_too_large",
        "PDF page images exceed the bounded input budget",
    )
}

fn max_base64_length(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

pub(crate) fn validate_pages(pages: &[DocumentPdfPageImage]) -> Result<(), DocumentMaterialError> {
    if pages.is_empty() || pages.len() > DOCUMENT_PDF_MAX_PAGES {
        return Err(failure(
            DocumentMaterialErrorKind::InvalidRequest,
            "document.pdf.invalid_request",
            "PDF export requires between 1 and 256 page images",
        ));
    }
    let mut total_bytes = 0_usize;
    let mut total_pixels = 0_u64;
    for page in pages {
        if ![page.width_points, page.height_points].iter().all(|value| {
            value.is_finite() && *value > 0.0 && *value <= DOCUMENT_PDF_MAX_PAGE_POINTS
        }) {
            return Err(invalid_page("PDF page dimensions are invalid"));
        }
        if page.png_base64.len() > max_base64_length(DOCUMENT_PDF_MAX_INPUT_BYTES) {
            return Err(input_too_large());
        }
        let png = STANDARD
            .decode(&page.png_base64)
            .map_err(|_| invalid_page("PDF page image is not canonical base64"))?;
        total_bytes = total_bytes
            .checked_add(png.len())
            .filter(|value| *value <= DOCUMENT_PDF_MAX_INPUT_BYTES)
            .ok_or_else(input_too_large)?;
        // The worker fully decodes PNGs. This header check bounds that decode
        // before spawning; it is not a claim that arbitrary PNG data is valid.
        if png.len() < 33
            || &png[..8] != PNG_SIGNATURE
            || png[8..12] != 13_u32.to_be_bytes()
            || &png[12..16] != b"IHDR"
        {
            return Err(invalid_page("PDF export only accepts PNG page images"));
        }
        let width = u32::from_be_bytes(png[16..20].try_into().expect("PNG width slice"));
        let height = u32::from_be_bytes(png[20..24].try_into().expect("PNG height slice"));
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > DOCUMENT_PDF_MAX_PAGE_PIXELS {
            return Err(input_too_large());
        }
        total_pixels = total_pixels
            .checked_add(pixels)
            .filter(|value| *value <= DOCUMENT_PDF_MAX_TOTAL_PIXELS)
            .ok_or_else(input_too_large)?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerExport {
    ok: bool,
    pdf_base64: String,
    byte_length: u32,
    page_count: u32,
}

fn parse_export(
    value: Value,
    expected_pages: usize,
) -> Result<DocumentPdfExport, DocumentMaterialError> {
    let invalid = || {
        failure(
            DocumentMaterialErrorKind::InvalidResponse,
            "document.pdf.response_invalid",
            "material worker returned an invalid PDF export receipt",
        )
    };
    let receipt: WorkerExport = serde_json::from_value(value).map_err(|_| invalid())?;
    if !receipt.ok
        || receipt.page_count as usize != expected_pages
        || receipt.byte_length == 0
        || receipt.byte_length as usize > DOCUMENT_PDF_MAX_OUTPUT_BYTES
        || receipt.pdf_base64.len() > max_base64_length(DOCUMENT_PDF_MAX_OUTPUT_BYTES)
    {
        return Err(invalid());
    }
    let bytes = STANDARD
        .decode(&receipt.pdf_base64)
        .map_err(|_| invalid())?;
    if bytes.len() != receipt.byte_length as usize || !bytes.starts_with(b"%PDF-") {
        return Err(invalid());
    }
    Ok(DocumentPdfExport {
        pdf_base64: receipt.pdf_base64,
        byte_length: receipt.byte_length,
        page_count: receipt.page_count,
    })
}

pub(super) fn worker_response_failure(code: &str, detail: &str) -> Option<DocumentMaterialError> {
    let kind = match code {
        "document.pdf.invalid_request"
        | "document.pdf.invalid_page"
        | "document.pdf.input_too_large" => DocumentMaterialErrorKind::InvalidRequest,
        "document.pdf.output_too_large" => DocumentMaterialErrorKind::Unsupported,
        "document.pdf.runtime_unavailable" => DocumentMaterialErrorKind::Unavailable,
        "document.pdf.conversion_failed" => DocumentMaterialErrorKind::WorkerFailed,
        _ => return None,
    };
    Some(failure(kind, code, detail))
}

fn map_transport_error(error: DocumentMaterialError) -> DocumentMaterialError {
    if !error.code().starts_with("resource.stage3.material.") {
        return error;
    }
    let code = match error.kind() {
        DocumentMaterialErrorKind::InvalidRequest => "document.pdf.invalid_request",
        DocumentMaterialErrorKind::Unavailable => "document.pdf.runtime_unavailable",
        DocumentMaterialErrorKind::TimedOut => "document.pdf.timed_out",
        DocumentMaterialErrorKind::InvalidResponse => "document.pdf.response_invalid",
        _ => "document.pdf.conversion_failed",
    };
    failure(error.kind(), code, error.detail())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_page(width: u32, height: u32) -> DocumentPdfPageImage {
        let mut png = PNG_SIGNATURE.to_vec();
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.resize(33, 0);
        DocumentPdfPageImage {
            png_base64: STANDARD.encode(png),
            width_points: 595.0,
            height_points: 842.0,
        }
    }

    #[test]
    fn page_contract_rejects_empty_extra_fields_and_non_png_data() {
        assert_eq!(
            validate_pages(&[]).expect_err("empty").code(),
            "document.pdf.invalid_request"
        );
        let page = header_page(10, 20);
        assert!(validate_pages(&vec![page.clone(); DOCUMENT_PDF_MAX_PAGES + 1]).is_err());
        let mut unknown = serde_json::to_value(&page).expect("page value");
        unknown["input_path"] = json!("C:/arbitrary.png");
        assert!(serde_json::from_value::<DocumentPdfPageImage>(unknown).is_err());
        let mut invalid = page;
        invalid.png_base64 = STANDARD.encode(b"not PNG");
        assert_eq!(
            validate_pages(&[invalid]).expect_err("not PNG").code(),
            "document.pdf.invalid_page"
        );
    }

    #[test]
    fn dimensions_and_pixel_budgets_are_hard_limits() {
        let page = header_page(4000, 4000);
        assert!(validate_pages(&vec![page.clone(); 8]).is_ok());
        assert_eq!(
            validate_pages(&vec![page.clone(); 9])
                .expect_err("total pixels")
                .code(),
            "document.pdf.input_too_large"
        );
        assert!(validate_pages(&[header_page(4001, 4000)]).is_err());
        for width_points in [
            0.0,
            -1.0,
            f64::NAN,
            f64::INFINITY,
            DOCUMENT_PDF_MAX_PAGE_POINTS + 1.0,
        ] {
            let mut invalid = page.clone();
            invalid.width_points = width_points;
            assert_eq!(
                validate_pages(&[invalid]).expect_err("dimensions").code(),
                "document.pdf.invalid_page"
            );
        }
    }

    #[test]
    fn encoded_page_input_is_bounded_before_decode_or_spawn() {
        let mut page = header_page(1, 1);
        page.png_base64 = "A".repeat(max_base64_length(DOCUMENT_PDF_MAX_INPUT_BYTES) + 1);
        assert_eq!(
            validate_pages(&[page]).expect_err("bytes").code(),
            "document.pdf.input_too_large"
        );
    }

    #[test]
    fn pdf_receipt_requires_matching_length_page_count_and_signature() {
        let bytes = b"%PDF-1.7\nreceipt fixture";
        let receipt = json!({"ok":true,"pdf_base64":STANDARD.encode(bytes),"byte_length":bytes.len(),"page_count":2});
        assert_eq!(
            parse_export(receipt.clone(), 2)
                .expect("receipt")
                .page_count,
            2
        );
        assert!(parse_export(receipt.clone(), 1).is_err());
        let mut wrong_length = receipt.clone();
        wrong_length["byte_length"] = json!(bytes.len() + 1);
        assert!(parse_export(wrong_length, 2).is_err());
        let mut wrong_signature = receipt.clone();
        wrong_signature["pdf_base64"] = json!(STANDARD.encode(vec![0; bytes.len()]));
        assert!(parse_export(wrong_signature, 2).is_err());
        let mut too_large = receipt;
        too_large["byte_length"] = json!(DOCUMENT_PDF_MAX_OUTPUT_BYTES + 1);
        assert!(parse_export(too_large, 2).is_err());
    }

    #[test]
    fn large_conversion_does_not_raise_legacy_operation_envelopes() {
        let source = include_str!("lib.rs");
        let legacy = source
            .split("fn exchange_controlled(")
            .nth(1)
            .expect("legacy exchange")
            .split("fn exchange_bounded_controlled(")
            .next()
            .expect("legacy boundary");
        assert!(legacy.contains("128 * 1024, 4 * 1024 * 1024"));
        let transport = source
            .split("fn exchange_bounded_controlled(")
            .nth(1)
            .expect("transport")
            .split("pub fn probe(")
            .next()
            .expect("transport boundary");
        assert!(
            transport.find("let deadline =").expect("deadline")
                < transport.find("stdin.write_all").expect("stdin")
        );
        assert!(transport.contains("thread::spawn(move ||"));
        assert!(transport.contains("child.kill()"));
        assert!(transport.contains("child.wait()"));
    }
}
