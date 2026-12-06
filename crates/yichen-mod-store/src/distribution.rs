//! The portable envelope carries an unchanged owner ZIP. Reading its navigation
//! is not admission: the desktop compares it with the original inner package.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
use yichen_contracts::COMPONENT_RUNTIME_MAX_ZIP_BYTES;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const NAVIGATION_MEMBER: &str = "distribution.yichen-nav";
pub const ORIGINAL_MEMBER: &str = "package.zip";
const FORMAT: &str = "yichen.distribution.v1";
const MAX_NAVIGATION: usize = 64 * 1024;
pub const MAX_DISTRIBUTION_BYTES: usize = COMPONENT_RUNTIME_MAX_ZIP_BYTES + MAX_NAVIGATION + 1024;
const INVALID: &str = "mod_store.distribution_invalid";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistributionKind {
    Component,
    ConversationPlugin,
}

impl DistributionKind {
    fn maximum(self) -> usize {
        match self {
            Self::Component => COMPONENT_RUNTIME_MAX_ZIP_BYTES,
            Self::ConversationPlugin => 8 * 1024 * 1024,
        }
    }
}

/// Only portable descriptions belong here: no install receipt, local path,
/// grant, account, capability, environment claim, or target binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DistributionSource {
    pub kind: DistributionKind,
    pub package_id: String,
    pub version: String,
    pub display_name: String,
    pub components: Vec<String>,
    pub windows: Vec<String>,
    pub declared_skills: Vec<String>,
}

impl DistributionSource {
    fn valid(&self) -> bool {
        let visible = |s: &str, max: usize| {
            !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(|c|
                c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' |
                    '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        };
        visible(&self.package_id, 160) && visible(&self.version, 128) && visible(&self.display_name, 160)
            && [&self.components, &self.windows, &self.declared_skills].iter()
                .all(|items| items.len() <= 128 && items.iter().all(|s| visible(s, 512)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DistributionNavigation {
    pub schema_id: String,
    pub source: DistributionSource,
    pub original_bytes: u64,
    pub original_sha256: String,
}

impl DistributionNavigation {
    fn for_original(source: DistributionSource, original: &[u8]) -> Result<Self, &'static str> {
        if !source.valid() || original.is_empty() || original.len() > source.kind.maximum() {
            return Err(INVALID);
        }
        Ok(Self {
            schema_id: FORMAT.to_owned(),
            source,
            original_bytes: original.len() as u64,
            original_sha256: format!("{:x}", Sha256::digest(original)),
        })
    }
}

pub fn encode(source: DistributionSource, original: &[u8]) -> Result<Vec<u8>, &'static str> {
    let nav = DistributionNavigation::for_original(source, original)?;
    let bytes = serde_json::to_vec_pretty(&nav).map_err(|_| INVALID)?;
    if bytes.len() > MAX_NAVIGATION {
        return Err(INVALID);
    }
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default());
    let mut out = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len() + original.len() + 256)));
    for (name, data) in [(NAVIGATION_MEMBER, bytes.as_slice()), (ORIGINAL_MEMBER, original)] {
        out.start_file(name, options).map_err(|_| INVALID)?;
        out.write_all(data).map_err(|_| INVALID)?;
    }
    Ok(out.finish().map_err(|_| INVALID)?.into_inner())
}

/// This profile has exactly two stored, contiguous, ordinary members with
/// fixed names. Validate the ZIP32 count before letting the ZIP library allocate.
pub fn decode(raw: &[u8]) -> Result<(DistributionNavigation, Vec<u8>), &'static str> {
    if !(22..=MAX_DISTRIBUTION_BYTES).contains(&raw.len()) { return Err(INVALID); }
    let footer = &raw[raw.len() - 22..];
    let central = u32::from_le_bytes(footer[16..20].try_into().map_err(|_| INVALID)?) as usize;
    let central_size = u32::from_le_bytes(footer[12..16].try_into().map_err(|_| INVALID)?) as usize;
    if footer[..12] != *b"PK\x05\x06\x00\x00\x00\x00\x02\x00\x02\x00" || footer[20..] != [0; 2]
        || central_size != 2 * 46 + NAVIGATION_MEMBER.len() + ORIGINAL_MEMBER.len()
        || central.checked_add(central_size) != Some(raw.len() - 22) { return Err(INVALID); }

    let mut zip = ZipArchive::new(Cursor::new(raw)).map_err(|_| INVALID)?;
    if zip.len() != 2 || zip.offset() != 0 || zip.zip64_comment().is_some()
        || zip.has_overlapping_files().map_err(|_| INVALID)? { return Err(INVALID); }
    let mut ranges = Vec::with_capacity(2);
    let (mut navigation, mut original) = (None, None);
    for i in 0..2 {
        let entry = zip.by_index(i).map_err(|_| INVALID)?;
        let (out, limit) = match entry.name() {
            NAVIGATION_MEMBER => (&mut navigation, MAX_NAVIGATION),
            ORIGINAL_MEMBER => (&mut original, COMPONENT_RUNTIME_MAX_ZIP_BYTES),
            _ => return Err(INVALID),
        };
        let size = usize::try_from(entry.size()).map_err(|_| INVALID)?;
        let start = usize::try_from(entry.header_start()).map_err(|_| INVALID)?;
        let data = usize::try_from(entry.data_start()).map_err(|_| INVALID)?;
        let name = entry.name().as_bytes();
        let header_end = start.checked_add(30).ok_or(INVALID)?;
        let name_end = header_end.checked_add(name.len()).ok_or(INVALID)?;
        if out.is_some() || !(1..=limit).contains(&size) || !entry.is_file() || entry.is_symlink() || entry.encrypted()
            || entry.unix_mode().is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
            || entry.compression() != CompressionMethod::Stored || entry.compressed_size() != entry.size()
            || entry.name_raw() != name || data != name_end || raw.get(header_end..name_end) != Some(name) {
            return Err(INVALID);
        }
        ranges.push((start, data.checked_add(size).ok_or(INVALID)?));
        let mut bytes = Vec::with_capacity(size);
        entry.take(size as u64 + 1).read_to_end(&mut bytes).map_err(|_| INVALID)?;
        if bytes.len() != size { return Err(INVALID); }
        *out = Some(bytes);
    }
    ranges.sort_unstable();
    if ranges[0].0 != 0 || ranges[0].1 != ranges[1].0 || ranges[1].1 != central { return Err(INVALID); }
    let nav: DistributionNavigation = serde_json::from_slice(&navigation.ok_or(INVALID)?).map_err(|_| INVALID)?;
    let original = original.ok_or(INVALID)?;
    if nav.schema_id != FORMAT || nav.original_bytes != original.len() as u64
        || !nav.source.valid() || original.len() > nav.source.kind.maximum()
        || nav.original_sha256 != format!("{:x}", Sha256::digest(&original)) { return Err(INVALID); }
    Ok((nav, original))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn source(kind: DistributionKind) -> DistributionSource {
        DistributionSource { kind, package_id: "user.note".into(), display_name: "Note".into(),
            version: "1.0".into(), components: vec![], windows: vec!["main".into()],
            declared_skills: vec!["skills/notes.md".into()] }
    }
    fn zip(entries: &[(&str, &[u8])], compression: CompressionMethod) -> Vec<u8> {
        let mut out = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            out.start_file(*name, SimpleFileOptions::default().compression_method(compression)).unwrap();
            out.write_all(bytes).unwrap();
        }
        out.finish().unwrap().into_inner()
    }
    #[test]
    fn distribution_round_trip_keeps_exact_original_for_both_owners() {
        for kind in [DistributionKind::Component, DistributionKind::ConversationPlugin] {
            let name = if kind == DistributionKind::Component { "component-runtime.json" } else { "yichen-plugin.json" };
            let inner = zip(&[(name, b"{}")], CompressionMethod::Stored);
            let expected = source(kind);
            let bytes = encode(expected.clone(), &inner).unwrap();
            let (nav, original) = decode(&bytes).unwrap();
            assert_eq!(nav.source, expected);
            assert_eq!(original, inner);
        }
    }
    #[test]
    fn distribution_rejects_undeclared_data_redirects_tampering_and_unknown_versions() {
        let inner = b"original";
        let nav = DistributionNavigation::for_original(source(DistributionKind::ConversationPlugin), inner).unwrap();
        let nav = serde_json::to_value(nav).unwrap();
        let plain = serde_json::to_vec(&nav).unwrap();
        for (field, replacement) in [
            ("schema_id", json!("future")), ("original_bytes", json!(7)),
            ("original_sha256", json!("0".repeat(64))), ("directory_grant", json!("trusted")),
            ("install", json!(true))
        ] {
            let mut invalid = nav.clone();
            invalid[field] = replacement;
            assert!(decode(&zip(&[(NAVIGATION_MEMBER, &serde_json::to_vec(&invalid).unwrap()), (ORIGINAL_MEMBER, inner)], CompressionMethod::Stored)).is_err());
        }
        let mut invalid = nav;
        invalid["source"]["display_name"] = Value::String("Line\nforged approval".into());
        assert!(decode(&zip(&[(NAVIGATION_MEMBER, &serde_json::to_vec(&invalid).unwrap()), (ORIGINAL_MEMBER, inner)], CompressionMethod::Stored)).is_err());
        for bad in [zip(&[(NAVIGATION_MEMBER, &plain), ("../package.zip", inner)], CompressionMethod::Stored),
                    zip(&[(NAVIGATION_MEMBER, &plain), (ORIGINAL_MEMBER, inner), ("extra", b"")], CompressionMethod::Stored)] {
            assert!(decode(&bad).is_err());
        }
        let mut mismatched_name = zip(&[(NAVIGATION_MEMBER, &plain), (ORIGINAL_MEMBER, inner)], CompressionMethod::Stored);
        mismatched_name[30] = b'X';
        assert!(decode(&mismatched_name).is_err());
    }
}
