//! Local browser sync.
//!
//! YiChen never asks the user to sign in to Chrome, Edge or Firefox. When the
//! browser owner signs in and enables bookmark sync inside the browser, the
//! synced bookmarks are written into the local browser profile; this module
//! only reads those local profiles and turns bookmarks into generic web page
//! import candidates.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ExternalIndexV2BrowserDetectEntry, ExternalIndexV2BrowserKind, ExternalIndexV2BrowserProfile,
    ExternalIndexV2ImportCandidate, ExternalIndexV2UsagePipeline,
};

pub const BOOKMARK_IMPORT_BATCH_SIZE: usize = 50;
const MAX_TITLE_CHARS: usize = 256;
const MAX_URL_LEN: usize = 2048;
const MAX_FOLDER_DEPTH: usize = 128;
const CHROMIUM_STAGING_FAILED: &str = "external_platform.browser_bookmarks_staging_failed";

#[derive(serde::Deserialize, serde::Serialize)]
pub struct BrowserBookmarkItem {
    pub title: String,
    pub url: String,
    pub folder_path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserBookmarkReadSummary {
    pub delivered_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserBookmarkReadError {
    pub code: &'static str,
    pub delivered_count: usize,
}

pub struct BrowserProfileRecord {
    pub profile_id: String,
    pub profile_name: String,
}

struct ChromiumChannel {
    key: &'static str,
    user_data_rel: &'static str,
}

const CHROMIUM_CHANNELS: &[ChromiumChannel] = &[
    ChromiumChannel {
        key: "google-chrome",
        user_data_rel: r"Google\Chrome\User Data",
    },
    ChromiumChannel {
        key: "google-chrome-beta",
        user_data_rel: r"Google\Chrome Beta\User Data",
    },
    ChromiumChannel {
        key: "google-chrome-dev",
        user_data_rel: r"Google\Chrome Dev\User Data",
    },
    ChromiumChannel {
        key: "google-chrome-canary",
        user_data_rel: r"Google\Chrome SxS\User Data",
    },
    ChromiumChannel {
        key: "chromium",
        user_data_rel: r"Chromium\User Data",
    },
    ChromiumChannel {
        key: "edge",
        user_data_rel: r"Microsoft\Edge\User Data",
    },
    ChromiumChannel {
        key: "edge-beta",
        user_data_rel: r"Microsoft\Edge Beta\User Data",
    },
    ChromiumChannel {
        key: "edge-dev",
        user_data_rel: r"Microsoft\Edge Dev\User Data",
    },
    ChromiumChannel {
        key: "edge-canary",
        user_data_rel: r"Microsoft\Edge Canary\User Data",
    },
];

pub fn detect_browsers() -> Vec<ExternalIndexV2BrowserDetectEntry> {
    let mut chrome_profiles = Vec::new();
    let mut edge_profiles = Vec::new();
    for channel in CHROMIUM_CHANNELS {
        let root = local_app_data().join(channel.user_data_rel);
        let profiles = scan_chromium_root(&root, channel.key);
        if channel.key.starts_with("edge") {
            edge_profiles.extend(profiles);
        } else {
            chrome_profiles.extend(profiles);
        }
    }
    let firefox_profiles = scan_firefox_profiles();
    vec![
        browser_entry(
            ExternalIndexV2BrowserKind::Chrome,
            "Chrome",
            chrome_profiles,
        ),
        browser_entry(ExternalIndexV2BrowserKind::Edge, "Edge", edge_profiles),
        browser_entry(
            ExternalIndexV2BrowserKind::Firefox,
            "Firefox",
            firefox_profiles,
        ),
    ]
}

pub fn read_bookmarks_in_batches<F>(
    browser: &ExternalIndexV2BrowserKind,
    profile_id: &str,
    mut consume_batch: F,
) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    match browser {
        ExternalIndexV2BrowserKind::Chrome | ExternalIndexV2BrowserKind::Edge => {
            stream_chromium_bookmarks(browser, profile_id, &mut consume_batch)
        }
        ExternalIndexV2BrowserKind::Firefox => {
            stream_firefox_bookmarks(profile_id, &mut consume_batch)
        }
    }
}

pub fn bookmark_to_candidate(
    item: &BrowserBookmarkItem,
    browser: &ExternalIndexV2BrowserKind,
) -> ExternalIndexV2ImportCandidate {
    let provider = match browser {
        ExternalIndexV2BrowserKind::Chrome => "chrome_bookmarks",
        ExternalIndexV2BrowserKind::Edge => "edge_bookmarks",
        ExternalIndexV2BrowserKind::Firefox => "firefox_bookmarks",
    };
    ExternalIndexV2ImportCandidate {
        resource_kind: "web_page".to_owned(),
        remote_provider: Some(provider.to_owned()),
        remote_id: item.url.clone(),
        canonical_url: Some(item.url.clone()),
        mechanical_name: item.title.clone(),
        source_fields: serde_json::json!({
            "title": item.title,
            "folder_path": item.folder_path,
        }),
        usage_pipeline: ExternalIndexV2UsagePipeline::Web,
        remote_status: "active".to_owned(),
    }
}

pub fn browser_display_name(browser: &ExternalIndexV2BrowserKind) -> &'static str {
    match browser {
        ExternalIndexV2BrowserKind::Chrome => "Chrome",
        ExternalIndexV2BrowserKind::Edge => "Edge",
        ExternalIndexV2BrowserKind::Firefox => "Firefox",
    }
}

fn browser_entry(
    browser: ExternalIndexV2BrowserKind,
    display_name: &'static str,
    profiles: Vec<BrowserProfileRecord>,
) -> ExternalIndexV2BrowserDetectEntry {
    let available = !profiles.is_empty();
    let profiles = profiles
        .into_iter()
        .map(|profile| ExternalIndexV2BrowserProfile {
            profile_id: profile.profile_id,
            profile_name: profile.profile_name,
        })
        .collect();
    ExternalIndexV2BrowserDetectEntry {
        browser,
        display_name: display_name.to_owned(),
        available,
        reason: if available {
            None
        } else {
            Some("未检测到本机书签数据（可能未安装或尚未同步到本地）".to_owned())
        },
        profiles,
    }
}

fn local_app_data() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Users\Public"))
}

fn app_data() -> PathBuf {
    std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Users\Public"))
}

fn scan_chromium_root(root: &Path, channel_key: &str) -> Vec<BrowserProfileRecord> {
    let mut records = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return records;
    };
    let profile_names = chromium_profile_names(root);
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if !path.join("Bookmarks").is_file() && !path.join("Bookmarks.bak").is_file() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let profile_name = profile_names
            .get(&dir_name)
            .cloned()
            .unwrap_or_else(|| dir_name.clone());
        records.push(BrowserProfileRecord {
            profile_id: format!("{channel_key}/{dir_name}"),
            profile_name,
        });
    }
    records
}

fn chromium_profile_names(root: &Path) -> HashMap<String, String> {
    let Ok(text) = fs::read_to_string(root.join("Local State")) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return HashMap::new();
    };
    let mut names = HashMap::new();
    let Some(cache) = value
        .pointer("/profile/info_cache")
        .and_then(Value::as_object)
    else {
        return names;
    };
    for (key, info) in cache {
        let name = info
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(key)
            .to_owned();
        names.insert(key.clone(), name);
    }
    names
}

fn scan_firefox_profiles() -> Vec<BrowserProfileRecord> {
    scan_firefox_profile_records()
        .into_iter()
        .map(|record| BrowserProfileRecord {
            profile_id: record.profile_id,
            profile_name: record.profile_name,
        })
        .collect()
}

struct FirefoxProfileRecord {
    profile_id: String,
    profile_name: String,
    dir: PathBuf,
}

fn scan_firefox_profile_records() -> Vec<FirefoxProfileRecord> {
    let root = app_data().join(r"Mozilla\Firefox");
    let ini_path = root.join("profiles.ini");
    let Ok(text) = fs::read_to_string(&ini_path) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    let mut current_section: Option<HashMap<String, String>> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(section) = current_section.take() {
                if let Some(record) = firefox_section_record(&root, section) {
                    records.push(record);
                }
            }
            current_section = Some(HashMap::new());
            continue;
        }
        if let Some(section) = current_section.as_mut() {
            if let Some((key, value)) = line.split_once('=') {
                section.insert(key.trim().to_owned(), value.trim().to_owned());
            }
        }
    }
    if let Some(section) = current_section {
        if let Some(record) = firefox_section_record(&root, section) {
            records.push(record);
        }
    }
    records
}

fn firefox_section_record(
    root: &Path,
    section: HashMap<String, String>,
) -> Option<FirefoxProfileRecord> {
    let rel_path = section.get("Path")?.trim().to_owned();
    if rel_path.is_empty() {
        return None;
    }
    let is_relative = section
        .get("IsRelative")
        .map(|value| value.trim() == "1")
        .unwrap_or(true);
    let dir = if is_relative {
        root.join(&rel_path)
    } else {
        PathBuf::from(&rel_path)
    };
    if !dir.join("places.sqlite").is_file() {
        return None;
    }
    let dir_name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| rel_path.clone());
    let profile_name = section
        .get("Name")
        .filter(|name| !name.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| dir_name.clone());
    Some(FirefoxProfileRecord {
        profile_id: format!("firefox/{dir_name}"),
        profile_name,
        dir,
    })
}

fn stream_chromium_bookmarks<F>(
    browser: &ExternalIndexV2BrowserKind,
    profile_id: &str,
    consume_batch: &mut F,
) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    let profile_dir =
        resolve_chromium_profile(browser, profile_id).map_err(|code| BrowserBookmarkReadError {
            code,
            delivered_count: 0,
        })?;
    let file =
        open_chromium_bookmarks_file(&profile_dir).map_err(|code| BrowserBookmarkReadError {
            code,
            delivered_count: 0,
        })?;
    let source_before = chromium_source_fence(&file)?;
    stream_chromium_reader(file, consume_batch, |file| {
        if source_before == chromium_source_fence(file)? {
            Ok(())
        } else {
            Err(BrowserBookmarkReadError {
                code: "external_platform.browser_bookmarks_source_changed",
                delivered_count: 0,
            })
        }
    })
}

fn resolve_chromium_profile(
    browser: &ExternalIndexV2BrowserKind,
    profile_id: &str,
) -> Result<PathBuf, &'static str> {
    let Some((channel_key, dir_name)) = profile_id.split_once('/') else {
        return Err("external_platform.browser_profile_invalid");
    };
    if dir_name.is_empty() {
        return Err("external_platform.browser_profile_invalid");
    }
    let channel = CHROMIUM_CHANNELS
        .iter()
        .find(|channel| channel.key == channel_key)
        .ok_or("external_platform.browser_profile_invalid")?;
    let is_edge = channel.key.starts_with("edge");
    let wants_edge = *browser == ExternalIndexV2BrowserKind::Edge;
    if is_edge != wants_edge {
        return Err("external_platform.browser_profile_invalid");
    }
    let profile_dir = local_app_data().join(channel.user_data_rel).join(dir_name);
    if !profile_dir.join("Bookmarks").is_file() && !profile_dir.join("Bookmarks.bak").is_file() {
        return Err("external_platform.browser_bookmarks_missing");
    }
    Ok(profile_dir)
}

fn open_chromium_bookmarks_file(profile_dir: &Path) -> Result<File, &'static str> {
    let primary = profile_dir.join("Bookmarks");
    if primary.is_file() {
        if let Ok(file) = File::open(&primary) {
            return Ok(file);
        }
    }
    let backup = profile_dir.join("Bookmarks.bak");
    if backup.is_file() {
        return File::open(&backup).map_err(|_| "external_platform.browser_bookmarks_unreadable");
    }
    Err("external_platform.browser_bookmarks_missing")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChromiumSourceFence {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn chromium_source_fence(file: &File) -> Result<ChromiumSourceFence, BrowserBookmarkReadError> {
    let metadata = file.metadata().map_err(|_| BrowserBookmarkReadError {
        code: "external_platform.browser_bookmarks_unreadable",
        delivered_count: 0,
    })?;
    Ok(ChromiumSourceFence {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

struct BookmarkBatcher<'a, F> {
    consume_batch: &'a mut F,
    pending: Vec<BrowserBookmarkItem>,
    delivered_count: usize,
}

impl<'a, F> BookmarkBatcher<'a, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    fn new(consume_batch: &'a mut F) -> Self {
        Self {
            consume_batch,
            pending: Vec::with_capacity(BOOKMARK_IMPORT_BATCH_SIZE),
            delivered_count: 0,
        }
    }

    fn push(&mut self, item: BrowserBookmarkItem) -> Result<(), BrowserBookmarkReadError> {
        self.pending.push(item);
        if self.pending.len() == BOOKMARK_IMPORT_BATCH_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError> {
        self.flush()?;
        Ok(BrowserBookmarkReadSummary {
            delivered_count: self.delivered_count,
        })
    }

    fn flush(&mut self) -> Result<(), BrowserBookmarkReadError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(
            &mut self.pending,
            Vec::with_capacity(BOOKMARK_IMPORT_BATCH_SIZE),
        );
        let batch_len = batch.len();
        if let Err(code) = (self.consume_batch)(batch) {
            return Err(BrowserBookmarkReadError {
                code,
                delivered_count: self.delivered_count,
            });
        }
        self.delivered_count += batch_len;
        Ok(())
    }

    fn read_error(&self, code: &'static str) -> BrowserBookmarkReadError {
        BrowserBookmarkReadError {
            code,
            delivered_count: self.delivered_count,
        }
    }
}

#[derive(Clone)]
struct ChromiumFolderRecord {
    parent: Option<u64>,
    name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChromiumReadPass {
    DiscoverFolders,
    EmitBookmarks,
}

struct ChromiumReadState<'a, F> {
    pass: ChromiumReadPass,
    next_node: u64,
    folders: HashMap<u64, ChromiumFolderRecord>,
    batcher: BookmarkBatcher<'a, F>,
    stream_error: Option<BrowserBookmarkReadError>,
    signature: Sha256,
}

fn stream_chromium_reader<R, F>(
    mut reader: R,
    consume_batch: &mut F,
    verify_source: impl FnOnce(&R) -> Result<(), BrowserBookmarkReadError>,
) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
where
    R: Read + Seek,
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    let staging_error = |_| BrowserBookmarkReadError {
        code: CHROMIUM_STAGING_FAILED,
        delivered_count: 0,
    };
    // An unnamed SQLite database is private to this connection and is removed
    // on close. Spool batches without retaining the entire profile in memory.
    let mut spool = rusqlite::Connection::open("").map_err(staging_error)?;
    spool.execute_batch("CREATE TABLE bookmark_batches (ordinal INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .map_err(staging_error)?;
    let tx = spool.transaction().map_err(staging_error)?;
    {
        let mut insert = tx.prepare("INSERT INTO bookmark_batches (payload) VALUES (?1)")
            .map_err(staging_error)?;
        stage_chromium_reader(&mut reader, &mut |batch| {
            let payload = serde_json::to_vec(&batch).map_err(|_| CHROMIUM_STAGING_FAILED)?;
            insert.execute([payload]).map_err(|_| CHROMIUM_STAGING_FAILED)?;
            Ok(())
        })
        .map_err(|error| BrowserBookmarkReadError { delivered_count: 0, ..error })?;
    }
    verify_source(&reader)?;
    drop(reader);
    tx.commit().map_err(staging_error)?;

    let mut select = spool.prepare("SELECT payload FROM bookmark_batches ORDER BY ordinal")
        .map_err(staging_error)?;
    let mut rows = select.query([]).map_err(staging_error)?;
    let mut delivered_count = 0;
    loop {
        let failure = |code| BrowserBookmarkReadError { code, delivered_count };
        let Some(row) = rows.next().map_err(|_| failure(CHROMIUM_STAGING_FAILED))? else {
            break;
        };
        let payload: Vec<u8> = row.get(0).map_err(|_| failure(CHROMIUM_STAGING_FAILED))?;
        let batch: Vec<BrowserBookmarkItem> =
            serde_json::from_slice(&payload).map_err(|_| failure(CHROMIUM_STAGING_FAILED))?;
        let len = batch.len();
        consume_batch(batch).map_err(failure)?;
        delivered_count += len;
    }
    Ok(BrowserBookmarkReadSummary { delivered_count })
}

fn stage_chromium_reader<R, F>(
    mut reader: R,
    stage_batch: &mut F,
) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
where
    R: Read + Seek,
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    // Chromium commonly serializes `children` before a folder's `name`. A
    // first streaming pass retains only O(folder_count) path metadata; the
    // second pass stages bookmarks in bounded batches from the same file handle.
    let mut state = ChromiumReadState {
        pass: ChromiumReadPass::DiscoverFolders,
        next_node: 0,
        folders: HashMap::new(),
        batcher: BookmarkBatcher::new(stage_batch),
        stream_error: None,
        signature: Sha256::new(),
    };
    parse_chromium_pass(&mut reader, &mut state)?;
    let first_signature = state.signature.finalize_reset();
    reader.seek(SeekFrom::Start(0)).map_err(|_| {
        state
            .batcher
            .read_error("external_platform.browser_bookmarks_unreadable")
    })?;
    state.pass = ChromiumReadPass::EmitBookmarks;
    state.next_node = 0;
    parse_chromium_pass(&mut reader, &mut state)?;
    let second_signature = state.signature.finalize_reset();
    if first_signature != second_signature {
        return Err(state
            .batcher
            .read_error("external_platform.browser_bookmarks_source_changed"));
    }
    state.batcher.finish()
}

fn parse_chromium_pass<R, F>(
    reader: &mut R,
    state: &mut ChromiumReadState<'_, F>,
) -> Result<(), BrowserBookmarkReadError>
where
    R: Read,
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(reader));
    let parsed = ChromiumFileSeed { state }.deserialize(&mut deserializer);
    if parsed.is_ok() {
        if let Err(_error) = deserializer.end() {
            return Err(state.stream_error.take().unwrap_or_else(|| {
                state
                    .batcher
                    .read_error("external_platform.browser_bookmarks_parse_failed")
            }));
        }
        return Ok(());
    }
    Err(state.stream_error.take().unwrap_or_else(|| {
        state
            .batcher
            .read_error("external_platform.browser_bookmarks_parse_failed")
    }))
}

struct ChromiumFileSeed<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
}

impl<'de, F> DeserializeSeed<'de> for ChromiumFileSeed<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(ChromiumFileVisitor { state: self.state })
    }
}

struct ChromiumFileVisitor<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
}

impl<'de, F> Visitor<'de> for ChromiumFileVisitor<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Chromium bookmarks object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        while let Some(key) = map.next_key::<String>()? {
            if key == "roots" {
                map.next_value_seed(ChromiumRootsSeed { state: self.state })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct ChromiumRootsSeed<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
}

impl<'de, F> DeserializeSeed<'de> for ChromiumRootsSeed<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(ChromiumRootsVisitor { state: self.state })
    }
}

struct ChromiumRootsVisitor<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
}

impl<'de, F> Visitor<'de> for ChromiumRootsVisitor<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Chromium bookmark roots")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        while map.next_key::<IgnoredAny>()?.is_some() {
            map.next_value_seed(ChromiumNodeSeed {
                state: self.state,
                parent_folder: None,
                depth: 0,
            })?;
        }
        Ok(())
    }
}

struct ChromiumNodeSeed<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
    parent_folder: Option<u64>,
    depth: usize,
}

impl<'de, F> DeserializeSeed<'de> for ChromiumNodeSeed<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(ChromiumNodeVisitor {
            state: self.state,
            parent_folder: self.parent_folder,
            depth: self.depth,
        })
    }
}

struct ChromiumNodeVisitor<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
    parent_folder: Option<u64>,
    depth: usize,
}

impl<'de, F> Visitor<'de> for ChromiumNodeVisitor<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Chromium bookmark node")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let ordinal = self.state.next_node;
        self.state.next_node += 1;
        let mut node_type = String::new();
        let mut name = String::new();
        let mut url: Option<String> = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "type" => node_type = map.next_value()?,
                "name" => name = map.next_value()?,
                "url" => url = map.next_value()?,
                "children" if self.depth < MAX_FOLDER_DEPTH => {
                    map.next_value_seed(ChromiumChildrenSeed {
                        state: self.state,
                        parent_folder: ordinal,
                        depth: self.depth + 1,
                    })?;
                }
                "children" => {
                    map.next_value::<IgnoredAny>()?;
                    self.state.stream_error = Some(
                        self.state
                            .batcher
                            .read_error("external_platform.browser_bookmarks_depth_exceeded"),
                    );
                    return Err(<A::Error as serde::de::Error>::custom(
                        "bookmark folder depth exceeded",
                    ));
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        update_chromium_signature(
            &mut self.state.signature,
            ordinal,
            self.parent_folder,
            &node_type,
            &name,
            url.as_deref(),
        );
        if self.state.pass == ChromiumReadPass::DiscoverFolders && node_type == "folder" {
            self.state.folders.insert(
                ordinal,
                ChromiumFolderRecord {
                    parent: self.parent_folder,
                    name: truncate_title(name.trim()),
                },
            );
        } else if self.state.pass == ChromiumReadPass::EmitBookmarks && node_type == "url" {
            if let Some(url) = url.filter(|url| is_importable_url(url)) {
                let title = if name.trim().is_empty() {
                    url.clone()
                } else {
                    name
                };
                let folder_path = match self.parent_folder {
                    Some(parent) => match chromium_folder_path(parent, &self.state.folders) {
                        Ok(path) => path,
                        Err(mut error) => {
                            error.delivered_count = self.state.batcher.delivered_count;
                            self.state.stream_error = Some(error);
                            return Err(<A::Error as serde::de::Error>::custom(
                                "invalid bookmark folder graph",
                            ));
                        }
                    },
                    None => String::new(),
                };
                if let Err(error) = self.state.batcher.push(BrowserBookmarkItem {
                    title: truncate_title(&title),
                    url,
                    folder_path,
                }) {
                    self.state.stream_error = Some(error);
                    return Err(<A::Error as serde::de::Error>::custom(
                        "bookmark batch consumer failed",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn update_chromium_signature(
    signature: &mut Sha256,
    ordinal: u64,
    parent_folder: Option<u64>,
    node_type: &str,
    name: &str,
    url: Option<&str>,
) {
    signature.update(ordinal.to_le_bytes());
    signature.update(parent_folder.unwrap_or(u64::MAX).to_le_bytes());
    update_signature_field(signature, node_type.as_bytes());
    update_signature_field(signature, name.as_bytes());
    update_signature_field(signature, url.unwrap_or("").as_bytes());
}

fn update_signature_field(signature: &mut Sha256, value: &[u8]) {
    signature.update((value.len() as u64).to_le_bytes());
    signature.update(value);
}

struct ChromiumChildrenSeed<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
    parent_folder: u64,
    depth: usize,
}

impl<'de, F> DeserializeSeed<'de> for ChromiumChildrenSeed<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_seq(ChromiumChildrenVisitor {
            state: self.state,
            parent_folder: self.parent_folder,
            depth: self.depth,
        })
    }
}

struct ChromiumChildrenVisitor<'a, 'b, F> {
    state: &'a mut ChromiumReadState<'b, F>,
    parent_folder: u64,
    depth: usize,
}

impl<'de, F> Visitor<'de> for ChromiumChildrenVisitor<'_, '_, F>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Chromium bookmark children")
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while sequence
            .next_element_seed(ChromiumNodeSeed {
                state: self.state,
                parent_folder: Some(self.parent_folder),
                depth: self.depth,
            })?
            .is_some()
        {}
        Ok(())
    }
}

fn chromium_folder_path(
    folder_id: u64,
    folders: &HashMap<u64, ChromiumFolderRecord>,
) -> Result<String, BrowserBookmarkReadError> {
    let mut current = Some(folder_id);
    let mut visited = HashSet::new();
    let mut components = Vec::new();
    while let Some(current_id) = current {
        if visited.len() >= MAX_FOLDER_DEPTH || !visited.insert(current_id) {
            return Err(BrowserBookmarkReadError {
                code: "external_platform.browser_bookmarks_depth_exceeded",
                delivered_count: 0,
            });
        }
        let Some(folder) = folders.get(&current_id) else {
            return Err(BrowserBookmarkReadError {
                code: "external_platform.browser_bookmarks_source_changed",
                delivered_count: 0,
            });
        };
        if !folder.name.is_empty() {
            components.push(folder.name.as_str());
        }
        current = folder.parent;
    }
    components.reverse();
    Ok(components.join("/"))
}

fn stream_firefox_bookmarks<F>(
    profile_id: &str,
    consume_batch: &mut F,
) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    let profile_dir =
        resolve_firefox_profile(profile_id).map_err(|code| BrowserBookmarkReadError {
            code,
            delivered_count: 0,
        })?;
    let source_db = profile_dir.join("places.sqlite");
    if !source_db.is_file() {
        return Err(BrowserBookmarkReadError {
            code: "external_platform.browser_bookmarks_missing",
            delivered_count: 0,
        });
    }
    let connection = rusqlite::Connection::open_with_flags(
        &source_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| BrowserBookmarkReadError {
        code: "external_platform.browser_bookmarks_unreadable",
        delivered_count: 0,
    })?;
    connection
        .pragma_update(None, "query_only", true)
        .map_err(|_| BrowserBookmarkReadError {
            code: "external_platform.browser_bookmarks_unreadable",
            delivered_count: 0,
        })?;
    stream_firefox_connection(&connection, consume_batch)
}

fn stream_firefox_connection<F>(
    connection: &rusqlite::Connection,
    consume_batch: &mut F,
) -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
where
    F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
{
    let mut batcher = BookmarkBatcher::new(consume_batch);
    // Keep one read cursor open so SQLite holds a stable snapshot while rows
    // are handed to the sink; no database copy or all-row Vec is required.
    let mut statement = connection
        .prepare(
            "WITH RECURSIVE bookmark_tree(\
                 id, parent, type, title, url, folder_path, depth, visited\
             ) AS (\
                 SELECT b.id, b.parent, b.type, b.title, p.url, \
                        CASE b.id \
                            WHEN 2 THEN '书签菜单' \
                            WHEN 3 THEN '书签工具栏' \
                            WHEN 4 THEN '其他书签' \
                            ELSE '移动端书签' \
                        END, 0, printf(',%d,', b.id) \
                 FROM moz_bookmarks b \
                 LEFT JOIN moz_places p ON p.id = b.fk \
                 WHERE b.id IN (2, 3, 4, 5) \
                 UNION ALL \
                 SELECT b.id, b.parent, b.type, b.title, p.url, \
                        CASE WHEN b.type = 2 THEN \
                            bookmark_tree.folder_path || '/' || \
                            COALESCE(NULLIF(TRIM(b.title), ''), '未命名文件夹') \
                        ELSE bookmark_tree.folder_path END, \
                        bookmark_tree.depth + 1, \
                        bookmark_tree.visited || printf('%d,', b.id) \
                 FROM moz_bookmarks b \
                 JOIN bookmark_tree ON b.parent = bookmark_tree.id \
                 LEFT JOIN moz_places p ON p.id = b.fk \
                 WHERE bookmark_tree.depth < ?1 \
                   AND instr(bookmark_tree.visited, printf(',%d,', b.id)) = 0\
             ), bounded_output(id, title, url, folder_path, boundary) AS (\
                 SELECT id, title, url, folder_path, 0 \
                 FROM bookmark_tree \
                 WHERE type = 1 \
                 UNION ALL \
                 SELECT b.id, NULL, NULL, NULL, \
                        CASE WHEN bookmark_tree.depth >= ?1 THEN 1 ELSE 2 END \
                 FROM bookmark_tree \
                 JOIN moz_bookmarks b ON b.parent = bookmark_tree.id \
                 WHERE bookmark_tree.depth >= ?1 \
                    OR instr(bookmark_tree.visited, printf(',%d,', b.id)) > 0\
             ) \
             SELECT boundary, title, url, folder_path \
             FROM bounded_output \
             ORDER BY id, boundary",
        )
        .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?;
    let mut rows = statement
        .query([MAX_FOLDER_DEPTH as i64])
        .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?;
    while let Some(row) = rows
        .next()
        .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?
    {
        let boundary = row
            .get::<_, i64>(0)
            .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?;
        if boundary != 0 {
            let code = if boundary == 1 {
                "external_platform.browser_bookmarks_depth_exceeded"
            } else {
                "external_platform.browser_bookmarks_tree_invalid"
            };
            return Err(batcher.read_error(code));
        }
        let title = row
            .get::<_, Option<String>>(1)
            .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?
            .unwrap_or_default();
        let url = row
            .get::<_, Option<String>>(2)
            .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?;
        let folder_path = row
            .get::<_, String>(3)
            .map_err(|_| batcher.read_error("external_platform.browser_bookmarks_unreadable"))?;
        let Some(url) = url else {
            continue;
        };
        if !is_importable_url(&url) {
            continue;
        }
        let title = if title.trim().is_empty() {
            url.clone()
        } else {
            title
        };
        batcher.push(BrowserBookmarkItem {
            title: truncate_title(&title),
            url,
            folder_path,
        })?;
    }
    batcher.finish()
}

fn resolve_firefox_profile(profile_id: &str) -> Result<PathBuf, &'static str> {
    for record in scan_firefox_profile_records() {
        if record.profile_id == profile_id {
            if record.dir.join("places.sqlite").is_file() {
                return Ok(record.dir);
            }
            return Err("external_platform.browser_profile_missing");
        }
    }
    let Some(dir_name) = profile_id.strip_prefix("firefox/") else {
        return Err("external_platform.browser_profile_invalid");
    };
    if dir_name.is_empty() {
        return Err("external_platform.browser_profile_invalid");
    }
    let root = app_data().join(r"Mozilla\Firefox");
    let direct = root.join(dir_name);
    if direct.join("places.sqlite").is_file() {
        return Ok(direct);
    }
    Err("external_platform.browser_profile_missing")
}

fn is_importable_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && url.len() <= MAX_URL_LEN
}

fn truncate_title(title: &str) -> String {
    if title.chars().count() <= MAX_TITLE_CHARS {
        title.to_owned()
    } else {
        title.chars().take(MAX_TITLE_CHARS).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailDuringSecondPass {
        inner: std::io::Cursor<Vec<u8>>,
        second_pass: bool,
        fail_at: u64,
    }

    struct SwapOnRewind {
        first: std::io::Cursor<Vec<u8>>,
        second: std::io::Cursor<Vec<u8>>,
        swapped: bool,
    }

    impl Read for SwapOnRewind {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.swapped {
                self.second.read(buffer)
            } else {
                self.first.read(buffer)
            }
        }
    }

    impl Seek for SwapOnRewind {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            if matches!(position, SeekFrom::Start(0)) && self.first.position() != 0 {
                self.swapped = true;
                return self.second.seek(position);
            }
            if self.swapped {
                self.second.seek(position)
            } else {
                self.first.seek(position)
            }
        }
    }

    fn firefox_fixture_connection() -> rusqlite::Connection {
        let connection = rusqlite::Connection::open_in_memory().expect("sqlite");
        connection
            .execute_batch(
                "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT);\
                 CREATE TABLE moz_bookmarks (\
                     id INTEGER PRIMARY KEY, parent INTEGER NOT NULL, type INTEGER NOT NULL,\
                     title TEXT, fk INTEGER\
                 );",
            )
            .expect("schema");
        connection
    }

    impl Read for FailDuringSecondPass {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if !self.second_pass {
                return self.inner.read(buffer);
            }
            let position = self.inner.position();
            if position >= self.fail_at {
                return Err(std::io::Error::other("fixture read failure"));
            }
            let allowed = (self.fail_at - position) as usize;
            let read_len = buffer.len().min(allowed);
            self.inner.read(&mut buffer[..read_len])
        }
    }

    impl Seek for FailDuringSecondPass {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            if matches!(position, SeekFrom::Start(0)) && self.inner.position() != 0 {
                self.second_pass = true;
            }
            self.inner.seek(position)
        }
    }

    fn stream_test_chromium_reader<R, F>(reader: R, consume_batch: &mut F)
        -> Result<BrowserBookmarkReadSummary, BrowserBookmarkReadError>
    where
        R: Read + Seek,
        F: FnMut(Vec<BrowserBookmarkItem>) -> Result<(), &'static str>,
    {
        stream_chromium_reader(reader, consume_batch, |_| Ok(()))
    }

    #[test]
    fn importable_url_accepts_http_https_only() {
        assert!(is_importable_url("https://example.com/a"));
        assert!(is_importable_url("http://example.com/a"));
        assert!(!is_importable_url("chrome://settings"));
        assert!(!is_importable_url("edge://settings"));
        assert!(!is_importable_url("about:blank"));
        assert!(!is_importable_url("javascript:alert(1)"));
        assert!(!is_importable_url("file:///C:/x.html"));
    }

    #[test]
    fn chromium_reader_streams_fifty_items_per_batch_without_a_total_limit() {
        let children = (0..121)
            .map(|index| {
                serde_json::json!({
                    "type": "url",
                    "name": format!("页面 {index}"),
                    "url": format!("https://example.com/{index}")
                })
            })
            .collect::<Vec<_>>();
        // Chromium writes children before the folder's name. The two-pass reader
        // must still recover the correct path without retaining all bookmarks.
        let fixture = serde_json::to_vec(&serde_json::json!({
            "roots": {
                "bookmark_bar": {
                    "children": [{
                        "children": children,
                        "type": "folder",
                        "name": "文档"
                    }],
                    "type": "folder",
                    "name": "书签栏"
                }
            },
            "version": 1
        }))
        .expect("fixture");
        let mut batch_sizes = Vec::new();
        let mut paths = Vec::new();
        let summary = stream_test_chromium_reader(std::io::Cursor::new(fixture), &mut |batch| {
            batch_sizes.push(batch.len());
            paths.extend(batch.into_iter().map(|item| item.folder_path));
            Ok(())
        })
        .expect("stream bookmarks");
        assert_eq!(batch_sizes, vec![50, 50, 21]);
        assert_eq!(summary.delivered_count, 121);
        assert!(paths.iter().all(|path| path == "书签栏/文档"));
    }

    #[test]
    fn chromium_reader_does_not_truncate_after_five_thousand_bookmarks() {
        let children = (0..5001)
            .map(|index| {
                serde_json::json!({
                    "type": "url",
                    "name": format!("页面 {index}"),
                    "url": format!("https://example.com/{index}")
                })
            })
            .collect::<Vec<_>>();
        let fixture = serde_json::to_vec(&serde_json::json!({
            "roots": {
                "bookmark_bar": {
                    "children": children,
                    "name": "书签栏",
                    "type": "folder"
                }
            }
        }))
        .expect("fixture");
        let mut batch_sizes = Vec::new();
        let summary = stream_test_chromium_reader(std::io::Cursor::new(fixture), &mut |batch| {
            batch_sizes.push(batch.len());
            Ok(())
        })
        .expect("stream bookmarks");
        assert_eq!(summary.delivered_count, 5001);
        assert_eq!(batch_sizes.len(), 101);
        assert!(batch_sizes[..100].iter().all(|size| *size == 50));
        assert_eq!(batch_sizes[100], 1);
    }

    #[test]
    fn chromium_reader_reports_items_delivered_before_sink_failure() {
        let children = (0..110)
            .map(|index| {
                serde_json::json!({
                    "type": "url",
                    "name": format!("页面 {index}"),
                    "url": format!("https://example.com/{index}")
                })
            })
            .collect::<Vec<_>>();
        let fixture = serde_json::to_vec(&serde_json::json!({
            "roots": {
                "bookmark_bar": {
                    "type": "folder",
                    "name": "书签栏",
                    "children": children
                }
            }
        }))
        .expect("fixture");
        let mut calls = 0;
        let error = stream_test_chromium_reader(std::io::Cursor::new(fixture), &mut |_batch| {
            calls += 1;
            if calls == 2 {
                Err("fixture.sink_failed")
            } else {
                Ok(())
            }
        })
        .expect_err("second batch must fail");
        assert_eq!(error.code, "fixture.sink_failed");
        assert_eq!(error.delivered_count, 50);
    }

    #[test]
    fn chromium_reader_commits_nothing_when_second_pass_read_fails() {
        let children = (0..110)
            .map(|index| {
                serde_json::json!({
                    "type": "url",
                    "name": format!("页面 {index:03}"),
                    "url": format!("https://example.com/{index}")
                })
            })
            .collect::<Vec<_>>();
        let fixture = serde_json::to_vec(&serde_json::json!({
            "roots": {
                "bookmark_bar": {
                    "children": children,
                    "name": "书签栏",
                    "type": "folder"
                }
            }
        }))
        .expect("fixture");
        let fail_at = fixture
            .windows("页面 075".len())
            .position(|window| window == "页面 075".as_bytes())
            .expect("failure boundary") as u64;
        let reader = FailDuringSecondPass {
            inner: std::io::Cursor::new(fixture),
            second_pass: false,
            fail_at,
        };
        let mut delivered_batches = 0;
        let error = stream_test_chromium_reader(reader, &mut |_batch| {
            delivered_batches += 1;
            Ok(())
        })
        .expect_err("second pass read must fail");
        assert_eq!(delivered_batches, 0);
        assert_eq!(error.delivered_count, 0);
        assert_eq!(
            error.code,
            "external_platform.browser_bookmarks_parse_failed"
        );
    }

    #[test]
    fn chromium_reader_rejects_a_different_valid_source_after_rewind() {
        let fixture = |version: &str| {
            let children = (0..BOOKMARK_IMPORT_BATCH_SIZE).map(|index| {
                serde_json::json!({
                    "type": "url",
                    "name": format!("{version} {index}"),
                    "url": format!("https://example.com/{version}/{index}")
                })
            }).collect::<Vec<_>>();
            serde_json::to_vec(&serde_json::json!({
                "roots": {
                    "bookmark_bar": {
                        "children": children,
                        "name": version,
                        "type": "folder"
                    }
                }
            }))
            .expect("fixture")
        };
        let reader = SwapOnRewind {
            first: std::io::Cursor::new(fixture("old")),
            second: std::io::Cursor::new(fixture("new")),
            swapped: false,
        };
        let mut delivered = 0;
        let error = stream_test_chromium_reader(reader, &mut |batch| {
            delivered += batch.len();
            Ok(())
        })
        .expect_err("changed source must not complete");
        assert_eq!(
            error.code,
            "external_platform.browser_bookmarks_source_changed"
        );
        assert_eq!(error.delivered_count, 0);
        assert_eq!(delivered, 0);

        let late_change = stream_chromium_reader(
            std::io::Cursor::new(fixture("old")),
            &mut |_| panic!("sink must wait for the final source fence"),
            |_| Err(BrowserBookmarkReadError {
                code: "external_platform.browser_bookmarks_source_changed",
                delivered_count: 0,
            }),
        ).expect_err("changed source metadata must not publish staged batches");
        assert_eq!(late_change, error);
    }

    #[test]
    fn firefox_reader_uses_a_row_cursor_and_emits_fifty_item_batches() {
        let connection = firefox_fixture_connection();
        connection
            .execute_batch(
                "INSERT INTO moz_bookmarks(id, parent, type, title, fk) VALUES\
                     (2, 0, 2, 'menu', NULL),\
                     (3, 0, 2, 'toolbar', NULL),\
                     (4, 0, 2, 'other', NULL),\
                     (5, 0, 2, 'mobile', NULL),\
                     (10, 3, 2, '资料', NULL);",
            )
            .expect("schema");
        for index in 0..105_i64 {
            let place_id = 1000 + index;
            let bookmark_id = 2000 + index;
            connection
                .execute(
                    "INSERT INTO moz_places(id, url) VALUES (?1, ?2)",
                    rusqlite::params![place_id, format!("https://example.com/{index}")],
                )
                .expect("place");
            connection
                .execute(
                    "INSERT INTO moz_bookmarks(id, parent, type, title, fk) \
                     VALUES (?1, 10, 1, ?2, ?3)",
                    rusqlite::params![bookmark_id, format!("页面 {index}"), place_id],
                )
                .expect("bookmark");
        }
        let mut batch_sizes = Vec::new();
        let mut first_path = None;
        let summary = stream_firefox_connection(&connection, &mut |batch| {
            batch_sizes.push(batch.len());
            first_path.get_or_insert_with(|| batch[0].folder_path.clone());
            Ok(())
        })
        .expect("stream firefox");
        assert_eq!(batch_sizes, vec![50, 50, 5]);
        assert_eq!(summary.delivered_count, 105);
        assert_eq!(first_path.as_deref(), Some("书签工具栏/资料"));
    }

    #[test]
    fn firefox_reader_rejects_a_bookmark_tree_cycle() {
        let connection = firefox_fixture_connection();
        connection
            .execute(
                "INSERT INTO moz_bookmarks(id, parent, type, title, fk) \
                 VALUES (2, 2, 2, 'cycle', NULL)",
                [],
            )
            .expect("cycle");
        let error = stream_firefox_connection(&connection, &mut |_batch| Ok(()))
            .expect_err("cycle must fail");
        assert_eq!(
            error.code,
            "external_platform.browser_bookmarks_tree_invalid"
        );
        assert_eq!(error.delivered_count, 0);
    }

    #[test]
    fn firefox_reader_rejects_folders_beyond_the_depth_boundary() {
        let connection = firefox_fixture_connection();
        connection
            .execute(
                "INSERT INTO moz_bookmarks(id, parent, type, title, fk) \
                 VALUES (3, 0, 2, 'toolbar', NULL)",
                [],
            )
            .expect("root");
        let mut parent = 3_i64;
        for depth in 0..=MAX_FOLDER_DEPTH {
            let id = 1000 + depth as i64;
            connection
                .execute(
                    "INSERT INTO moz_bookmarks(id, parent, type, title, fk) \
                     VALUES (?1, ?2, 2, ?3, NULL)",
                    rusqlite::params![id, parent, format!("层 {depth}")],
                )
                .expect("folder");
            parent = id;
        }
        let error = stream_firefox_connection(&connection, &mut |_batch| Ok(()))
            .expect_err("excessive depth must fail");
        assert_eq!(
            error.code,
            "external_platform.browser_bookmarks_depth_exceeded"
        );
        assert_eq!(error.delivered_count, 0);
    }

    #[test]
    fn truncate_title_keeps_boundary() {
        let long = "x".repeat(300);
        assert_eq!(truncate_title(&long).chars().count(), MAX_TITLE_CHARS);
        assert_eq!(truncate_title("短标题"), "短标题");
    }
}
