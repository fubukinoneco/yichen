use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, SeekFrom, Write};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_identity::{
    IdentityMigrationDecryptor, IdentityMigrationEncryptor, MIGRATION_MAX_HEADER_BYTES,
    MIGRATION_PLAINTEXT_FRAME_BYTES, MigrationContainerCompletion,
};
use zeroize::Zeroizing;
use zip::read::read_zipfile_from_stream;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, HasZipMetadata, ZipArchive, ZipWriter};

const CONTAINER_MAGIC: &[u8] = b"YICHEN-XINGSHI-PACKAGE:1:ZIP32-STORED\n";
const ARCHIVE_PROFILE: &str = "zip32-stored-v1";
const MAX_ARCHIVE_BYTES: u64 = 2_147_483_647;
const INVENTORY_ENTRY: &str = "inventory.json";
const GUIDE_ENTRY: &str = "guide.md";
const COPY_BUFFER_BYTES: usize = 65_536;
const ZIP32_EOCD_BYTES: u64 = 22;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct PackageBudget {
    pub(crate) archive_bytes: u64,
    pub(crate) material_bytes: u64,
    pub(crate) materials: usize,
    pub(crate) inventory_bytes: usize,
    pub(crate) guide_bytes: usize,
}

impl PackageBudget {
    pub(crate) fn validate(self) -> Result<Self, &'static str> {
        if self.archive_bytes > MAX_ARCHIVE_BYTES
            || self.archive_bytes < ZIP32_EOCD_BYTES
            || self.material_bytes > self.archive_bytes
            || self.materials == 0
            || self.materials > 4_096
            || self.inventory_bytes == 0
            || self.inventory_bytes > 4_194_304
            || self.guide_bytes == 0
            || self.guide_bytes > 4_194_304
        {
            return Err("xingshi.migration.budget_invalid");
        }
        Ok(self)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MaterialDescriptor {
    pub(crate) material_id: String,
    pub(crate) logical_name: String,
    pub(crate) media_type: String,
    pub(crate) owner: String,
    pub(crate) revision: String,
    pub(crate) captured_at_unix_ms: u64,
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
}

impl MaterialDescriptor {
    fn entry_name(&self) -> String {
        format!("materials/{}.bin", self.material_id)
    }

    pub(crate) fn validate(&self, budget: PackageBudget) -> Result<(), &'static str> {
        if !is_sha256(&self.material_id)
            || !is_sha256(&self.sha256)
            || !safe_label(&self.logical_name, 256)
            || !safe_identifier(&self.media_type, 128, true)
            || !safe_identifier(&self.owner, 128, false)
            || !safe_identifier(&self.revision, 256, false)
            || self.bytes > budget.material_bytes
        {
            return Err("xingshi.migration.inventory_invalid");
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageInventory {
    schema_version: u16,
    archive_profile: String,
    pub(crate) materials: Vec<MaterialDescriptor>,
    guide_bytes: u64,
    guide_sha256: String,
    material_bytes: u64,
}

impl PackageInventory {
    fn validate(&self, budget: PackageBudget) -> Result<(), &'static str> {
        if self.schema_version != 1
            || self.archive_profile != ARCHIVE_PROFILE
            || self.materials.is_empty()
            || self.materials.len() > budget.materials
            || self.guide_bytes == 0
            || self.guide_bytes > budget.guide_bytes as u64
            || !is_sha256(&self.guide_sha256)
        {
            return Err("xingshi.migration.inventory_invalid");
        }
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut total = 0_u64;
        for material in &self.materials {
            material.validate(budget)?;
            if !ids.insert(&material.material_id)
                || !names.insert(material.logical_name.to_lowercase())
            {
                return Err("xingshi.migration.inventory_duplicate");
            }
            total = total
                .checked_add(material.bytes)
                .ok_or("xingshi.migration.package_limit_exceeded")?;
        }
        if total != self.material_bytes || total > budget.archive_bytes {
            return Err("xingshi.migration.inventory_invalid");
        }
        Ok(())
    }
}

pub(crate) struct PreparedMaterial<R> {
    pub(crate) descriptor: MaterialDescriptor,
    pub(crate) reader: R,
}

pub(crate) fn inventory_sha256(
    materials: &[MaterialDescriptor], guide: &[u8], budget: PackageBudget,
) -> Result<String, &'static str> {
    let inventory = make_inventory(materials.to_vec(), guide, budget)?;
    let encoded = serde_json::to_vec(&inventory)
        .map_err(|_| "xingshi.migration.inventory_invalid")?;
    if encoded.len() > budget.inventory_bytes {
        return Err("xingshi.migration.package_limit_exceeded");
    }
    Ok(digest(&encoded))
}

fn make_inventory(
    materials: Vec<MaterialDescriptor>, guide: &[u8], budget: PackageBudget,
) -> Result<PackageInventory, &'static str> {
    if guide.is_empty() || guide.len() > budget.guide_bytes || std::str::from_utf8(guide).is_err() {
        return Err("xingshi.migration.guide_invalid");
    }
    let material_bytes = materials.iter().try_fold(0_u64, |sum, item| {
        sum.checked_add(item.bytes).ok_or("xingshi.migration.package_limit_exceeded")
    })?;
    let inventory = PackageInventory {
        schema_version: 1, archive_profile: ARCHIVE_PROFILE.to_owned(), materials,
        guide_bytes: guide.len() as u64, guide_sha256: digest(guide), material_bytes,
    };
    inventory.validate(budget)?;
    Ok(inventory)
}

pub(crate) fn write_archive<R: Read, W: Write + Seek>(
    mut output: W,
    materials: &mut [PreparedMaterial<R>],
    guide: &[u8],
    budget: PackageBudget,
    check_scope: &mut impl FnMut() -> Result<(), &'static str>,
) -> Result<W, &'static str> {
    let budget = budget.validate()?;
    if output.seek(SeekFrom::End(0)).map_err(io_error)? != 0 {
        return Err("xingshi.migration.staging_not_empty");
    }
    let inventory = make_inventory(
        materials.iter().map(|item| item.descriptor.clone()).collect(), guide, budget,
    )?;
    let inventory_bytes = Zeroizing::new(
        serde_json::to_vec(&inventory).map_err(|_| "xingshi.migration.inventory_invalid")?,
    );
    if inventory_bytes.len() > budget.inventory_bytes {
        return Err("xingshi.migration.package_limit_exceeded");
    }
    let mut writer = ZipWriter::new(BoundedWriter::new(output, budget.archive_bytes));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600);
    writer
        .start_file(INVENTORY_ENTRY, options)
        .map_err(zip_error)?;
    writer.write_all(&inventory_bytes).map_err(io_error)?;
    writer.start_file(GUIDE_ENTRY, options).map_err(zip_error)?;
    writer.write_all(guide).map_err(io_error)?;
    for material in materials {
        check_scope()?;
        writer
            .start_file(material.descriptor.entry_name(), options)
            .map_err(zip_error)?;
        let sha256 = copy_exact(
            &mut material.reader,
            &mut writer,
            material.descriptor.bytes,
            check_scope,
        )?;
        if sha256 != material.descriptor.sha256 {
            return Err("xingshi.migration.material_changed");
        }
    }
    check_scope()?;
    let mut output = writer.finish().map_err(zip_error)?.inner;
    output.flush().map_err(io_error)?;
    Ok(output)
}

pub(crate) fn encrypt_archive<R: Read + Seek, W: Write>(
    archive: &mut R,
    output: &mut W,
    mut stream: IdentityMigrationEncryptor,
    budget: PackageBudget,
    check_scope: &mut impl FnMut() -> Result<(), &'static str>,
) -> Result<String, &'static str> {
    let budget = budget.validate()?;
    let length = archive.seek(SeekFrom::End(0)).map_err(io_error)?;
    if length > budget.archive_bytes || length != stream.plaintext_bytes() {
        return Err("xingshi.migration.package_limit_exceeded");
    }
    archive.rewind().map_err(io_error)?;
    check_scope()?;
    let header = stream.header_bytes();
    let package_id = digest(header);
    output.write_all(CONTAINER_MAGIC).map_err(io_error)?;
    write_length(output, header.len())?;
    output.write_all(header).map_err(io_error)?;
    let mut remaining = length;
    let mut plaintext = Zeroizing::new(vec![0_u8; MIGRATION_PLAINTEXT_FRAME_BYTES as usize]);
    for frame in 0..stream.frame_count() {
        check_scope()?;
        let length = remaining.min(u64::from(MIGRATION_PLAINTEXT_FRAME_BYTES)) as usize;
        archive
            .read_exact(&mut plaintext[..length])
            .map_err(io_error)?;
        remaining -= length as u64;
        let ciphertext = if frame + 1 == stream.frame_count() {
            stream.encrypt_last(&plaintext[..length])
        } else {
            stream.encrypt_next(&plaintext[..length])
        }
        .map_err(crypto_error)?;
        write_length(output, ciphertext.len())?;
        for bytes in ciphertext.chunks(COPY_BUFFER_BYTES) {
            output.write_all(bytes).map_err(io_error)?;
        }
    }
    require_eof(archive)?;
    check_scope()?;
    output.flush().map_err(io_error)?;
    Ok(package_id)
}

pub(crate) fn read_container_header(source: &mut impl Read) -> Result<Vec<u8>, &'static str> {
    let mut magic = [0_u8; CONTAINER_MAGIC.len()];
    source.read_exact(&mut magic).map_err(io_error)?;
    if magic != CONTAINER_MAGIC {
        return Err("xingshi.migration.package_profile_unsupported");
    }
    let bytes = read_length(source)? as usize;
    if bytes == 0 || bytes > MIGRATION_MAX_HEADER_BYTES {
        return Err("xingshi.migration.package_header_invalid");
    }
    let mut header = vec![0_u8; bytes];
    source.read_exact(&mut header).map_err(io_error)?;
    Ok(header)
}

pub(crate) struct QuarantinedArchive<S> {
    storage: S,
    completion: MigrationContainerCompletion,
}

pub(crate) fn decrypt_archive<R: Read, S: Read + Write + Seek>(
    source: &mut R,
    mut storage: S,
    mut stream: IdentityMigrationDecryptor,
    budget: PackageBudget,
    check_scope: &mut impl FnMut() -> Result<(), &'static str>,
) -> Result<QuarantinedArchive<S>, &'static str> {
    let budget = budget.validate()?;
    if stream.plaintext_bytes() > budget.archive_bytes
        || storage.seek(SeekFrom::End(0)).map_err(io_error)? != 0
    {
        return Err("xingshi.migration.package_limit_exceeded");
    }
    let mut final_frame = None;
    let mut remaining = stream.plaintext_bytes();
    for frame in 0..stream.frame_count() {
        check_scope()?;
        let length = read_length(source)?;
        let expected_plaintext = remaining.min(u64::from(MIGRATION_PLAINTEXT_FRAME_BYTES));
        if u64::from(length) != expected_plaintext + 16 {
            return Err("xingshi.migration.package_frame_invalid");
        }
        let mut ciphertext = vec![0_u8; length as usize];
        source.read_exact(&mut ciphertext).map_err(io_error)?;
        let plaintext = if frame + 1 == stream.frame_count() {
            let (plaintext, marker) = stream.decrypt_last(&ciphertext).map_err(crypto_error)?;
            final_frame = Some(marker);
            plaintext
        } else {
            stream.decrypt_next(&ciphertext).map_err(crypto_error)?
        };
        storage.write_all(plaintext.as_bytes()).map_err(io_error)?;
        remaining -= expected_plaintext;
    }
    let completion = final_frame
        .ok_or("xingshi.migration.package_frame_invalid")?
        .verify_physical_eof(source)
        .map_err(crypto_error)?;
    if remaining != 0
        || completion.plaintext_bytes() != storage.stream_position().map_err(io_error)?
    {
        return Err("xingshi.migration.package_frame_invalid");
    }
    check_scope()?;
    storage.flush().map_err(io_error)?;
    Ok(QuarantinedArchive {
        storage,
        completion,
    })
}

pub(crate) struct VerifiedPackage<W> {
    pub(crate) package_id: String,
    pub(crate) inventory: PackageInventory,
    pub(crate) entries: BTreeMap<String, W>,
}

impl<S: Read + Seek> QuarantinedArchive<S> {
    pub(crate) fn verify<W: Write>(
        mut self,
        budget: PackageBudget,
        create_private_file: &mut impl FnMut(&str) -> Result<W, &'static str>,
        check_scope: &mut impl FnMut() -> Result<(), &'static str>,
    ) -> Result<VerifiedPackage<W>, &'static str> {
        let budget = budget.validate()?;
        let inventory = inspect_archive(&mut self.storage, budget)?;
        let inventory_bytes = Zeroizing::new(
            serde_json::to_vec(&inventory).map_err(|_| "xingshi.migration.inventory_invalid")?,
        );
        let mut expected = BTreeMap::from([
            (
                INVENTORY_ENTRY.to_owned(),
                Some((inventory_bytes.len() as u64, digest(&inventory_bytes))),
            ),
            (
                GUIDE_ENTRY.to_owned(),
                Some((inventory.guide_bytes, inventory.guide_sha256.clone())),
            ),
        ]);
        for material in &inventory.materials {
            expected.insert(
                material.entry_name(),
                Some((material.bytes, material.sha256.clone())),
            );
        }
        self.storage.rewind().map_err(io_error)?;
        let mut files = BTreeMap::new();
        for _ in 0..expected.len() {
            check_scope()?;
            let mut entry = read_zipfile_from_stream(&mut self.storage)
                .map_err(zip_error)?
                .ok_or("xingshi.migration.archive_invalid")?;
            let name = entry.name().to_owned();
            let record = expected
                .get(&name)
                .ok_or("xingshi.migration.archive_invalid")?;
            if entry.compression() != CompressionMethod::Stored
                || entry.encrypted()
                || entry.compressed_size() != entry.size()
                || files.contains_key(&name)
            {
                return Err("xingshi.migration.archive_invalid");
            }
            let mut output = create_private_file(&name)?;
            let length = entry_length(record, entry.size());
            let sha256 = copy_exact(&mut entry, &mut output, length, check_scope)?;
            if let Some((length, expected_sha256)) = record
                && (entry.size() != *length || sha256 != *expected_sha256)
            {
                return Err("xingshi.migration.inventory_integrity_failed");
            }
            output.flush().map_err(io_error)?;
            files.insert(name, output);
        }
        let position = self.storage.stream_position().map_err(io_error)?;
        let mut archive = ZipArchive::new(&mut self.storage).map_err(zip_error)?;
        if position != archive.central_directory_start()
            || archive.has_overlapping_files().map_err(zip_error)?
        {
            return Err("xingshi.migration.archive_invalid");
        }
        check_scope()?;
        Ok(VerifiedPackage {
            package_id: hex::encode(self.completion.header_sha256()),
            inventory,
            entries: files,
        })
    }
}

fn entry_length(record: &Option<(u64, String)>, actual: u64) -> u64 {
    record.as_ref().map_or(actual, |(bytes, _)| *bytes)
}

fn inspect_archive<R: Read + Seek>(
    reader: &mut R,
    budget: PackageBudget,
) -> Result<PackageInventory, &'static str> {
    let footer = inspect_zip32_footer(reader, budget)?;
    reader.rewind().map_err(io_error)?;
    let mut archive = ZipArchive::new(reader).map_err(zip_error)?;
    if archive.offset() != 0
        || archive.len() != footer.entries
        || archive.central_directory_start() != footer.central_start
        || !archive.comment().is_empty()
        || archive.zip64_comment().is_some()
        || archive.has_overlapping_files().map_err(zip_error)?
    {
        return Err("xingshi.migration.archive_invalid");
    }
    let mut local_ranges = Vec::with_capacity(footer.entries);
    let mut central_ranges = Vec::with_capacity(footer.entries);
    let mut names = BTreeSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(zip_error)?;
        let name = entry.name();
        let metadata = entry.get_metadata();
        if !valid_entry_name(name)
            || entry.name_raw() != name.as_bytes()
            || u8::from(metadata.system) != 3
            || metadata.external_attributes != 0o100600 << 16
            || metadata.using_data_descriptor
            || metadata.large_file
            || metadata
                .central_extra_field
                .as_ref()
                .is_some_and(|extra| !extra.is_empty())
            || entry.unix_mode() != Some(0o100600)
            || !entry.is_file()
            || entry.is_symlink()
            || entry.encrypted()
            || entry.compression() != CompressionMethod::Stored
            || entry.size() != entry.compressed_size()
            || !entry.comment().is_empty()
            || entry.extra_data().is_some_and(|extra| !extra.is_empty())
            || !names.insert(name.to_owned())
        {
            return Err("xingshi.migration.archive_invalid");
        }
        let limit = match name {
            INVENTORY_ENTRY => budget.inventory_bytes as u64,
            GUIDE_ENTRY => budget.guide_bytes as u64,
            _ => budget.material_bytes,
        };
        let data_end = entry
            .data_start()
            .checked_add(entry.size())
            .ok_or("xingshi.migration.archive_invalid")?;
        let central_end = entry
            .central_header_start()
            .checked_add(46 + name.len() as u64)
            .ok_or("xingshi.migration.archive_invalid")?;
        if entry.size() > limit
            || entry.data_start() != entry.header_start() + 30 + name.len() as u64
            || data_end > footer.central_start
            || central_end > footer.end
        {
            return Err("xingshi.migration.archive_invalid");
        }
        local_ranges.push((entry.header_start(), data_end));
        central_ranges.push((entry.central_header_start(), central_end));
    }
    require_contiguous(&mut local_ranges, 0, footer.central_start)?;
    require_contiguous(&mut central_ranges, footer.central_start, footer.end)?;
    let mut bytes = Zeroizing::new(Vec::new());
    archive
        .by_name(INVENTORY_ENTRY)
        .map_err(zip_error)?
        .take(budget.inventory_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > budget.inventory_bytes {
        return Err("xingshi.migration.package_limit_exceeded");
    }
    let inventory: PackageInventory =
        serde_json::from_slice(&bytes).map_err(|_| "xingshi.migration.inventory_invalid")?;
    if serde_json::to_vec(&inventory).map_err(|_| "xingshi.migration.inventory_invalid")? != *bytes
    {
        return Err("xingshi.migration.inventory_invalid");
    }
    inventory.validate(budget)?;
    let expected: BTreeSet<_> = inventory
        .materials
        .iter()
        .map(MaterialDescriptor::entry_name)
        .chain([INVENTORY_ENTRY.to_owned(), GUIDE_ENTRY.to_owned()])
        .collect();
    if expected != names {
        return Err("xingshi.migration.inventory_integrity_failed");
    }
    Ok(inventory)
}

struct Zip32Footer {
    entries: usize,
    central_start: u64,
    end: u64,
}

// A fixed profile admission check before the ZIP library can allocate from attacker counts.
// The library remains the sole parser for local headers and the central directory.
fn inspect_zip32_footer<R: Read + Seek>(
    reader: &mut R,
    budget: PackageBudget,
) -> Result<Zip32Footer, &'static str> {
    let length = reader.seek(SeekFrom::End(0)).map_err(io_error)?;
    if length < ZIP32_EOCD_BYTES || length > budget.archive_bytes || length > MAX_ARCHIVE_BYTES {
        return Err("xingshi.migration.package_limit_exceeded");
    }
    reader
        .seek(SeekFrom::End(-(ZIP32_EOCD_BYTES as i64)))
        .map_err(io_error)?;
    let mut footer = [0_u8; ZIP32_EOCD_BYTES as usize];
    reader.read_exact(&mut footer).map_err(io_error)?;
    let entries = usize::from(u16::from_le_bytes([footer[10], footer[11]]));
    let central_bytes = u64::from(u32::from_le_bytes(footer[12..16].try_into().unwrap()));
    let central_start = u64::from(u32::from_le_bytes(footer[16..20].try_into().unwrap()));
    let end = length - ZIP32_EOCD_BYTES;
    if footer[..4] != *b"PK\x05\x06"
        || footer[4..8] != [0; 4]
        || footer[8..10] != footer[10..12]
        || footer[20..22] != [0; 2]
        || entries < 3
        || entries > budget.materials + 2
        || central_start.checked_add(central_bytes) != Some(end)
        || central_bytes < entries as u64 * 46
    {
        return Err("xingshi.migration.archive_profile_unsupported");
    }
    Ok(Zip32Footer {
        entries,
        central_start,
        end,
    })
}

fn require_contiguous(ranges: &mut [(u64, u64)], begin: u64, end: u64) -> Result<(), &'static str> {
    ranges.sort_unstable();
    let mut next = begin;
    for &(start, finish) in ranges.iter() {
        if start != next || finish < start {
            return Err("xingshi.migration.archive_invalid");
        }
        next = finish;
    }
    (next == end)
        .then_some(())
        .ok_or("xingshi.migration.archive_invalid")
}

fn copy_exact(
    reader: &mut impl Read,
    writer: &mut impl Write,
    bytes: u64,
    check_scope: &mut impl FnMut() -> Result<(), &'static str>,
) -> Result<String, &'static str> {
    let mut buffer = Zeroizing::new(vec![0_u8; COPY_BUFFER_BYTES]);
    let mut remaining = bytes;
    let mut hash = Sha256::new();
    while remaining != 0 {
        check_scope()?;
        let chunk = remaining.min(COPY_BUFFER_BYTES as u64) as usize;
        reader.read_exact(&mut buffer[..chunk]).map_err(io_error)?;
        writer.write_all(&buffer[..chunk]).map_err(io_error)?;
        hash.update(&buffer[..chunk]);
        remaining -= chunk as u64;
    }
    require_eof(reader)?;
    Ok(hex::encode(hash.finalize()))
}

fn require_eof(reader: &mut impl Read) -> Result<(), &'static str> {
    let mut byte = [0_u8; 1];
    match reader.read(&mut byte) {
        Ok(0) => Ok(()),
        Ok(_) => Err("xingshi.migration.trailing_data"),
        Err(error) => Err(io_error(error)),
    }
}

fn read_length(reader: &mut impl Read) -> Result<u32, &'static str> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes).map_err(io_error)?;
    Ok(u32::from_le_bytes(bytes))
}

fn write_length(writer: &mut impl Write, length: usize) -> Result<(), &'static str> {
    let length = u32::try_from(length).map_err(|_| "xingshi.migration.package_limit_exceeded")?;
    writer.write_all(&length.to_le_bytes()).map_err(io_error)
}

fn valid_entry_name(name: &str) -> bool {
    matches!(name, INVENTORY_ENTRY | GUIDE_ENTRY)
        || name
            .strip_prefix("materials/")
            .and_then(|name| name.strip_suffix(".bin"))
            .is_some_and(is_sha256)
}

fn safe_label(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.trim() == value
        && !value
            .chars()
            .any(|value| value.is_control() || matches!(value, '/' | '\\' | ':'))
}

fn safe_identifier(value: &str, max_bytes: usize, slash: bool) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-' | b'+')
                || (slash && byte == b'/')
        })
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn io_error(_: io::Error) -> &'static str {
    "xingshi.migration.io_failed"
}

fn zip_error(_: zip::result::ZipError) -> &'static str {
    "xingshi.migration.archive_invalid"
}

pub(crate) fn crypto_error(error: yichen_identity::MigrationCryptoError) -> &'static str {
    use yichen_identity::MigrationCryptoErrorKind;
    match error.kind() {
        MigrationCryptoErrorKind::RootMismatch => "xingshi.migration.identity_mismatch",
        MigrationCryptoErrorKind::ResourceBudgetExceeded => {
            "xingshi.migration.package_limit_exceeded"
        }
        _ => "xingshi.migration.package_authentication_failed",
    }
}

struct BoundedWriter<W> {
    inner: W,
    position: u64,
    length: u64,
    limit: u64,
}

impl<W> BoundedWriter<W> {
    fn new(inner: W, limit: u64) -> Self {
        Self {
            inner,
            position: 0,
            length: 0,
            limit,
        }
    }
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .position
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > self.limit)
        {
            return Err(io::Error::other("migration archive budget exceeded"));
        }
        let written = self.inner.write(bytes)?;
        self.position += written as u64;
        self.length = self.length.max(self.position);
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for BoundedWriter<W> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let absolute = match position {
            SeekFrom::Start(value) => value,
            SeekFrom::Current(value) => self
                .position
                .checked_add_signed(value)
                .ok_or_else(|| io::Error::other("migration seek out of bounds"))?,
            SeekFrom::End(value) => self
                .length
                .checked_add_signed(value)
                .ok_or_else(|| io::Error::other("migration seek out of bounds"))?,
        };
        if absolute > self.limit {
            return Err(io::Error::other("migration seek out of bounds"));
        }
        let actual = self.inner.seek(SeekFrom::Start(absolute))?;
        if actual != absolute {
            return Err(io::Error::other("migration seek mismatch"));
        }
        self.position = actual;
        Ok(self.position)
    }
}

#[cfg(test)]
#[path = "xingshi_migration_package_tests.rs"]
mod tests;
