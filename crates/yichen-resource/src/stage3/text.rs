use std::path::Path;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_STAGE3_DECODER_VERSION, ResourceBoundaryKind, ResourceStage3SourceEncoding,
    ResourceStage3SourceRef,
};

use super::Stage3DomainError;

pub const RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;

pub const RESOURCE_STAGE3_SUPPORTED_TEXT_EXTENSIONS: &[&str] = &[
    "csv", "htm", "html", "json", "jsonl", "log", "markdown", "md", "rst", "toml", "tsv", "txt",
    "xml", "yaml", "yml",
];

const KNOWN_NON_TEXT_EXTENSIONS: &[&str] = &[
    "7z", "aac", "avi", "bmp", "doc", "docx", "epub", "flac", "gif", "gz", "jpeg", "jpg", "m4a",
    "mkv", "mov", "mp3", "mp4", "ogg", "opus", "pdf", "png", "ppt", "pptx", "rar", "tar", "tif",
    "tiff", "wav", "webm", "webp", "xls", "xlsx", "zip",
];

#[must_use]
pub fn stage3_material_source_matches(
    frozen: &ResourceStage3SourceRef,
    observed: &ResourceStage3SourceRef,
) -> bool {
    frozen.owner_id == observed.owner_id
        && frozen.workspace_id == observed.workspace_id
        && frozen.entry_id == observed.entry_id
        && frozen.resource_id == observed.resource_id
        && frozen.subject == observed.subject
        && frozen.boundary_kind == observed.boundary_kind
        && frozen.primary_entry_ref == observed.primary_entry_ref
        && frozen.content_scope == observed.content_scope
        && frozen.byte_length == observed.byte_length
        && frozen.modified_at_unix_ms == observed.modified_at_unix_ms
        && frozen.content_sha256 == observed.content_sha256
        && frozen.encoding == observed.encoding
        && frozen.decoder_version == observed.decoder_version
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3SourceMapEntry {
    pub normalized_start_byte: u64,
    pub normalized_end_byte: u64,
    pub original_start_byte: u64,
    pub original_end_byte: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3DecodedText {
    pub encoding: ResourceStage3SourceEncoding,
    pub decoder_version: &'static str,
    pub original_sha256: String,
    pub normalized_sha256: String,
    pub text: String,
    pub line_start_bytes: Vec<u64>,
    pub source_map: Vec<Stage3SourceMapEntry>,
}

impl Stage3DecodedText {
    #[must_use]
    pub fn line_for_offset(&self, offset: u64) -> u64 {
        match self.line_start_bytes.binary_search(&offset) {
            Ok(index) => index as u64 + 1,
            Err(0) => 1,
            Err(index) => index as u64,
        }
    }

    #[must_use]
    pub fn original_range(&self, start: u64, end: u64) -> Option<(u64, u64)> {
        if start >= end || end > self.text.len() as u64 {
            return None;
        }
        let first = self.source_map.iter().find(|entry| {
            entry.normalized_start_byte <= start && start < entry.normalized_end_byte
        })?;
        let last = self
            .source_map
            .iter()
            .find(|entry| entry.normalized_start_byte < end && end <= entry.normalized_end_byte)?;
        let original_start = interpolate_original(first, start)?;
        let original_end = interpolate_original(last, end)?;
        (original_start < original_end).then_some((original_start, original_end))
    }
}

#[must_use]
pub fn stage3_text_extension_supported(file_name: &str) -> bool {
    extension(file_name).is_some_and(|extension| {
        RESOURCE_STAGE3_SUPPORTED_TEXT_EXTENSIONS
            .binary_search(&extension.as_str())
            .is_ok()
    })
}

pub fn decode_stage3_text(
    file_name: &str,
    boundary_kind: ResourceBoundaryKind,
    bytes: &[u8],
    max_source_bytes: usize,
) -> Result<Stage3DecodedText, Stage3DomainError> {
    validate_text_source_kind(file_name, boundary_kind)?;
    if bytes.is_empty() {
        return Err(Stage3DomainError::source_empty(
            "the selected text file is empty",
        ));
    }
    if max_source_bytes == 0 || bytes.len() > max_source_bytes {
        return Err(Stage3DomainError::source_too_large(format!(
            "source has {} bytes but the configured limit is {max_source_bytes}",
            bytes.len()
        )));
    }

    let (encoding, decoded) = decode_scalars(bytes)?;
    let (text, source_map) = normalize_scalars(&decoded)?;
    if text.trim().is_empty() {
        return Err(Stage3DomainError::source_empty(
            "the selected text file contains no non-whitespace text",
        ));
    }
    let mut line_start_bytes = vec![0];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' && index + 1 < text.len() {
            line_start_bytes.push((index + 1) as u64);
        }
    }
    Ok(Stage3DecodedText {
        encoding,
        decoder_version: RESOURCE_STAGE3_DECODER_VERSION,
        original_sha256: sha256_hex(bytes),
        normalized_sha256: sha256_hex(text.as_bytes()),
        text,
        line_start_bytes,
        source_map,
    })
}

/// Fast path for internally generated UTF-8 copies which are already newline
/// normalized. It avoids constructing a scalar receipt for the entire book;
/// the source map is one identity span because no transformation is allowed.
pub fn decode_stage3_normalized_utf8_owned(
    file_name: &str,
    boundary_kind: ResourceBoundaryKind,
    text: String,
    max_source_bytes: usize,
) -> Result<Stage3DecodedText, Stage3DomainError> {
    validate_text_source_kind(file_name, boundary_kind)?;
    if text.is_empty() {
        return Err(Stage3DomainError::source_empty(
            "the selected text file is empty",
        ));
    }
    if max_source_bytes == 0 || text.len() > max_source_bytes {
        return Err(Stage3DomainError::source_too_large(format!(
            "source has {} bytes but the configured limit is {max_source_bytes}",
            text.len()
        )));
    }
    if text.chars().any(|character| {
        character == '\r'
            || character == '\0'
            || (character.is_control() && !matches!(character, '\n' | '\t'))
    }) {
        return Err(Stage3DomainError::unsupported_encoding(
            "normalized UTF-8 text contains a carriage return, NUL, or unsupported control character",
        ));
    }
    if text.trim().is_empty() {
        return Err(Stage3DomainError::source_empty(
            "the selected text file contains no non-whitespace text",
        ));
    }
    let mut line_start_bytes = vec![0];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' && index + 1 < text.len() {
            line_start_bytes.push((index + 1) as u64);
        }
    }
    let digest = sha256_hex(text.as_bytes());
    let length = text.len() as u64;
    Ok(Stage3DecodedText {
        encoding: ResourceStage3SourceEncoding::Utf8,
        decoder_version: RESOURCE_STAGE3_DECODER_VERSION,
        original_sha256: digest.clone(),
        normalized_sha256: digest,
        text,
        line_start_bytes,
        source_map: vec![Stage3SourceMapEntry {
            normalized_start_byte: 0,
            normalized_end_byte: length,
            original_start_byte: 0,
            original_end_byte: length,
        }],
    })
}

fn validate_text_source_kind(
    file_name: &str,
    boundary_kind: ResourceBoundaryKind,
) -> Result<(), Stage3DomainError> {
    if boundary_kind != ResourceBoundaryKind::SingleFile {
        return Err(Stage3DomainError::unsupported_file_type(
            "Stage 3 v1 accepts one directly readable text file",
        ));
    }
    let Some(extension) = extension(file_name) else {
        return Err(Stage3DomainError::unsupported_file_type(
            "Stage 3 v1 requires a supported text-file extension",
        ));
    };
    if KNOWN_NON_TEXT_EXTENSIONS
        .binary_search(&extension.as_str())
        .is_ok()
        || RESOURCE_STAGE3_SUPPORTED_TEXT_EXTENSIONS
            .binary_search(&extension.as_str())
            .is_err()
    {
        return Err(Stage3DomainError::unsupported_file_type(format!(
            "file extension .{extension} is not supported by the Stage 3 text reader"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct DecodedScalar {
    character: char,
    original_start_byte: usize,
    original_end_byte: usize,
}

fn decode_scalars(
    bytes: &[u8],
) -> Result<(ResourceStage3SourceEncoding, Vec<DecodedScalar>), Stage3DomainError> {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return decode_utf8(&bytes[3..], 3, ResourceStage3SourceEncoding::Utf8Bom);
    }
    if bytes.starts_with(&[0xff, 0xfe]) {
        return decode_utf16(
            &bytes[2..],
            2,
            true,
            ResourceStage3SourceEncoding::Utf16LeBom,
        );
    }
    if bytes.starts_with(&[0xfe, 0xff]) {
        return decode_utf16(
            &bytes[2..],
            2,
            false,
            ResourceStage3SourceEncoding::Utf16BeBom,
        );
    }
    decode_utf8(bytes, 0, ResourceStage3SourceEncoding::Utf8)
}

fn decode_utf8(
    bytes: &[u8],
    original_base: usize,
    encoding: ResourceStage3SourceEncoding,
) -> Result<(ResourceStage3SourceEncoding, Vec<DecodedScalar>), Stage3DomainError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        Stage3DomainError::unsupported_encoding(
            "source is neither valid UTF-8 nor BOM-declared UTF-16",
        )
    })?;
    let mut scalars = Vec::with_capacity(text.chars().count());
    for (start, character) in text.char_indices() {
        scalars.push(DecodedScalar {
            character,
            original_start_byte: original_base + start,
            original_end_byte: original_base + start + character.len_utf8(),
        });
    }
    Ok((encoding, scalars))
}

fn decode_utf16(
    bytes: &[u8],
    original_base: usize,
    little_endian: bool,
    encoding: ResourceStage3SourceEncoding,
) -> Result<(ResourceStage3SourceEncoding, Vec<DecodedScalar>), Stage3DomainError> {
    if bytes.len() % 2 != 0 {
        return Err(Stage3DomainError::unsupported_encoding(
            "UTF-16 input has an odd byte count",
        ));
    }
    let read_unit = |offset: usize| {
        let pair = [bytes[offset], bytes[offset + 1]];
        if little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    };
    let mut scalars = Vec::with_capacity(bytes.len() / 2);
    let mut offset = 0;
    while offset < bytes.len() {
        let first = read_unit(offset);
        let (character, consumed) = if (0xd800..=0xdbff).contains(&first) {
            if offset + 3 >= bytes.len() {
                return Err(Stage3DomainError::unsupported_encoding(
                    "UTF-16 input ends with an incomplete surrogate pair",
                ));
            }
            let second = read_unit(offset + 2);
            if !(0xdc00..=0xdfff).contains(&second) {
                return Err(Stage3DomainError::unsupported_encoding(
                    "UTF-16 input contains an invalid surrogate pair",
                ));
            }
            let codepoint =
                0x1_0000 + ((u32::from(first) - 0xd800) << 10) + (u32::from(second) - 0xdc00);
            (
                char::from_u32(codepoint).ok_or_else(|| {
                    Stage3DomainError::unsupported_encoding(
                        "UTF-16 input contains an invalid Unicode scalar",
                    )
                })?,
                4,
            )
        } else if (0xdc00..=0xdfff).contains(&first) {
            return Err(Stage3DomainError::unsupported_encoding(
                "UTF-16 input contains an unpaired low surrogate",
            ));
        } else {
            (
                char::from_u32(u32::from(first)).ok_or_else(|| {
                    Stage3DomainError::unsupported_encoding(
                        "UTF-16 input contains an invalid Unicode scalar",
                    )
                })?,
                2,
            )
        };
        scalars.push(DecodedScalar {
            character,
            original_start_byte: original_base + offset,
            original_end_byte: original_base + offset + consumed,
        });
        offset += consumed;
    }
    Ok((encoding, scalars))
}

fn normalize_scalars(
    decoded: &[DecodedScalar],
) -> Result<(String, Vec<Stage3SourceMapEntry>), Stage3DomainError> {
    let mut normalized = String::new();
    let mut source_map = Vec::new();
    let mut index = 0;
    while index < decoded.len() {
        let scalar = decoded[index];
        let (character, original_end, consumed) = if scalar.character == '\r'
            && decoded
                .get(index + 1)
                .is_some_and(|next| next.character == '\n')
        {
            ('\n', decoded[index + 1].original_end_byte, 2)
        } else if scalar.character == '\r' {
            ('\n', scalar.original_end_byte, 1)
        } else {
            (scalar.character, scalar.original_end_byte, 1)
        };
        if character == '\0' || (character.is_control() && !matches!(character, '\n' | '\t')) {
            return Err(Stage3DomainError::unsupported_encoding(
                "text contains a NUL or unsupported control character",
            ));
        }
        let normalized_start = normalized.len();
        normalized.push(character);
        let entry = Stage3SourceMapEntry {
            normalized_start_byte: normalized_start as u64,
            normalized_end_byte: normalized.len() as u64,
            original_start_byte: scalar.original_start_byte as u64,
            original_end_byte: original_end as u64,
        };
        push_or_merge_source_map(&mut source_map, entry);
        index += consumed;
    }
    Ok((normalized, source_map))
}

fn push_or_merge_source_map(
    source_map: &mut Vec<Stage3SourceMapEntry>,
    next: Stage3SourceMapEntry,
) {
    if let Some(previous) = source_map.last_mut() {
        let previous_normalized = previous.normalized_end_byte - previous.normalized_start_byte;
        let previous_original = previous.original_end_byte - previous.original_start_byte;
        let next_normalized = next.normalized_end_byte - next.normalized_start_byte;
        let next_original = next.original_end_byte - next.original_start_byte;
        if previous.normalized_end_byte == next.normalized_start_byte
            && previous.original_end_byte == next.original_start_byte
            && previous_normalized.saturating_mul(next_original)
                == previous_original.saturating_mul(next_normalized)
        {
            previous.normalized_end_byte = next.normalized_end_byte;
            previous.original_end_byte = next.original_end_byte;
            return;
        }
    }
    source_map.push(next);
}

fn interpolate_original(entry: &Stage3SourceMapEntry, normalized_offset: u64) -> Option<u64> {
    if normalized_offset < entry.normalized_start_byte
        || normalized_offset > entry.normalized_end_byte
    {
        return None;
    }
    let normalized_length = entry.normalized_end_byte - entry.normalized_start_byte;
    let original_length = entry.original_end_byte - entry.original_start_byte;
    let relative = normalized_offset - entry.normalized_start_byte;
    let numerator = relative.checked_mul(original_length)?;
    if numerator % normalized_length != 0 {
        return None;
    }
    Some(entry.original_start_byte + numerator / normalized_length)
}

fn extension(file_name: &str) -> Option<String> {
    Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        RESOURCE_STAGE3_SOURCE_EMPTY_CODE, RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE,
        RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE,
    };

    #[test]
    fn extension_gate_runs_before_empty_text_check() {
        let audio = decode_stage3_text(
            "empty.mp3",
            ResourceBoundaryKind::SingleFile,
            &[],
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect_err("audio is unsupported even at zero bytes");
        assert_eq!(audio.code(), RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE);

        let text = decode_stage3_text(
            "empty.txt",
            ResourceBoundaryKind::SingleFile,
            &[],
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect_err("empty text");
        assert_eq!(text.code(), RESOURCE_STAGE3_SOURCE_EMPTY_CODE);
    }

    #[test]
    fn utf8_bom_and_newlines_are_normalized_with_source_mapping() {
        let decoded = decode_stage3_text(
            "book.md",
            ResourceBoundaryKind::SingleFile,
            b"\xef\xbb\xbf# Title\r\nBody\rTail",
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decode");
        assert_eq!(decoded.encoding, ResourceStage3SourceEncoding::Utf8Bom);
        assert_eq!(decoded.text, "# Title\nBody\nTail");
        assert_eq!(decoded.line_start_bytes, vec![0, 8, 13]);
        assert_eq!(decoded.original_range(0, 7), Some((3, 10)));
    }

    #[test]
    fn utf16_little_and_big_endian_support_surrogate_pairs() {
        let text = "章一\r\nA😀";
        for (bom, encoded, expected) in [
            (
                [0xff, 0xfe],
                text.encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>(),
                ResourceStage3SourceEncoding::Utf16LeBom,
            ),
            (
                [0xfe, 0xff],
                text.encode_utf16()
                    .flat_map(u16::to_be_bytes)
                    .collect::<Vec<_>>(),
                ResourceStage3SourceEncoding::Utf16BeBom,
            ),
        ] {
            let bytes = bom.into_iter().chain(encoded).collect::<Vec<_>>();
            let decoded = decode_stage3_text(
                "book.txt",
                ResourceBoundaryKind::SingleFile,
                &bytes,
                RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
            )
            .expect("decode UTF-16");
            assert_eq!(decoded.encoding, expected);
            assert_eq!(decoded.text, "章一\nA😀");
            assert_eq!(
                decoded.original_range(0, decoded.text.len() as u64),
                Some((2, bytes.len() as u64))
            );
        }
    }

    #[test]
    fn invalid_utf16_and_nul_are_rejected() {
        let odd = decode_stage3_text(
            "book.txt",
            ResourceBoundaryKind::SingleFile,
            &[0xff, 0xfe, 0x41],
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect_err("odd UTF-16");
        assert_eq!(odd.code(), RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE);

        let nul = decode_stage3_text(
            "book.txt",
            ResourceBoundaryKind::SingleFile,
            b"A\0B",
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect_err("NUL");
        assert_eq!(nul.code(), RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE);
    }

    #[test]
    fn normalized_owned_fast_path_matches_standard_utf8_semantics() {
        let source = "标题\nASCII and 中文\n末行";
        let standard = decode_stage3_text(
            "ocr-output.txt",
            ResourceBoundaryKind::SingleFile,
            source.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("standard decode");
        let fast = decode_stage3_normalized_utf8_owned(
            "ocr-output.txt",
            ResourceBoundaryKind::SingleFile,
            source.to_owned(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("fast decode");
        assert_eq!(fast.encoding, standard.encoding);
        assert_eq!(fast.original_sha256, standard.original_sha256);
        assert_eq!(fast.normalized_sha256, standard.normalized_sha256);
        assert_eq!(fast.text, standard.text);
        assert_eq!(fast.line_start_bytes, standard.line_start_bytes);
        assert_eq!(fast.source_map, standard.source_map);
        assert_eq!(fast.source_map.len(), 1);
    }

    #[test]
    fn normalized_owned_fast_path_enforces_normalization_and_byte_limit() {
        let carriage_return = decode_stage3_normalized_utf8_owned(
            "ocr-output.txt",
            ResourceBoundaryKind::SingleFile,
            "first\rsecond".to_owned(),
            1024,
        )
        .expect_err("carriage return");
        assert_eq!(
            carriage_return.code(),
            RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE
        );

        let too_large = decode_stage3_normalized_utf8_owned(
            "ocr-output.txt",
            ResourceBoundaryKind::SingleFile,
            "中文".to_owned(),
            5,
        )
        .expect_err("UTF-8 byte limit");
        assert_eq!(
            too_large.code(),
            yichen_contracts::RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE
        );
    }

    #[test]
    fn directory_sources_and_unknown_extensions_are_unsupported() {
        assert_eq!(
            decode_stage3_text(
                "book.txt",
                ResourceBoundaryKind::Directory,
                b"text",
                RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
            )
            .expect_err("directory")
            .code(),
            RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE
        );
        assert!(!stage3_text_extension_supported("book.pdf"));
        assert!(stage3_text_extension_supported("BOOK.MD"));
    }

    #[test]
    fn material_source_identity_ignores_ephemeral_authority_but_not_content() {
        let source = ResourceStage3SourceRef {
            owner_id: "owner-1".to_owned(),
            workspace_id: None,
            entry_id: "entry-1".to_owned(),
            resource_id: 1,
            subject: yichen_contracts::ResourceStage3Subject::Resource,
            credential_revision: 1,
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "book.txt".to_owned(),
            controlled_file_reference_id: "reference-old".to_owned(),
            content_scope: yichen_contracts::ResourceStage3ContentScope::WholeFile,
            byte_length: 4,
            modified_at_unix_ms: 1,
            content_sha256: "a".repeat(64),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
            source_fence_sha256: "b".repeat(64),
        };
        let mut renewed = source.clone();
        renewed.credential_revision = 2;
        renewed.controlled_file_reference_id = "reference-new".to_owned();
        renewed.source_fence_sha256 = "c".repeat(64);
        assert!(stage3_material_source_matches(&source, &renewed));

        renewed.content_sha256 = "d".repeat(64);
        assert!(!stage3_material_source_matches(&source, &renewed));
    }
}
