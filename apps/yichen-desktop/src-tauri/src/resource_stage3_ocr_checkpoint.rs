use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_document_native::MATERIAL_WORKER_MAX_PAGES;
use yichen_resource::RESOURCE_DATABASE_COPY_DIRECTORY;

const CHECKPOINT_SCHEMA_ID: &str = "yichen.resource.stage3_ocr_checkpoint";
const CHECKPOINT_SCHEMA_VERSION: u16 = 1;
const CHECKPOINT_DIRECTORY: &str = ".ocr-work";
const JOURNAL_FILE_NAME: &str = "journal.json";
const JOURNAL_MAX_BYTES: usize = 8 * 1024 * 1024;

static TEMPORARY_ORDINAL: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct OcrCheckpointIdentity {
    pub credential_path: PathBuf,
    pub item_id: String,
    pub source_relative_ref: String,
    pub source_sha256: String,
    pub source_size_bytes: u64,
    pub page_count: u32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct OcrPageExecutionTrace {
    pub engine_id: String,
    pub engine_version: String,
    pub model_revision: Option<String>,
    pub model_digest_sha256: Option<String>,
    pub config_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OcrAssembledCopy {
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub char_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OcrCheckpointErrorKind {
    InvalidRequest,
    SourceChanged,
    PageCountChanged,
    JournalInvalid,
    StorageUnavailable,
    AssembledCopyTooLarge,
    AssembledCopyTooManyCharacters,
    InvalidPageText,
}

#[derive(Debug)]
pub(crate) struct OcrCheckpointError {
    kind: OcrCheckpointErrorKind,
}

impl OcrCheckpointError {
    pub(crate) const fn kind(&self) -> OcrCheckpointErrorKind {
        self.kind
    }
}

#[derive(Debug)]
enum VerifiedArtifactReadError {
    Missing,
    Corrupt,
    StorageUnavailable(OcrCheckpointError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointJournal {
    schema_id: String,
    schema_version: u16,
    item_id: String,
    source_relative_ref: String,
    source_sha256: String,
    source_size_bytes: u64,
    page_count: u32,
    pages: Vec<CheckpointPage>,
    assembled: Option<CheckpointArtifact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointPage {
    page_index: u32,
    file_name: String,
    sha256: String,
    size_bytes: u64,
    char_count: u64,
    execution: CheckpointExecutionTrace,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointExecutionTrace {
    engine_id: String,
    engine_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_digest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    config_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointArtifact {
    relative_ref: String,
    sha256: String,
    size_bytes: u64,
    char_count: u64,
    page_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::enum_variant_names,
    reason = "fault points explicitly name the durable write operation being interrupted"
)]
pub(crate) enum CheckpointFaultPoint {
    PageWrite,
    JournalWrite,
    AssemblyWrite,
}

pub(crate) trait CheckpointFaultInjector: Clone {
    fn check(&self, point: CheckpointFaultPoint) -> io::Result<()>;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NoCheckpointFaults;

impl CheckpointFaultInjector for NoCheckpointFaults {
    fn check(&self, _point: CheckpointFaultPoint) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct OcrCheckpointSession<F = NoCheckpointFaults> {
    copy_directory: PathBuf,
    #[cfg(test)]
    directory: PathBuf,
    pages_directory: PathBuf,
    journal_path: PathBuf,
    journal: CheckpointJournal,
    faults: F,
}

impl OcrCheckpointSession<NoCheckpointFaults> {
    pub(crate) fn open(identity: &OcrCheckpointIdentity) -> Result<Self, OcrCheckpointError> {
        Self::open_with_faults(identity, NoCheckpointFaults)
    }
}

impl<F: CheckpointFaultInjector> OcrCheckpointSession<F> {
    fn open_with_faults(
        identity: &OcrCheckpointIdentity,
        faults: F,
    ) -> Result<Self, OcrCheckpointError> {
        validate_identity(identity)?;
        let mut directory = checkpoint_directory(identity)?;
        let copy_directory = directory
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?
            .to_path_buf();
        ensure_plain_directory(&copy_directory)?;
        let mut pages_directory = ensure_controlled_child_directory(&directory, "pages")?;
        let mut journal_path = directory.join(JOURNAL_FILE_NAME);
        let journal_exists = match fs::symlink_metadata(&journal_path) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(_) => {
                return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
            }
        };
        let journal = if journal_exists {
            match read_journal(&journal_path).and_then(|journal| {
                validate_journal_binding(&journal, identity)?;
                Ok(journal)
            }) {
                Ok(journal) => journal,
                Err(error)
                    if matches!(
                        error.kind(),
                        OcrCheckpointErrorKind::JournalInvalid
                            | OcrCheckpointErrorKind::SourceChanged
                            | OcrCheckpointErrorKind::PageCountChanged
                    ) =>
                {
                    retire_checkpoint_directory(&directory)?;
                    directory = checkpoint_directory(identity)?;
                    pages_directory = ensure_controlled_child_directory(&directory, "pages")?;
                    journal_path = directory.join(JOURNAL_FILE_NAME);
                    let journal = new_journal(identity);
                    write_journal(&journal_path, &journal, &faults)?;
                    journal
                }
                Err(error) => return Err(error),
            }
        } else {
            let journal = new_journal(identity);
            write_journal(&journal_path, &journal, &faults)?;
            journal
        };
        let mut session = Self {
            copy_directory,
            #[cfg(test)]
            directory,
            pages_directory,
            journal_path,
            journal,
            faults,
        };
        session.reconcile_completed_files()?;
        Ok(session)
    }

    pub(crate) fn completed_page(
        &mut self,
        page_index: u32,
    ) -> Result<Option<String>, OcrCheckpointError> {
        self.validate_page_index(page_index)?;
        let Some(position) = self
            .journal
            .pages
            .iter()
            .position(|page| page.page_index == page_index)
        else {
            return Ok(None);
        };
        let record = self.journal.pages[position].clone();
        let page_path = self.pages_directory.join(&record.file_name);
        if let Some(text) = read_checkpoint_page(&page_path, &record)? {
            return Ok(Some(text));
        }
        remove_controlled_file(&page_path)?;
        self.journal.pages.remove(position);
        self.journal.assembled = None;
        self.persist_journal()?;
        Ok(None)
    }

    pub(crate) fn commit_page(
        &mut self,
        page_index: u32,
        text: &str,
        execution: &OcrPageExecutionTrace,
    ) -> Result<String, OcrCheckpointError> {
        self.validate_page_index(page_index)?;
        validate_execution_trace(execution)?;
        if self
            .journal
            .pages
            .iter()
            .any(|page| page.page_index == page_index)
        {
            return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
        }
        let normalized = normalize_ocr_page_text(text)?;
        let file_name = page_file_name(page_index);
        let page_path = self.pages_directory.join(&file_name);
        self.faults
            .check(CheckpointFaultPoint::PageWrite)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        atomic_replace_file(&page_path, normalized.as_bytes())?;
        let bytes = read_bounded(&page_path, normalized.len())?;
        if bytes != normalized.as_bytes() {
            return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
        }
        let record = CheckpointPage {
            page_index,
            file_name,
            sha256: sha256_bytes(&bytes),
            size_bytes: u64::try_from(bytes.len())
                .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?,
            char_count: u64::try_from(normalized.chars().count())
                .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?,
            execution: CheckpointExecutionTrace {
                engine_id: execution.engine_id.clone(),
                engine_version: execution.engine_version.clone(),
                model_revision: execution.model_revision.clone(),
                model_digest_sha256: execution.model_digest_sha256.clone(),
                config_sha256: execution.config_sha256.clone(),
            },
        };
        let mut next = self.journal.clone();
        next.pages.push(record);
        next.pages.sort_by_key(|page| page.page_index);
        next.assembled = None;
        write_journal(&self.journal_path, &next, &self.faults)?;
        self.journal = next;
        Ok(normalized)
    }

    pub(crate) fn assemble(
        &mut self,
        max_bytes: u64,
        max_chars: u64,
        resource_copy_relative_ref: &str,
    ) -> Result<OcrAssembledCopy, OcrCheckpointError> {
        let resource_copy_path =
            resolve_resource_copy_path(&self.copy_directory, resource_copy_relative_ref)?;
        if let Some(artifact) = self.journal.assembled.clone() {
            if artifact.page_count == self.journal.page_count
                && artifact.relative_ref == resource_copy_relative_ref
            {
                enforce_assembly_limits(
                    artifact.size_bytes,
                    artifact.char_count,
                    max_bytes,
                    max_chars,
                )?;
                if let Ok(stats) = inspect_utf8_artifact(&resource_copy_path)
                    && stats.sha256 == artifact.sha256
                    && stats.size_bytes == artifact.size_bytes
                    && stats.char_count == artifact.char_count
                {
                    return Ok(stats);
                }
            }
            self.journal.assembled = None;
            self.persist_journal()?;
        }
        if self.journal.pages.len() != self.journal.page_count as usize {
            return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
        }
        self.faults
            .check(CheckpointFaultPoint::AssemblyWrite)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        let assembled = stream_pages_to_copy(
            &self.pages_directory,
            &self.journal.pages,
            &resource_copy_path,
            max_bytes,
            max_chars,
        )?;
        let mut next = self.journal.clone();
        next.assembled = Some(CheckpointArtifact {
            relative_ref: resource_copy_relative_ref.to_owned(),
            sha256: assembled.sha256.clone(),
            size_bytes: assembled.size_bytes,
            char_count: assembled.char_count,
            page_count: next.page_count,
        });
        write_journal(&self.journal_path, &next, &self.faults)?;
        self.journal = next;
        Ok(assembled)
    }

    fn validate_page_index(&self, page_index: u32) -> Result<(), OcrCheckpointError> {
        if page_index >= self.journal.page_count {
            return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
        }
        Ok(())
    }

    fn persist_journal(&self) -> Result<(), OcrCheckpointError> {
        write_journal(&self.journal_path, &self.journal, &self.faults)
    }

    fn reconcile_completed_files(&mut self) -> Result<(), OcrCheckpointError> {
        validate_journal_shape(&self.journal)?;
        let mut invalid_page_indexes = BTreeSet::new();
        for page in &self.journal.pages {
            let path = self.pages_directory.join(&page.file_name);
            if read_checkpoint_page(&path, page)?.is_none() {
                invalid_page_indexes.insert(page.page_index);
            }
        }

        let mut changed = false;
        if !invalid_page_indexes.is_empty() {
            for page in self
                .journal
                .pages
                .iter()
                .filter(|page| invalid_page_indexes.contains(&page.page_index))
            {
                let path = self.pages_directory.join(&page.file_name);
                remove_controlled_file(&path)?;
            }
            self.journal
                .pages
                .retain(|page| !invalid_page_indexes.contains(&page.page_index));
            changed = true;
        }
        if let Some(artifact) = self.journal.assembled.as_ref() {
            let artifact_path =
                resolve_resource_copy_path(&self.copy_directory, artifact.relative_ref.as_str());
            if artifact.page_count != self.journal.page_count
                || artifact_path
                    .ok()
                    .and_then(|path| inspect_utf8_artifact(&path).ok())
                    .is_none_or(|stats| {
                        stats.sha256 != artifact.sha256
                            || stats.size_bytes != artifact.size_bytes
                            || stats.char_count != artifact.char_count
                    })
            {
                changed = true;
                self.journal.assembled = None;
            }
        }
        if changed {
            self.persist_journal()?;
        }
        Ok(())
    }
}

fn new_journal(identity: &OcrCheckpointIdentity) -> CheckpointJournal {
    CheckpointJournal {
        schema_id: CHECKPOINT_SCHEMA_ID.to_owned(),
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        item_id: identity.item_id.clone(),
        source_relative_ref: identity.source_relative_ref.clone(),
        source_sha256: identity.source_sha256.clone(),
        source_size_bytes: identity.source_size_bytes,
        page_count: identity.page_count,
        pages: Vec::new(),
        assembled: None,
    }
}

fn normalize_ocr_page_text(text: &str) -> Result<String, OcrCheckpointError> {
    let mut normalized = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        let character = if character == '\r' {
            if characters.peek() == Some(&'\n') {
                characters.next();
            }
            '\n'
        } else {
            character
        };
        if character == '\0' || (character.is_control() && !matches!(character, '\n' | '\t')) {
            return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidPageText));
        }
        normalized.push(character);
    }
    Ok(normalized)
}

fn stream_pages_to_copy(
    pages_directory: &Path,
    pages: &[CheckpointPage],
    target: &Path,
    max_bytes: u64,
    max_chars: u64,
) -> Result<OcrAssembledCopy, OcrCheckpointError> {
    validate_replace_target(target)?;
    let temporary = temporary_sibling(target)?;
    let result = (|| {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        let mut writer = BufWriter::new(file);
        let mut digest = Sha256::new();
        let mut total_bytes = 0_u64;
        let mut total_chars = 0_u64;
        for (ordinal, page) in pages.iter().enumerate() {
            if ordinal > 0 {
                write_assembled_chunk(
                    &mut writer,
                    &mut digest,
                    b"\n\n",
                    &mut total_bytes,
                    &mut total_chars,
                    max_bytes,
                    max_chars,
                )?;
            }
            let page_path = pages_directory.join(&page.file_name);
            let metadata = fs::symlink_metadata(&page_path)
                .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
            if !metadata.is_file()
                || metadata_is_link_like(&metadata)
                || metadata.len() != page.size_bytes
            {
                return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
            }
            let mut reader = BufReader::new(
                File::open(&page_path)
                    .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?,
            );
            let mut page_digest = Sha256::new();
            let mut page_bytes = 0_u64;
            let mut page_chars = 0_u64;
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let read = reader
                    .read(&mut buffer)
                    .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
                if read == 0 {
                    break;
                }
                let chunk = &buffer[..read];
                page_digest.update(chunk);
                page_bytes = page_bytes
                    .checked_add(read as u64)
                    .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
                page_chars = page_chars
                    .checked_add(utf8_leading_byte_count(chunk))
                    .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
                write_assembled_chunk(
                    &mut writer,
                    &mut digest,
                    chunk,
                    &mut total_bytes,
                    &mut total_chars,
                    max_bytes,
                    max_chars,
                )?;
            }
            if page_bytes != page.size_bytes
                || page_chars != page.char_count
                || format!("{:x}", page_digest.finalize()) != page.sha256
            {
                return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
            }
        }
        writer
            .flush()
            .and_then(|()| writer.get_ref().sync_all())
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        drop(writer);
        replace_file(&temporary, target)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        Ok(OcrAssembledCopy {
            path: target.to_path_buf(),
            sha256: format!("{:x}", digest.finalize()),
            size_bytes: total_bytes,
            char_count: total_chars,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn write_assembled_chunk(
    writer: &mut BufWriter<File>,
    digest: &mut Sha256,
    bytes: &[u8],
    total_bytes: &mut u64,
    total_chars: &mut u64,
    max_bytes: u64,
    max_chars: u64,
) -> Result<(), OcrCheckpointError> {
    let next_bytes = total_bytes
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::AssembledCopyTooLarge))?;
    let next_chars = total_chars
        .checked_add(utf8_leading_byte_count(bytes))
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::AssembledCopyTooManyCharacters))?;
    enforce_assembly_limits(next_bytes, next_chars, max_bytes, max_chars)?;
    writer
        .write_all(bytes)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    digest.update(bytes);
    *total_bytes = next_bytes;
    *total_chars = next_chars;
    Ok(())
}

fn inspect_utf8_artifact(path: &Path) -> Result<OcrAssembledCopy, OcrCheckpointError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    if !metadata.is_file() || metadata_is_link_like(&metadata) {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    let mut reader = BufReader::new(
        File::open(path)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?,
    );
    let mut digest = Sha256::new();
    let mut size_bytes = 0_u64;
    let mut char_count = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        if read == 0 {
            break;
        }
        let bytes = &buffer[..read];
        digest.update(bytes);
        size_bytes = size_bytes
            .checked_add(read as u64)
            .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        char_count = char_count
            .checked_add(utf8_leading_byte_count(bytes))
            .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    }
    if size_bytes != metadata.len() {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    Ok(OcrAssembledCopy {
        path: path.to_path_buf(),
        sha256: format!("{:x}", digest.finalize()),
        size_bytes,
        char_count,
    })
}

fn enforce_assembly_limits(
    size_bytes: u64,
    char_count: u64,
    max_bytes: u64,
    max_chars: u64,
) -> Result<(), OcrCheckpointError> {
    if max_bytes == 0 || size_bytes > max_bytes {
        return Err(checkpoint_error(
            OcrCheckpointErrorKind::AssembledCopyTooLarge,
        ));
    }
    if max_chars == 0 || char_count > max_chars {
        return Err(checkpoint_error(
            OcrCheckpointErrorKind::AssembledCopyTooManyCharacters,
        ));
    }
    Ok(())
}

fn utf8_leading_byte_count(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .filter(|byte| **byte & 0b1100_0000 != 0b1000_0000)
        .count() as u64
}

pub(crate) fn retire_ocr_checkpoint(
    identity: &OcrCheckpointIdentity,
) -> Result<(), OcrCheckpointError> {
    validate_identity(identity)?;
    let root = identity
        .credential_path
        .parent()
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::InvalidRequest))?
        .canonicalize()
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    let relative = Path::new(RESOURCE_DATABASE_COPY_DIRECTORY)
        .join(CHECKPOINT_DIRECTORY)
        .join(checkpoint_directory_name(identity));
    let Some(directory) = resolve_existing_plain_directory(root, &relative)? else {
        return Ok(());
    };
    retire_checkpoint_directory(&directory)
}

pub(crate) fn retire_ocr_checkpoints_for_source(
    credential_path: &Path,
    item_id: &str,
    source_relative_ref: &str,
    source_sha256: &str,
) -> Result<(), OcrCheckpointError> {
    if !credential_path.is_absolute()
        || item_id.trim().is_empty()
        || item_id.len() > 512
        || item_id.chars().any(char::is_control)
        || !is_portable_relative_ref(source_relative_ref)
        || !is_sha256(source_sha256)
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
    }
    let Some(root) = existing_checkpoint_root(credential_path)? else {
        return Ok(());
    };
    let mut matches = Vec::new();
    for entry in fs::read_dir(&root)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?
    {
        let entry =
            entry.map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_checkpoint_directory_name(&name) {
            continue;
        }
        let directory = entry.path();
        if ensure_plain_directory(&directory).is_err() {
            continue;
        }
        let Ok(journal) = read_journal(&directory.join(JOURNAL_FILE_NAME)) else {
            continue;
        };
        if validate_journal_shape(&journal).is_err() {
            continue;
        }
        if journal.item_id == item_id
            && journal.source_relative_ref == source_relative_ref
            && journal.source_sha256 == source_sha256
        {
            matches.push(directory);
        }
    }
    for directory in matches {
        retire_checkpoint_directory(&directory)?;
    }
    Ok(())
}

fn retire_checkpoint_directory(directory: &Path) -> Result<(), OcrCheckpointError> {
    ensure_plain_directory(directory)?;
    let parent = directory
        .parent()
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    ensure_plain_directory(parent)?;
    let name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    if !is_checkpoint_directory_name(name) {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    let retired = directory.with_file_name(format!(
        "{name}.retired-{}-{}",
        std::process::id(),
        TEMPORARY_ORDINAL.fetch_add(1, Ordering::Relaxed)
    ));
    fs::rename(directory, &retired)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    let _ = remove_retired_checkpoint_tree(&retired);
    Ok(())
}

fn existing_checkpoint_root(credential_path: &Path) -> Result<Option<PathBuf>, OcrCheckpointError> {
    let root = credential_path
        .parent()
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::InvalidRequest))?
        .canonicalize()
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    resolve_existing_plain_directory(
        root,
        &Path::new(RESOURCE_DATABASE_COPY_DIRECTORY).join(CHECKPOINT_DIRECTORY),
    )
}

fn validate_identity(identity: &OcrCheckpointIdentity) -> Result<(), OcrCheckpointError> {
    if !identity.credential_path.is_absolute()
        || identity.item_id.trim().is_empty()
        || identity.item_id.len() > 512
        || identity.item_id.chars().any(char::is_control)
        || !is_portable_relative_ref(&identity.source_relative_ref)
        || !is_sha256(&identity.source_sha256)
        || identity.source_size_bytes == 0
        || identity.page_count == 0
        || identity.page_count > MATERIAL_WORKER_MAX_PAGES
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
    }
    Ok(())
}

fn validate_execution_trace(trace: &OcrPageExecutionTrace) -> Result<(), OcrCheckpointError> {
    if trace.engine_id.trim().is_empty()
        || trace.engine_id.len() > 256
        || trace.engine_version.trim().is_empty()
        || trace.engine_version.len() > 256
        || trace
            .model_revision
            .as_ref()
            .is_some_and(|value| value.len() > 512)
        || trace
            .model_digest_sha256
            .as_ref()
            .is_some_and(|value| !is_sha256(value))
        || trace
            .config_sha256
            .as_ref()
            .is_some_and(|value| !is_sha256(value))
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
    }
    Ok(())
}

fn validate_journal_binding(
    journal: &CheckpointJournal,
    identity: &OcrCheckpointIdentity,
) -> Result<(), OcrCheckpointError> {
    if journal.schema_id != CHECKPOINT_SCHEMA_ID
        || journal.schema_version != CHECKPOINT_SCHEMA_VERSION
        || journal.item_id != identity.item_id
        || journal.source_relative_ref != identity.source_relative_ref
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
    }
    if journal.source_sha256 != identity.source_sha256 {
        return Err(checkpoint_error(OcrCheckpointErrorKind::SourceChanged));
    }
    if journal.page_count != identity.page_count {
        return Err(checkpoint_error(OcrCheckpointErrorKind::PageCountChanged));
    }
    validate_journal_shape(journal)
}

fn validate_journal_shape(journal: &CheckpointJournal) -> Result<(), OcrCheckpointError> {
    if journal.item_id.trim().is_empty()
        || journal.item_id.len() > 512
        || journal.item_id.chars().any(char::is_control)
        || !is_portable_relative_ref(&journal.source_relative_ref)
        || !is_sha256(&journal.source_sha256)
        || journal.source_size_bytes == 0
        || journal.page_count == 0
        || journal.page_count > MATERIAL_WORKER_MAX_PAGES
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
    }
    let mut indexes = BTreeSet::new();
    let mut previous_index = None;
    for page in &journal.pages {
        if page.page_index >= journal.page_count
            || !indexes.insert(page.page_index)
            || previous_index.is_some_and(|previous| page.page_index <= previous)
            || page.file_name != page_file_name(page.page_index)
            || !is_sha256(&page.sha256)
            || page.char_count > page.size_bytes
            || page.execution.engine_id.trim().is_empty()
            || page.execution.engine_id.len() > 256
            || page.execution.engine_version.trim().is_empty()
            || page.execution.engine_version.len() > 256
            || page
                .execution
                .model_revision
                .as_ref()
                .is_some_and(|value| value.len() > 512)
            || page
                .execution
                .model_digest_sha256
                .as_ref()
                .is_some_and(|value| !is_sha256(value))
            || page
                .execution
                .config_sha256
                .as_ref()
                .is_some_and(|value| !is_sha256(value))
        {
            return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
        }
        previous_index = Some(page.page_index);
    }
    if let Some(artifact) = &journal.assembled
        && (!is_resource_copy_relative_ref(&artifact.relative_ref)
            || artifact.page_count != journal.page_count
            || !is_sha256(&artifact.sha256)
            || artifact.char_count > artifact.size_bytes)
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
    }
    Ok(())
}

fn read_journal(path: &Path) -> Result<CheckpointJournal, OcrCheckpointError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    if !metadata.is_file() || metadata_is_link_like(&metadata) {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    if metadata.len() > JOURNAL_MAX_BYTES as u64 {
        return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?
        .take((JOURNAL_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    if bytes.len() > JOURNAL_MAX_BYTES {
        return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::JournalInvalid))
}

fn write_journal<F: CheckpointFaultInjector>(
    path: &Path,
    journal: &CheckpointJournal,
    faults: &F,
) -> Result<(), OcrCheckpointError> {
    validate_journal_shape(journal)?;
    let bytes = serde_json::to_vec_pretty(journal)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::JournalInvalid))?;
    if bytes.len() > JOURNAL_MAX_BYTES {
        return Err(checkpoint_error(OcrCheckpointErrorKind::JournalInvalid));
    }
    faults
        .check(CheckpointFaultPoint::JournalWrite)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    atomic_replace_file(path, &bytes)?;
    let persisted = read_bounded(path, JOURNAL_MAX_BYTES)?;
    if persisted != bytes {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    Ok(())
}

fn checkpoint_directory(identity: &OcrCheckpointIdentity) -> Result<PathBuf, OcrCheckpointError> {
    let root = identity
        .credential_path
        .parent()
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::InvalidRequest))?
        .canonicalize()
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    let copy_directory = ensure_relative_directory(&root, RESOURCE_DATABASE_COPY_DIRECTORY)?;
    let checkpoint_root = ensure_controlled_child_directory(&copy_directory, CHECKPOINT_DIRECTORY)?;
    let directory_name = checkpoint_directory_name(identity);
    ensure_controlled_child_directory(&checkpoint_root, &directory_name)
}

fn resolve_existing_plain_directory(
    mut current: PathBuf,
    relative: &Path,
) -> Result<Option<PathBuf>, OcrCheckpointError> {
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata_is_link_like(&metadata) => {}
            Ok(_) => {
                return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
            }
        }
    }
    Ok(Some(current))
}

fn resolve_resource_copy_path(
    copy_directory: &Path,
    relative_ref: &str,
) -> Result<PathBuf, OcrCheckpointError> {
    let relative = Path::new(relative_ref);
    if !is_resource_copy_relative_ref(relative_ref) {
        return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
    }
    ensure_plain_directory(copy_directory)?;
    Ok(copy_directory.join(
        relative
            .file_name()
            .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::InvalidRequest))?,
    ))
}

fn is_resource_copy_relative_ref(relative_ref: &str) -> bool {
    let relative = Path::new(relative_ref);
    !relative_ref.is_empty()
        && !relative_ref.contains('\\')
        && !relative.is_absolute()
        && relative.parent() == Some(Path::new(RESOURCE_DATABASE_COPY_DIRECTORY))
        && relative
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        && relative
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("item-") && !name.chars().any(char::is_control))
}

fn checkpoint_directory_name(identity: &OcrCheckpointIdentity) -> String {
    let binding = format!(
        "{}\0{}\0{}\0{}",
        identity.item_id, identity.source_relative_ref, identity.source_sha256, identity.page_count
    );
    format!("checkpoint-{}", sha256_bytes(binding.as_bytes()))
}

fn is_checkpoint_directory_name(name: &str) -> bool {
    name.strip_prefix("checkpoint-").is_some_and(is_sha256)
}

fn ensure_relative_directory(root: &Path, relative: &str) -> Result<PathBuf, OcrCheckpointError> {
    let mut current = root.to_path_buf();
    for component in Path::new(relative).components() {
        let Component::Normal(name) = component else {
            return Err(checkpoint_error(OcrCheckpointErrorKind::InvalidRequest));
        };
        current = ensure_controlled_child_directory(&current, name)?;
    }
    Ok(current)
}

fn ensure_controlled_child_directory(
    parent: &Path,
    child: impl AsRef<Path>,
) -> Result<PathBuf, OcrCheckpointError> {
    ensure_plain_directory(parent)?;
    let path = parent.join(child);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() && !metadata_is_link_like(&metadata) => Ok(path),
        Ok(_) => Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&path)
                .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
            ensure_plain_directory(&path)?;
            Ok(path)
        }
        Err(_) => Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable)),
    }
}

fn ensure_plain_directory(path: &Path) -> Result<(), OcrCheckpointError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    if !metadata.is_dir() || metadata_is_link_like(&metadata) {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    Ok(())
}

fn atomic_replace_file(path: &Path, bytes: &[u8]) -> Result<(), OcrCheckpointError> {
    validate_replace_target(path)?;
    let temporary = temporary_sibling(path)?;
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        drop(file);
        replace_file(&temporary, path)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn validate_replace_target(path: &Path) -> Result<(), OcrCheckpointError> {
    let parent = path
        .parent()
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    ensure_plain_directory(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {}
        Ok(_) => return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable)),
    }
    Ok(())
}

fn temporary_sibling(path: &Path) -> Result<PathBuf, OcrCheckpointError> {
    let parent = path
        .parent()
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    Ok(parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        TEMPORARY_ORDINAL.fetch_add(1, Ordering::Relaxed)
    )))
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    yichen_webview_native::durable_move(source, target, true)
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)?;
    if let Some(parent) = target.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn read_verified_artifact(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<Vec<u8>, VerifiedArtifactReadError> {
    let parent = path.parent().ok_or_else(|| {
        VerifiedArtifactReadError::StorageUnavailable(checkpoint_error(
            OcrCheckpointErrorKind::StorageUnavailable,
        ))
    })?;
    ensure_plain_directory(parent).map_err(VerifiedArtifactReadError::StorageUnavailable)?;
    usize::try_from(expected_size).map_err(|_| {
        VerifiedArtifactReadError::StorageUnavailable(checkpoint_error(
            OcrCheckpointErrorKind::StorageUnavailable,
        ))
    })?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(classify_missing_artifact(parent));
        }
        Err(_) => {
            return Err(VerifiedArtifactReadError::StorageUnavailable(
                checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable),
            ));
        }
    };
    if !metadata.is_file() || metadata_is_link_like(&metadata) {
        return Err(VerifiedArtifactReadError::StorageUnavailable(
            checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable),
        ));
    }
    if metadata.len() != expected_size {
        return Err(VerifiedArtifactReadError::Corrupt);
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(classify_missing_artifact(parent));
        }
        Err(_) => {
            return Err(VerifiedArtifactReadError::StorageUnavailable(
                checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable),
            ));
        }
    };
    if bytes.len() as u64 != expected_size || sha256_bytes(&bytes) != expected_sha256 {
        return Err(VerifiedArtifactReadError::Corrupt);
    }
    Ok(bytes)
}

fn classify_missing_artifact(parent: &Path) -> VerifiedArtifactReadError {
    match ensure_plain_directory(parent) {
        Ok(()) => VerifiedArtifactReadError::Missing,
        Err(error) => VerifiedArtifactReadError::StorageUnavailable(error),
    }
}

fn read_checkpoint_page(
    path: &Path,
    page: &CheckpointPage,
) -> Result<Option<String>, OcrCheckpointError> {
    let bytes = match read_verified_artifact(path, page.size_bytes, &page.sha256) {
        Ok(bytes) => bytes,
        Err(VerifiedArtifactReadError::Missing | VerifiedArtifactReadError::Corrupt) => {
            return Ok(None);
        }
        Err(VerifiedArtifactReadError::StorageUnavailable(error)) => return Err(error),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    if text.chars().count() as u64 != page.char_count {
        return Ok(None);
    }
    Ok(Some(text))
}

fn read_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, OcrCheckpointError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    if !metadata.is_file() || metadata_is_link_like(&metadata) || metadata.len() > max_bytes as u64
    {
        return Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable));
    }
    fs::read(path).map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))
}

fn remove_controlled_file(path: &Path) -> Result<(), OcrCheckpointError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {
            fs::remove_file(path)
                .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))
        }
        Ok(_) => Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable)),
    }
}

fn remove_retired_checkpoint_tree(path: &Path) -> Result<(), OcrCheckpointError> {
    ensure_plain_directory(path)?;
    let pages = path.join("pages");
    if pages.exists() {
        ensure_plain_directory(&pages)?;
        for entry in fs::read_dir(&pages)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?
        {
            let entry =
                entry.map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
            remove_controlled_file(&entry.path())?;
        }
        fs::remove_dir(&pages)
            .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
    }
    for entry in fs::read_dir(path)
        .map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?
    {
        let entry =
            entry.map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))?;
        remove_controlled_file(&entry.path())?;
    }
    fs::remove_dir(path).map_err(|_| checkpoint_error(OcrCheckpointErrorKind::StorageUnavailable))
}

fn page_file_name(page_index: u32) -> String {
    format!("page_{:06}.txt", page_index + 1)
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn is_portable_relative_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4_096
        && !value.contains('\\')
        && !Path::new(value).is_absolute()
        && Path::new(value)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn checkpoint_error(kind: OcrCheckpointErrorKind) -> OcrCheckpointError {
    OcrCheckpointError { kind }
}

#[cfg(windows)]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct TestFaults {
        remaining: Arc<Mutex<BTreeMap<String, usize>>>,
    }

    impl TestFaults {
        fn arm(&self, point: CheckpointFaultPoint) {
            self.remaining
                .lock()
                .expect("fault registry")
                .insert(format!("{point:?}"), 1);
        }
    }

    impl CheckpointFaultInjector for TestFaults {
        fn check(&self, point: CheckpointFaultPoint) -> io::Result<()> {
            let key = format!("{point:?}");
            let mut remaining = self.remaining.lock().expect("fault registry");
            if let Some(count) = remaining.get_mut(&key)
                && *count > 0
            {
                *count -= 1;
                return Err(io::Error::other("injected checkpoint fault"));
            }
            Ok(())
        }
    }

    struct Fixture {
        root: PathBuf,
        identity: OcrCheckpointIdentity,
    }

    impl Fixture {
        fn new(page_count: u32) -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-stage3-ocr-checkpoint-{}-{}",
                std::process::id(),
                TEMPORARY_ORDINAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).expect("fixture root");
            let credential_path = root.join("fixture.ycr");
            fs::write(&credential_path, b"fixture").expect("fixture credential");
            Self {
                root,
                identity: OcrCheckpointIdentity {
                    credential_path,
                    item_id: "resource-item-fixture".to_owned(),
                    source_relative_ref: "fixture.pdf".to_owned(),
                    source_sha256: "a".repeat(64),
                    source_size_bytes: 1024,
                    page_count,
                },
            }
        }

        fn trace(engine_id: &str) -> OcrPageExecutionTrace {
            OcrPageExecutionTrace {
                engine_id: engine_id.to_owned(),
                engine_version: "1.0.0".to_owned(),
                model_revision: Some("fixture".to_owned()),
                model_digest_sha256: Some("b".repeat(64)),
                config_sha256: Some("c".repeat(64)),
            }
        }

        fn copy_ref(name: &str) -> String {
            format!("{RESOURCE_DATABASE_COPY_DIRECTORY}/item-{name}.md")
        }

        fn copy_path(&self, relative_ref: &str) -> PathBuf {
            self.root.join(relative_ref)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn assert_misbound_journal_is_replaced(mutate: impl FnOnce(&mut CheckpointJournal)) {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "stale page", &Fixture::trace("engine-a"))
            .expect("commit stale page");
        let journal_path = session.journal_path.clone();
        drop(session);

        let mut journal = read_journal(&journal_path).expect("read journal");
        mutate(&mut journal);
        write_journal(&journal_path, &journal, &NoCheckpointFaults)
            .expect("write misbound journal");

        let mut recovered = OcrCheckpointSession::open(&fixture.identity).expect("recover");
        assert_eq!(recovered.completed_page(0).expect("fresh page"), None);
        assert!(recovered.journal.pages.is_empty());
        assert_eq!(recovered.journal.item_id, fixture.identity.item_id);
        assert_eq!(
            recovered.journal.source_sha256,
            fixture.identity.source_sha256
        );
        assert_eq!(recovered.journal.page_count, fixture.identity.page_count);
        assert!(
            fs::read_dir(&recovered.pages_directory)
                .expect("fresh pages directory")
                .next()
                .is_none()
        );
    }

    #[test]
    fn cancelled_session_preserves_validated_pages_for_resume() {
        let fixture = Fixture::new(2);
        {
            let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
            session
                .commit_page(0, "first page", &Fixture::trace("engine-a"))
                .expect("commit first page");
        }
        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(
            resumed.completed_page(0).expect("read page").as_deref(),
            Some("first page")
        );
        assert_eq!(resumed.completed_page(1).expect("missing page"), None);
    }

    #[test]
    fn engine_change_does_not_block_page_resume() {
        let fixture = Fixture::new(2);
        let mut first = OcrCheckpointSession::open(&fixture.identity).expect("open");
        first
            .commit_page(0, "old engine page", &Fixture::trace("engine-a"))
            .expect("commit old engine page");
        drop(first);

        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(
            resumed.completed_page(0).expect("old page"),
            Some("old engine page".to_owned())
        );
        resumed
            .commit_page(1, "new engine page", &Fixture::trace("engine-b"))
            .expect("commit new engine page");
        let copy_ref = Fixture::copy_ref("engine-change");
        let assembled = resumed.assemble(1024, 1024, &copy_ref).expect("assemble");
        assert_eq!(
            fs::read(assembled.path).expect("read assembled copy"),
            b"old engine page\n\nnew engine page"
        );
    }

    #[test]
    fn source_change_uses_a_distinct_fresh_checkpoint() {
        let fixture = Fixture::new(1);
        let mut first = OcrCheckpointSession::open(&fixture.identity).expect("open");
        first
            .commit_page(0, "old source", &Fixture::trace("engine-a"))
            .expect("commit old source");
        drop(first);

        let mut changed = fixture.identity.clone();
        changed.source_sha256 = "d".repeat(64);
        changed.source_size_bytes += 1;
        let mut fresh = OcrCheckpointSession::open(&changed).expect("fresh source checkpoint");
        assert_eq!(fresh.completed_page(0).expect("fresh page"), None);

        let mut original =
            OcrCheckpointSession::open(&fixture.identity).expect("old source resume");
        assert_eq!(
            original.completed_page(0).expect("old page"),
            Some("old source".to_owned())
        );
    }

    #[test]
    fn corrupt_journal_is_isolated_and_replaced_with_a_fresh_checkpoint() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "stale page", &Fixture::trace("engine-a"))
            .expect("commit stale page");
        let journal_path = session.journal_path.clone();
        drop(session);
        fs::write(&journal_path, b"{not-json").expect("corrupt journal");

        let mut recovered = OcrCheckpointSession::open(&fixture.identity).expect("recover");
        assert_eq!(recovered.completed_page(0).expect("fresh page"), None);
        assert!(recovered.journal.pages.is_empty());
        assert!(
            fs::read_dir(&recovered.pages_directory)
                .expect("fresh pages directory")
                .next()
                .is_none()
        );
        validate_journal_binding(&recovered.journal, &fixture.identity)
            .expect("fresh journal binding");
    }

    #[test]
    fn misbound_journals_are_isolated_and_replaced() {
        assert_misbound_journal_is_replaced(|journal| {
            journal.item_id = "resource-item-other".to_owned();
        });
        assert_misbound_journal_is_replaced(|journal| {
            journal.source_sha256 = "d".repeat(64);
        });
        assert_misbound_journal_is_replaced(|journal| {
            journal.page_count += 1;
        });
    }

    #[test]
    fn oversized_plain_journal_is_invalid_and_replaced() {
        let fixture = Fixture::new(1);
        let session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        let journal_path = session.journal_path.clone();
        drop(session);
        let file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&journal_path)
            .expect("open journal for resize");
        file.set_len(JOURNAL_MAX_BYTES as u64 + 1)
            .expect("oversize journal");
        drop(file);
        assert_eq!(
            read_journal(&journal_path)
                .expect_err("oversized journal")
                .kind(),
            OcrCheckpointErrorKind::JournalInvalid
        );

        let recovered = OcrCheckpointSession::open(&fixture.identity).expect("recover");
        assert!(recovered.journal.pages.is_empty());
        validate_journal_binding(&recovered.journal, &fixture.identity)
            .expect("fresh journal binding");
    }

    #[test]
    fn non_file_journal_remains_a_storage_error() {
        let fixture = Fixture::new(1);
        let session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        let journal_path = session.journal_path.clone();
        drop(session);
        fs::remove_file(&journal_path).expect("remove journal");
        fs::create_dir(&journal_path).expect("replace journal with directory");

        let error = match OcrCheckpointSession::open(&fixture.identity) {
            Ok(_) => panic!("directory journal must not be recovered"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), OcrCheckpointErrorKind::StorageUnavailable);
        assert!(journal_path.is_dir());
    }

    #[test]
    fn corrupt_page_is_not_skipped() {
        let fixture = Fixture::new(1);
        let mut first = OcrCheckpointSession::open(&fixture.identity).expect("open");
        first
            .commit_page(0, "valid page", &Fixture::trace("engine-a"))
            .expect("commit");
        let page_path = first.pages_directory.join(page_file_name(0));
        drop(first);
        fs::write(page_path, b"corrupt").expect("corrupt page");

        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(resumed.completed_page(0).expect("invalidated page"), None);
        resumed
            .commit_page(0, "repaired page", &Fixture::trace("engine-b"))
            .expect("repair page");
    }

    #[test]
    fn missing_page_is_removed_from_the_journal_and_can_be_rebuilt() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "first page", &Fixture::trace("engine-a"))
            .expect("commit");
        let page_path = session.pages_directory.join(page_file_name(0));
        fs::remove_file(&page_path).expect("remove completed page");

        assert_eq!(
            session.completed_page(0).expect("invalidate missing page"),
            None
        );
        assert!(session.journal.pages.is_empty());
        assert!(
            read_journal(&session.journal_path)
                .expect("persisted journal")
                .pages
                .is_empty()
        );

        session
            .commit_page(0, "rebuilt page", &Fixture::trace("engine-b"))
            .expect("rebuild");
        assert_eq!(
            session.completed_page(0).expect("rebuilt page"),
            Some("rebuilt page".to_owned())
        );
    }

    #[test]
    fn completed_page_propagates_non_file_storage_error_without_mutation() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "page", &Fixture::trace("engine-a"))
            .expect("commit");
        let page_path = session.pages_directory.join(page_file_name(0));
        fs::remove_file(&page_path).expect("remove page");
        fs::create_dir(&page_path).expect("replace page with directory");

        assert_eq!(
            session
                .completed_page(0)
                .expect_err("directory must be a storage error")
                .kind(),
            OcrCheckpointErrorKind::StorageUnavailable
        );
        assert_eq!(session.journal.pages.len(), 1);
        assert_eq!(
            read_journal(&session.journal_path)
                .expect("journal remains readable")
                .pages
                .len(),
            1
        );
        assert!(page_path.is_dir());
    }

    #[test]
    fn completed_page_does_not_treat_a_missing_pages_boundary_as_a_missing_page() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "page", &Fixture::trace("engine-a"))
            .expect("commit");
        let page_path = session.pages_directory.join(page_file_name(0));
        fs::remove_file(&page_path).expect("remove page");
        fs::remove_dir(&session.pages_directory).expect("remove pages boundary");

        assert_eq!(
            session
                .completed_page(0)
                .expect_err("missing pages boundary must be a storage error")
                .kind(),
            OcrCheckpointErrorKind::StorageUnavailable
        );
        assert_eq!(session.journal.pages.len(), 1);
        assert_eq!(
            read_journal(&session.journal_path)
                .expect("journal remains readable")
                .pages
                .len(),
            1
        );
    }

    #[test]
    fn reconciliation_propagates_non_file_storage_error_without_mutation() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "page", &Fixture::trace("engine-a"))
            .expect("commit");
        let page_path = session.pages_directory.join(page_file_name(0));
        let journal_path = session.journal_path.clone();
        drop(session);
        fs::remove_file(&page_path).expect("remove page");
        fs::create_dir(&page_path).expect("replace page with directory");

        let error = match OcrCheckpointSession::open(&fixture.identity) {
            Ok(_) => panic!("directory page must not be reconciled as missing"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), OcrCheckpointErrorKind::StorageUnavailable);
        assert_eq!(
            read_journal(&journal_path)
                .expect("journal remains readable")
                .pages
                .len(),
            1
        );
        assert!(page_path.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn reconciliation_propagates_locked_page_open_error_and_later_resumes() {
        use std::os::windows::fs::OpenOptionsExt;

        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "page", &Fixture::trace("engine-a"))
            .expect("commit");
        let page_path = session.pages_directory.join(page_file_name(0));
        let journal_path = session.journal_path.clone();
        drop(session);

        let lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&page_path)
            .expect("exclusive page handle");
        let error = match OcrCheckpointSession::open(&fixture.identity) {
            Ok(_) => panic!("locked page must remain a storage error"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), OcrCheckpointErrorKind::StorageUnavailable);
        assert_eq!(
            read_journal(&journal_path)
                .expect("journal remains readable")
                .pages
                .len(),
            1
        );
        assert!(page_path.is_file());
        drop(lock);

        let mut resumed =
            OcrCheckpointSession::open(&fixture.identity).expect("resume after unlock");
        assert_eq!(
            resumed.completed_page(0).expect("completed page"),
            Some("page".to_owned())
        );
    }

    #[test]
    fn page_write_failure_never_marks_page_complete() {
        let fixture = Fixture::new(1);
        let faults = TestFaults::default();
        let mut session = OcrCheckpointSession::open_with_faults(&fixture.identity, faults.clone())
            .expect("open");
        faults.arm(CheckpointFaultPoint::PageWrite);
        assert_eq!(
            session
                .commit_page(0, "page", &Fixture::trace("engine-a"))
                .expect_err("page write failure")
                .kind(),
            OcrCheckpointErrorKind::StorageUnavailable
        );
        drop(session);
        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(resumed.completed_page(0).expect("not complete"), None);
    }

    #[test]
    fn journal_write_failure_leaves_page_uncommitted_and_recoverable() {
        let fixture = Fixture::new(1);
        let faults = TestFaults::default();
        let mut session = OcrCheckpointSession::open_with_faults(&fixture.identity, faults.clone())
            .expect("open");
        faults.arm(CheckpointFaultPoint::JournalWrite);
        assert_eq!(
            session
                .commit_page(0, "orphan page", &Fixture::trace("engine-a"))
                .expect_err("journal failure")
                .kind(),
            OcrCheckpointErrorKind::StorageUnavailable
        );
        drop(session);
        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(resumed.completed_page(0).expect("not committed"), None);
        resumed
            .commit_page(0, "retried page", &Fixture::trace("engine-b"))
            .expect("retry");
    }

    #[test]
    fn assembly_failure_preserves_pages_and_resume_reuses_them() {
        let fixture = Fixture::new(2);
        let faults = TestFaults::default();
        let mut session = OcrCheckpointSession::open_with_faults(&fixture.identity, faults.clone())
            .expect("open");
        session
            .commit_page(0, "one", &Fixture::trace("engine-a"))
            .expect("page one");
        session
            .commit_page(1, "two", &Fixture::trace("engine-a"))
            .expect("page two");
        faults.arm(CheckpointFaultPoint::AssemblyWrite);
        let copy_ref = Fixture::copy_ref("assembly-resume");
        assert_eq!(
            session
                .assemble(1024, 1024, &copy_ref)
                .expect_err("assembly failure")
                .kind(),
            OcrCheckpointErrorKind::StorageUnavailable
        );
        drop(session);

        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(
            resumed.completed_page(0).expect("page one"),
            Some("one".to_owned())
        );
        assert_eq!(
            resumed.completed_page(1).expect("page two"),
            Some("two".to_owned())
        );
        let assembled = resumed.assemble(1024, 1024, &copy_ref).expect("assemble");
        assert_eq!(
            fs::read(assembled.path).expect("read assembled copy"),
            b"one\n\ntwo"
        );
    }

    #[test]
    fn assembly_limit_failure_preserves_pages_for_merge_only_retry() {
        let fixture = Fixture::new(2);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "first", &Fixture::trace("engine-a"))
            .expect("page one");
        session
            .commit_page(1, "second", &Fixture::trace("engine-a"))
            .expect("page two");
        let copy_ref = Fixture::copy_ref("limit-retry");
        assert_eq!(
            session
                .assemble(8, 1024, &copy_ref)
                .expect_err("byte limit")
                .kind(),
            OcrCheckpointErrorKind::AssembledCopyTooLarge
        );
        assert!(!fixture.copy_path(&copy_ref).exists());
        drop(session);

        let mut resumed = OcrCheckpointSession::open(&fixture.identity).expect("resume");
        assert_eq!(
            resumed.completed_page(0).expect("page one"),
            Some("first".to_owned())
        );
        assert_eq!(
            resumed.completed_page(1).expect("page two"),
            Some("second".to_owned())
        );
        let assembled = resumed
            .assemble(1024, 1024, &copy_ref)
            .expect("retry merge");
        assert_eq!(
            fs::read(assembled.path).expect("read assembled copy"),
            b"first\n\nsecond"
        );
    }

    #[test]
    fn assembly_character_limit_is_distinct_and_does_not_publish_partial_copy() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "中文内容", &Fixture::trace("engine-a"))
            .expect("page");
        let copy_ref = Fixture::copy_ref("character-limit");
        assert_eq!(
            session
                .assemble(1024, 3, &copy_ref)
                .expect_err("character limit")
                .kind(),
            OcrCheckpointErrorKind::AssembledCopyTooManyCharacters
        );
        assert!(!fixture.copy_path(&copy_ref).exists());
    }

    #[test]
    fn successful_retirement_removes_active_checkpoint_without_touching_package() {
        let fixture = Fixture::new(1);
        let mut session = OcrCheckpointSession::open(&fixture.identity).expect("open");
        session
            .commit_page(0, "done", &Fixture::trace("engine-a"))
            .expect("page");
        session
            .assemble(1024, 1024, &Fixture::copy_ref("retirement"))
            .expect("assemble");
        let directory = session.directory.clone();
        drop(session);

        retire_ocr_checkpoint(&fixture.identity).expect("retire");
        assert!(!directory.exists());
        assert!(fixture.identity.credential_path.is_file());
    }

    #[test]
    fn source_retirement_removes_all_page_count_variants_but_not_other_sources() {
        let fixture = Fixture::new(1);
        let mut one = OcrCheckpointSession::open(&fixture.identity).expect("one-page checkpoint");
        one.commit_page(0, "one", &Fixture::trace("engine-a"))
            .expect("one page");
        let one_directory = one.directory.clone();
        drop(one);

        let mut two_identity = fixture.identity.clone();
        two_identity.page_count = 2;
        let two = OcrCheckpointSession::open(&two_identity).expect("two-page checkpoint");
        let two_directory = two.directory.clone();
        drop(two);

        let mut other_identity = fixture.identity.clone();
        other_identity.source_sha256 = "d".repeat(64);
        let other = OcrCheckpointSession::open(&other_identity).expect("other source checkpoint");
        let other_directory = other.directory.clone();
        drop(other);

        retire_ocr_checkpoints_for_source(
            &fixture.identity.credential_path,
            &fixture.identity.item_id,
            &fixture.identity.source_relative_ref,
            &fixture.identity.source_sha256,
        )
        .expect("retire matching source");
        assert!(!one_directory.exists());
        assert!(!two_directory.exists());
        assert!(other_directory.exists());
    }

    #[test]
    fn corrupt_unrelated_checkpoint_does_not_block_source_retirement() {
        let fixture = Fixture::new(1);
        let session = OcrCheckpointSession::open(&fixture.identity).expect("checkpoint");
        let directory = session.directory.clone();
        let checkpoint_root = directory.parent().expect("checkpoint root").to_path_buf();
        drop(session);
        let corrupt = checkpoint_root.join(format!("checkpoint-{}", "e".repeat(64)));
        fs::create_dir(&corrupt).expect("corrupt checkpoint directory");
        fs::write(corrupt.join(JOURNAL_FILE_NAME), b"not-json").expect("corrupt journal");

        retire_ocr_checkpoints_for_source(
            &fixture.identity.credential_path,
            &fixture.identity.item_id,
            &fixture.identity.source_relative_ref,
            &fixture.identity.source_sha256,
        )
        .expect("retire matching source");
        assert!(!directory.exists());
        assert!(corrupt.exists());
    }
}
