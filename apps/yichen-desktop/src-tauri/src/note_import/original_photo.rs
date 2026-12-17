use std::io::Read;

/// Return original browser-decodable bytes only; never rasterize on this path.
pub fn read(mut reader: impl Read, size: u64) -> Result<Vec<u8>, &'static str> {
    if size > 16 * 1024 * 1024 {
        return Err("notebook.import_limits_exceeded");
    }
    let mut header = [0u8; 12];
    reader.read_exact(&mut header).map_err(|_| "notebook.import_invalid")?;
    if !(header.starts_with(b"\x89PNG\r\n\x1a\n") || header.starts_with(b"\xff\xd8\xff")
        || header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") || header.starts_with(b"BM")
        || (&header[..4] == b"RIFF" && &header[8..] == b"WEBP")) {
        return Err("notebook.import_invalid");
    }
    let mut bytes = Vec::with_capacity(size as usize);
    bytes.extend_from_slice(&header);
    reader.take(size.saturating_sub(12) + 1).read_to_end(&mut bytes).map_err(|_| "notebook.import_io_failed")?;
    if bytes.len() as u64 != size { return Err("notebook.import_selection_expired"); }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_bytes_only_even_with_orientation_metadata() {
        let original = b"\xff\xd8\xff\xe1\x00\x18Exif\x00\x00unchanged";
        assert_eq!(read(original.as_slice(), original.len() as u64).unwrap(), original);
        for size in [13, 32] {
            assert_eq!(read(original.as_slice(), size), Err("notebook.import_selection_expired"));
        }
    }
    #[test]
    fn unapproved_format_and_oversized_source_are_not_served() {
        assert_eq!(read(b"<svg hidden>".as_slice(), 12), Err("notebook.import_invalid"));
        assert_eq!(read(std::io::empty(), 16 * 1024 * 1024 + 1), Err("notebook.import_limits_exceeded"));
    }
}
