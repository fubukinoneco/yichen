use crate::RESOURCE_DATABASE_MANAGED_ROOT;
use serde_json::{Map, Value, json};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use yichen_contracts::{
    ResourceBoundaryKind, ResourceManagerResourceInfo, ResourceManagerResourceItem,
    ResourceManagerTechnicalFacet,
};
use yichen_files::exact_local_read::ExactLocalFileRead;

const ZIP_END: &[u8; 4] = b"PK\x05\x06";
const ZIP64_END: &[u8; 4] = b"PK\x06\x06";
const ZIP64_LOCATOR: &[u8; 4] = b"PK\x06\x07";
const ZIP_HEADER_SIZE: usize = 46;
const ZIP_END_SIZE: usize = 22;
const MAX_END_BYTES: usize = ZIP_END_SIZE + u16::MAX as usize;
const MAX_DIRECTORY_BYTES: usize = 64 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 1024;
const MAX_SAMPLE_NAMES: usize = 8;
const MAX_LABEL_BYTES: usize = 120;

pub fn local_evidence(
    credential_path: &Path,
    resource: &ResourceManagerResourceInfo,
    item: &ResourceManagerResourceItem,
    credential_revision: u64,
) -> Value {
    let mut evidence = json!({"package_name": clean_label(&resource.package_name)});
    if let Some(group) = item.containing_group.as_deref().and_then(clean_label) {
        evidence["containing_group"] = json!(group);
    }
    if item.boundary_kind == Some(ResourceBoundaryKind::SingleFile)
        && let Some(media) = media_snapshot(&item.script_facts.facets)
    {
        evidence["media"] = media;
    }
    let technical = item.script_facts.lightweight_technical.as_ref();
    let mut refs = item
        .source_refs
        .iter()
        .filter(|r| r.role == "resource_boundary");
    let relative = refs.next().map(|r| r.relative_ref.as_str());
    let zip_file = relative.is_some_and(has_zip_extension);
    let zip_reported = technical
        .and_then(|t| t.file_extension.as_deref())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    if zip_file || zip_reported {
        let names = credential_path
            .parent()
            .filter(|root| *root == Path::new(&resource.absolute_folder_path))
            .filter(|_| {
                resource.credential_revision == credential_revision
                    && item.boundary_kind == Some(ResourceBoundaryKind::SingleFile)
                    && refs.next().is_none()
            })
            .zip(relative)
            .and_then(|(root, relative)| selected_zip(root, relative))
            .and_then(|path| ExactLocalFileRead::capture_selected(&path).ok())
            .filter(|source| {
                technical
                    .and_then(|t| t.file_size_bytes)
                    .is_none_or(|size| size == source.length())
            })
            .and_then(|file| {
                zip_member_sample(file.length(), |offset, len| {
                    file.read_range(offset, len).ok()
                })
            });
        evidence["zip_directory"] = match names {
            Some(names) => json!({"status": "observed", "sample_member_names": names}),
            None => json!({"status": "unavailable"}),
        };
    }
    evidence
}

fn media_snapshot(facets: &[ResourceManagerTechnicalFacet]) -> Option<Value> {
    use ResourceManagerTechnicalFacet::{Audio, Image, Video};

    // Project only useful file specs from the previous structure probe. Omit
    // unknowns and do not re-open a resource while assembling its index task.
    let mut media = Map::new();
    for facet in facets {
        let (key, mut data) = match facet {
            Audio {
                duration_ms,
                codec,
                sample_rate_hz,
                bit_depth,
                channels,
                bitrate_bps,
                lossless,
                ..
            } => (
                "audio",
                json!({
                    "duration_ms": duration_ms, "codec": codec, "sample_rate_hz": sample_rate_hz,
                    "bit_depth": bit_depth, "channels": channels, "bitrate_bps": bitrate_bps,
                    "lossless": lossless,
                }),
            ),
            Video {
                duration_ms,
                width_px,
                height_px,
                video_codec,
                ..
            } => (
                "video",
                json!({
                    "duration_ms": duration_ms, "width_px": width_px, "height_px": height_px,
                    "codec": video_codec,
                }),
            ),
            Image {
                width_px,
                height_px,
                ..
            } => (
                "image",
                json!({
                    "width_px": width_px, "height_px": height_px,
                }),
            ),
            _ => continue,
        };
        if let Some(fields) = data.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
            if !fields.is_empty() {
                media.entry(key).or_insert(data);
            }
        }
    }
    (!media.is_empty()).then_some(Value::Object(media))
}

fn clean_label(label: &str) -> Option<&str> {
    (!label.trim().is_empty()
        && label.len() <= MAX_LABEL_BYTES
        && !label.chars().any(char::is_control))
    .then_some(label)
}

fn has_zip_extension(relative: &str) -> bool {
    Path::new(relative)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

fn selected_zip(root: &Path, relative: &str) -> Option<PathBuf> {
    if !has_zip_extension(relative) {
        return None;
    }
    let mut path = root.to_path_buf();
    for (index, part) in relative.split('/').enumerate() {
        if !ordinary_name(part) || (index == 0 && part == RESOURCE_DATABASE_MANAGED_ROOT) {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

fn ordinary_name(part: &str) -> bool {
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        && !part.chars().any(char::is_control)
}

struct ZipDirectory {
    offset: u64,
    size: u32,
    count: usize,
    end: [u8; ZIP_END_SIZE],
}

fn directory_end(tail: &[u8], tail_offset: u64) -> Option<ZipDirectory> {
    for start in (0..=tail.len().checked_sub(ZIP_END_SIZE)?).rev() {
        if !tail[start..].starts_with(ZIP_END) {
            continue;
        }
        let end: [u8; ZIP_END_SIZE] = tail.get(start..start + ZIP_END_SIZE)?.try_into().ok()?;
        let disk_count = usize::from(u16::from_le_bytes([end[8], end[9]]));
        let count = usize::from(u16::from_le_bytes([end[10], end[11]]));
        let size = u32::from_le_bytes(end[12..16].try_into().ok()?);
        let offset = u64::from(u32::from_le_bytes(end[16..20].try_into().ok()?));
        let comment_size = usize::from(u16::from_le_bytes([end[20], end[21]]));
        if end[4..8] == [0; 4]
            && disk_count == count
            && count <= MAX_DIRECTORY_ENTRIES
            && (count * ZIP_HEADER_SIZE..=MAX_DIRECTORY_BYTES).contains(&(size as usize))
            && offset + u64::from(size) == tail_offset + start as u64
            && start + ZIP_END_SIZE + comment_size == tail.len()
        {
            return Some(ZipDirectory {
                offset,
                size,
                count,
                end,
            });
        }
    }
    None
}

fn zip_member_sample(
    length: u64,
    mut read: impl FnMut(u64, u32) -> Option<Vec<u8>>,
) -> Option<Vec<String>> {
    let footer_offset = length.checked_sub(ZIP_END_SIZE as u64)?;
    let footer = read(footer_offset, ZIP_END_SIZE as u32)?;
    let directory = if let Some(directory) = directory_end(&footer, footer_offset) {
        directory
    } else {
        // ZIP comments can follow the footer; never let a parser search through the whole file.
        let len = length.min(MAX_END_BYTES as u64);
        let offset = length - len;
        directory_end(&read(offset, len as u32)?, offset)?
    };
    if directory.count == 0 && directory.size == 0 {
        return Some(Vec::new());
    }
    let mut bytes = read(directory.offset, directory.size)?;
    if bytes.len() != directory.size as usize
        || bytes
            .windows(4)
            .any(|w| w == ZIP_END || w == ZIP64_END || w == ZIP64_LOCATOR)
    {
        return None;
    }

    // Give the real ZIP parser only the bounded central directory, never member contents.
    // Relocate its footer; only names are used, so no member data offsets are followed.
    let mut end = directory.end;
    end[16..22].fill(0);
    bytes.extend_from_slice(&end);
    let archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut names: Vec<_> = archive
        .file_names()
        .filter(|name| name.split('/').all(ordinary_name))
        .filter_map(|name| clean_label(name.rsplit('/').next()?))
        .collect();
    names.sort_unstable_by(|left, right| (name_rank(left), left).cmp(&(name_rank(right), right)));
    names.dedup();
    Some(
        names
            .into_iter()
            .take(MAX_SAMPLE_NAMES)
            .map(str::to_owned)
            .collect(),
    )
}

fn name_rank(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("readme") || lower.contains("manifest") {
        return 0;
    }
    match lower.rsplit_once('.').map(|(_, ext)| ext) {
        Some("exe" | "msi" | "apk" | "appimage" | "epub" | "pdf" | "docx" | "txt" | "md") => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    #[test]
    fn media_snapshot_only_carries_observed_specs() {
        let audio = ResourceManagerTechnicalFacet::Audio {
            duration_ms: None,
            container: Some("mpeg".into()),
            codec: Some("mp3".into()),
            sample_rate_hz: Some(44_100),
            bit_depth: None,
            channels: Some(2),
            bitrate_bps: Some(192_000),
            lossless: Some(false),
        };
        let video = ResourceManagerTechnicalFacet::Video {
            duration_ms: Some(30_000),
            width_px: Some(1920),
            height_px: Some(1080),
            container: Some("mp4".into()),
            video_codec: None,
            audio_codec: None,
            frame_rate_numerator: None,
            frame_rate_denominator: None,
            bitrate_bps: None,
            hdr: None,
        };
        let image = ResourceManagerTechnicalFacet::Image {
            width_px: 200,
            height_px: 300,
            bit_depth: None,
            color_space: Some("sRGB".into()),
            has_alpha: Some(true),
            frame_count: None,
        };
        let document = ResourceManagerTechnicalFacet::Document {
            format: "pdf".into(),
            page_count: Some(50),
            encrypted: None,
        };
        assert!(media_snapshot(std::slice::from_ref(&document)).is_none());
        assert_eq!(
            media_snapshot(&[audio, video, image, document]),
            Some(json!({
                "audio": {"codec":"mp3","sample_rate_hz":44100,"channels":2,"bitrate_bps":192000,"lossless":false},
                "video": {"duration_ms":30000,"width_px":1920,"height_px":1080},
                "image": {"width_px":200,"height_px":300},
            })),
        );
    }

    fn test_zip(names: &[&str], comment: &str) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.set_comment(comment);
        for name in names {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(&vec![b'x'; 128 * 1024]).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn reads_member_names_without_reading_member_bytes() {
        let bytes = test_zip(
            &[
                "app/settings.ini",
                "app/cpuz_readme.txt",
                "app/cpuz_x64.exe",
            ],
            "",
        );
        let offset = bytes.len() - ZIP_END_SIZE;
        let directory = directory_end(&bytes[offset..], offset as u64).unwrap();
        let mut reads = Vec::new();
        let names = zip_member_sample(bytes.len() as u64, |start, len| {
            reads.push((start, len));
            Some(bytes[start as usize..start as usize + len as usize].to_vec())
        });
        assert_eq!(
            names.unwrap(),
            ["cpuz_readme.txt", "cpuz_x64.exe", "settings.ini"]
        );
        assert_eq!(
            reads,
            [
                (offset as u64, ZIP_END_SIZE as u32),
                (directory.offset, directory.size)
            ]
        );
    }

    #[test]
    fn commented_zip_is_bounded_and_rejects_unsafe_sample_names() {
        let names = (0..14)
            .map(|i| format!("assets/{i}.png"))
            .collect::<Vec<_>>();
        let long = "x".repeat(MAX_LABEL_BYTES + 1);
        let mut names = names.iter().map(String::as_str).collect::<Vec<_>>();
        names.extend([
            "app/App_readme.txt",
            "../escape.exe",
            "/absolute.exe",
            long.as_str(),
        ]);
        let bytes = test_zip(&names, "valid comment");
        let mut total_bytes = 0;
        let names = zip_member_sample(bytes.len() as u64, |start, len| {
            total_bytes += len as usize;
            Some(bytes[start as usize..start as usize + len as usize].to_vec())
        })
        .unwrap();
        assert!(total_bytes <= ZIP_END_SIZE + MAX_END_BYTES + MAX_DIRECTORY_BYTES);
        assert_eq!(names.first().unwrap(), "App_readme.txt");
        assert_eq!(names.len(), MAX_SAMPLE_NAMES);
        assert!(
            !names
                .iter()
                .any(|name| name.ends_with(".exe") || name.len() > MAX_LABEL_BYTES)
        );
    }

    #[test]
    fn invalid_or_oversized_directory_does_not_produce_evidence() {
        let mut bytes = test_zip(&["app.exe"], "");
        let offset = bytes.len() - ZIP_END_SIZE;
        bytes[offset + 12..offset + 16]
            .copy_from_slice(&(MAX_DIRECTORY_BYTES as u32 + 1).to_le_bytes());
        let names = zip_member_sample(bytes.len() as u64, |start, len| {
            assert!(len as usize <= MAX_END_BYTES);
            Some(bytes[start as usize..start as usize + len as usize].to_vec())
        });
        assert!(names.is_none());
        assert_eq!(zip_member_sample(22, |_, _| Some(vec![b'x'; 22])), None);
    }

    #[test]
    fn candidate_paths_are_only_ordinary_children_not_product_data() {
        let root = Path::new("package");
        assert_eq!(
            selected_zip(root, "sub/item.ZIP"),
            Some(root.join("sub").join("item.ZIP"))
        );
        for bad in [
            "/item.zip",
            "../item.zip",
            "./item.zip",
            "sub//item.zip",
            "sub /item.zip",
            "C:item.zip",
            "C:/item.zip",
            "sub\\item.zip",
            "sub/item.zip:ads",
            "credential.ycr",
        ] {
            assert!(selected_zip(root, bad).is_none(), "{bad}");
        }
        assert!(
            selected_zip(root, &format!("{RESOURCE_DATABASE_MANAGED_ROOT}/item.zip")).is_none()
        );
    }
}
