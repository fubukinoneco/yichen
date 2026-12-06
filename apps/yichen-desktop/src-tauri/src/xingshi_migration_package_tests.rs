use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_identity::{
    FormalIdentityPackageService, KdfParameters, MigrationResourceBudget, SecretInput,
    UnlockedFormalIdentity,
};

use super::*;

const GUIDE: &[u8] =
    b"# Rebuild\nMaterials preserve the custom cognitive chain and unknown fields.\n";
static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn budget() -> PackageBudget {
    PackageBudget {
        archive_bytes: 16_777_216,
        material_bytes: 8_388_608,
        materials: 32,
        inventory_bytes: 65_536,
        guide_bytes: 65_536,
    }
}

fn crypto_budget() -> MigrationResourceBudget {
    MigrationResourceBudget::new(16_777_216, 16_778_000, 32).unwrap()
}

#[test]
fn bounded_writer_end_seek_uses_length_and_rejects_signed_underflow_or_budget_overflow() {
    let mut writer = BoundedWriter::new(Cursor::new(Vec::new()), 8);
    writer.write_all(b"abcd").unwrap();
    writer.seek(SeekFrom::Start(1)).unwrap();
    assert_eq!(writer.seek(SeekFrom::End(0)).unwrap(), 4);
    assert_eq!(writer.seek(SeekFrom::End(-2)).unwrap(), 2);
    assert!(writer.seek(SeekFrom::End(i64::MIN)).is_err());
    assert!(writer.seek(SeekFrom::End(5)).is_err());
    assert_eq!(writer.seek(SeekFrom::Current(0)).unwrap(), 2);
    writer.write_all(b"xy").unwrap();
    assert_eq!(writer.seek(SeekFrom::End(0)).unwrap(), 4);
    assert_eq!(writer.inner.into_inner(), b"abxy");
}

struct IdentityFixture {
    root: PathBuf,
    identity: UnlockedFormalIdentity,
}

impl IdentityFixture {
    fn new() -> Self {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".tmp/i2-migration-validation");
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!(
            "package-{}-{}-{}",
            std::process::id(),
            FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .unwrap();
        let password = SecretInput::from_utf8("synthetic package password".to_owned()).unwrap();
        let mut creation = service
            .create_at_path(
                &root.join("root.yid"),
                "migration-fixture",
                "Migration Fixture",
                &password,
                1_791_216_000_000,
            )
            .unwrap();
        creation.confirm_backup();
        Self {
            root,
            identity: creation.into_unlocked().unwrap(),
        }
    }

    fn independent_unlock(&self) -> UnlockedFormalIdentity {
        let password = SecretInput::from_utf8("synthetic package password".to_owned()).unwrap();
        FormalIdentityPackageService::new()
            .unlock_path(&self.root.join("root.yid"), "migration-fixture", &password)
            .unwrap()
    }
}

impl Drop for IdentityFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn material(name: &str, bytes: Vec<u8>) -> PreparedMaterial<Cursor<Vec<u8>>> {
    PreparedMaterial {
        descriptor: MaterialDescriptor {
            material_id: digest(name.as_bytes()),
            logical_name: name.to_owned(),
            media_type: "application/json".to_owned(),
            owner: "xingshi.custom-cognition".to_owned(),
            revision: "snapshot-1".to_owned(),
            captured_at_unix_ms: 1_791_216_000_000,
            bytes: bytes.len() as u64,
            sha256: digest(&bytes),
        },
        reader: Cursor::new(bytes),
    }
}

fn archive(materials: &mut [PreparedMaterial<Cursor<Vec<u8>>>]) -> Vec<u8> {
    write_archive(
        Cursor::new(Vec::new()),
        materials,
        GUIDE,
        budget(),
        &mut || Ok(()),
    )
    .unwrap()
    .into_inner()
}

fn encrypted(fixture: &IdentityFixture, archive: &[u8]) -> Vec<u8> {
    let stream = fixture
        .identity
        .begin_migration_export(archive.len() as u64, crypto_budget())
        .unwrap();
    let mut output = Vec::new();
    encrypt_archive(
        &mut Cursor::new(archive),
        &mut output,
        stream,
        budget(),
        &mut || Ok(()),
    )
    .unwrap();
    output
}

fn decrypt(
    fixture: &IdentityFixture,
    bytes: &[u8],
) -> Result<QuarantinedArchive<Cursor<Vec<u8>>>, &'static str> {
    let mut source = Cursor::new(bytes);
    let header = read_container_header(&mut source)?;
    let stream = fixture
        .independent_unlock()
        .open_migration_import(&header, crypto_budget())
        .map_err(crypto_error)?;
    decrypt_archive(
        &mut source,
        Cursor::new(Vec::new()),
        stream,
        budget(),
        &mut || Ok(()),
    )
}

#[test]
fn same_root_package_releases_all_materials_only_after_real_eof_inventory_and_guide() {
    let fixture = IdentityFixture::new();
    let custom =
        br#"{"unknown_field":{"preserve":true},"cognitive_chain":["alpha","beta"]}"#.to_vec();
    let bytes = archive(&mut [
        material("custom cognitive chain", custom.clone()),
        material("empty attachment", Vec::new()),
    ]);
    let container = encrypted(&fixture, &bytes);
    let quarantine = decrypt(&fixture, &container).unwrap();
    let mut created = 0;
    let verified = quarantine
        .verify(
            budget(),
            &mut |_| {
                created += 1;
                Ok(Vec::new())
            },
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(created, 4);
    assert_eq!(verified.inventory.materials.len(), 2);
    assert_eq!(verified.entries[GUIDE_ENTRY], GUIDE);
    assert_eq!(
        verified.entries[&format!("materials/{}.bin", digest(b"custom cognitive chain"))],
        custom
    );
    assert!(verified.entries[&format!("materials/{}.bin", digest(b"empty attachment"))].is_empty());
    assert!(is_sha256(&verified.package_id));
    assert!(!String::from_utf8_lossy(&verified.entries[INVENTORY_ENTRY]).contains("root.yid"));
}

#[test]
fn exact_crypto_frame_boundary_roundtrips_without_an_extra_unverified_frame() {
    let fixture = IdentityFixture::new();
    let mut payload = vec![b'x'; MIGRATION_PLAINTEXT_FRAME_BYTES as usize - 1_024];
    let mut bytes = archive(&mut [material("boundary", payload.clone())]);
    for _ in 0..4 {
        let difference = MIGRATION_PLAINTEXT_FRAME_BYTES as isize - bytes.len() as isize;
        if difference == 0 {
            break;
        }
        payload.resize(payload.len().checked_add_signed(difference).unwrap(), b'x');
        bytes = archive(&mut [material("boundary", payload.clone())]);
    }
    assert_eq!(bytes.len(), MIGRATION_PLAINTEXT_FRAME_BYTES as usize);
    let container = encrypted(&fixture, &bytes);
    let verified = decrypt(&fixture, &container)
        .unwrap()
        .verify(budget(), &mut |_| Ok(Vec::new()), &mut || Ok(()))
        .unwrap();
    assert_eq!(
        verified.entries[&format!("materials/{}.bin", digest(b"boundary"))],
        payload
    );
}

#[test]
fn physical_tail_truncation_altered_frame_and_foreign_root_cannot_release_quarantine() {
    let fixture = IdentityFixture::new();
    let other = IdentityFixture::new();
    let bytes = archive(&mut [material("custom", b"custom-data".to_vec())]);
    let container = encrypted(&fixture, &bytes);
    let mut tail = container.clone();
    tail.push(1);
    assert!(decrypt(&fixture, &tail).is_err());
    assert!(decrypt(&fixture, &container[..container.len() - 1]).is_err());
    let mut altered = container.clone();
    *altered.last_mut().unwrap() ^= 0x40;
    assert!(decrypt(&fixture, &altered).is_err());
    assert!(matches!(
        decrypt(&other, &container),
        Err("xingshi.migration.identity_mismatch")
    ));
}

#[test]
fn malformed_inner_inventory_hash_unknown_entries_and_guide_fail_before_publication() {
    let fixture = IdentityFixture::new();
    let mut entry = material("custom", b"custom-data".to_vec());
    entry.descriptor.sha256 = digest(b"wrong-data");
    assert!(matches!(
        write_archive(
            Cursor::new(Vec::new()),
            &mut [entry],
            GUIDE,
            budget(),
            &mut || Ok(())
        ),
        Err("xingshi.migration.material_changed")
    ));
    let bytes = archive(&mut [material("custom", b"custom-data".to_vec())]);
    let mut altered = bytes.clone();
    let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let offset = zip.by_name(GUIDE_ENTRY).unwrap().data_start() as usize;
    altered[offset] ^= 1;
    let container = encrypted(&fixture, &altered);
    assert!(
        decrypt(&fixture, &container)
            .unwrap()
            .verify(budget(), &mut |_| Ok(Vec::new()), &mut || Ok(()))
            .is_err()
    );
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "../outside",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(b"unsafe").unwrap();
    let outside = zip.finish().unwrap().into_inner();
    assert!(inspect_archive(&mut Cursor::new(outside), budget()).is_err());
    assert!(matches!(
        write_archive(
            Cursor::new(Vec::new()),
            &mut [material("custom", Vec::new())],
            b"",
            budget(),
            &mut || Ok(())
        ),
        Err("xingshi.migration.guide_invalid")
    ));
}

#[test]
fn zip32_preflight_bounds_counts_duplicate_folding_overlap_attributes_and_tail() {
    let bytes = archive(&mut [
        material("first", b"one".to_vec()),
        material("second", b"two".to_vec()),
    ]);
    let footer = bytes.len() - ZIP32_EOCD_BYTES as usize;
    let mut excessive = bytes.clone();
    excessive[footer + 8..footer + 12].copy_from_slice(&[0xff; 4]);
    assert!(matches!(
        inspect_archive(&mut Cursor::new(excessive), budget()),
        Err("xingshi.migration.archive_profile_unsupported")
    ));
    let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let first = zip.by_index(2).unwrap();
    let first_central = first.central_header_start() as usize;
    let first_header = first.header_start();
    let first_name = first.name().as_bytes().to_vec();
    drop(first);
    let second_central = zip.by_index(3).unwrap().central_header_start() as usize;
    let mut duplicate = bytes.clone();
    duplicate[second_central + 46..second_central + 46 + first_name.len()]
        .copy_from_slice(&first_name);
    assert!(inspect_archive(&mut Cursor::new(duplicate), budget()).is_err());
    let mut overlap = bytes.clone();
    overlap[second_central + 42..second_central + 46]
        .copy_from_slice(&(first_header as u32).to_le_bytes());
    assert!(inspect_archive(&mut Cursor::new(overlap), budget()).is_err());
    let mut symlink = bytes.clone();
    symlink[first_central + 38..first_central + 42]
        .copy_from_slice(&(0o120600_u32 << 16).to_le_bytes());
    assert!(inspect_archive(&mut Cursor::new(symlink), budget()).is_err());
    let mut compression = bytes.clone();
    compression[first_central + 10..first_central + 12].copy_from_slice(&8_u16.to_le_bytes());
    assert!(inspect_archive(&mut Cursor::new(compression), budget()).is_err());
    let mut tail = bytes;
    tail.push(0);
    assert!(inspect_archive(&mut Cursor::new(tail), budget()).is_err());
}

struct SparseLengthReader(u64, u64);

impl Read for SparseLengthReader {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("over-limit metadata must not read or allocate the body")
    }
}

impl Seek for SparseLengthReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.1 = match position {
            SeekFrom::Start(value) => value,
            SeekFrom::End(value) => self.0.checked_add_signed(value).unwrap(),
            SeekFrom::Current(value) => self.1.checked_add_signed(value).unwrap(),
        };
        Ok(self.1)
    }
}

#[test]
fn two_gib_profile_boundary_and_material_budget_reject_without_body_allocation() {
    let mut limits = budget();
    limits.archive_bytes = MAX_ARCHIVE_BYTES;
    assert!(matches!(
        inspect_zip32_footer(&mut SparseLengthReader(MAX_ARCHIVE_BYTES + 1, 0), limits),
        Err("xingshi.migration.package_limit_exceeded")
    ));
    limits.archive_bytes = MAX_ARCHIVE_BYTES + 1;
    assert!(matches!(
        limits.validate(),
        Err("xingshi.migration.budget_invalid")
    ));
    let mut limits = budget();
    limits.material_bytes = 2;
    assert!(
        write_archive(
            Cursor::new(Vec::new()),
            &mut [material("custom", b"three".to_vec())],
            GUIDE,
            limits,
            &mut || Ok(())
        )
        .is_err()
    );
    let mut duplicate = [
        material("same", b"one".to_vec()),
        material("SAME", b"two".to_vec()),
    ];
    assert!(matches!(
        write_archive(
            Cursor::new(Vec::new()),
            &mut duplicate,
            GUIDE,
            budget(),
            &mut || Ok(())
        ),
        Err("xingshi.migration.inventory_duplicate")
    ));
}

#[test]
fn identity_change_and_output_failure_never_return_a_completed_package() {
    let fixture = IdentityFixture::new();
    let bytes = archive(&mut [material("custom", b"custom-data".to_vec())]);
    let container = encrypted(&fixture, &bytes);
    let mut source = Cursor::new(&container);
    let header = read_container_header(&mut source).unwrap();
    let stream = fixture
        .identity
        .open_migration_import(&header, crypto_budget())
        .unwrap();
    assert!(matches!(
        decrypt_archive(
            &mut source,
            Cursor::new(Vec::new()),
            stream,
            budget(),
            &mut || Err("remote.request_context_changed")
        ),
        Err("remote.request_context_changed")
    ));
    let mut created = 0;
    let result = decrypt(&fixture, &container).unwrap().verify(
        budget(),
        &mut |_| {
            created += 1;
            if created == 2 {
                Err("xingshi.migration.io_failed")
            } else {
                Ok(Vec::new())
            }
        },
        &mut || Ok(()),
    );
    assert!(matches!(result, Err("xingshi.migration.io_failed")));
}
