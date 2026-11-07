use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use reqwest::header as req_header;
use sha2::{Digest, Sha256};
use tauri::Manager;
use yichen_contracts::{
    FileReferenceCapability, FileReferenceKind, LocalFileMediaSourceOpenRequest,
    MediaSourceConsumerOwner, MediaSourceKind, MediaSourceOpenRequest, MediaSourceOpenResult,
    MediaSourceReleaseRequest, MediaSourceReleaseResult, ModuleLocalFileMediaSourceOpenRequest,
    ModuleMediaSourceOpenRequest, ModuleMediaSourceReleaseRequest,
    ModuleNetworkMediaSourceOpenRequest, NetworkMediaSourceOpenRequest,
    NetworkMediaSourceOpenResult, TRANSFER_CHUNK_BYTES, TransferObjectRef,
};
use yichen_files::media_range::parse_range;
use yichen_files::{ControlledFileRegistry, FileAccessScope, FileReferenceLifetime};
use yichen_local_files::{FileTransferLimits, LocalFileTransferSource, TrustedFileActor};
use yichen_transfer::core::{CoreError, TransferSource};

use crate::auth::DesktopIdentityState;
use crate::component_source_snapshot::{
    ComponentInstanceSourceBinding, ComponentInstanceSourceDescriptor,
};
use crate::local_file_runtime::CapturedLocalFileDomain;

pub const MEDIA_SOURCE_OPEN_COMMAND: &str = "media_source.open";
pub const MEDIA_SOURCE_OPEN_LOCAL_FILE_COMMAND: &str = "media_source.open_local_file";
pub const MEDIA_SOURCE_OPEN_NETWORK_COMMAND: &str = "media_source.open_network";
pub const MEDIA_SOURCE_RELEASE_COMMAND: &str = "media_source.release";
const MEDIA_SOURCE_TTL_MS: u64 = 86_400_000;
const MEDIA_SOURCE_RENEW_WINDOW_MS: u64 = 43_200_000;
const MAX_ACTIVE_MEDIA_SOURCES: usize = 256;
const MAX_ACTIVE_NETWORK_SOURCES: usize = 64;
const MAX_NETWORK_STREAM_TOKENS: usize = 1_024;
const MAX_NETWORK_UPSTREAM_HEADERS: usize = 16;
const MAX_NETWORK_UPSTREAM_HEADER_BYTES: usize = 8_192;
const MAX_PROTOCOL_CHUNK_BYTES: u64 = 4 * 1_048_576;
const MAX_GLOBAL_PROTOCOL_REQUESTS: usize = 16;
const MAX_SOURCE_PROTOCOL_REQUESTS: usize = 4;
const NETWORK_REDIRECT_LIMIT: u8 = 5;

#[derive(Debug, Clone)]
struct MediaSourceLease {
    person_id: String,
    owner: MediaSourceConsumerOwner,
    reader: MediaSourceReader,
    mime_type: String,
    size_bytes: u64,
    active_protocol_requests: Arc<AtomicUsize>,
    expires_at_unix_ms: u64,
}

#[derive(Debug)]
struct ProtocolMediaSource {
    reader: MediaSourceReader,
    mime_type: String,
    size_bytes: u64,
    active_protocol_requests: Arc<AtomicUsize>,
    global_protocol_requests: Arc<AtomicUsize>,
}

#[derive(Debug, Clone)]
enum MediaSourceReader {
    ControlledFile {
        path: PathBuf,
        file: Arc<Mutex<File>>,
        modified: SystemTime,
    },
    LocalFile(Arc<LocalFileMediaReader>),
}

struct LocalFileMediaReader {
    domain: CapturedLocalFileDomain,
    source: Mutex<LocalFileTransferSource>,
    object: TransferObjectRef,
}

impl std::fmt::Debug for LocalFileMediaReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalFileMediaReader")
            .finish_non_exhaustive()
    }
}

impl LocalFileMediaReader {
    fn qualify_current(&self) -> Result<(), &'static str> {
        self.domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        self.source
            .lock()
            .map_err(|_| "media_source.state_unavailable")?
            .qualify_current_read(&self.object)
            .map_err(crate::local_file_commands::error_code)?;
        self.domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)
    }

    fn read_range(&self, start: u64, end: u64, total_bytes: u64) -> Result<Vec<u8>, &'static str> {
        self.domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        let mut source = self
            .source
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        source
            .qualify_current_read(&self.object)
            .map_err(crate::local_file_commands::error_code)?;
        let bytes = read_transfer_range(&mut *source, &self.object, start, end, total_bytes)?;
        source
            .qualify_current_read(&self.object)
            .map_err(crate::local_file_commands::error_code)?;
        self.domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        Ok(bytes)
    }

    fn qualify_browse_open(
        &self,
        view: &yichen_contracts::LocalFileViewLease,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        self.domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        self.source
            .lock()
            .map_err(|_| "media_source.state_unavailable")?
            .qualify_browse_media_open(view, now_unix_ms)
            .map_err(crate::local_file_commands::error_code)?;
        self.domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedLocalFileMediaSource {
    reader: Arc<LocalFileMediaReader>,
    view: yichen_contracts::LocalFileViewLease,
    owner: MediaSourceConsumerOwner,
    person_id: String,
    display_name: String,
    size_bytes: u64,
    kind: MediaSourceKind,
    mime_type: &'static str,
}

struct LocalFileMediaOpen<'a> {
    owner: MediaSourceConsumerOwner,
    view: &'a yichen_contracts::LocalFileViewLease,
    entry_ref: &'a str,
    expected_revision: &'a str,
    kind: MediaSourceKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetworkStreamToken {
    pub person_id: String,
    pub owner: MediaSourceConsumerOwner,
    pub provider_id: String,
    pub provider_ref: String,
    pub kind: MediaSourceKind,
    pub display_name: String,
    pub mime_type: String,
    pub upstream_url: String,
    pub request_headers: Vec<(String, String)>,
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetworkSourceProbe {
    pub(crate) size_bytes: u64,
    pub(crate) mime_type: String,
}

impl NetworkStreamToken {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.person_id.is_empty()
            || !self
                .person_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err("media_source.token_person_invalid");
        }
        self.owner
            .validate()
            .map_err(|_| "media_source.token_owner_invalid")?;
        if self.provider_id.is_empty()
            || self.provider_id.len() > 64
            || !self
                .provider_id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err("media_source.token_provider_invalid");
        }
        if self.provider_ref.is_empty()
            || self.provider_ref.len() > 512
            || !self.provider_ref.is_ascii()
            || self
                .provider_ref
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err("media_source.token_provider_ref_invalid");
        }
        if self.display_name.trim().is_empty() || self.display_name.chars().count() > 256 {
            return Err("media_source.token_display_name_invalid");
        }
        let expected_mime_prefix = match self.kind {
            MediaSourceKind::Audio => "audio/",
            MediaSourceKind::Video => "video/",
        };
        if self.mime_type.len() > 128
            || self.mime_type.len() == expected_mime_prefix.len()
            || !self.mime_type.starts_with(expected_mime_prefix)
            || !self.mime_type.is_ascii()
            || self
                .mime_type
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        {
            return Err("media_source.token_mime_type_invalid");
        }
        let url = reqwest::Url::parse(&self.upstream_url)
            .map_err(|_| "media_source.token_url_invalid")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().unwrap_or("").is_empty()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("media_source.token_url_invalid");
        }
        if self.request_headers.len() > MAX_NETWORK_UPSTREAM_HEADERS {
            return Err("media_source.token_headers_invalid");
        }
        let header_bytes = self
            .request_headers
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum::<usize>();
        if header_bytes > MAX_NETWORK_UPSTREAM_HEADER_BYTES {
            return Err("media_source.token_headers_invalid");
        }
        if self.request_headers.iter().any(|(name, value)| {
            name.is_empty()
                || name
                    .bytes()
                    .any(|byte| byte.is_ascii_control() || byte == b' ' || byte == b':')
                || value.bytes().any(|byte| byte == b'\r' || byte == b'\n')
        }) {
            return Err("media_source.token_headers_invalid");
        }
        if self.expires_at_unix_ms == 0 {
            return Err("media_source.token_expiry_invalid");
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct RemoteMediaSourceLease {
    person_id: String,
    owner: MediaSourceConsumerOwner,
    mime_type: String,
    size_bytes: u64,
    upstream_url: String,
    request_headers: Vec<(String, String)>,
    active_protocol_requests: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
    expires_at_unix_ms: u64,
}

struct RemoteProtocolSource {
    mime_type: String,
    size_bytes: u64,
    upstream_url: String,
    request_headers: Vec<(String, String)>,
    active_protocol_requests: Arc<AtomicUsize>,
    global_protocol_requests: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
}

enum ResolvedProtocolSource {
    Local(ProtocolMediaSource),
    Remote(RemoteProtocolSource),
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedMediaSource {
    pub(crate) path: PathBuf,
    pub(crate) size_bytes: u64,
    file: Arc<Mutex<File>>,
    modified: SystemTime,
    detected_kind: MediaSourceKind,
    detected_mime_type: &'static str,
}

struct ControlledSourceOpen<'a> {
    owner: MediaSourceConsumerOwner,
    reference_id: &'a str,
    kind: MediaSourceKind,
    mime_type: &'a str,
}

struct NetworkSourceOpen<'a> {
    owner: MediaSourceConsumerOwner,
    provider_id: &'a str,
    provider_ref: &'a str,
    kind: MediaSourceKind,
    display_name: &'a str,
    mime_type: &'a str,
}

fn component_owner(component_id: &str, instance_id: &str) -> MediaSourceConsumerOwner {
    MediaSourceConsumerOwner::Component {
        component_id: component_id.to_owned(),
        instance_id: instance_id.to_owned(),
    }
}

fn validate_local_file_consumer(
    owner: &MediaSourceConsumerOwner,
    person_id: &str,
    actor: &TrustedFileActor,
) -> Result<(), &'static str> {
    owner
        .validate()
        .map_err(|_| "media_source.request_invalid")?;
    let TrustedFileActor::LocalOwner {
        owner_id,
        personal_workspace_id,
        ..
    } = actor
    else {
        return Err("media_source.scope_mismatch");
    };
    if owner_id != person_id {
        return Err("media_source.scope_mismatch");
    }
    if let MediaSourceConsumerOwner::Module {
        module_id,
        workspace_id,
        ..
    } = owner
    {
        if module_id != "system.multimedia" || workspace_id != personal_workspace_id {
            return Err("media_source.scope_mismatch");
        }
    }
    Ok(())
}

fn owner_workspace_matches(owner: &MediaSourceConsumerOwner, workspace: Option<&str>) -> bool {
    match owner {
        MediaSourceConsumerOwner::Component { .. } => true,
        MediaSourceConsumerOwner::Module { workspace_id, .. } => {
            workspace == Some(workspace_id.as_str())
        }
    }
}

impl PreparedMediaSource {
    pub(crate) fn fingerprint(&self) -> Result<String, &'static str> {
        let fingerprint = media_fingerprint_file(&self.file, self.size_bytes)?;
        validate_file_snapshot(&self.file, self.size_bytes, self.modified)?;
        Ok(fingerprint)
    }
}

pub struct DesktopMediaSourceState {
    sources: Mutex<HashMap<String, MediaSourceLease>>,
    remote_sources: Mutex<HashMap<String, RemoteMediaSourceLease>>,
    network_tokens: Mutex<HashMap<String, NetworkStreamToken>>,
    files: Arc<ControlledFileRegistry>,
    global_protocol_requests: Arc<AtomicUsize>,
    client: reqwest::Client,
    probe_client: reqwest::Client,
}

impl DesktopMediaSourceState {
    pub fn new(files: Arc<ControlledFileRegistry>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("media proxy client");
        let probe_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(usize::from(
                NETWORK_REDIRECT_LIMIT,
            )))
            .build()
            .expect("media probe client");
        Self {
            sources: Mutex::new(HashMap::new()),
            remote_sources: Mutex::new(HashMap::new()),
            network_tokens: Mutex::new(HashMap::new()),
            files,
            global_protocol_requests: Arc::new(AtomicUsize::new(0)),
            client,
            probe_client,
        }
    }

    pub(crate) fn prepare_open(
        &self,
        request: &MediaSourceOpenRequest,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<PreparedMediaSource, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.prepare_controlled_open(
            &request.reference_id,
            request.kind,
            &request.mime_type,
            person_id,
            now_unix_ms,
        )
    }

    pub(crate) fn prepare_module_open(
        &self,
        request: &ModuleMediaSourceOpenRequest,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<PreparedMediaSource, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.prepare_controlled_open(
            &request.reference_id,
            request.kind,
            &request.mime_type,
            person_id,
            now_unix_ms,
        )
    }

    fn prepare_controlled_open(
        &self,
        reference_id: &str,
        kind: MediaSourceKind,
        mime_type: &str,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<PreparedMediaSource, &'static str> {
        self.purge_expired(now_unix_ms)?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "media_source.scope_invalid")?;
        let source = self
            .files
            .resolve(
                reference_id,
                &scope,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| "media_source.reference_invalid")?;
        if source.kind() != FileReferenceKind::File {
            return Err("media_source.reference_invalid");
        }
        let (detected_kind, detected_mime_type) =
            detect_media_type(source.as_path(), kind).ok_or("media_source.format_unsupported")?;
        if detected_kind != kind || detected_mime_type != mime_type {
            return Err("media_source.format_mismatch");
        }
        let file = open_readonly_media_file(source.as_path())
            .map_err(|_| "media_source.reference_invalid")?;
        let metadata = file
            .metadata()
            .map_err(|_| "media_source.reference_invalid")?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("media_source.reference_invalid");
        }
        Ok(PreparedMediaSource {
            path: source.as_path().to_path_buf(),
            size_bytes: metadata.len(),
            file: Arc::new(Mutex::new(file)),
            modified: metadata
                .modified()
                .map_err(|_| "media_source.reference_invalid")?,
            detected_kind,
            detected_mime_type,
        })
    }

    pub(crate) fn open_prepared(
        &self,
        request: &MediaSourceOpenRequest,
        prepared: &PreparedMediaSource,
        content_fingerprint: String,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.open_controlled_prepared(
            ControlledSourceOpen {
                owner: component_owner(&request.component_id, &request.instance_id),
                reference_id: &request.reference_id,
                kind: request.kind,
                mime_type: &request.mime_type,
            },
            prepared,
            Some(content_fingerprint),
            person_id,
            now_unix_ms,
        )
    }

    pub(crate) fn open_module_prepared(
        &self,
        request: &ModuleMediaSourceOpenRequest,
        prepared: &PreparedMediaSource,
        content_fingerprint: Option<String>,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.open_controlled_prepared(
            ControlledSourceOpen {
                owner: request.consumer_owner(),
                reference_id: &request.reference_id,
                kind: request.kind,
                mime_type: &request.mime_type,
            },
            prepared,
            content_fingerprint,
            person_id,
            now_unix_ms,
        )
    }

    fn open_controlled_prepared(
        &self,
        request: ControlledSourceOpen<'_>,
        prepared: &PreparedMediaSource,
        content_fingerprint: Option<String>,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        request
            .owner
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.purge_expired(now_unix_ms)?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "media_source.scope_invalid")?;
        let source = self
            .files
            .resolve(
                request.reference_id,
                &scope,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| "media_source.reference_invalid")?;
        let metadata = source
            .as_path()
            .metadata()
            .map_err(|_| "media_source.reference_invalid")?;
        let modified = metadata
            .modified()
            .map_err(|_| "media_source.reference_invalid")?;
        if source.kind() != FileReferenceKind::File
            || !metadata.is_file()
            || metadata.len() != prepared.size_bytes
            || modified != prepared.modified
            || source.as_path() != prepared.path
            || prepared.detected_kind != request.kind
            || prepared.detected_mime_type != request.mime_type
        {
            return Err("media_source.reference_invalid");
        }
        validate_file_snapshot(&prepared.file, prepared.size_bytes, prepared.modified)?;
        let expires_at_unix_ms = now_unix_ms
            .checked_add(MEDIA_SOURCE_TTL_MS)
            .ok_or("media_source.time_invalid")?;
        let alias = self
            .files
            .issue_readonly_alias(
                request.reference_id,
                &scope,
                FileReferenceLifetime::Session { expires_at_unix_ms },
                now_unix_ms,
            )
            .map_err(|_| "media_source.lease_unavailable")?;
        let source_id = alias.reference_id;
        let lease = MediaSourceLease {
            person_id: person_id.to_owned(),
            owner: request.owner,
            reader: MediaSourceReader::ControlledFile {
                path: prepared.path.clone(),
                file: Arc::clone(&prepared.file),
                modified: prepared.modified,
            },
            mime_type: prepared.detected_mime_type.to_owned(),
            size_bytes: prepared.size_bytes,
            active_protocol_requests: Arc::new(AtomicUsize::new(0)),
            expires_at_unix_ms,
        };
        let mut sources = match self.sources.lock() {
            Ok(sources) => sources,
            Err(_) => {
                let _ = self.files.revoke_reference(&source_id);
                return Err("media_source.state_unavailable");
            }
        };
        if sources.len() >= MAX_ACTIVE_MEDIA_SOURCES {
            drop(sources);
            let _ = self.files.revoke_reference(&source_id);
            return Err("media_source.capacity_reached");
        }
        sources.insert(source_id.clone(), lease);
        drop(sources);
        let result = MediaSourceOpenResult {
            url: media_source_url(&source_id),
            source_id: source_id.clone(),
            content_fingerprint,
            display_name: alias.display_name,
            mime_type: prepared.detected_mime_type.to_owned(),
            size_bytes: prepared.size_bytes,
            expires_at_unix_ms,
        };
        if result.validate().is_err() {
            if let Ok(mut sources) = self.sources.lock() {
                sources.remove(&source_id);
            }
            let _ = self.files.revoke_reference(&source_id);
            return Err("media_source.result_invalid");
        }
        Ok(result)
    }

    pub(crate) fn prepare_local_file_open(
        &self,
        request: &LocalFileMediaSourceOpenRequest,
        domain: CapturedLocalFileDomain,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<PreparedLocalFileMediaSource, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.prepare_local_file_for_consumer(
            LocalFileMediaOpen {
                owner: component_owner(&request.component_id, &request.instance_id),
                view: &request.view,
                entry_ref: &request.entry_ref,
                expected_revision: &request.expected_revision,
                kind: request.kind,
            },
            domain,
            person_id,
            now_unix_ms,
        )
    }

    pub(crate) fn prepare_module_local_file_open(
        &self,
        request: &ModuleLocalFileMediaSourceOpenRequest,
        domain: CapturedLocalFileDomain,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<PreparedLocalFileMediaSource, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        if request.expected_person_id != person_id {
            return Err("media_source.scope_mismatch");
        }
        self.prepare_local_file_for_consumer(
            LocalFileMediaOpen {
                owner: request.consumer_owner(),
                view: &request.view,
                entry_ref: &request.entry_ref,
                expected_revision: &request.expected_revision,
                kind: request.kind,
            },
            domain,
            person_id,
            now_unix_ms,
        )
    }

    fn prepare_local_file_for_consumer(
        &self,
        request: LocalFileMediaOpen<'_>,
        domain: CapturedLocalFileDomain,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<PreparedLocalFileMediaSource, &'static str> {
        self.purge_expired(now_unix_ms)?;
        validate_local_file_consumer(&request.owner, person_id, &domain.actor)?;
        domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        let source = domain
            .manager
            .transfer_source_in_browse_view(
                &domain.actor,
                request.view,
                request.entry_ref,
                request.expected_revision,
                FileTransferLimits::default(),
                now_unix_ms,
            )
            .map_err(crate::local_file_commands::error_code)?;
        let display_name = source
            .visible_display_name_for(&domain.actor)
            .map_err(crate::local_file_commands::error_code)?;
        let (kind, mime_type) = detect_media_type(Path::new(&display_name), request.kind)
            .ok_or("media_source.format_unsupported")?;
        if kind != request.kind {
            return Err("media_source.format_mismatch");
        }
        let snapshot = source.describe().map_err(local_file_core_error_code)?;
        if snapshot.total_bytes == 0
            || snapshot.object.object_id != request.entry_ref
            || snapshot.object.version != request.expected_revision
        {
            return Err("media_source.reference_invalid");
        }
        source
            .qualify_browse_media_open(request.view, now_unix_ms)
            .map_err(crate::local_file_commands::error_code)?;
        domain
            .validate_current_scope()
            .map_err(crate::local_file_commands::error_code)?;
        Ok(PreparedLocalFileMediaSource {
            reader: Arc::new(LocalFileMediaReader {
                domain,
                source: Mutex::new(source),
                object: snapshot.object,
            }),
            view: request.view.clone(),
            owner: request.owner,
            person_id: person_id.to_owned(),
            display_name,
            size_bytes: snapshot.total_bytes,
            kind,
            mime_type,
        })
    }

    pub(crate) fn open_local_file_prepared(
        &self,
        request: &LocalFileMediaSourceOpenRequest,
        prepared: &PreparedLocalFileMediaSource,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.open_local_file_for_consumer(
            LocalFileMediaOpen {
                owner: component_owner(&request.component_id, &request.instance_id),
                view: &request.view,
                entry_ref: &request.entry_ref,
                expected_revision: &request.expected_revision,
                kind: request.kind,
            },
            prepared,
            person_id,
            now_unix_ms,
        )
    }

    pub(crate) fn open_module_local_file_prepared(
        &self,
        request: &ModuleLocalFileMediaSourceOpenRequest,
        prepared: &PreparedLocalFileMediaSource,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        if request.expected_person_id != person_id {
            return Err("media_source.scope_mismatch");
        }
        self.open_local_file_for_consumer(
            LocalFileMediaOpen {
                owner: request.consumer_owner(),
                view: &request.view,
                entry_ref: &request.entry_ref,
                expected_revision: &request.expected_revision,
                kind: request.kind,
            },
            prepared,
            person_id,
            now_unix_ms,
        )
    }

    fn open_local_file_for_consumer(
        &self,
        request: LocalFileMediaOpen<'_>,
        prepared: &PreparedLocalFileMediaSource,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        self.purge_expired(now_unix_ms)?;
        validate_local_file_consumer(&request.owner, person_id, &prepared.reader.domain.actor)?;
        if prepared.person_id != person_id
            || prepared.owner != request.owner
            || &prepared.view != request.view
            || prepared.reader.object.object_id != request.entry_ref
            || prepared.reader.object.version != request.expected_revision
            || prepared.kind != request.kind
        {
            return Err("media_source.scope_mismatch");
        }
        prepared
            .reader
            .qualify_browse_open(request.view, now_unix_ms)?;
        let expires_at_unix_ms = now_unix_ms
            .checked_add(MEDIA_SOURCE_TTL_MS)
            .ok_or("media_source.time_invalid")?;
        let source_id = format!("lfm-{}", crate::ipc::random_hex(16)?);
        let result = MediaSourceOpenResult {
            source_id: source_id.clone(),
            url: media_source_url(&source_id),
            content_fingerprint: None,
            display_name: prepared.display_name.clone(),
            mime_type: prepared.mime_type.to_owned(),
            size_bytes: prepared.size_bytes,
            expires_at_unix_ms,
        };
        result
            .validate()
            .map_err(|_| "media_source.result_invalid")?;
        let lease = MediaSourceLease {
            person_id: person_id.to_owned(),
            owner: request.owner,
            reader: MediaSourceReader::LocalFile(Arc::clone(&prepared.reader)),
            mime_type: prepared.mime_type.to_owned(),
            size_bytes: prepared.size_bytes,
            active_protocol_requests: Arc::new(AtomicUsize::new(0)),
            expires_at_unix_ms,
        };
        let mut sources = self
            .sources
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        if sources.len() >= MAX_ACTIVE_MEDIA_SOURCES {
            return Err("media_source.capacity_reached");
        }
        if sources.contains_key(&source_id) {
            return Err("media_source.lease_unavailable");
        }
        sources.insert(source_id.clone(), lease);
        drop(sources);
        if let Err(error) = prepared.reader.qualify_current() {
            if let Ok(mut sources) = self.sources.lock() {
                sources.remove(&source_id);
            }
            return Err(error);
        }
        Ok(result)
    }

    #[cfg_attr(not(test), allow(dead_code))] // registered by the external pipeline hook in batch 6
    pub(crate) fn register_network_stream_token(
        &self,
        token: NetworkStreamToken,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        token.validate()?;
        self.purge_expired(now_unix_ms)?;
        let mut tokens = self
            .network_tokens
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        if tokens.len() >= MAX_NETWORK_STREAM_TOKENS {
            return Err("media_source.token_capacity_reached");
        }
        if let Some(existing) = tokens.get(&token.provider_ref)
            && (existing.person_id != token.person_id || existing.owner != token.owner)
        {
            return Err("media_source.token_conflict");
        }
        tokens.insert(token.provider_ref.clone(), token);
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))] // revoked by the external pipeline hook in batch 6
    pub(crate) fn revoke_network_stream_token(
        &self,
        provider_ref: &str,
        person_id: &str,
    ) -> Result<bool, &'static str> {
        let mut tokens = self
            .network_tokens
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        let removed = tokens
            .get(provider_ref)
            .is_some_and(|token| token.person_id == person_id);
        if removed {
            tokens.remove(provider_ref);
        }
        Ok(removed)
    }

    pub(crate) fn take_network_stream_token(
        &self,
        request: &NetworkMediaSourceOpenRequest,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<NetworkStreamToken, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.take_network_token(
            NetworkSourceOpen {
                owner: component_owner(&request.component_id, &request.instance_id),
                provider_id: &request.provider_id,
                provider_ref: &request.provider_ref,
                kind: request.kind,
                display_name: &request.display_name,
                mime_type: &request.mime_type,
            },
            person_id,
            now_unix_ms,
        )
    }

    pub(crate) fn take_module_network_stream_token(
        &self,
        request: &ModuleNetworkMediaSourceOpenRequest,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<NetworkStreamToken, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.take_network_token(
            NetworkSourceOpen {
                owner: request.consumer_owner(),
                provider_id: &request.provider_id,
                provider_ref: &request.provider_ref,
                kind: request.kind,
                display_name: &request.display_name,
                mime_type: &request.mime_type,
            },
            person_id,
            now_unix_ms,
        )
    }

    fn take_network_token(
        &self,
        request: NetworkSourceOpen<'_>,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<NetworkStreamToken, &'static str> {
        self.purge_expired(now_unix_ms)?;
        let tokens = self
            .network_tokens
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        let token = tokens
            .get(request.provider_ref)
            .filter(|token| {
                token.person_id == person_id
                    && token.owner == request.owner
                    && token.provider_id == request.provider_id
                    && token.kind == request.kind
                    && token.expires_at_unix_ms > now_unix_ms
            })
            .cloned()
            .ok_or("media_source.token_unavailable")?;
        Ok(token)
    }

    pub(crate) async fn probe_network_source(
        &self,
        token: &NetworkStreamToken,
    ) -> Result<NetworkSourceProbe, &'static str> {
        let headers = header_map(&token.request_headers)?;
        let mut failure = "media_source.probe_unavailable";
        let range = self
            .probe_client
            .get(&token.upstream_url)
            .header(req_header::RANGE, "bytes=0-0")
            .headers(headers.clone());
        if let Ok(response) = range.send().await {
            if let Some(probe) = network_source_probe_from_headers(
                response.status(),
                response.headers(),
                true,
                token,
            ) {
                return Ok(probe);
            }
            failure =
                preferred_network_probe_error(failure, network_probe_error(response.status()));
        }
        let head = self.probe_client.head(&token.upstream_url).headers(headers);
        if let Ok(response) = head.send().await {
            if let Some(probe) = network_source_probe_from_headers(
                response.status(),
                response.headers(),
                false,
                token,
            ) {
                return Ok(probe);
            }
            failure =
                preferred_network_probe_error(failure, network_probe_error(response.status()));
        }
        Err(failure)
    }

    pub(crate) fn open_network_prepared(
        &self,
        request: &NetworkMediaSourceOpenRequest,
        token: &NetworkStreamToken,
        probe: &NetworkSourceProbe,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<NetworkMediaSourceOpenResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.open_network_for_owner(
            NetworkSourceOpen {
                owner: component_owner(&request.component_id, &request.instance_id),
                provider_id: &request.provider_id,
                provider_ref: &request.provider_ref,
                kind: request.kind,
                display_name: &request.display_name,
                mime_type: &request.mime_type,
            },
            token,
            probe,
            person_id,
            now_unix_ms,
        )
    }

    pub(crate) fn open_module_network_prepared(
        &self,
        request: &ModuleNetworkMediaSourceOpenRequest,
        token: &NetworkStreamToken,
        probe: &NetworkSourceProbe,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        let opened = self.open_network_for_owner(
            NetworkSourceOpen {
                owner: request.consumer_owner(),
                provider_id: &request.provider_id,
                provider_ref: &request.provider_ref,
                kind: request.kind,
                display_name: &request.display_name,
                mime_type: &request.mime_type,
            },
            token,
            probe,
            person_id,
            now_unix_ms,
        )?;
        Ok(MediaSourceOpenResult {
            source_id: opened.source_id,
            url: opened.url,
            content_fingerprint: None,
            display_name: opened.display_name,
            mime_type: opened.mime_type,
            size_bytes: opened.size_bytes,
            expires_at_unix_ms: opened.expires_at_unix_ms,
        })
    }

    fn open_network_for_owner(
        &self,
        request: NetworkSourceOpen<'_>,
        token: &NetworkStreamToken,
        probe: &NetworkSourceProbe,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<NetworkMediaSourceOpenResult, &'static str> {
        self.purge_expired(now_unix_ms)?;
        if token.person_id != person_id
            || token.owner != request.owner
            || token.provider_id != request.provider_id
            || token.provider_ref != request.provider_ref
            || token.kind != request.kind
            || token.mime_type != request.mime_type
            || token.expires_at_unix_ms <= now_unix_ms
        {
            return Err("media_source.token_scope_mismatch");
        }
        // A token revoked or replaced during asynchronous probing cannot mint a late lease.
        if !self
            .network_tokens
            .lock()
            .map_err(|_| "media_source.state_unavailable")?
            .get(request.provider_ref)
            .is_some_and(|current| current == token)
        {
            return Err("media_source.token_unavailable");
        }
        let expires_at_unix_ms = now_unix_ms
            .checked_add(MEDIA_SOURCE_TTL_MS)
            .ok_or("media_source.time_invalid")?;
        let source_id = format!("net-{}", token.provider_ref);
        if !valid_source_id(&source_id) {
            return Err("media_source.source_id_invalid");
        }
        let mut remote_sources = self
            .remote_sources
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        if remote_sources.len() >= MAX_ACTIVE_NETWORK_SOURCES
            || remote_sources.contains_key(&source_id)
        {
            return Err("media_source.capacity_reached");
        }
        remote_sources.insert(
            source_id.clone(),
            RemoteMediaSourceLease {
                person_id: person_id.to_owned(),
                owner: request.owner,
                mime_type: probe.mime_type.clone(),
                size_bytes: probe.size_bytes,
                upstream_url: token.upstream_url.clone(),
                request_headers: token.request_headers.clone(),
                active_protocol_requests: Arc::new(AtomicUsize::new(0)),
                cancelled: Arc::new(AtomicBool::new(false)),
                expires_at_unix_ms,
            },
        );
        drop(remote_sources);
        let result = NetworkMediaSourceOpenResult {
            url: media_source_url(&source_id),
            source_id,
            display_name: request.display_name.to_owned(),
            mime_type: probe.mime_type.clone(),
            size_bytes: probe.size_bytes,
            expires_at_unix_ms,
        };
        if result.validate().is_err() {
            if let Ok(mut remote_sources) = self.remote_sources.lock() {
                remote_sources.remove(&result.source_id);
            }
            return Err("media_source.result_invalid");
        }
        Ok(result)
    }

    #[cfg(test)]
    fn open(
        &self,
        request: &MediaSourceOpenRequest,
        person_id: &str,
        now_unix_ms: u64,
    ) -> Result<MediaSourceOpenResult, &'static str> {
        let prepared = self.prepare_open(request, person_id, now_unix_ms)?;
        let fingerprint = prepared.fingerprint()?;
        self.open_prepared(request, &prepared, fingerprint, person_id, now_unix_ms)
    }

    pub fn release(
        &self,
        request: &MediaSourceReleaseRequest,
        person_id: &str,
    ) -> Result<MediaSourceReleaseResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.release_owned(
            &component_owner(&request.component_id, &request.instance_id),
            &request.source_id,
            person_id,
        )
    }

    pub(crate) fn release_module(
        &self,
        request: &ModuleMediaSourceReleaseRequest,
        person_id: &str,
    ) -> Result<MediaSourceReleaseResult, &'static str> {
        request
            .validate()
            .map_err(|_| "media_source.request_invalid")?;
        self.release_owned(&request.consumer_owner(), &request.source_id, person_id)
    }

    fn release_owned(
        &self,
        owner: &MediaSourceConsumerOwner,
        source_id: &str,
        person_id: &str,
    ) -> Result<MediaSourceReleaseResult, &'static str> {
        let mut sources = match self.sources.lock() {
            Ok(sources) => sources,
            Err(_) => return Err("media_source.state_unavailable"),
        };
        let Some(lease) = sources.get(source_id) else {
            drop(sources);
            return self.release_remote(owner, source_id, person_id);
        };
        if lease.person_id != person_id || &lease.owner != owner {
            return Err("media_source.scope_mismatch");
        }
        let registry_reference = matches!(&lease.reader, MediaSourceReader::ControlledFile { .. });
        if registry_reference {
            let scope = FileAccessScope::new(person_id.to_owned(), None)
                .map_err(|_| "media_source.scope_invalid")?;
            self.files
                .revoke_references(&[source_id.to_owned()], &scope)
                .map_err(|_| "media_source.release_failed")?;
        }
        sources.remove(source_id);
        drop(sources);
        Ok(MediaSourceReleaseResult {
            source_id: source_id.to_owned(),
            released: true,
        })
    }

    fn release_remote(
        &self,
        owner: &MediaSourceConsumerOwner,
        source_id: &str,
        person_id: &str,
    ) -> Result<MediaSourceReleaseResult, &'static str> {
        let mut remote_sources = self
            .remote_sources
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        let Some(lease) = remote_sources.get(source_id) else {
            return Ok(MediaSourceReleaseResult {
                source_id: source_id.to_owned(),
                released: false,
            });
        };
        if lease.person_id != person_id || &lease.owner != owner {
            return Err("media_source.scope_mismatch");
        }
        lease.cancelled.store(true, Ordering::Release);
        remote_sources.remove(source_id);
        Ok(MediaSourceReleaseResult {
            source_id: source_id.to_owned(),
            released: true,
        })
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        let source_ids = {
            let mut sources = self
                .sources
                .lock()
                .map_err(|_| "media_source.state_unavailable")?;
            let source_ids = sources
                .iter()
                .filter(|(_, lease)| {
                    matches!(&lease.reader, MediaSourceReader::ControlledFile { .. })
                })
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            sources.clear();
            source_ids
        };
        for source_id in source_ids {
            let _ = self.files.revoke_reference(&source_id);
        }
        let remote_source_ids = {
            let mut remote_sources = self
                .remote_sources
                .lock()
                .map_err(|_| "media_source.state_unavailable")?;
            let source_ids = remote_sources.keys().cloned().collect::<Vec<_>>();
            for source_id in &source_ids {
                if let Some(lease) = remote_sources.get(source_id) {
                    lease.cancelled.store(true, Ordering::Release);
                }
            }
            remote_sources.clear();
            source_ids
        };
        let _ = remote_source_ids;
        let mut tokens = self
            .network_tokens
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        tokens.clear();
        Ok(())
    }

    fn purge_expired(&self, now_unix_ms: u64) -> Result<(), &'static str> {
        let expired = {
            let mut sources = self
                .sources
                .lock()
                .map_err(|_| "media_source.state_unavailable")?;
            let expired = sources
                .iter()
                .filter(|(_, lease)| lease.expires_at_unix_ms <= now_unix_ms)
                .map(|(source_id, _)| source_id.clone())
                .collect::<Vec<_>>();
            let mut registry_references = Vec::new();
            for source_id in &expired {
                if sources.remove(source_id).is_some_and(|lease| {
                    matches!(lease.reader, MediaSourceReader::ControlledFile { .. })
                }) {
                    registry_references.push(source_id.clone());
                }
            }
            registry_references
        };
        for source_id in expired {
            let _ = self.files.revoke_reference(&source_id);
        }
        let remote_expired = {
            let mut remote_sources = self
                .remote_sources
                .lock()
                .map_err(|_| "media_source.state_unavailable")?;
            let expired = remote_sources
                .iter()
                .filter(|(_, lease)| lease.expires_at_unix_ms <= now_unix_ms)
                .map(|(source_id, _)| source_id.clone())
                .collect::<Vec<_>>();
            for source_id in &expired {
                if let Some(lease) = remote_sources.get(source_id) {
                    lease.cancelled.store(true, Ordering::Release);
                }
                remote_sources.remove(source_id);
            }
            expired
        };
        let _ = remote_expired;
        let mut tokens = self
            .network_tokens
            .lock()
            .map_err(|_| "media_source.state_unavailable")?;
        let token_expired = tokens
            .iter()
            .filter(|(_, token)| token.expires_at_unix_ms <= now_unix_ms)
            .map(|(provider_ref, _)| provider_ref.clone())
            .collect::<Vec<_>>();
        for provider_ref in token_expired {
            tokens.remove(&provider_ref);
        }
        drop(tokens);
        self.files
            .purge_expired(now_unix_ms)
            .map_err(|_| "media_source.state_unavailable")
    }

    fn resolve_remote_protocol_source(
        &self,
        source_id: &str,
        person_id: &str,
        workspace_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<RemoteProtocolSource, &'static str> {
        self.resolve_remote_protocol_source_for_owner(
            source_id,
            person_id,
            workspace_id,
            None,
            now_unix_ms,
        )
    }

    fn resolve_remote_protocol_source_for_owner(
        &self,
        source_id: &str,
        person_id: &str,
        workspace_id: Option<&str>,
        owner: Option<&MediaSourceConsumerOwner>,
        now_unix_ms: u64,
    ) -> Result<RemoteProtocolSource, &'static str> {
        let lease = self
            .remote_sources
            .lock()
            .map_err(|_| "media_source.state_unavailable")?
            .get(source_id)
            .filter(|lease| {
                lease.person_id == person_id
                    && owner_workspace_matches(&lease.owner, workspace_id)
                    && owner.is_none_or(|owner| &lease.owner == owner)
                    && lease.expires_at_unix_ms > now_unix_ms
            })
            .cloned()
            .ok_or("media_source.reference_invalid")?;
        if lease.cancelled.load(Ordering::Acquire) {
            return Err("media_source.reference_invalid");
        }
        Ok(RemoteProtocolSource {
            mime_type: lease.mime_type,
            size_bytes: lease.size_bytes,
            upstream_url: lease.upstream_url,
            request_headers: lease.request_headers,
            active_protocol_requests: lease.active_protocol_requests,
            global_protocol_requests: Arc::clone(&self.global_protocol_requests),
            cancelled: lease.cancelled,
        })
    }

    fn resolve_protocol_source(
        &self,
        source_id: &str,
        person_id: &str,
        workspace_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<ProtocolMediaSource, &'static str> {
        self.resolve_protocol_source_for_owner(
            source_id,
            person_id,
            workspace_id,
            None,
            now_unix_ms,
        )
    }

    fn resolve_protocol_source_for_owner(
        &self,
        source_id: &str,
        person_id: &str,
        workspace_id: Option<&str>,
        owner: Option<&MediaSourceConsumerOwner>,
        now_unix_ms: u64,
    ) -> Result<ProtocolMediaSource, &'static str> {
        self.purge_expired(now_unix_ms)?;
        let lease = self
            .sources
            .lock()
            .map_err(|_| "media_source.state_unavailable")?
            .get(source_id)
            .filter(|lease| {
                lease.person_id == person_id
                    && owner_workspace_matches(&lease.owner, workspace_id)
                    && owner.is_none_or(|owner| &lease.owner == owner)
                    && lease.expires_at_unix_ms > now_unix_ms
            })
            .cloned()
            .ok_or("media_source.reference_invalid")?;
        let scope = FileAccessScope::new(person_id.to_owned(), None)
            .map_err(|_| "media_source.scope_invalid")?;
        match &lease.reader {
            MediaSourceReader::ControlledFile {
                path,
                file,
                modified,
            } => {
                let resolved = self
                    .files
                    .resolve(
                        source_id,
                        &scope,
                        FileReferenceCapability::Read,
                        now_unix_ms,
                    )
                    .map_err(|_| "media_source.reference_invalid")?;
                if resolved.kind() != FileReferenceKind::File || resolved.as_path() != path {
                    return Err("media_source.reference_invalid");
                }
                validate_file_snapshot(file, lease.size_bytes, *modified)?;
            }
            MediaSourceReader::LocalFile(reader) => reader.qualify_current()?,
        }
        if lease.expires_at_unix_ms.saturating_sub(now_unix_ms) <= MEDIA_SOURCE_RENEW_WINDOW_MS {
            let expires_at_unix_ms = now_unix_ms
                .checked_add(MEDIA_SOURCE_TTL_MS)
                .ok_or("media_source.time_invalid")?;
            if matches!(&lease.reader, MediaSourceReader::ControlledFile { .. }) {
                self.files
                    .renew_reference(source_id, &scope, now_unix_ms, expires_at_unix_ms)
                    .map_err(|_| "media_source.reference_invalid")?;
            }
            if let Some(current) = self
                .sources
                .lock()
                .map_err(|_| "media_source.state_unavailable")?
                .get_mut(source_id)
                && current.person_id == person_id
            {
                if owner.is_some_and(|owner| &current.owner != owner) {
                    return Err("media_source.reference_invalid");
                }
                current.expires_at_unix_ms = expires_at_unix_ms;
            }
        }
        Ok(ProtocolMediaSource {
            reader: lease.reader,
            mime_type: lease.mime_type,
            size_bytes: lease.size_bytes,
            active_protocol_requests: lease.active_protocol_requests,
            global_protocol_requests: Arc::clone(&self.global_protocol_requests),
        })
    }
}

fn media_source_url(source_id: &str) -> String {
    #[cfg(any(windows, target_os = "android"))]
    {
        format!("http://yichen-media.localhost/{source_id}")
    }
    #[cfg(not(any(windows, target_os = "android")))]
    {
        format!("yichen-media://localhost/{source_id}")
    }
}

fn detect_media_type(
    path: &Path,
    requested_kind: MediaSourceKind,
) -> Option<(MediaSourceKind, &'static str)> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "mp3" => Some((MediaSourceKind::Audio, "audio/mpeg")),
        "wav" => Some((MediaSourceKind::Audio, "audio/wav")),
        "flac" => Some((MediaSourceKind::Audio, "audio/flac")),
        "m4a" => Some((MediaSourceKind::Audio, "audio/mp4")),
        "aac" => Some((MediaSourceKind::Audio, "audio/aac")),
        "ogg" | "oga" | "opus" => Some((MediaSourceKind::Audio, "audio/ogg")),
        "mp4" => Some(match requested_kind {
            MediaSourceKind::Audio => (MediaSourceKind::Audio, "audio/mp4"),
            MediaSourceKind::Video => (MediaSourceKind::Video, "video/mp4"),
        }),
        "m4v" => Some((MediaSourceKind::Video, "video/mp4")),
        "webm" => Some((MediaSourceKind::Video, "video/webm")),
        "ogv" => Some((MediaSourceKind::Video, "video/ogg")),
        "mov" => Some((MediaSourceKind::Video, "video/quicktime")),
        "mkv" => Some((MediaSourceKind::Video, "video/x-matroska")),
        _ => None,
    }
}

fn open_readonly_media_file(path: &Path) -> Result<File, std::io::Error> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

fn validate_file_snapshot(
    file: &Arc<Mutex<File>>,
    size_bytes: u64,
    modified: SystemTime,
) -> Result<(), &'static str> {
    let metadata = file
        .lock()
        .map_err(|_| "media_source.state_unavailable")?
        .metadata()
        .map_err(|_| "media_source.reference_invalid")?;
    if !metadata.is_file()
        || metadata.len() != size_bytes
        || metadata
            .modified()
            .map_err(|_| "media_source.reference_invalid")?
            != modified
    {
        return Err("media_source.reference_invalid");
    }
    Ok(())
}

#[cfg(test)]
fn media_fingerprint(path: &Path, size_bytes: u64) -> Result<String, &'static str> {
    let file = Arc::new(Mutex::new(
        open_readonly_media_file(path).map_err(|_| "media_source.reference_invalid")?,
    ));
    media_fingerprint_file(&file, size_bytes)
}

fn media_fingerprint_file(
    file: &Arc<Mutex<File>>,
    size_bytes: u64,
) -> Result<String, &'static str> {
    const HASH_BUFFER_BYTES: usize = 1_048_576;
    if size_bytes == 0 {
        return Err("media_source.reference_invalid");
    }
    let mut file = file.lock().map_err(|_| "media_source.state_unavailable")?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| "media_source.reference_invalid")?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_BYTES];
    let mut total_read = 0_u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| "media_source.reference_invalid")?;
        if read == 0 {
            break;
        }
        total_read = total_read
            .checked_add(u64::try_from(read).map_err(|_| "media_source.reference_invalid")?)
            .ok_or("media_source.reference_invalid")?;
        hasher.update(&buffer[..read]);
    }
    if total_read != size_bytes {
        return Err("media_source.reference_invalid");
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| "media_source.reference_invalid")?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub fn media_source_protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let webview_label = context.webview_label().to_owned();
    let app = context.app_handle().clone();
    use tauri::http::{Method, StatusCode, header};

    if webview_label != "main" {
        responder.respond(protocol_error(StatusCode::FORBIDDEN));
        return;
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        responder.respond(
            tauri::http::Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "GET, HEAD")
                .body(Vec::new())
                .unwrap_or_else(|_| protocol_error(StatusCode::INTERNAL_SERVER_ERROR)),
        );
        return;
    }
    let source_id = request.uri().path().trim_matches('/').to_owned();
    if !valid_source_id(&source_id) {
        responder.respond(protocol_error(StatusCode::NOT_FOUND));
        return;
    }
    let (person_id, workspace_id) = match app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()
    {
        Ok(Some(scope)) => (
            scope.native.owner_person_id,
            scope.native.personal_workspace_id,
        ),
        _ => {
            responder.respond(protocol_error(StatusCode::UNAUTHORIZED));
            return;
        }
    };
    let now_unix_ms = match crate::ipc::unix_time_ms() {
        Ok(value) => value,
        Err(_) => {
            responder.respond(protocol_error(StatusCode::SERVICE_UNAVAILABLE));
            return;
        }
    };
    let method = request.method().clone();
    let range_header = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let state = app.state::<DesktopMediaSourceState>();
    let resolved = if source_id.starts_with("net-") {
        state
            .resolve_remote_protocol_source(
                &source_id,
                &person_id,
                Some(&workspace_id),
                now_unix_ms,
            )
            .map(ResolvedProtocolSource::Remote)
    } else {
        state
            .resolve_protocol_source(&source_id, &person_id, Some(&workspace_id), now_unix_ms)
            .map(ResolvedProtocolSource::Local)
    };
    let resolved = match resolved {
        Ok(value) => value,
        Err(code) => {
            responder.respond(protocol_error_with_code(StatusCode::NOT_FOUND, code));
            return;
        }
    };
    std::mem::drop(dispatch_protocol_source(
        resolved,
        method,
        range_header,
        state.client.clone(),
        None,
        move |response| responder.respond(response),
    ));
}

type ProtocolReadCurrent = dyn Fn() -> Result<(), &'static str> + Send + Sync;

/// The owner comes only from the native instance binding. The child supplies a
/// source ID, never an alternate identity or a main-window media-list scope.
pub(crate) fn captured_component_media_source_protocol(
    app: &tauri::AppHandle,
    source: &ComponentInstanceSourceBinding,
    current: impl Fn() -> Result<(), &'static str> + Send + Sync + 'static,
    request: tauri::http::Request<Vec<u8>>,
    respond: impl FnOnce(tauri::http::Response<Vec<u8>>) + Send + 'static,
) {
    use tauri::http::{StatusCode, header};

    let current: Arc<ProtocolReadCurrent> = Arc::new(current);
    let now_unix_ms = match crate::ipc::unix_time_ms() {
        Ok(value) => value,
        Err(_) => {
            respond(protocol_error(StatusCode::SERVICE_UNAVAILABLE));
            return;
        }
    };
    let state = app.state::<DesktopMediaSourceState>();
    let resolved = match prepare_component_protocol_source(
        &state,
        &source.descriptor(),
        current.as_ref(),
        &request,
        now_unix_ms,
    ) {
        Ok(source) => source,
        Err(response) => {
            respond(response);
            return;
        }
    };
    let range_header = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    std::mem::drop(dispatch_protocol_source(
        resolved,
        request.method().clone(),
        range_header,
        state.client.clone(),
        Some(current),
        respond,
    ));
}

fn prepare_component_protocol_source(
    state: &DesktopMediaSourceState,
    captured: &ComponentInstanceSourceDescriptor,
    current: &ProtocolReadCurrent,
    request: &tauri::http::Request<Vec<u8>>,
    now_unix_ms: u64,
) -> Result<ResolvedProtocolSource, tauri::http::Response<Vec<u8>>> {
    use tauri::http::{Method, StatusCode, header};

    if let Some(response) = protocol_current_error(Some(current)) {
        return Err(response);
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return Err(tauri::http::Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(Vec::new())
            .unwrap_or_else(|_| protocol_error(StatusCode::INTERNAL_SERVER_ERROR)));
    }
    // Wry reverses its Windows http://<scheme>.localhost workaround before
    // handing the request to this callback. Neither form admits URL aliases.
    let uri = request.uri();
    let valid_origin = matches!(
        (
            uri.scheme_str(),
            uri.authority().map(|value| value.as_str())
        ),
        (Some("yichen-media"), Some("localhost")) | (Some("http"), Some("yichen-media.localhost"))
    );
    let source_id = uri.path().strip_prefix('/').unwrap_or("");
    if !valid_origin
        || uri.query().is_some()
        || !request.body().is_empty()
        || !valid_source_id(source_id)
    {
        return Err(protocol_error(StatusCode::NOT_FOUND));
    }
    let owner = component_owner(&captured.component_id, &captured.instance_id);
    let resolved = if source_id.starts_with("net-") {
        state
            .resolve_remote_protocol_source_for_owner(
                source_id,
                &captured.person_id,
                Some(&captured.workspace_id),
                Some(&owner),
                now_unix_ms,
            )
            .map(ResolvedProtocolSource::Remote)
    } else {
        state
            .resolve_protocol_source_for_owner(
                source_id,
                &captured.person_id,
                Some(&captured.workspace_id),
                Some(&owner),
                now_unix_ms,
            )
            .map(ResolvedProtocolSource::Local)
    }
    .map_err(|code| protocol_error_with_code(StatusCode::NOT_FOUND, code))?;
    if let Some(response) = protocol_current_error(Some(current)) {
        return Err(response);
    }
    Ok(resolved)
}

fn protocol_current_error(
    current: Option<&ProtocolReadCurrent>,
) -> Option<tauri::http::Response<Vec<u8>>> {
    current.and_then(|current| {
        current()
            .err()
            .map(|code| protocol_error_with_code(tauri::http::StatusCode::FORBIDDEN, code))
    })
}

fn dispatch_protocol_source(
    resolved: ResolvedProtocolSource,
    method: tauri::http::Method,
    range_header: Option<String>,
    client: reqwest::Client,
    current: Option<Arc<ProtocolReadCurrent>>,
    respond: impl FnOnce(tauri::http::Response<Vec<u8>>) + Send + 'static,
) -> Option<tauri::async_runtime::JoinHandle<()>> {
    if let Some(response) = protocol_current_error(current.as_deref()) {
        respond(response);
        return None;
    }
    match resolved {
        ResolvedProtocolSource::Local(source) => {
            let Some(_permit) = ProtocolReadPermit::acquire(
                &source.active_protocol_requests,
                &source.global_protocol_requests,
            ) else {
                respond(protocol_overloaded_error());
                return None;
            };
            Some(tauri::async_runtime::spawn_blocking(move || {
                let _permit = _permit;
                if let Some(response) = protocol_current_error(current.as_deref()) {
                    respond(response);
                    return;
                }
                let response = protocol_source_response(&source, &method, range_header.as_deref());
                respond(protocol_current_error(current.as_deref()).unwrap_or(response));
            }))
        }
        ResolvedProtocolSource::Remote(source) => {
            let Some(_permit) = ProtocolReadPermit::acquire(
                &source.active_protocol_requests,
                &source.global_protocol_requests,
            ) else {
                respond(protocol_overloaded_error());
                return None;
            };
            Some(tauri::async_runtime::spawn(async move {
                if let Some(response) = protocol_current_error(current.as_deref()) {
                    respond(response);
                    return;
                }
                let response =
                    remote_protocol_response(&source, &method, range_header, _permit, &client)
                        .await;
                respond(protocol_current_error(current.as_deref()).unwrap_or(response));
            }))
        }
    }
}

struct ProtocolReadPermit {
    source: Arc<AtomicUsize>,
    global: Arc<AtomicUsize>,
}

impl ProtocolReadPermit {
    fn acquire(source_active: &Arc<AtomicUsize>, global: &Arc<AtomicUsize>) -> Option<Self> {
        if !try_increment_below(global, MAX_GLOBAL_PROTOCOL_REQUESTS) {
            return None;
        }
        if !try_increment_below(source_active, MAX_SOURCE_PROTOCOL_REQUESTS) {
            global.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self {
            source: Arc::clone(source_active),
            global: Arc::clone(global),
        })
    }
}

impl Drop for ProtocolReadPermit {
    fn drop(&mut self) {
        self.source.fetch_sub(1, Ordering::AcqRel);
        self.global.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_increment_below(counter: &AtomicUsize, maximum: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= maximum {
            return false;
        }
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(next) => current = next,
        }
    }
}

fn protocol_source_response(
    source: &ProtocolMediaSource,
    method: &tauri::http::Method,
    range_header: Option<&str>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method, StatusCode};

    if let Err(code) = qualify_protocol_source(source) {
        return protocol_error_with_code(StatusCode::NOT_FOUND, code);
    }
    if method == Method::HEAD {
        return protocol_response(
            StatusCode::OK,
            &source.mime_type,
            source.size_bytes,
            None,
            source.size_bytes,
            Vec::new(),
        );
    }
    let requested = match parse_range(range_header, source.size_bytes) {
        Ok(value) => value,
        Err(()) => return range_error(source.size_bytes),
    };
    if requested.is_none() {
        if source.size_bytes <= MAX_PROTOCOL_CHUNK_BYTES {
            let body = match read_range(source, 0, source.size_bytes - 1) {
                Ok(value) => value,
                Err(code) => return protocol_error_with_code(StatusCode::NOT_FOUND, code),
            };
            return protocol_response(
                StatusCode::OK,
                &source.mime_type,
                source.size_bytes,
                None,
                source.size_bytes,
                body,
            );
        }
        // WebView2 may begin media discovery with a plain GET before issuing
        // byte ranges. Serve the same bounded first chunk as `bytes=0-` so a
        // large local file remains streamable without reading it wholesale.
        let end = MAX_PROTOCOL_CHUNK_BYTES - 1;
        let body = match read_range(source, 0, end) {
            Ok(value) => value,
            Err(code) => return protocol_error_with_code(StatusCode::NOT_FOUND, code),
        };
        return protocol_response(
            StatusCode::PARTIAL_CONTENT,
            &source.mime_type,
            source.size_bytes,
            Some((0, end)),
            MAX_PROTOCOL_CHUNK_BYTES,
            body,
        );
    }
    let start = requested.map_or(0, |(start, _)| start);
    let requested_end = requested
        .and_then(|(_, end)| end)
        .unwrap_or(source.size_bytes.saturating_sub(1));
    let end = requested_end.min(
        start
            .saturating_add(MAX_PROTOCOL_CHUNK_BYTES.saturating_sub(1))
            .min(source.size_bytes.saturating_sub(1)),
    );
    let content_length = end.saturating_sub(start).saturating_add(1);
    let body = match read_range(source, start, end) {
        Ok(value) => value,
        Err(code) => return protocol_error_with_code(StatusCode::NOT_FOUND, code),
    };
    protocol_response(
        StatusCode::PARTIAL_CONTENT,
        &source.mime_type,
        source.size_bytes,
        Some((start, end)),
        content_length,
        body,
    )
}

fn valid_source_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn header_map(headers: &[(String, String)]) -> Result<reqwest::header::HeaderMap, &'static str> {
    let mut map = reqwest::header::HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "media_source.token_headers_invalid")?;
        let value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|_| "media_source.token_headers_invalid")?;
        map.insert(name, value);
    }
    Ok(map)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UpstreamContentRange {
    start: u64,
    end: u64,
    total: u64,
}

fn parse_content_range(value: &str) -> Option<UpstreamContentRange> {
    let (unit, value) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.parse::<u64>().ok()?;
    let end = end.parse::<u64>().ok()?;
    let total = total.parse::<u64>().ok()?;
    if total == 0 || start > end || end >= total {
        return None;
    }
    Some(UpstreamContentRange { start, end, total })
}

fn parse_content_range_total(value: &str) -> Option<u64> {
    parse_content_range(value).map(|range| range.total)
}

fn probe_size_from_headers(
    status: reqwest::StatusCode,
    headers: &req_header::HeaderMap,
    ranged_request: bool,
) -> Option<u64> {
    if !status.is_success() {
        return None;
    }
    if ranged_request
        && let Some(total) = headers
            .get(req_header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range_total)
    {
        return Some(total);
    }
    if ranged_request && status != reqwest::StatusCode::OK {
        return None;
    }
    headers
        .get(req_header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
}

fn media_type_from_headers(
    headers: &req_header::HeaderMap,
    kind: MediaSourceKind,
) -> Option<String> {
    let value = headers.get(req_header::CONTENT_TYPE)?.to_str().ok()?;
    let media_type = value.split(';').next()?.trim().to_ascii_lowercase();
    let expected_prefix = match kind {
        MediaSourceKind::Audio => "audio/",
        MediaSourceKind::Video => "video/",
    };
    if media_type.len() > 128
        || media_type.len() == expected_prefix.len()
        || !media_type.starts_with(expected_prefix)
        || !media_type.is_ascii()
        || media_type
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return None;
    }
    Some(media_type)
}

fn network_source_probe_from_headers(
    status: reqwest::StatusCode,
    headers: &req_header::HeaderMap,
    ranged_request: bool,
    token: &NetworkStreamToken,
) -> Option<NetworkSourceProbe> {
    let size_bytes = probe_size_from_headers(status, headers, ranged_request)?;
    let mime_type =
        media_type_from_headers(headers, token.kind).unwrap_or_else(|| token.mime_type.clone());
    Some(NetworkSourceProbe {
        size_bytes,
        mime_type,
    })
}

fn network_probe_error(status: reqwest::StatusCode) -> &'static str {
    match status.as_u16() {
        401 => "media_source.upstream_http_401",
        403 => "media_source.upstream_http_403",
        404 => "media_source.upstream_http_404",
        410 => "media_source.upstream_http_410",
        429 => "media_source.upstream_http_429",
        500..=599 => "media_source.upstream_http_5xx",
        _ if status.is_success() => "media_source.upstream_metadata_invalid",
        _ => "media_source.upstream_http_error",
    }
}

fn network_probe_error_priority(code: &str) -> u8 {
    match code {
        "media_source.upstream_http_401"
        | "media_source.upstream_http_403"
        | "media_source.upstream_http_404"
        | "media_source.upstream_http_410"
        | "media_source.upstream_http_429" => 3,
        "media_source.upstream_metadata_invalid" | "media_source.upstream_http_5xx" => 2,
        _ => 1,
    }
}

fn preferred_network_probe_error(current: &'static str, candidate: &'static str) -> &'static str {
    if network_probe_error_priority(candidate) > network_probe_error_priority(current) {
        candidate
    } else {
        current
    }
}

fn resolve_redirect(base: &str, location: &str) -> Result<String, ()> {
    let base = reqwest::Url::parse(base).map_err(|_| ())?;
    let resolved = base.join(location).map_err(|_| ())?;
    if !matches!(resolved.scheme(), "http" | "https")
        || resolved.host_str().unwrap_or("").is_empty()
    {
        return Err(());
    }
    Ok(resolved.to_string())
}

struct PlannedRange {
    upstream_range: Option<String>,
    response_range: Option<(u64, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteBodyPlan {
    Full {
        expected_length: u64,
    },
    Ranged {
        upstream_length: u64,
        slice_start: u64,
        slice_end_exclusive: u64,
    },
}

fn plan_remote_range(range_header: Option<&str>, size_bytes: u64) -> Result<PlannedRange, ()> {
    let parsed = parse_range(range_header, size_bytes)?;
    match parsed {
        Some((start, requested_end)) => {
            let end = requested_end
                .unwrap_or(size_bytes.saturating_sub(1))
                .min(size_bytes.saturating_sub(1));
            let bounded_end =
                end.min(start.saturating_add(MAX_PROTOCOL_CHUNK_BYTES.saturating_sub(1)));
            Ok(PlannedRange {
                upstream_range: Some(format!("bytes={start}-{bounded_end}")),
                response_range: Some((start, bounded_end)),
            })
        }
        None => {
            if size_bytes > MAX_PROTOCOL_CHUNK_BYTES {
                Ok(PlannedRange {
                    upstream_range: Some(format!("bytes=0-{}", MAX_PROTOCOL_CHUNK_BYTES - 1)),
                    response_range: Some((0, MAX_PROTOCOL_CHUNK_BYTES - 1)),
                })
            } else {
                Ok(PlannedRange {
                    upstream_range: None,
                    response_range: None,
                })
            }
        }
    }
}

fn plan_remote_body(
    planned: &PlannedRange,
    upstream_status: reqwest::StatusCode,
    content_range: Option<&str>,
    size_bytes: u64,
) -> Result<RemoteBodyPlan, &'static str> {
    let Some((requested_start, requested_end)) = planned.response_range else {
        if upstream_status != reqwest::StatusCode::OK {
            return Err("upstream_full_response_invalid");
        }
        return Ok(RemoteBodyPlan::Full {
            expected_length: size_bytes,
        });
    };
    if upstream_status != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err("upstream_range_ignored");
    }
    let upstream = content_range
        .and_then(parse_content_range)
        .ok_or("upstream_content_range_invalid")?;
    if upstream.total != size_bytes
        || upstream.start > requested_start
        || upstream.end < requested_end
    {
        return Err("upstream_content_range_mismatch");
    }
    let upstream_length = upstream
        .end
        .checked_sub(upstream.start)
        .and_then(|value| value.checked_add(1))
        .ok_or("upstream_content_range_invalid")?;
    if upstream_length > MAX_PROTOCOL_CHUNK_BYTES {
        return Err("upstream_range_oversized");
    }
    let slice_start = requested_start
        .checked_sub(upstream.start)
        .ok_or("upstream_content_range_mismatch")?;
    let slice_end_exclusive = requested_end
        .checked_sub(upstream.start)
        .and_then(|value| value.checked_add(1))
        .ok_or("upstream_content_range_mismatch")?;
    Ok(RemoteBodyPlan::Ranged {
        upstream_length,
        slice_start,
        slice_end_exclusive,
    })
}

fn normalize_remote_body(plan: RemoteBodyPlan, body: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    match plan {
        RemoteBodyPlan::Full { expected_length } => {
            if body.len() as u64 != expected_length {
                return Err("upstream_body_length_mismatch");
            }
            Ok(body)
        }
        RemoteBodyPlan::Ranged {
            upstream_length,
            slice_start,
            slice_end_exclusive,
        } => {
            if body.len() as u64 != upstream_length {
                return Err("upstream_body_length_mismatch");
            }
            let slice_start =
                usize::try_from(slice_start).map_err(|_| "upstream_content_range_invalid")?;
            let slice_end_exclusive = usize::try_from(slice_end_exclusive)
                .map_err(|_| "upstream_content_range_invalid")?;
            body.get(slice_start..slice_end_exclusive)
                .map(|slice| slice.to_vec())
                .ok_or("upstream_content_range_mismatch")
        }
    }
}

async fn read_remote_body(
    response: &mut reqwest::Response,
    limit: u64,
) -> Result<Vec<u8>, &'static str> {
    let mut body = Vec::new();
    loop {
        if body.len() as u64 > limit {
            return Err("media_source.upstream_oversized");
        }
        let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "media_source.upstream_unavailable")?
        else {
            break;
        };
        body.extend_from_slice(&chunk);
    }
    if body.len() as u64 > limit {
        return Err("media_source.upstream_oversized");
    }
    Ok(body)
}

async fn remote_protocol_response(
    source: &RemoteProtocolSource,
    method: &tauri::http::Method,
    range_header: Option<String>,
    _permit: ProtocolReadPermit,
    client: &reqwest::Client,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method as TauriMethod, StatusCode};

    if source.cancelled.load(Ordering::Acquire) {
        return protocol_error(StatusCode::NOT_FOUND);
    }
    let planned = match plan_remote_range(range_header.as_deref(), source.size_bytes) {
        Ok(planned) => planned,
        Err(()) => return range_error(source.size_bytes),
    };
    let mut current_url = source.upstream_url.clone();
    for _ in 0..=NETWORK_REDIRECT_LIMIT {
        if source.cancelled.load(Ordering::Acquire) {
            return protocol_error(StatusCode::NOT_FOUND);
        }
        let request = if method == TauriMethod::HEAD {
            client.head(&current_url)
        } else {
            client.get(&current_url)
        };
        let request = match header_map(&source.request_headers) {
            Ok(headers) => request.headers(headers),
            Err(_) => return protocol_error(StatusCode::INTERNAL_SERVER_ERROR),
        };
        let request = if let Some(range) = &planned.upstream_range {
            request.header(req_header::RANGE, range.clone())
        } else {
            request
        };
        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => return protocol_error(StatusCode::BAD_GATEWAY),
        };
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(req_header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
            else {
                return protocol_error(StatusCode::BAD_GATEWAY);
            };
            match resolve_redirect(&current_url, &location) {
                Ok(next) => current_url = next,
                Err(()) => return protocol_error(StatusCode::BAD_GATEWAY),
            }
            continue;
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return protocol_error_with_code(StatusCode::FORBIDDEN, "network_forbidden");
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return protocol_too_many_requests();
        }
        if !status.is_success() {
            return protocol_error(StatusCode::BAD_GATEWAY);
        }
        if method == TauriMethod::HEAD {
            return protocol_response(
                StatusCode::OK,
                &source.mime_type,
                source.size_bytes,
                None,
                source.size_bytes,
                Vec::new(),
            );
        }
        let body_plan = match plan_remote_body(
            &planned,
            status,
            response
                .headers()
                .get(req_header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok()),
            source.size_bytes,
        ) {
            Ok(plan) => plan,
            Err(code) => return protocol_error_with_code(StatusCode::BAD_GATEWAY, code),
        };
        let mut response = response;
        let body = match read_remote_body(&mut response, MAX_PROTOCOL_CHUNK_BYTES).await {
            Ok(body) => body,
            Err(_) => return protocol_error(StatusCode::BAD_GATEWAY),
        };
        let body = match normalize_remote_body(body_plan, body) {
            Ok(body) => body,
            Err(code) => return protocol_error_with_code(StatusCode::BAD_GATEWAY, code),
        };
        if source.cancelled.load(Ordering::Acquire) {
            return protocol_error(StatusCode::NOT_FOUND);
        }
        match planned.response_range {
            Some((start, end)) => {
                return protocol_response(
                    StatusCode::PARTIAL_CONTENT,
                    &source.mime_type,
                    source.size_bytes,
                    Some((start, end)),
                    body.len() as u64,
                    body,
                );
            }
            None => {
                return protocol_response(
                    StatusCode::OK,
                    &source.mime_type,
                    source.size_bytes,
                    None,
                    body.len() as u64,
                    body,
                );
            }
        }
    }
    protocol_error(StatusCode::BAD_GATEWAY)
}

fn protocol_error_with_code(
    status: tauri::http::StatusCode,
    code: &'static str,
) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header("x-yichen-error", code)
        .body(Vec::new())
        .unwrap_or_else(|_| protocol_error(tauri::http::StatusCode::INTERNAL_SERVER_ERROR))
}

fn protocol_too_many_requests() -> tauri::http::Response<Vec<u8>> {
    protocol_overloaded_error()
}

fn read_range(source: &ProtocolMediaSource, start: u64, end: u64) -> Result<Vec<u8>, &'static str> {
    let length = bounded_media_range_length(start, end, source.size_bytes)?;
    if let MediaSourceReader::LocalFile(reader) = &source.reader {
        return reader.read_range(start, end, source.size_bytes);
    }
    let MediaSourceReader::ControlledFile { file, modified, .. } = &source.reader else {
        return Err("media_source.reference_invalid");
    };
    let mut file = file.lock().map_err(|_| "media_source.state_unavailable")?;
    let mut read = || -> Result<Vec<u8>, std::io::Error> {
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.len() != source.size_bytes
            || metadata.modified()? != *modified
        {
            return Err(std::io::Error::other("media source changed"));
        }
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; length];
        file.read_exact(&mut bytes)?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.len() != source.size_bytes
            || metadata.modified()? != *modified
        {
            return Err(std::io::Error::other("media source changed"));
        }
        Ok(bytes)
    };
    read().map_err(|_| "media_source.reference_invalid")
}

fn qualify_protocol_source(source: &ProtocolMediaSource) -> Result<(), &'static str> {
    match &source.reader {
        MediaSourceReader::ControlledFile { file, modified, .. } => {
            validate_file_snapshot(file, source.size_bytes, *modified)
        }
        MediaSourceReader::LocalFile(reader) => reader.qualify_current(),
    }
}

fn bounded_media_range_length(
    start: u64,
    end: u64,
    total_bytes: u64,
) -> Result<usize, &'static str> {
    if end >= total_bytes {
        return Err("media_source.range_invalid");
    }
    let length = end
        .checked_sub(start)
        .and_then(|value| value.checked_add(1))
        .ok_or("media_source.range_invalid")?;
    if length > MAX_PROTOCOL_CHUNK_BYTES {
        return Err("media_source.range_invalid");
    }
    usize::try_from(length).map_err(|_| "media_source.range_invalid")
}

fn read_transfer_range(
    source: &mut impl TransferSource,
    object: &TransferObjectRef,
    start: u64,
    end: u64,
    total_bytes: u64,
) -> Result<Vec<u8>, &'static str> {
    let length = bounded_media_range_length(start, end, total_bytes)?;
    let mut bytes = Vec::with_capacity(length);
    let mut offset = start;
    while bytes.len() < length {
        let chunk_length = (length - bytes.len()).min(TRANSFER_CHUNK_BYTES as usize) as u32;
        let chunk = source
            .read_chunk(object, offset, chunk_length)
            .map_err(local_file_core_error_code)?;
        if chunk.len() != chunk_length as usize {
            return Err("local_files.storage_integrity");
        }
        bytes.extend_from_slice(&chunk);
        offset = offset
            .checked_add(u64::from(chunk_length))
            .ok_or("media_source.range_invalid")?;
    }
    Ok(bytes)
}

fn local_file_core_error_code(error: CoreError) -> &'static str {
    match error {
        CoreError::AuthorizationDenied | CoreError::Revoked => "local_files.denied",
        CoreError::Conflict | CoreError::ReceiptMismatch => "local_files.conflict",
        CoreError::LimitExceeded => "local_files.limit_exceeded",
        CoreError::Integrity => "local_files.storage_integrity",
        CoreError::SourceUnavailable | CoreError::Expired => "local_files.unavailable",
        CoreError::StorageUnavailable => "local_files.storage_unavailable",
        CoreError::EffectUncertain => "local_files.effect_uncertain",
        CoreError::InvalidContract | CoreError::InvalidState | CoreError::UnsupportedVersion => {
            "local_files.invalid_request"
        }
    }
}

fn protocol_response(
    status: tauri::http::StatusCode,
    mime_type: &str,
    total_size_bytes: u64,
    range: Option<(u64, u64)>,
    content_length: u64,
    body: Vec<u8>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::header;

    let mut builder = tauri::http::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime_type)
        .header(header::CONTENT_LENGTH, content_length.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline");
    if let Some((start, end)) = range {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total_size_bytes}"),
        );
    }
    builder
        .body(body)
        .unwrap_or_else(|_| protocol_error(tauri::http::StatusCode::INTERNAL_SERVER_ERROR))
}

fn range_error(total_size_bytes: u64) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(tauri::http::StatusCode::RANGE_NOT_SATISFIABLE)
        .header(
            tauri::http::header::CONTENT_RANGE,
            format!("bytes */{total_size_bytes}"),
        )
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .body(Vec::new())
        .unwrap_or_else(|_| protocol_error(tauri::http::StatusCode::INTERNAL_SERVER_ERROR))
}

fn protocol_overloaded_error() -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(tauri::http::StatusCode::TOO_MANY_REQUESTS)
        .header(tauri::http::header::RETRY_AFTER, "1")
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header("x-yichen-error", "media_concurrency_limited")
        .body(Vec::new())
        .unwrap_or_else(|_| protocol_error(tauri::http::StatusCode::INTERNAL_SERVER_ERROR))
}

fn protocol_error(status: tauri::http::StatusCode) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Vec::new())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use tauri::http::{Method, StatusCode, header};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn spawn_single_range_server(
        bytes: Vec<u8>,
        content_type: &'static str,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("range listener");
        let address = listener.local_addr().expect("range address");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("range request");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while request.len() < 4096 && !request.windows(4).any(|part| part == b"\r\n\r\n") {
                let length = stream.read(&mut chunk).expect("read range request");
                if length == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..length]);
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request.contains("Range: bytes=0-0") || request.contains("range: bytes=0-0"));
            let response = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("write range headers");
            stream.write_all(&bytes[..1]).expect("write range body");
        });
        (format!("http://{address}/track.m4a"), handle)
    }

    fn spawn_probe_and_playback_range_server(
        bytes: Vec<u8>,
        content_type: &'static str,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("transport listener");
        let address = listener.local_addr().expect("transport address");
        let handle = thread::spawn(move || {
            for (expected_range, expected_path, redirect) in [
                ("bytes=0-0", "/track.m4a", true),
                ("bytes=0-0", "/cdn/track.m4a", false),
                ("bytes=2-5", "/track.m4a", true),
                ("bytes=2-5", "/cdn/track.m4a", false),
            ] {
                let (mut stream, _) = listener.accept().expect("transport request");
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while request.len() < 4096 && !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let length = stream.read(&mut chunk).expect("read transport request");
                    if length == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..length]);
                }
                let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
                assert!(request.starts_with(&format!("get {expected_path} http/1.1")));
                assert!(request.contains(&format!("range: {expected_range}")));
                assert!(request.contains("x-probe-scope: opaque"));
                if redirect {
                    stream
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: /cdn/track.m4a\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .expect("write transport redirect");
                    continue;
                }
                let (start, end) = if expected_range == "bytes=0-0" {
                    (0_usize, 0_usize)
                } else {
                    (2_usize, 5_usize)
                };
                let body = &bytes[start..=end];
                let response = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    body.len(),
                    bytes.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write transport headers");
                stream.write_all(body).expect("write transport body");
            }
        });
        (format!("http://{address}/track.m4a"), handle)
    }

    fn test_file(name: &str, bytes: &[u8]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "yichen-media-source-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("media test root");
        let path = root.join(name);
        fs::write(&path, bytes).expect("media fixture");
        path.canonicalize().expect("canonical media fixture")
    }

    fn protocol_fixture(path: &Path, mime_type: &str) -> ProtocolMediaSource {
        let file = open_readonly_media_file(path).expect("open protocol fixture");
        let metadata = file.metadata().expect("protocol fixture metadata");
        ProtocolMediaSource {
            reader: MediaSourceReader::ControlledFile {
                path: path.to_path_buf(),
                file: Arc::new(Mutex::new(file)),
                modified: metadata.modified().expect("protocol fixture modified"),
            },
            mime_type: mime_type.to_owned(),
            size_bytes: metadata.len(),
            active_protocol_requests: Arc::new(AtomicUsize::new(0)),
            global_protocol_requests: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn content_length(response: &tauri::http::Response<Vec<u8>>) -> &str {
        response
            .headers()
            .get(header::CONTENT_LENGTH)
            .expect("content length")
            .to_str()
            .expect("content length text")
    }

    fn open_fixture(
        bytes: &[u8],
        now_unix_ms: u64,
    ) -> (
        PathBuf,
        Arc<ControlledFileRegistry>,
        DesktopMediaSourceState,
        MediaSourceOpenResult,
    ) {
        let path = test_file("track.mp3", bytes);
        let files = Arc::new(ControlledFileRegistry::default());
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let selected = files
            .register_user_selection(
                scope,
                &path,
                now_unix_ms,
                now_unix_ms + MEDIA_SOURCE_TTL_MS * 3,
            )
            .expect("selection");
        let state = DesktopMediaSourceState::new(Arc::clone(&files));
        let opened = state
            .open(
                &MediaSourceOpenRequest {
                    component_id: "yichen.music_player".to_owned(),
                    instance_id: "music-instance-01".to_owned(),
                    reference_id: selected.reference_id,
                    kind: MediaSourceKind::Audio,
                    display_name: "track.mp3".to_owned(),
                    mime_type: "audio/mpeg".to_owned(),
                },
                "person-01",
                now_unix_ms,
            )
            .expect("open media source");
        (path, files, state, opened)
    }

    struct CountingTransferSource {
        bytes: Vec<u8>,
        object: TransferObjectRef,
        calls: Vec<(u64, u32)>,
        fail_after: Option<usize>,
        short_chunk: bool,
    }

    impl TransferSource for CountingTransferSource {
        fn describe(&self) -> Result<yichen_transfer::core::SourceSnapshot, CoreError> {
            Ok(yichen_transfer::core::SourceSnapshot {
                object: self.object.clone(),
                total_bytes: self.bytes.len() as u64,
            })
        }

        fn read_chunk(
            &mut self,
            object: &TransferObjectRef,
            offset: u64,
            length: u32,
        ) -> Result<Vec<u8>, CoreError> {
            if object != &self.object {
                return Err(CoreError::Conflict);
            }
            assert!(length > 0 && length <= TRANSFER_CHUNK_BYTES);
            let call = self.calls.len();
            self.calls.push((offset, length));
            if self.fail_after.is_some_and(|after| call >= after) {
                return Err(CoreError::AuthorizationDenied);
            }
            let end = offset as usize + length as usize - usize::from(self.short_chunk);
            Ok(self.bytes[offset as usize..end].to_vec())
        }
    }

    fn counting_transfer_source() -> CountingTransferSource {
        CountingTransferSource {
            bytes: (0..MAX_PROTOCOL_CHUNK_BYTES + 69)
                .map(|index| (index % 251) as u8)
                .collect(),
            object: TransferObjectRef {
                domain: "system.local_file_manager".into(),
                object_id: "a".repeat(64),
                version: "b".repeat(64),
                binding_generation: 1,
            },
            calls: Vec::new(),
            fail_after: None,
            short_chunk: false,
        }
    }

    #[test]
    fn transfer_media_ranges_split_exactly_at_the_native_limit_without_a_probe_read() {
        let mut source = counting_transfer_source();
        let object = source.object.clone();
        let total = source.bytes.len() as u64;
        let start = 17;
        let end = start + MAX_PROTOCOL_CHUNK_BYTES - 1;
        let bytes =
            read_transfer_range(&mut source, &object, start, end, total).expect("bounded range");
        assert_eq!(bytes, source.bytes[start as usize..=end as usize]);
        assert_eq!(
            source.calls,
            (0..4)
                .map(|chunk| (
                    start + chunk * u64::from(TRANSFER_CHUNK_BYTES),
                    TRANSFER_CHUNK_BYTES
                ))
                .collect::<Vec<_>>()
        );

        source.calls.clear();
        let end = start + u64::from(TRANSFER_CHUNK_BYTES) + 7;
        let bytes =
            read_transfer_range(&mut source, &object, start, end, total).expect("range with tail");
        assert_eq!(bytes, source.bytes[start as usize..=end as usize]);
        assert_eq!(
            source.calls,
            vec![
                (start, TRANSFER_CHUNK_BYTES),
                (start + u64::from(TRANSFER_CHUNK_BYTES), 8)
            ]
        );

        source.calls.clear();
        for (start, end) in [(0, MAX_PROTOCOL_CHUNK_BYTES), (total, total), (10, 9)] {
            assert_eq!(
                read_transfer_range(&mut source, &object, start, end, total),
                Err("media_source.range_invalid")
            );
        }
        assert!(
            source.calls.is_empty(),
            "invalid ranges must not issue native body reads"
        );
    }

    #[test]
    fn transfer_media_range_rejects_short_chunks_and_discards_partially_failed_bodies() {
        let mut source = counting_transfer_source();
        let object = source.object.clone();
        let total = source.bytes.len() as u64;
        source.short_chunk = true;
        assert_eq!(
            read_transfer_range(&mut source, &object, 3, 7, total),
            Err("local_files.storage_integrity")
        );

        source.short_chunk = false;
        source.calls.clear();
        source.fail_after = Some(1);
        assert_eq!(
            read_transfer_range(
                &mut source,
                &object,
                3,
                u64::from(TRANSFER_CHUNK_BYTES) + 7,
                total
            ),
            Err("local_files.denied")
        );
        assert_eq!(source.calls.len(), 2);
    }

    #[test]
    fn protocol_head_qualifies_metadata_without_reading_a_body_or_changing_the_cursor() {
        let path = test_file("head.mp3", b"0123456789");
        let mut source = protocol_fixture(&path, "audio/mpeg");
        let MediaSourceReader::ControlledFile { file, .. } = &source.reader else {
            panic!("controlled fixture");
        };
        file.lock()
            .expect("file")
            .seek(SeekFrom::Start(5))
            .expect("seek fixture");
        let response = protocol_source_response(&source, &Method::HEAD, Some("bytes=1-8"));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(content_length(&response), "10");
        assert!(response.body().is_empty());
        assert_eq!(
            file.lock()
                .expect("file")
                .stream_position()
                .expect("cursor"),
            5
        );

        source.size_bytes += 1;
        let response = protocol_source_response(&source, &Method::HEAD, None);
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers()["x-yichen-error"],
            "media_source.reference_invalid"
        );
        assert!(response.body().is_empty());
        drop(source);
        fs::remove_dir_all(path.parent().expect("head parent")).expect("head cleanup");
    }

    #[test]
    fn media_type_allowlist_is_explicit() {
        assert_eq!(
            detect_media_type(Path::new("movie.mp4"), MediaSourceKind::Video),
            Some((MediaSourceKind::Video, "video/mp4"))
        );
        assert_eq!(
            detect_media_type(Path::new("track.mp4"), MediaSourceKind::Audio),
            Some((MediaSourceKind::Audio, "audio/mp4"))
        );
        assert_eq!(
            detect_media_type(Path::new("track.FLAC"), MediaSourceKind::Audio),
            Some((MediaSourceKind::Audio, "audio/flac"))
        );
        assert_eq!(
            detect_media_type(Path::new("page.html"), MediaSourceKind::Audio),
            None
        );
    }

    #[test]
    fn range_parser_supports_open_bounded_and_suffix_ranges() {
        assert_eq!(parse_range(None, 20), Ok(None));
        assert_eq!(parse_range(Some("bytes=2-8"), 20), Ok(Some((2, Some(8)))));
        assert_eq!(parse_range(Some("bytes=9-"), 20), Ok(Some((9, None))));
        assert_eq!(parse_range(Some("bytes=-4"), 20), Ok(Some((16, Some(19)))));
        assert!(parse_range(Some("bytes=20-"), 20).is_err());
        assert!(parse_range(Some("bytes=8-2"), 20).is_err());
        assert!(parse_range(Some("bytes=1-2,4-5"), 20).is_err());
    }

    #[test]
    fn fingerprint_is_the_sha256_of_the_complete_file() {
        let known = test_file("known.mp3", b"abc");
        assert_eq!(
            media_fingerprint(&known, 3).expect("known fingerprint"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut first = vec![b'a'; 3 * 1_048_576];
        let mut second = first.clone();
        first[1_500_000] = b'x';
        second[1_500_000] = b'y';
        let first_path = test_file("first.mp3", &first);
        let second_path = test_file("second.mp3", &second);
        assert_ne!(
            media_fingerprint(&first_path, first.len() as u64).expect("first fingerprint"),
            media_fingerprint(&second_path, second.len() as u64).expect("second fingerprint")
        );

        fs::remove_dir_all(known.parent().expect("known parent")).expect("known cleanup");
        fs::remove_dir_all(first_path.parent().expect("first parent")).expect("first cleanup");
        fs::remove_dir_all(second_path.parent().expect("second parent")).expect("second cleanup");
    }

    #[test]
    fn protocol_serves_bounded_first_get_and_range_continuations() {
        let bytes = (0..(MAX_PROTOCOL_CHUNK_BYTES + 17))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let path = test_file("large.mp3", &bytes);
        let source = protocol_fixture(&path, "audio/mpeg");

        let get = protocol_source_response(&source, &Method::GET, None);
        assert_eq!(get.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(get.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(content_length(&get), MAX_PROTOCOL_CHUNK_BYTES.to_string());
        assert_eq!(get.body(), &bytes[..MAX_PROTOCOL_CHUNK_BYTES as usize]);
        assert_eq!(get.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            get.headers()[header::CONTENT_RANGE],
            format!("bytes 0-{}/{}", MAX_PROTOCOL_CHUNK_BYTES - 1, bytes.len())
        );

        let head = protocol_source_response(&source, &Method::HEAD, None);
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(head.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(content_length(&head), bytes.len().to_string());
        assert!(head.body().is_empty());

        let range = protocol_source_response(&source, &Method::GET, Some("bytes=2-5"));
        assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(content_length(&range), "4");
        assert_eq!(range.body(), &bytes[2..=5]);
        assert_eq!(
            range.headers()[header::CONTENT_RANGE],
            format!("bytes 2-5/{}", bytes.len())
        );

        let open_range = protocol_source_response(&source, &Method::GET, Some("bytes=0-"));
        assert_eq!(open_range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            content_length(&open_range),
            MAX_PROTOCOL_CHUNK_BYTES.to_string()
        );
        assert_eq!(open_range.body().len() as u64, MAX_PROTOCOL_CHUNK_BYTES);

        let continuation = protocol_source_response(
            &source,
            &Method::GET,
            Some(&format!("bytes={}-", MAX_PROTOCOL_CHUNK_BYTES)),
        );
        assert_eq!(continuation.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(content_length(&continuation), "17");
        assert_eq!(
            continuation.body(),
            &bytes[MAX_PROTOCOL_CHUNK_BYTES as usize..]
        );
        assert_eq!(
            continuation.headers()[header::CONTENT_RANGE],
            format!(
                "bytes {}-{}/{}",
                MAX_PROTOCOL_CHUNK_BYTES,
                bytes.len() - 1,
                bytes.len()
            )
        );

        let small_bytes = b"small fixture";
        let small_path = test_file("small.mp3", small_bytes);
        let small_source = protocol_fixture(&small_path, "audio/mpeg");
        let small_get = protocol_source_response(&small_source, &Method::GET, None);
        assert_eq!(small_get.status(), StatusCode::OK);
        assert_eq!(small_get.body(), small_bytes);
        assert!(small_get.headers().get(header::CONTENT_RANGE).is_none());

        let head_with_invalid_range = protocol_source_response(
            &source,
            &Method::HEAD,
            Some(&format!("bytes={}-", bytes.len())),
        );
        assert_eq!(head_with_invalid_range.status(), StatusCode::OK);
        assert_eq!(
            content_length(&head_with_invalid_range),
            bytes.len().to_string()
        );
        assert!(head_with_invalid_range.body().is_empty());
        assert!(
            head_with_invalid_range
                .headers()
                .get(header::CONTENT_RANGE)
                .is_none()
        );
        drop(source);
        drop(small_source);
        fs::remove_dir_all(path.parent().expect("media parent")).expect("media cleanup");
        fs::remove_dir_all(small_path.parent().expect("small media parent"))
            .expect("small media cleanup");
    }

    #[test]
    fn local_audio_open_resolves_to_the_managed_protocol_bytes() {
        let bytes = b"local audio fixture";
        let (path, files, state, opened) = open_fixture(bytes, 1_000);
        assert_eq!(opened.mime_type, "audio/mpeg");
        assert!(opened.url.ends_with(&format!("/{}", opened.source_id)));

        let source = state
            .resolve_protocol_source(&opened.source_id, "person-01", None, 1_001)
            .expect("resolve local protocol source");
        let response = protocol_source_response(&source, &Method::GET, None);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(response.body(), bytes);

        drop(source);
        drop(state);
        drop(files);
        fs::remove_dir_all(path.parent().expect("local audio parent"))
            .expect("local audio cleanup");
    }

    #[test]
    fn protocol_request_permits_bound_per_source_and_global_concurrency() {
        let path = test_file("permit.mp3", b"permit fixture");
        let source = protocol_fixture(&path, "audio/mpeg");
        let permits = (0..MAX_SOURCE_PROTOCOL_REQUESTS)
            .map(|_| {
                ProtocolReadPermit::acquire(
                    &source.active_protocol_requests,
                    &source.global_protocol_requests,
                )
                .expect("source permit")
            })
            .collect::<Vec<_>>();
        assert!(
            ProtocolReadPermit::acquire(
                &source.active_protocol_requests,
                &source.global_protocol_requests,
            )
            .is_none()
        );
        drop(permits);
        let permit = ProtocolReadPermit::acquire(
            &source.active_protocol_requests,
            &source.global_protocol_requests,
        )
        .expect("released source permit");
        drop(permit);

        source
            .global_protocol_requests
            .store(MAX_GLOBAL_PROTOCOL_REQUESTS, Ordering::Release);
        assert!(
            ProtocolReadPermit::acquire(
                &source.active_protocol_requests,
                &source.global_protocol_requests,
            )
            .is_none()
        );
        source.global_protocol_requests.store(0, Ordering::Release);
        let overloaded = protocol_overloaded_error();
        assert_eq!(overloaded.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(overloaded.headers()[header::RETRY_AFTER], "1");

        drop(source);
        fs::remove_dir_all(path.parent().expect("permit parent")).expect("permit cleanup");
    }

    #[cfg(windows)]
    #[test]
    fn active_media_lease_denies_same_path_write_and_delete_on_windows() {
        let (path, _files, state, opened) = open_fixture(b"stable handle", 2_000);
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());
        state
            .release(
                &MediaSourceReleaseRequest {
                    component_id: "yichen.music_player".to_owned(),
                    instance_id: "music-instance-01".to_owned(),
                    source_id: opened.source_id,
                },
                "person-01",
            )
            .expect("release stable handle");
        fs::remove_dir_all(path.parent().expect("stable handle parent"))
            .expect("stable handle cleanup");
    }

    #[cfg(not(windows))]
    #[test]
    fn protocol_reads_the_bound_handle_and_rejects_in_place_changes() {
        let original = b"bound-original";
        let replacement = b"path-replaced!";
        assert_eq!(original.len(), replacement.len());
        let path = test_file("bound.mp3", original);
        let moved = path.with_extension("moved");
        let source = protocol_fixture(&path, "audio/mpeg");
        fs::rename(&path, &moved).expect("move original inode");
        fs::write(&path, replacement).expect("replace source path");
        assert_eq!(
            read_range(&source, 0, original.len() as u64 - 1).expect("bound read"),
            original
        );
        fs::write(&moved, b"changed-size").expect("change bound inode");
        assert!(read_range(&source, 0, 2).is_err());
        drop(source);
        fs::remove_dir_all(path.parent().expect("bound parent")).expect("bound cleanup");
    }

    #[test]
    fn media_leases_are_scoped_released_and_idempotent() {
        let (path, files, state, opened) = open_fixture(b"media bytes", 1_000);
        let wrong_scope = MediaSourceReleaseRequest {
            component_id: "yichen.video_player".to_owned(),
            instance_id: "music-instance-01".to_owned(),
            source_id: opened.source_id.clone(),
        };
        assert_eq!(
            state.release(&wrong_scope, "person-01"),
            Err("media_source.scope_mismatch")
        );
        let release = MediaSourceReleaseRequest {
            component_id: "yichen.music_player".to_owned(),
            instance_id: "music-instance-01".to_owned(),
            source_id: opened.source_id.clone(),
        };
        assert_eq!(
            state.release(&release, "person-02"),
            Err("media_source.scope_mismatch")
        );
        assert!(
            state
                .release(&release, "person-01")
                .expect("release")
                .released
        );
        assert!(
            !state
                .release(&release, "person-01")
                .expect("idempotent release")
                .released
        );
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        assert!(
            files
                .resolve(
                    &opened.source_id,
                    &scope,
                    FileReferenceCapability::Read,
                    1_001,
                )
                .is_err()
        );
        fs::remove_dir_all(path.parent().expect("media parent")).expect("media cleanup");
    }

    #[test]
    fn protocol_access_renews_near_expiry_and_purges_expired_leases() {
        let (path, files, state, opened) = open_fixture(b"renewable media", 1_000);
        let original_expiry = opened.expires_at_unix_ms;
        let renewal_time = original_expiry - MEDIA_SOURCE_RENEW_WINDOW_MS;
        state
            .resolve_protocol_source(&opened.source_id, "person-01", None, renewal_time)
            .expect("renewed protocol source");
        let renewed_expiry = state
            .sources
            .lock()
            .expect("sources")
            .get(&opened.source_id)
            .expect("renewed lease")
            .expires_at_unix_ms;
        assert_eq!(renewed_expiry, renewal_time + MEDIA_SOURCE_TTL_MS);
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        assert!(
            files
                .resolve(
                    &opened.source_id,
                    &scope,
                    FileReferenceCapability::Read,
                    original_expiry + 1,
                )
                .is_ok()
        );
        assert!(matches!(
            state.resolve_protocol_source(&opened.source_id, "person-01", None, renewed_expiry),
            Err("media_source.reference_invalid")
        ));
        assert!(
            !state
                .sources
                .lock()
                .expect("sources")
                .contains_key(&opened.source_id)
        );
        assert!(
            files
                .resolve(
                    &opened.source_id,
                    &scope,
                    FileReferenceCapability::Read,
                    renewed_expiry,
                )
                .is_err()
        );
        fs::remove_dir_all(path.parent().expect("media parent")).expect("media cleanup");
    }

    fn network_token(provider_ref: &str) -> NetworkStreamToken {
        NetworkStreamToken {
            person_id: "person-01".to_owned(),
            owner: component_owner("yichen.video_player", "video-instance-01"),
            provider_id: "bilibili".to_owned(),
            provider_ref: provider_ref.to_owned(),
            kind: MediaSourceKind::Video,
            display_name: "network.mp4".to_owned(),
            mime_type: "video/mp4".to_owned(),
            upstream_url: "https://example.com/stream.mp4".to_owned(),
            request_headers: vec![("Referer".to_owned(), "https://www.bilibili.com/".to_owned())],
            expires_at_unix_ms: 10_000,
        }
    }

    fn network_open_request(provider_ref: &str) -> NetworkMediaSourceOpenRequest {
        NetworkMediaSourceOpenRequest {
            component_id: "yichen.video_player".to_owned(),
            instance_id: "video-instance-01".to_owned(),
            provider_id: "bilibili".to_owned(),
            provider_ref: provider_ref.to_owned(),
            kind: MediaSourceKind::Video,
            display_name: "network.mp4".to_owned(),
            mime_type: "video/mp4".to_owned(),
        }
    }

    fn module_owner(workspace: &str, instance: &str) -> MediaSourceConsumerOwner {
        MediaSourceConsumerOwner::Module {
            module_id: "system.multimedia".into(),
            workspace_id: workspace.into(),
            instance_id: instance.into(),
        }
    }

    #[test]
    fn module_local_file_consumer_requires_the_actual_local_owner_workspace() {
        let actor = TrustedFileActor::LocalOwner {
            owner_id: "person-01".into(),
            personal_workspace_id: "workspace-1".into(),
            device_id: "device-01".into(),
        };
        let module = module_owner("workspace-1", "multimedia-instance-1");
        validate_local_file_consumer(&module, "person-01", &actor).expect("actual local owner");
        validate_local_file_consumer(
            &component_owner("yichen.music_player", "legacy-instance"),
            "person-01",
            &actor,
        )
        .expect("existing component DTO behavior retained");
        assert_eq!(
            validate_local_file_consumer(&module, "person-02", &actor),
            Err("media_source.scope_mismatch")
        );
        assert_eq!(
            validate_local_file_consumer(
                &module_owner("workspace-2", "multimedia-instance-1"),
                "person-01",
                &actor
            ),
            Err("media_source.scope_mismatch")
        );
        let other_module = MediaSourceConsumerOwner::Module {
            module_id: "system.notebook".into(),
            workspace_id: "workspace-1".into(),
            instance_id: "multimedia-instance-1".into(),
        };
        assert_eq!(
            validate_local_file_consumer(&other_module, "person-01", &actor),
            Err("media_source.scope_mismatch")
        );
        let remote = TrustedFileActor::ServerMember {
            workspace_id: "workspace-1".into(),
            session_id: "session-1".into(),
            member_id: "member-1".into(),
            device_id: "device-1".into(),
            connection_epoch: 1,
        };
        assert_eq!(
            validate_local_file_consumer(&module, "person-01", &remote),
            Err("media_source.scope_mismatch")
        );
    }

    #[test]
    fn module_file_sources_reuse_controlled_ranges_and_isolate_every_owner_dimension() {
        let (path, _files, state, component_source) = open_fixture(b"0123456789", 1_000);
        let request = ModuleMediaSourceOpenRequest {
            module_id: "system.multimedia".into(),
            workspace_id: "workspace-1".into(),
            instance_id: "multimedia-instance-1".into(),
            reference_id: component_source.source_id.clone(),
            kind: MediaSourceKind::Audio,
            display_name: "track.mp3".into(),
            mime_type: "audio/mpeg".into(),
        };
        assert!(
            state
                .prepare_module_open(&request, "person-02", 1_001)
                .is_err()
        );
        let prepared = state
            .prepare_module_open(&request, "person-01", 1_001)
            .expect("prepare module source");
        let opened = state
            .open_module_prepared(&request, &prepared, None, "person-01", 1_002)
            .expect("module source");
        assert_eq!(opened.content_fingerprint, None);
        assert!(
            state
                .resolve_protocol_source(&opened.source_id, "person-01", None, 1_003)
                .is_err()
        );
        assert!(
            state
                .resolve_protocol_source(
                    &opened.source_id,
                    "person-01",
                    Some("other-workspace"),
                    1_003
                )
                .is_err()
        );
        let protocol = state
            .resolve_protocol_source(&opened.source_id, "person-01", Some("workspace-1"), 1_003)
            .expect("module range source");
        let response = protocol_source_response(&protocol, &Method::GET, Some("bytes=2-5"));
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.body(), b"2345");
        let release = ModuleMediaSourceReleaseRequest {
            module_id: request.module_id,
            workspace_id: request.workspace_id,
            instance_id: request.instance_id,
            source_id: opened.source_id.clone(),
        };
        for wrong in [
            ModuleMediaSourceReleaseRequest {
                module_id: "system.other".into(),
                ..release.clone()
            },
            ModuleMediaSourceReleaseRequest {
                workspace_id: "other-workspace".into(),
                ..release.clone()
            },
            ModuleMediaSourceReleaseRequest {
                instance_id: "multimedia-instance-2".into(),
                ..release.clone()
            },
        ] {
            assert_eq!(
                state.release_module(&wrong, "person-01"),
                Err("media_source.scope_mismatch")
            );
        }
        assert_eq!(
            state.release_module(&release, "person-02"),
            Err("media_source.scope_mismatch")
        );
        assert_eq!(
            state.release(
                &MediaSourceReleaseRequest {
                    component_id: "system.multimedia".into(),
                    instance_id: release.instance_id.clone(),
                    source_id: opened.source_id.clone()
                },
                "person-01"
            ),
            Err("media_source.scope_mismatch")
        );
        assert!(
            state
                .release_module(&release, "person-01")
                .expect("release module source")
                .released
        );
        assert!(
            !state
                .release_module(&release, "person-01")
                .expect("idempotent module release")
                .released
        );
        assert!(
            state
                .resolve_protocol_source(&component_source.source_id, "person-01", None, 1_004)
                .is_ok()
        );
        drop(protocol);
        drop(prepared);
        state.clear().expect("clear source aliases");
        drop(state);
        fs::remove_dir_all(path.parent().expect("module media parent"))
            .expect("module media cleanup");
    }

    #[test]
    fn module_network_uses_the_existing_proxy_and_rejects_component_token_takeover() {
        let bytes = b"0123456789".to_vec();
        let (upstream_url, server) =
            spawn_probe_and_playback_range_server(bytes.clone(), "audio/mp4");
        let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));
        let token = NetworkStreamToken {
            person_id: "person-01".into(),
            owner: module_owner("workspace-1", "multimedia-instance-1"),
            provider_id: "qq".into(),
            provider_ref: "module-range-1".into(),
            kind: MediaSourceKind::Audio,
            display_name: "remote.m4a".into(),
            mime_type: "audio/mp4".into(),
            upstream_url,
            request_headers: vec![("X-Probe-Scope".into(), "opaque".into())],
            expires_at_unix_ms: 100_000,
        };
        state
            .register_network_stream_token(token.clone(), 1_000)
            .expect("module network token");
        assert_eq!(
            state.register_network_stream_token(
                NetworkStreamToken {
                    owner: component_owner("yichen.music_player", "music-instance-01"),
                    ..token.clone()
                },
                1_001
            ),
            Err("media_source.token_conflict")
        );
        let request = ModuleNetworkMediaSourceOpenRequest {
            module_id: "system.multimedia".into(),
            workspace_id: "workspace-1".into(),
            instance_id: "multimedia-instance-1".into(),
            provider_id: "qq".into(),
            provider_ref: "module-range-1".into(),
            kind: MediaSourceKind::Audio,
            display_name: "remote.m4a".into(),
            mime_type: "audio/mp4".into(),
        };
        assert_eq!(
            state.take_module_network_stream_token(
                &ModuleNetworkMediaSourceOpenRequest {
                    workspace_id: "other-workspace".into(),
                    ..request.clone()
                },
                "person-01",
                1_001
            ),
            Err("media_source.token_unavailable")
        );
        let owned = state
            .take_module_network_stream_token(&request, "person-01", 1_001)
            .expect("take module token");
        let probe = tauri::async_runtime::block_on(state.probe_network_source(&owned))
            .expect("module probe");
        let opened = state
            .open_module_network_prepared(&request, &owned, &probe, "person-01", 1_002)
            .expect("module network source");
        assert!(opened.validate().is_ok());
        assert!(
            state
                .resolve_remote_protocol_source(
                    &opened.source_id,
                    "person-01",
                    Some("other-workspace"),
                    1_003
                )
                .is_err()
        );
        let source = state
            .resolve_remote_protocol_source(
                &opened.source_id,
                "person-01",
                Some("workspace-1"),
                1_003,
            )
            .expect("module proxy source");
        let permit = ProtocolReadPermit::acquire(
            &source.active_protocol_requests,
            &source.global_protocol_requests,
        )
        .expect("range permit");
        let response = tauri::async_runtime::block_on(remote_protocol_response(
            &source,
            &Method::GET,
            Some("bytes=2-5".into()),
            permit,
            &state.client,
        ));
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.body(), b"2345");
        assert!(
            state
                .release_module(
                    &ModuleMediaSourceReleaseRequest {
                        module_id: request.module_id,
                        workspace_id: request.workspace_id,
                        instance_id: request.instance_id,
                        source_id: opened.source_id
                    },
                    "person-01"
                )
                .expect("release module network")
                .released
        );
        assert!(source.cancelled.load(Ordering::Acquire));
        server.join().expect("module range server");
    }

    #[test]
    fn revoked_network_tokens_cannot_create_a_late_prepared_module_lease() {
        let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));
        let token = NetworkStreamToken {
            owner: module_owner("workspace-1", "multimedia-instance-1"),
            ..network_token("module-late")
        };
        state
            .register_network_stream_token(token.clone(), 1_000)
            .expect("module token");
        state
            .revoke_network_stream_token("module-late", "person-01")
            .expect("revoke module token");
        let request = ModuleNetworkMediaSourceOpenRequest {
            module_id: "system.multimedia".into(),
            workspace_id: "workspace-1".into(),
            instance_id: "multimedia-instance-1".into(),
            provider_id: "bilibili".into(),
            provider_ref: "module-late".into(),
            kind: MediaSourceKind::Video,
            display_name: "network.mp4".into(),
            mime_type: "video/mp4".into(),
        };
        assert_eq!(
            state.open_module_network_prepared(
                &request,
                &token,
                &NetworkSourceProbe {
                    size_bytes: 42,
                    mime_type: "video/mp4".into()
                },
                "person-01",
                1_002
            ),
            Err("media_source.token_unavailable")
        );
        assert!(
            state
                .remote_sources
                .lock()
                .expect("remote sources")
                .is_empty()
        );
    }

    #[test]
    fn network_tokens_validate_urls_headers_and_scope() {
        let valid = network_token("stream-01");
        assert!(valid.validate().is_ok());
        assert!(
            NetworkStreamToken {
                upstream_url: "file:///tmp/stream.mp4".to_owned(),
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            NetworkStreamToken {
                upstream_url: "https://user:secret@example.com/stream.mp4".to_owned(),
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            NetworkStreamToken {
                request_headers: vec![(
                    "Cookie".to_owned(),
                    "session=abc\r\nInjected: yes".to_owned(),
                )],
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            NetworkStreamToken {
                provider_ref: "stream token".to_owned(),
                ..valid
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn network_tokens_are_reusable_scoped_and_expiring() {
        let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));
        state
            .register_network_stream_token(network_token("stream-01"), 1_000)
            .expect("register token");
        assert!(
            state
                .register_network_stream_token(
                    NetworkStreamToken {
                        person_id: "person-02".to_owned(),
                        ..network_token("stream-01")
                    },
                    1_000,
                )
                .is_err()
        );
        let wrong_scope = NetworkMediaSourceOpenRequest {
            instance_id: "other-instance".to_owned(),
            ..network_open_request("stream-01")
        };
        assert_eq!(
            state.take_network_stream_token(&wrong_scope, "person-01", 2_000),
            Err("media_source.token_unavailable")
        );
        let taken = state
            .take_network_stream_token(&network_open_request("stream-01"), "person-01", 2_000)
            .expect("take token");
        assert_eq!(taken.provider_ref, "stream-01");
        assert!(
            state
                .take_network_stream_token(&network_open_request("stream-01"), "person-01", 2_000)
                .is_ok(),
            "network stream tokens must stay usable for queue replay until expiry"
        );

        state
            .register_network_stream_token(network_token("stream-expired"), 1_000)
            .expect("register expiring token");
        assert_eq!(
            state.take_network_stream_token(
                &network_open_request("stream-expired"),
                "person-01",
                11_000,
            ),
            Err("media_source.token_unavailable")
        );
    }

    #[test]
    fn remote_media_leases_are_scoped_released_and_idempotent() {
        let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));
        let token = network_token("stream-remote-01");
        state
            .register_network_stream_token(token.clone(), 1_000)
            .expect("register token");
        let opened = state
            .open_network_prepared(
                &network_open_request("stream-remote-01"),
                &token,
                &NetworkSourceProbe {
                    size_bytes: 42,
                    mime_type: "video/mp4".to_owned(),
                },
                "person-01",
                2_000,
            )
            .expect("open remote source");
        assert!(opened.validate().is_ok());
        assert!(opened.url.starts_with("http://yichen-media.localhost/net-"));
        let release = MediaSourceReleaseRequest {
            component_id: "yichen.video_player".to_owned(),
            instance_id: "video-instance-01".to_owned(),
            source_id: opened.source_id.clone(),
        };
        assert_eq!(
            state.release(&release, "person-02"),
            Err("media_source.scope_mismatch")
        );
        assert!(
            state
                .release(&release, "person-01")
                .expect("release")
                .released
        );
        assert!(
            !state
                .release(&release, "person-01")
                .expect("idempotent release")
                .released
        );
    }

    #[test]
    fn remote_range_planning_is_bounded_and_consistent() {
        let large = plan_remote_range(None, 10 * 1024 * 1024).expect("large plan");
        assert_eq!(
            large.upstream_range,
            Some(format!("bytes=0-{}", MAX_PROTOCOL_CHUNK_BYTES - 1))
        );
        assert_eq!(
            large.response_range,
            Some((0, MAX_PROTOCOL_CHUNK_BYTES - 1))
        );

        let small = plan_remote_range(None, 1_024).expect("small plan");
        assert_eq!(small.upstream_range, None);
        assert_eq!(small.response_range, None);

        let tail = plan_remote_range(Some("bytes=100-"), 10 * 1024 * 1024).expect("tail plan");
        assert_eq!(
            tail.upstream_range,
            Some(format!("bytes=100-{}", 100 + MAX_PROTOCOL_CHUNK_BYTES - 1))
        );
        assert_eq!(
            tail.response_range,
            Some((100, 100 + MAX_PROTOCOL_CHUNK_BYTES - 1))
        );

        assert_eq!(parse_content_range_total("bytes 0-0/12345"), Some(12_345));
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
    }

    #[test]
    fn remote_partial_bodies_are_sliced_relative_to_content_range() {
        let planned = plan_remote_range(Some("bytes=100-105"), 1_000).expect("continuation plan");
        let exact = plan_remote_body(
            &planned,
            reqwest::StatusCode::PARTIAL_CONTENT,
            Some("bytes 100-105/1000"),
            1_000,
        )
        .expect("exact upstream range");
        assert_eq!(
            normalize_remote_body(exact, vec![10, 11, 12, 13, 14, 15]),
            Ok(vec![10, 11, 12, 13, 14, 15])
        );

        let wider = plan_remote_body(
            &planned,
            reqwest::StatusCode::PARTIAL_CONTENT,
            Some("bytes 90-110/1000"),
            1_000,
        )
        .expect("covering upstream range");
        let wider_body = (90_u8..=110).collect::<Vec<_>>();
        assert_eq!(
            normalize_remote_body(wider, wider_body),
            Ok((100_u8..=105).collect::<Vec<_>>())
        );
    }

    #[test]
    fn remote_partial_bodies_reject_ignored_or_inconsistent_ranges() {
        let planned = plan_remote_range(Some("bytes=100-105"), 1_000).expect("continuation plan");
        assert_eq!(
            plan_remote_body(&planned, reqwest::StatusCode::OK, None, 1_000),
            Err("upstream_range_ignored")
        );
        assert_eq!(
            plan_remote_body(&planned, reqwest::StatusCode::PARTIAL_CONTENT, None, 1_000,),
            Err("upstream_content_range_invalid")
        );
        assert_eq!(
            plan_remote_body(
                &planned,
                reqwest::StatusCode::PARTIAL_CONTENT,
                Some("bytes 101-105/1000"),
                1_000,
            ),
            Err("upstream_content_range_mismatch")
        );
        let exact = plan_remote_body(
            &planned,
            reqwest::StatusCode::PARTIAL_CONTENT,
            Some("bytes 100-105/1000"),
            1_000,
        )
        .expect("exact upstream range");
        assert_eq!(
            normalize_remote_body(exact, vec![1, 2, 3]),
            Err("upstream_body_length_mismatch")
        );
    }

    #[test]
    fn component_network_probe_preserves_total_size_and_media_type() {
        let mut ranged_headers = req_header::HeaderMap::new();
        ranged_headers.insert(
            req_header::CONTENT_RANGE,
            req_header::HeaderValue::from_static("bytes 0-0/12345"),
        );
        ranged_headers.insert(
            req_header::CONTENT_LENGTH,
            req_header::HeaderValue::from_static("1"),
        );
        ranged_headers.insert(
            req_header::CONTENT_TYPE,
            req_header::HeaderValue::from_static("Audio/FLAC; charset=binary"),
        );
        assert_eq!(
            probe_size_from_headers(reqwest::StatusCode::PARTIAL_CONTENT, &ranged_headers, true,),
            Some(12_345)
        );
        let audio_token = NetworkStreamToken {
            kind: MediaSourceKind::Audio,
            mime_type: "audio/mpeg".to_owned(),
            ..network_token("audio-probe")
        };
        assert_eq!(
            network_source_probe_from_headers(
                reqwest::StatusCode::PARTIAL_CONTENT,
                &ranged_headers,
                true,
                &audio_token,
            ),
            Some(NetworkSourceProbe {
                size_bytes: 12_345,
                mime_type: "audio/flac".to_owned(),
            })
        );

        ranged_headers.insert(
            req_header::CONTENT_TYPE,
            req_header::HeaderValue::from_static("audio/mp4; codecs=mp4a.40.2"),
        );
        assert_eq!(
            media_type_from_headers(&ranged_headers, MediaSourceKind::Audio),
            Some("audio/mp4".to_owned())
        );

        ranged_headers.insert(
            req_header::CONTENT_TYPE,
            req_header::HeaderValue::from_static("application/octet-stream"),
        );
        let mp4_token = NetworkStreamToken {
            kind: MediaSourceKind::Audio,
            mime_type: "audio/mp4".to_owned(),
            ..network_token("audio-mp4-probe")
        };
        assert_eq!(
            network_source_probe_from_headers(
                reqwest::StatusCode::PARTIAL_CONTENT,
                &ranged_headers,
                true,
                &mp4_token,
            )
            .map(|probe| probe.mime_type),
            Some("audio/mp4".to_owned())
        );

        ranged_headers.remove(req_header::CONTENT_RANGE);
        assert_eq!(
            probe_size_from_headers(reqwest::StatusCode::PARTIAL_CONTENT, &ranged_headers, true,),
            None
        );

        let mut full_headers = req_header::HeaderMap::new();
        full_headers.insert(
            req_header::CONTENT_LENGTH,
            req_header::HeaderValue::from_static("9876"),
        );
        assert_eq!(
            probe_size_from_headers(reqwest::StatusCode::OK, &full_headers, true),
            Some(9_876)
        );
        assert_eq!(
            network_probe_error(reqwest::StatusCode::FORBIDDEN),
            "media_source.upstream_http_403"
        );
        assert_eq!(
            network_probe_error(reqwest::StatusCode::OK),
            "media_source.upstream_metadata_invalid"
        );
    }

    #[test]
    fn network_probe_accepts_local_range_and_preserves_token_mime_fallback() {
        let (upstream_url, server) =
            spawn_single_range_server(vec![0, 1, 2, 3, 4, 5, 6, 7], "application/octet-stream");
        let token = NetworkStreamToken {
            upstream_url,
            mime_type: "audio/mp4".to_owned(),
            ..network_token("local-range-probe")
        };
        let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));

        let probe = tauri::async_runtime::block_on(state.probe_network_source(&token))
            .expect("local range probe");
        assert_eq!(probe.size_bytes, 8);
        assert_eq!(probe.mime_type, "audio/mp4");
        server.join().expect("range server");
    }

    #[test]
    fn qq_shaped_token_follows_redirects_and_proxies_bounded_audio_ranges() {
        let bytes = b"0123456789".to_vec();
        let (upstream_url, server) =
            spawn_probe_and_playback_range_server(bytes.clone(), "audio/mp4");
        let state = DesktopMediaSourceState::new(Arc::new(ControlledFileRegistry::default()));
        let token = NetworkStreamToken {
            person_id: "person-01".to_owned(),
            owner: component_owner("yichen.music_player", "music-instance-01"),
            provider_id: "qq".to_owned(),
            provider_ref: "ext-qq-range".to_owned(),
            kind: MediaSourceKind::Audio,
            display_name: "remote.m4a".to_owned(),
            mime_type: "audio/mp4".to_owned(),
            upstream_url,
            request_headers: vec![("X-Probe-Scope".to_owned(), "opaque".to_owned())],
            expires_at_unix_ms: 100_000,
        };
        state
            .register_network_stream_token(token, 1_000)
            .expect("register network token");
        let request = NetworkMediaSourceOpenRequest {
            component_id: "yichen.music_player".to_owned(),
            instance_id: "music-instance-01".to_owned(),
            provider_id: "qq".to_owned(),
            provider_ref: "ext-qq-range".to_owned(),
            kind: MediaSourceKind::Audio,
            display_name: "remote.m4a".to_owned(),
            mime_type: "audio/mp4".to_owned(),
        };
        let token = state
            .take_network_stream_token(&request, "person-01", 1_001)
            .expect("take scoped network token");
        let probe = tauri::async_runtime::block_on(state.probe_network_source(&token))
            .expect("probe network audio");
        assert_eq!(probe.size_bytes, bytes.len() as u64);
        assert_eq!(probe.mime_type, "audio/mp4");
        let opened = state
            .open_network_prepared(&request, &token, &probe, "person-01", 1_002)
            .expect("open network audio");
        assert!(opened.url.ends_with(&format!("/{}", opened.source_id)));

        let source = state
            .resolve_remote_protocol_source(&opened.source_id, "person-01", None, 1_003)
            .expect("resolve remote protocol source");
        let permit = ProtocolReadPermit::acquire(
            &source.active_protocol_requests,
            &source.global_protocol_requests,
        )
        .expect("protocol permit");
        let response = tauri::async_runtime::block_on(remote_protocol_response(
            &source,
            &Method::GET,
            Some("bytes=2-5".to_owned()),
            permit,
            &state.client,
        ));
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/mp4");
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 2-5/10");
        assert_eq!(response.body(), &bytes[2..=5]);
        server.join().expect("transport server");
    }

    #[test]
    fn remote_protocol_fails_closed_when_upstream_is_unreachable_or_cancelled() {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("test client");
        let source = RemoteProtocolSource {
            mime_type: "video/mp4".to_owned(),
            size_bytes: 1_024,
            upstream_url: "http://127.0.0.1:1/stream.mp4".to_owned(),
            request_headers: Vec::new(),
            active_protocol_requests: Arc::new(AtomicUsize::new(0)),
            global_protocol_requests: Arc::new(AtomicUsize::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let permit = ProtocolReadPermit {
            source: Arc::clone(&source.active_protocol_requests),
            global: Arc::clone(&source.global_protocol_requests),
        };
        let response = tauri::async_runtime::block_on(remote_protocol_response(
            &source,
            &tauri::http::Method::GET,
            None,
            permit,
            &client,
        ));
        assert_eq!(response.status(), tauri::http::StatusCode::BAD_GATEWAY);

        let cancelled = RemoteProtocolSource {
            cancelled: Arc::new(AtomicBool::new(true)),
            ..source
        };
        let permit = ProtocolReadPermit {
            source: Arc::clone(&cancelled.active_protocol_requests),
            global: Arc::clone(&cancelled.global_protocol_requests),
        };
        let response = tauri::async_runtime::block_on(remote_protocol_response(
            &cancelled,
            &tauri::http::Method::GET,
            None,
            permit,
            &client,
        ));
        assert_eq!(response.status(), tauri::http::StatusCode::NOT_FOUND);
    }

    include!("media_source_component_tests.rs");
}
