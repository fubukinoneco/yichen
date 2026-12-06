use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::{Compression, write::GzEncoder};
use tar::{Builder, EntryType, Header};

use crate::manifest::sha256_file;

use super::*;

struct Fixture { root: PathBuf, parent: PathBuf }

impl Fixture {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = parent.join(format!("yc-python-tar-{}-{sequence:x}", &crate::new_session_id()[..12]));
        fs::create_dir(&root).unwrap();
        Self { root, parent }
    }

    fn extract(&self, bytes: &[u8], expanded: u64) -> MaintenanceResult<()> {
        let source = self.root.join("base.tar.gz");
        let target = self.root.join("out");
        fs::write(&source, bytes).unwrap();
        fs::create_dir(&target).unwrap();
        let digest = sha256_file(&source).unwrap();
        extract_python_tar(&source, &target, expanded, &digest, "python/python.exe")
    }

    fn assert_empty(&self) { assert!(fs::read_dir(self.root.join("out")).unwrap().next().is_none()); }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(resolved) = self.root.canonicalize() {
            if resolved == self.root && resolved.parent() == Some(&self.parent) {
                let _ = fs::remove_dir_all(resolved);
            }
        }
    }
}

fn tar(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
    let mut archive = Builder::new(Vec::new());
    for (name, kind, bytes) in entries {
        let mut header = Header::new_ustar();
        header.set_entry_type(*kind);
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        if name.len() > 100 {
            header.set_path(name).unwrap();
        } else {
            // Preserve invalid path spellings in the negative fixtures.
            header.as_ustar_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        }
        header.set_cksum();
        archive.append(&header, *bytes).unwrap();
    }
    archive.into_inner().unwrap()
}

fn gzip(raw: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut compressed = GzEncoder::new(Vec::new(), Compression::fast());
    compressed.write_all(raw).unwrap();
    compressed.finish().unwrap()
}

#[test]
fn admits_only_plain_owned_members_and_keeps_ustar_prefix_and_empty_directory() {
    let fixture = Fixture::new();
    let long = format!("python/{}/{}", "a".repeat(88), "b".repeat(24));
    let raw = tar(&[("python/python.exe", EntryType::Regular, b"base"),
        ("python/empty/", EntryType::Directory, b""), (&long, EntryType::Regular, b"item")]);
    fixture.extract(&gzip(&raw), 8).unwrap();
    assert_eq!(fs::read(fixture.root.join("out/python/python.exe")).unwrap(), b"base");
    assert_eq!(fs::read(fixture.root.join("out").join(long)).unwrap(), b"item");
    assert!(fixture.root.join("out/python/empty").is_dir());
}

#[test]
fn rejects_paths_links_extensions_and_namespace_conflicts_before_writing() {
    let cases: &[&[(&str, EntryType, &[u8])]] = &[
        &[("python/../escape", EntryType::Regular, b"")],
        &[("python\\escape", EntryType::Regular, b"")],
        &[("/python/out", EntryType::Regular, b"")],
        &[("outside", EntryType::Regular, b"")],
        &[("python/CON.exe", EntryType::Regular, b"")],
        &[("python/PROGRA~1/data", EntryType::Regular, b"")],
        &[("python/target. ", EntryType::Regular, b"")],
        &[("python/lib/a", EntryType::Regular, b""), ("python/Lib/b", EntryType::Regular, b"")],
        &[("python/lib", EntryType::Regular, b""), ("python/lib/a", EntryType::Regular, b"")],
        &[("python/lib/a", EntryType::Regular, b""), ("python/lib", EntryType::Regular, b"")],
        &[("python/PYTHON.exe", EntryType::Regular, b"")],
        &[("python/link", EntryType::Symlink, b"")],
        &[("python/link", EntryType::Link, b"")],
        &[("python/device", EntryType::Char, b"")],
        &[("python/ext", EntryType::GNUSparse, b"")],
        &[("python/ext", EntryType::GNULongName, b"")],
        &[("python/ext", EntryType::XHeader, b"")],
        &[("python/ext", EntryType::XGlobalHeader, b"")],
        &[("python/dir/", EntryType::Directory, b"not empty")],
    ];
    for tail in cases {
        let fixture = Fixture::new();
        let mut entries = vec![("python/python.exe", EntryType::Regular, &b"base"[..])];
        entries.extend_from_slice(tail);
        let size = entries.iter().map(|entry| entry.2.len() as u64).sum();
        assert_eq!(fixture.extract(&gzip(&tar(&entries)), size).unwrap_err(), "maintenance.archive.entry_not_admitted", "{tail:?}");
        fixture.assert_empty();
    }
}

#[test]
fn rejects_wrong_payload_bounds_missing_interpreter_and_extra_streams_before_writing() {
    let raw = tar(&[("python/python.exe", EntryType::Regular, b"base")]);
    let packed = gzip(&raw);
    let mut appended = packed.clone();
    appended.extend_from_slice(b"extra compressed bytes");
    let mut concatenated = packed.clone();
    concatenated.extend_from_slice(&gzip(b"second gzip stream"));
    let mut corrupt_crc = packed.clone();
    let index = corrupt_crc.len() - 8;
    corrupt_crc[index] ^= 1;
    let mut raw_appended = raw;
    raw_appended.extend_from_slice(&tar(&[("python/more", EntryType::Regular, b"payload")]));
    let missing = gzip(&tar(&[("python/not-python.exe", EntryType::Regular, b"base")]));
    for (bytes, size) in [(packed.as_slice(), 3), (packed.as_slice(), 5),
        (&packed[..packed.len() - 2], 4), (&corrupt_crc, 4), (&appended, 4), (&concatenated, 4),
        (&gzip(&raw_appended), 4), (&missing, 4)] {
        let fixture = Fixture::new();
        assert!(fixture.extract(bytes, size).is_err());
        fixture.assert_empty();
    }
}
