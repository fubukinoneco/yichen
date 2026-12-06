use super::*;
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fs,
    io::{Cursor, Write},
    path::PathBuf,
};
use zip::{ZipWriter, write::SimpleFileOptions};

mod benchmark;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn authenticated_archive_requires_local_source_before_opening_network_paths() {
    for path in [r"\\invalid.example\unreachable\program.zip", r"\\?\UNC\invalid.example\unreachable\program.zip"] {
        assert_eq!(verified_archive(Path::new(path), Some(1), &"a".repeat(64)).unwrap_err(),
            "maintenance.archive.local_source_required");
    }
}

fn zip_bytes(method: CompressionMethod, entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(method);
    for (name, bytes) in entries {
        archive.start_file(*name, options).unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

fn fixture_dir(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    fs::create_dir(&path).unwrap();
    path
}

fn fixture() -> PathBuf {
    fixture_dir(
        &std::env::temp_dir().canonicalize().unwrap(),
        &format!("yc-zip-writer-{}", crate::new_session_id()),
    )
}

#[test]
fn exact_zip_members_are_readable_after_multi_chunk_and_empty_file_finish() {
    let root = fixture();
    let content = (0..2_104_321)
        .map(|byte| (byte % 251) as u8)
        .collect::<Vec<_>>();
    for (index, method) in [CompressionMethod::Stored, CompressionMethod::Deflated]
        .into_iter()
        .enumerate()
    {
        let source = root.join(format!("sample-{index}.zip"));
        let destination = fixture_dir(&root, &format!("sample-{index}"));
        let bytes = zip_bytes(
            method,
            &[("runtime/file.bin", &content), ("empty.bin", b"")],
        );
        fs::write(&source, &bytes).unwrap();
        extract_zip(&source, &destination, content.len() as u64, &digest(&bytes)).unwrap();
        assert_eq!(
            fs::read(destination.join("runtime/file.bin")).unwrap(),
            content
        );
        assert!(fs::read(destination.join("empty.bin")).unwrap().is_empty());
        assert_eq!(tree::inventory(&destination, true).unwrap().files.len(), 2);
    }
}

#[test]
fn truncated_zip_and_case_aliases_fail_admission_before_any_output() {
    let root = fixture();
    let mut truncated = zip_bytes(CompressionMethod::Stored, &[("member.bin", b"content")]);
    truncated.truncate(truncated.len() - 22); // Remove the complete EOCD.
    let aliases = zip_bytes(
        CompressionMethod::Stored,
        &[("File.bin", b"first"), ("file.bin", b"second")],
    );
    for (name, bytes, error) in [
        ("truncated", truncated, "maintenance.archive.invalid"),
        ("aliases", aliases, "maintenance.archive.entry_not_admitted"),
    ] {
        let source = root.join(format!("{name}.zip"));
        let destination = fixture_dir(&root, name);
        fs::write(&source, &bytes).unwrap();
        assert_eq!(
            extract_zip(&source, &destination, 100, &digest(&bytes)).unwrap_err(),
            error
        );
        assert!(fs::read_dir(destination).unwrap().next().is_none());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    Create,
    Write,
    Finish,
}

struct ObservedOutput<'a> {
    native: NativeStagedFileWriter,
    events: &'a RefCell<Vec<Event>>,
    fail_at: Option<Event>,
}

impl EntryOutput for ObservedOutput<'_> {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError> {
        self.events.borrow_mut().push(Event::Write);
        if self.fail_at == Some(Event::Write) {
            return Err(NativeError::Unavailable);
        }
        self.native.write_chunk(bytes)
    }

    fn finish(self) -> Result<(), NativeError> {
        self.events.borrow_mut().push(Event::Finish);
        if self.fail_at == Some(Event::Finish) {
            return Err(NativeError::Unavailable);
        }
        self.native.finish()
    }
}

#[test]
fn crc_and_writer_failures_prevent_member_completion_and_next_file_creation() {
    let root = fixture();
    let valid = zip_bytes(
        CompressionMethod::Stored,
        &[("first.bin", b"content"), ("next.bin", b"not reached")],
    );
    let mut corrupt = valid.clone();
    let data_start = ZipArchive::new(Cursor::new(&valid))
        .unwrap()
        .by_index(0)
        .unwrap()
        .data_start();
    corrupt[data_start as usize] ^= 1;
    for (name, bytes, fail_at, error) in [
        (
            "bad-crc",
            &corrupt,
            None,
            "maintenance.archive.entry_unreadable",
        ),
        (
            "write-failed",
            &valid,
            Some(Event::Write),
            "maintenance.archive.write_failed",
        ),
        (
            "finish-failed",
            &valid,
            Some(Event::Finish),
            "maintenance.archive.write_failed",
        ),
    ] {
        let source = root.join(format!("{name}.zip"));
        let destination = fixture_dir(&root, name);
        fs::write(&source, bytes).unwrap();
        let progress_path = root.join(format!("{name}.ini"));
        let scope = progress::begin(Some(&progress_path));
        let (archive, entries) = validate_zip(&source, &destination, 100, &digest(bytes)).unwrap();
        let events = RefCell::new(Vec::new());
        let result = extract_entries(archive, &destination, entries, |parent, leaf, size| {
            events.borrow_mut().push(Event::Create);
            Ok(ObservedOutput {
                native: parent.create_staged_file_writer(leaf, size)?,
                events: &events,
                fail_at,
            })
        });
        assert_eq!(result.unwrap_err(), error);
        assert!(!destination.join("next.bin").exists());
        let events = events.into_inner();
        assert!(events.first() == Some(&Event::Create));
        assert_eq!(
            events
                .iter()
                .filter(|event| **event == Event::Create)
                .count(),
            1
        );
        assert_eq!(
            events.contains(&Event::Finish),
            fail_at == Some(Event::Finish)
        );
        drop(scope);
        let status = fs::read(progress_path).unwrap();
        let units = status[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        assert!(
            String::from_utf16(&units)
                .unwrap()
                .contains("files_done=0\r\n")
        );
    }
}
