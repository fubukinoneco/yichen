use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime, Webview};
#[cfg(not(target_os = "windows"))]
use std::process::Command;

use crate::ipc_caller::is_main_renderer;

const LIBRARY_SCHEMA_VERSION: u8 = 1;
#[path = "ai_avatar_optional_dependency.rs"]
pub(crate) mod optional_dependency;
const MAX_PACKAGES: usize = 128;
const MAX_PACKAGE_FILES: usize = 4_096;
const MAX_TOTAL_FILES: usize = 16_384;
const MAX_DIRECTORY_DEPTH: usize = 12;
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_VRM_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PET_ATLAS_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LIVE2D_MOC_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LIVE2D_TEXTURE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LIVE2D_AUDIO_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LIVE2D_PACKAGE_BYTES: u64 = 192 * 1024 * 1024;
const MAX_LIVE2D_TEXTURE_COUNT: usize = 64;
const MAX_LIVE2D_TEXTURE_DIMENSION: u32 = 4_096;
const MAX_LIVE2D_TEXTURE_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_PROTOCOL_CONCURRENCY: usize = 2;
const MAX_PROTOCOL_PENDING_REQUESTS: usize = 64;
const MAX_MODEL_SCAN_CONCURRENCY: usize = 1;
const MAX_MODEL_SCAN_PENDING_REQUESTS: usize = 8;
const PROTOCOL_PERMIT_TIMEOUT: Duration = Duration::from_secs(5);
const MODEL_SCAN_PERMIT_TIMEOUT: Duration = Duration::from_secs(5);
const RUNTIME_VALIDATION_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_RUNTIME_VALIDATION_CACHE_ENTRIES: usize = 4;
const CODEX_V2_WIDTH: u32 = 1_536;
const CODEX_V2_HEIGHT: u32 = 2_288;
const CODEX_V2_STANDARD_ROWS: usize = 9;
const CODEX_V2_LOOK_DIRECTIONS: usize = 16;
const CODEX_V2_STANDARD_ROW_NAMES: [&str; CODEX_V2_STANDARD_ROWS] = [
    "idle",
    "running-right",
    "running-left",
    "waving",
    "jumping",
    "failed",
    "waiting",
    "running",
    "review",
];
const CODEX_V2_LOOK_DIRECTION_NAMES: [&str; CODEX_V2_LOOK_DIRECTIONS] = [
    "000", "022.5", "045", "067.5", "090", "112.5", "135", "157.5", "180", "202.5", "225", "247.5",
    "270", "292.5", "315", "337.5",
];
const CODEX_V2_USED_COLUMNS: [usize; CODEX_V2_STANDARD_ROWS] = [6, 8, 8, 4, 5, 8, 6, 6, 6];
const CODEX_V2_FRAME_DURATIONS_MS: [&[u16]; CODEX_V2_STANDARD_ROWS] = [
    &[280, 110, 110, 140, 140, 320],
    &[120, 120, 120, 120, 120, 120, 120, 220],
    &[120, 120, 120, 120, 120, 120, 120, 220],
    &[140, 140, 140, 280],
    &[140, 140, 140, 140, 280],
    &[140, 140, 140, 140, 140, 140, 140, 240],
    &[150, 150, 150, 150, 150, 260],
    &[120, 120, 120, 120, 120, 220],
    &[150, 150, 150, 150, 150, 280],
];
const GLB_MAGIC: u32 = 0x4654_6c67;
const GLB_JSON_CHUNK: u32 = 0x4e4f_534a;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AiAvatarManagedModelMode {
    Live2d,
    Vrm3d,
    DesktopPet,
}

impl AiAvatarManagedModelMode {
    const ALL: [Self; 3] = [Self::Live2d, Self::Vrm3d, Self::DesktopPet];

    const fn directory_name(self) -> &'static str {
        match self {
            Self::Live2d => "live2d",
            Self::Vrm3d => "vrm3d",
            Self::DesktopPet => "desktop-pet",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAvatarModelReleaseGate {
    pub code: &'static str,
    pub blocking: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAvatarManagedModel {
    pub id: String,
    pub display_name: String,
    pub entry_file: String,
    pub format: String,
    pub validation_level: &'static str,
    pub release_gate: Option<AiAvatarModelReleaseGate>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAvatarRejectedModelPackage {
    pub package_name: String,
    pub code: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAvatarModelScanResult {
    pub schema_version: u8,
    pub mode: AiAvatarManagedModelMode,
    pub models: Vec<AiAvatarManagedModel>,
    pub rejected: Vec<AiAvatarRejectedModelPackage>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAvatarManagedModelRuntimeResource {
    pub schema_version: u8,
    pub mode: AiAvatarManagedModelMode,
    pub id: String,
    pub format: String,
    pub entry_file: String,
    pub entry_url: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAvatarModelLibraryStatus {
    pub schema_version: u8,
    pub available: bool,
    pub modes: Vec<AiAvatarManagedModelMode>,
}

#[derive(Clone, Debug)]
struct PackageInventory {
    root: PathBuf,
    files: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
struct CachedRuntimePackage {
    inventory: PackageInventory,
    model: AiAvatarManagedModel,
    validated_at: Instant,
}

struct PendingProtocolRequest;
struct PendingModelScan;

type RuntimeValidationCacheKey = (PathBuf, AiAvatarManagedModelMode, String);
type RuntimeValidationCache = Mutex<BTreeMap<RuntimeValidationCacheKey, CachedRuntimePackage>>;

static RUNTIME_VALIDATION_CACHE: OnceLock<RuntimeValidationCache> = OnceLock::new();
static PROTOCOL_CONCURRENCY: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
static PROTOCOL_PENDING_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static MODEL_SCAN_CONCURRENCY: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
static MODEL_SCAN_PENDING_REQUESTS: AtomicUsize = AtomicUsize::new(0);

impl Drop for PendingProtocolRequest {
    fn drop(&mut self) {
        PROTOCOL_PENDING_REQUESTS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for PendingModelScan {
    fn drop(&mut self) {
        MODEL_SCAN_PENDING_REQUESTS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[tauri::command]
pub fn ai_avatar_model_library_status(
    app: AppHandle,
    caller: Webview,
) -> Result<AiAvatarModelLibraryStatus, &'static str> {
    require_model_library_owner_window(&caller)?;
    let root = managed_library_root(&app)?;
    ensure_managed_directories(&root)?;
    Ok(AiAvatarModelLibraryStatus {
        schema_version: LIBRARY_SCHEMA_VERSION,
        available: true,
        modes: AiAvatarManagedModelMode::ALL.to_vec(),
    })
}

#[tauri::command]
pub fn ai_avatar_model_directory_open(
    app: AppHandle,
    caller: Webview,
    mode: AiAvatarManagedModelMode,
) -> Result<(), &'static str> {
    require_model_library_owner_window(&caller)?;
    let root = managed_library_root(&app)?;
    let directory = managed_model_directory_target(&root, mode)?;
    open_directory(&directory)
}

fn managed_model_directory_target(root: &Path, mode: AiAvatarManagedModelMode) -> Result<PathBuf, &'static str> {
    ensure_managed_directories(root)?;
    let directory = root.join(mode.directory_name());
    verify_managed_directory(root, &directory)?;
    fs::canonicalize(directory).map_err(|_| "ai_avatar.model_library_unavailable")
}

#[tauri::command]
pub async fn ai_avatar_model_library_refresh(
    app: AppHandle,
    caller: Webview,
    mode: AiAvatarManagedModelMode,
) -> Result<AiAvatarModelScanResult, &'static str> {
    require_model_library_owner_window(&caller)?;
    let _pending = reserve_model_scan()?;
    let permit = tokio::time::timeout(
        MODEL_SCAN_PERMIT_TIMEOUT,
        model_scan_concurrency().clone().acquire_owned(),
    )
    .await
    .map_err(|_| "ai_avatar.model_library_scan_busy")?
    .map_err(|_| "ai_avatar.model_library_scan_unavailable")?;
    let root = managed_library_root(&app)?;
    ensure_managed_directories(&root)?;
    let result = tauri::async_runtime::spawn_blocking({
        let root = root.clone();
        move || scan_managed_model_library(&root, mode)
    })
    .await
    .map_err(|_| "ai_avatar.model_library_scan_failed")??;
    drop(permit);
    invalidate_runtime_validation_cache(&root, mode);
    Ok(result)
}

fn reserve_model_scan() -> Result<PendingModelScan, &'static str> {
    MODEL_SCAN_PENDING_REQUESTS
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |pending| {
            (pending < MAX_MODEL_SCAN_PENDING_REQUESTS).then_some(pending + 1)
        })
        .map_err(|_| "ai_avatar.model_library_scan_busy")?;
    Ok(PendingModelScan)
}

fn model_scan_concurrency() -> &'static Arc<tokio::sync::Semaphore> {
    MODEL_SCAN_CONCURRENCY
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_MODEL_SCAN_CONCURRENCY)))
}

#[tauri::command]
pub async fn ai_avatar_model_runtime_resolve(
    app: AppHandle,
    caller: Webview,
    mode: AiAvatarManagedModelMode,
    model_id: String,
) -> Result<AiAvatarManagedModelRuntimeResource, &'static str> {
    require_model_library_owner_window(&caller)?;
    validate_package_id(&model_id)?;
    let root = managed_library_root(&app)?;
    ensure_managed_directories(&root)?;
    tauri::async_runtime::spawn_blocking(move || {
        let (_, model) = validated_runtime_package(&root, mode, &model_id)?;
        if !browser_runtime_format_supported(mode, &model.format) {
            return Err("ai_avatar.model_runtime_format_unsupported");
        }
        let entry_url = managed_model_entry_url(mode, &model.id, &model.entry_file)?;
        Ok(AiAvatarManagedModelRuntimeResource {
            schema_version: LIBRARY_SCHEMA_VERSION,
            mode,
            id: model.id,
            format: model.format,
            entry_file: model.entry_file,
            entry_url,
        })
    })
    .await
    .map_err(|_| "ai_avatar.model_library_scan_failed")?
}

fn require_model_library_owner_window<R: Runtime>(caller: &Webview<R>) -> Result<(), &'static str> {
    if is_main_renderer(caller) {
        Ok(())
    } else {
        Err("ai_avatar.model_library_owner_window_required")
    }
}

fn browser_runtime_format_supported(mode: AiAvatarManagedModelMode, format: &str) -> bool {
    matches!(
        (mode, format),
        (AiAvatarManagedModelMode::Live2d, "live2d-cubism3")
            | (AiAvatarManagedModelMode::DesktopPet, "codex-pet-v2")
    )
}

fn managed_model_entry_url(
    mode: AiAvatarManagedModelMode,
    model_id: &str,
    entry_file: &str,
) -> Result<String, &'static str> {
    validate_package_id(model_id)?;
    let mut segments = vec![mode.directory_name().to_owned(), model_id.to_owned()];
    for component in Path::new(entry_file).components() {
        match component {
            Component::Normal(value) => segments.push(
                value
                    .to_str()
                    .ok_or("ai_avatar.model_resource_key_invalid")?
                    .to_owned(),
            ),
            _ => return Err("ai_avatar.model_resource_key_invalid"),
        }
    }
    if segments.len() < 3 {
        return Err("ai_avatar.model_resource_key_invalid");
    }
    let encoded = segments
        .iter()
        .map(|segment| utf8_percent_encode(segment, NON_ALPHANUMERIC).to_string())
        .collect::<Vec<_>>()
        .join("/");
    if cfg!(any(target_os = "windows", target_os = "android")) {
        Ok(format!("http://yichen-avatar.localhost/{encoded}"))
    } else {
        Ok(format!("yichen-avatar://localhost/{encoded}"))
    }
}

pub fn ai_avatar_model_protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let webview_label = context.webview_label().to_owned();
    let app = context.app_handle().clone();
    if PROTOCOL_PENDING_REQUESTS
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |pending| {
            (pending < MAX_PROTOCOL_PENDING_REQUESTS).then_some(pending + 1)
        })
        .is_err()
    {
        responder.respond(model_protocol_error(
            tauri::http::StatusCode::TOO_MANY_REQUESTS,
        ));
        return;
    }
    let pending = PendingProtocolRequest;
    std::mem::drop(tauri::async_runtime::spawn(async move {
        let _pending = pending;
        let permit = match tokio::time::timeout(
            PROTOCOL_PERMIT_TIMEOUT,
            protocol_concurrency().clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) | Err(_) => {
                responder.respond(model_protocol_error(
                    tauri::http::StatusCode::SERVICE_UNAVAILABLE,
                ));
                return;
            }
        };
        let response = tauri::async_runtime::spawn_blocking(move || {
            model_protocol_response(&webview_label, &app, request)
        })
        .await
        .unwrap_or_else(|_| model_protocol_error(tauri::http::StatusCode::INTERNAL_SERVER_ERROR));
        drop(permit);
        responder.respond(response);
    }));
}

fn protocol_concurrency() -> &'static Arc<tokio::sync::Semaphore> {
    PROTOCOL_CONCURRENCY
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_PROTOCOL_CONCURRENCY)))
}

fn runtime_validation_cache() -> &'static RuntimeValidationCache {
    RUNTIME_VALIDATION_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn invalidate_runtime_validation_cache(root: &Path, mode: AiAvatarManagedModelMode) {
    if let Ok(mut cache) = runtime_validation_cache().lock() {
        cache
            .retain(|(cached_root, cached_mode, _), _| cached_root != root || *cached_mode != mode);
    }
}

fn validated_runtime_package(
    root: &Path,
    mode: AiAvatarManagedModelMode,
    model_id: &str,
) -> Result<(PackageInventory, AiAvatarManagedModel), &'static str> {
    validate_package_id(model_id)?;
    verify_managed_directory(root, &root.join(mode.directory_name()))?;
    let key = (root.to_owned(), mode, model_id.to_owned());
    let now = Instant::now();
    let mut cache = runtime_validation_cache()
        .lock()
        .map_err(|_| "ai_avatar.model_protocol_unavailable")?;
    cache.retain(|_, package| {
        now.saturating_duration_since(package.validated_at) <= RUNTIME_VALIDATION_CACHE_TTL
    });
    if let Some(package) = cache.get(&key) {
        return Ok((package.inventory.clone(), package.model.clone()));
    }

    let package_path = root.join(mode.directory_name()).join(model_id);
    let mut total_entries = 0_usize;
    let inventory = inventory_package_counted(&package_path, &mut total_entries)?;
    let model = validate_inventory(mode, &inventory, model_id)?;
    cache.insert(
        key,
        CachedRuntimePackage {
            inventory: inventory.clone(),
            model: model.clone(),
            validated_at: now,
        },
    );
    while cache.len() > MAX_RUNTIME_VALIDATION_CACHE_ENTRIES {
        let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, package)| package.validated_at)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.remove(&oldest);
    }
    Ok((inventory, model))
}

fn model_protocol_response(
    webview_label: &str,
    app: &AppHandle,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Method, StatusCode, header};

    if webview_label != "live2d" {
        return model_protocol_error(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return tauri::http::Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .body(Vec::new())
            .unwrap_or_else(|_| model_protocol_error(StatusCode::INTERNAL_SERVER_ERROR));
    }
    let segments = match decode_protocol_segments(request.uri().path()) {
        Ok(value) => value,
        Err(_) => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    if segments.len() < 3 {
        return model_protocol_error(StatusCode::NOT_FOUND);
    }
    let mode = match segments[0].as_str() {
        "live2d" => AiAvatarManagedModelMode::Live2d,
        "desktop-pet" => AiAvatarManagedModelMode::DesktopPet,
        _ => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    let model_id = &segments[1];
    if validate_package_id(model_id).is_err() {
        return model_protocol_error(StatusCode::NOT_FOUND);
    }
    let relative_key = segments[2..].join("/");
    let root = match managed_library_root(app) {
        Ok(value) => value,
        Err(_) => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    let (inventory, model) = match validated_runtime_package(&root, mode, model_id) {
        Ok(value) => value,
        Err(_) => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    if model.id != *model_id || !browser_runtime_format_supported(mode, &model.format) {
        return model_protocol_error(StatusCode::NOT_FOUND);
    }
    let Some(resource) = inventory.files.iter().find(|path| {
        relative_resource_key(&inventory.root, path)
            .is_ok_and(|value| value.replace('\\', "/") == relative_key)
    }) else {
        return model_protocol_error(StatusCode::NOT_FOUND);
    };
    if reject_link_or_reparse(resource).is_err() {
        return model_protocol_error(StatusCode::NOT_FOUND);
    }
    let current_resource = match fs::canonicalize(resource) {
        Ok(value) => value,
        Err(_) => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    if current_resource != *resource || !current_resource.starts_with(&inventory.root) {
        return model_protocol_error(StatusCode::NOT_FOUND);
    }
    let (content_type, maximum_bytes) = match model_resource_content_type(mode, resource) {
        Some(value) => value,
        None => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    let metadata = match resource.metadata() {
        Ok(value) if value.is_file() && value.len() > 0 && value.len() <= maximum_bytes => value,
        _ => return model_protocol_error(StatusCode::NOT_FOUND),
    };
    let body = if request.method() == Method::GET {
        match fs::read(resource) {
            Ok(value) if value.len() as u64 == metadata.len() => value,
            _ => return model_protocol_error(StatusCode::NOT_FOUND),
        }
    } else {
        Vec::new()
    };
    tauri::http::Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, metadata.len().to_string())
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("access-control-allow-origin", "*")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline")
        .body(body)
        .unwrap_or_else(|_| model_protocol_error(StatusCode::INTERNAL_SERVER_ERROR))
}

pub(crate) fn resolve_vrm3d_runtime_model_path(
    app: &AppHandle,
    model_id: &str,
) -> Result<PathBuf, &'static str> {
    validate_package_id(model_id)?;
    let root = managed_library_root(app)?;
    ensure_managed_directories(&root)?;
    let (inventory, model) =
        validated_runtime_package(&root, AiAvatarManagedModelMode::Vrm3d, model_id)?;
    if !matches!(model.format.as_str(), "vrm0" | "vrm1") {
        return Err("ai_avatar.vrm_runtime_format_unsupported");
    }
    let entry = inventory.root.join(&model.entry_file);
    reject_link_or_reparse(&entry)?;
    let canonical =
        fs::canonicalize(&entry).map_err(|_| "ai_avatar.vrm_runtime_model_unavailable")?;
    if !canonical.starts_with(&inventory.root) || canonical != entry {
        return Err("ai_avatar.model_package_boundary_rejected");
    }
    let metadata = canonical
        .metadata()
        .map_err(|_| "ai_avatar.vrm_runtime_model_unavailable")?;
    if !metadata.is_file() || metadata.len() < 20 || metadata.len() > MAX_VRM_BYTES {
        return Err("ai_avatar.vrm_container_invalid");
    }
    Ok(canonical)
}

fn decode_protocol_segments(path: &str) -> Result<Vec<String>, &'static str> {
    path.trim_matches('/')
        .split('/')
        .map(|segment| {
            let decoded = percent_decode_str(segment)
                .decode_utf8()
                .map_err(|_| "ai_avatar.model_resource_key_invalid")?;
            if decoded.is_empty()
                || matches!(decoded.as_ref(), "." | "..")
                || decoded.contains(['/', '\\', '\0'])
            {
                return Err("ai_avatar.model_resource_key_invalid");
            }
            Ok(decoded.into_owned())
        })
        .collect()
}

fn model_resource_content_type(
    mode: AiAvatarManagedModelMode,
    path: &Path,
) -> Option<(&'static str, u64)> {
    let file_name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if file_name.ends_with(".json") {
        return Some(("application/json; charset=utf-8", MAX_JSON_BYTES));
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    match (mode, extension.as_str()) {
        (AiAvatarManagedModelMode::Live2d, "moc3") => {
            Some(("application/octet-stream", MAX_LIVE2D_MOC_BYTES))
        }
        (AiAvatarManagedModelMode::Live2d, "png") => Some(("image/png", MAX_LIVE2D_TEXTURE_BYTES)),
        (AiAvatarManagedModelMode::Live2d, "jpg" | "jpeg") => {
            Some(("image/jpeg", MAX_LIVE2D_TEXTURE_BYTES))
        }
        (AiAvatarManagedModelMode::Live2d, "webp") => {
            Some(("image/webp", MAX_LIVE2D_TEXTURE_BYTES))
        }
        (AiAvatarManagedModelMode::Live2d, "wav") => Some(("audio/wav", MAX_LIVE2D_AUDIO_BYTES)),
        (AiAvatarManagedModelMode::Live2d, "mp3") => Some(("audio/mpeg", MAX_LIVE2D_AUDIO_BYTES)),
        (AiAvatarManagedModelMode::Live2d, "ogg") => Some(("audio/ogg", MAX_LIVE2D_AUDIO_BYTES)),
        (AiAvatarManagedModelMode::DesktopPet, "webp") => Some(("image/webp", MAX_PET_ATLAS_BYTES)),
        _ => None,
    }
}

fn model_protocol_error(status: tauri::http::StatusCode) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header(tauri::http::header::CACHE_CONTROL, "no-store")
        .header("access-control-allow-origin", "*")
        .header("x-content-type-options", "nosniff")
        .body(Vec::new())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

fn managed_library_root(app: &AppHandle) -> Result<PathBuf, &'static str> {
    let app_local_data = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "ai_avatar.model_library_path_unavailable")?;
    let root = app_local_data.join("ai-avatar").join("models");
    ensure_managed_root(&app_local_data, &root)?;
    Ok(root)
}

fn ensure_plain_directory(path: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                return Err("ai_avatar.model_package_link_rejected");
            }
            if !metadata.is_dir() {
                return Err("ai_avatar.model_library_create_failed");
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| "ai_avatar.model_library_create_failed")?;
            reject_link_or_reparse(path)?;
        }
        Err(_) => return Err("ai_avatar.model_library_create_failed"),
    }
    Ok(())
}

fn ensure_managed_root(app_local_data: &Path, root: &Path) -> Result<(), &'static str> {
    fs::create_dir_all(app_local_data).map_err(|_| "ai_avatar.model_library_create_failed")?;
    reject_link_or_reparse(app_local_data)?;
    let avatar_root = app_local_data.join("ai-avatar");
    ensure_plain_directory(&avatar_root)?;
    ensure_plain_directory(root)?;

    let canonical_anchor =
        fs::canonicalize(app_local_data).map_err(|_| "ai_avatar.model_library_unavailable")?;
    let canonical_root =
        fs::canonicalize(root).map_err(|_| "ai_avatar.model_library_unavailable")?;
    if !canonical_root.starts_with(canonical_anchor) {
        return Err("ai_avatar.model_library_boundary_rejected");
    }
    Ok(())
}

fn ensure_managed_directories(root: &Path) -> Result<(), &'static str> {
    fs::create_dir_all(root).map_err(|_| "ai_avatar.model_library_create_failed")?;
    reject_link_or_reparse(root)?;
    for mode in AiAvatarManagedModelMode::ALL {
        let directory = root.join(mode.directory_name());
        fs::create_dir_all(&directory).map_err(|_| "ai_avatar.model_library_create_failed")?;
        verify_managed_directory(root, &directory)?;
    }
    Ok(())
}

fn verify_managed_directory(root: &Path, directory: &Path) -> Result<(), &'static str> {
    reject_link_or_reparse(directory)?;
    let canonical_root =
        fs::canonicalize(root).map_err(|_| "ai_avatar.model_library_unavailable")?;
    let canonical_directory =
        fs::canonicalize(directory).map_err(|_| "ai_avatar.model_library_unavailable")?;
    if !canonical_directory.starts_with(canonical_root) {
        return Err("ai_avatar.model_library_boundary_rejected");
    }
    Ok(())
}

pub fn scan_managed_model_library(
    root: &Path,
    mode: AiAvatarManagedModelMode,
) -> Result<AiAvatarModelScanResult, &'static str> {
    let directory = root.join(mode.directory_name());
    verify_managed_directory(root, &directory)?;
    let mut entries = Vec::with_capacity(MAX_PACKAGES);
    for entry in fs::read_dir(&directory).map_err(|_| "ai_avatar.model_library_read_failed")? {
        if entries.len() >= MAX_PACKAGES {
            return Err("ai_avatar.model_library_capacity_reached");
        }
        entries.push(entry.map_err(|_| "ai_avatar.model_library_read_failed")?);
    }
    entries.sort_by_key(fs::DirEntry::file_name);

    let mut models = Vec::new();
    let mut rejected = Vec::new();
    let mut ids = BTreeSet::new();
    let mut total_entries = 0_usize;
    for entry in entries {
        let package_name = entry
            .file_name()
            .to_str()
            .map(str::to_owned)
            .unwrap_or_else(|| "<non-utf8>".to_owned());
        let package = entry.path();
        let result = validate_package_id(&package_name).and_then(|()| {
            inventory_package_counted(&package, &mut total_entries)
                .and_then(|inventory| validate_inventory(mode, &inventory, &package_name))
        });
        match result {
            Ok(model) if ids.insert(model.id.to_ascii_lowercase()) => models.push(model),
            Ok(_) => rejected.push(AiAvatarRejectedModelPackage {
                package_name,
                code: "ai_avatar.model_id_duplicate",
            }),
            Err("ai_avatar.model_library_capacity_reached") => {
                return Err("ai_avatar.model_library_capacity_reached");
            }
            Err(code) => rejected.push(AiAvatarRejectedModelPackage { package_name, code }),
        }
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    rejected.sort_by(|left, right| left.package_name.cmp(&right.package_name));
    Ok(AiAvatarModelScanResult {
        schema_version: LIBRARY_SCHEMA_VERSION,
        mode,
        models,
        rejected,
    })
}

fn validate_inventory(
    mode: AiAvatarManagedModelMode,
    inventory: &PackageInventory,
    package_name: &str,
) -> Result<AiAvatarManagedModel, &'static str> {
    validate_package_id(package_name)?;
    match mode {
        AiAvatarManagedModelMode::Live2d => validate_live2d_package(inventory, package_name),
        AiAvatarManagedModelMode::Vrm3d => validate_vrm_package(inventory, package_name),
        AiAvatarManagedModelMode::DesktopPet => {
            validate_desktop_pet_package(inventory, package_name)
        }
    }
}

fn validate_package_id(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        || !value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
    {
        return Err("ai_avatar.model_id_invalid");
    }
    Ok(())
}

#[cfg(test)]
fn inventory_package(package: &Path) -> Result<PackageInventory, &'static str> {
    let mut total_entries = 0_usize;
    inventory_package_counted(package, &mut total_entries)
}

fn inventory_package_counted(
    package: &Path,
    total_entries: &mut usize,
) -> Result<PackageInventory, &'static str> {
    reject_link_or_reparse(package)?;
    let metadata = fs::metadata(package).map_err(|_| "ai_avatar.model_package_unavailable")?;
    if !metadata.is_dir() {
        return Err("ai_avatar.model_package_directory_required");
    }
    let root = fs::canonicalize(package).map_err(|_| "ai_avatar.model_package_unavailable")?;
    let mut files = Vec::new();
    let mut package_entries = 0_usize;
    inventory_directory(
        &root,
        &root,
        0,
        &mut files,
        &mut package_entries,
        total_entries,
    )?;
    files.sort();
    Ok(PackageInventory { root, files })
}

fn inventory_directory(
    package_root: &Path,
    directory: &Path,
    depth: usize,
    files: &mut Vec<PathBuf>,
    package_entries: &mut usize,
    total_entries: &mut usize,
) -> Result<(), &'static str> {
    if depth > MAX_DIRECTORY_DEPTH {
        return Err("ai_avatar.model_package_depth_exceeded");
    }
    let remaining_package_capacity = MAX_PACKAGE_FILES.saturating_sub(*package_entries);
    let remaining_library_capacity = MAX_TOTAL_FILES.saturating_sub(*total_entries);
    let entry_capacity_error = if remaining_library_capacity < remaining_package_capacity {
        "ai_avatar.model_library_capacity_reached"
    } else {
        "ai_avatar.model_package_capacity_reached"
    };
    let entry_capacity = remaining_package_capacity
        .min(remaining_library_capacity)
        .saturating_add(1);
    let mut entries = Vec::with_capacity(entry_capacity.min(256));
    for entry in fs::read_dir(directory).map_err(|_| "ai_avatar.model_package_read_failed")? {
        if entries.len() >= entry_capacity {
            return Err(entry_capacity_error);
        }
        entries.push(entry.map_err(|_| "ai_avatar.model_package_read_failed")?);
    }
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        *package_entries = package_entries.saturating_add(1);
        if *package_entries > MAX_PACKAGE_FILES {
            return Err("ai_avatar.model_package_capacity_reached");
        }
        *total_entries = total_entries.saturating_add(1);
        if *total_entries > MAX_TOTAL_FILES {
            return Err("ai_avatar.model_library_capacity_reached");
        }
        let path = entry.path();
        reject_link_or_reparse(&path)?;
        let canonical =
            fs::canonicalize(&path).map_err(|_| "ai_avatar.model_package_unavailable")?;
        if !canonical.starts_with(package_root) {
            return Err("ai_avatar.model_package_boundary_rejected");
        }
        let metadata = fs::metadata(&path).map_err(|_| "ai_avatar.model_package_unavailable")?;
        if metadata.is_dir() {
            inventory_directory(
                package_root,
                &canonical,
                depth + 1,
                files,
                package_entries,
                total_entries,
            )?;
        } else if metadata.is_file() {
            if has_forbidden_extension(&path) {
                return Err("ai_avatar.model_package_executable_rejected");
            }
            files.push(canonical);
        } else {
            return Err("ai_avatar.model_package_special_file_rejected");
        }
    }
    Ok(())
}

fn reject_link_or_reparse(path: &Path) -> Result<(), &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "ai_avatar.model_package_unavailable")?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err("ai_avatar.model_package_link_rejected");
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
const fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

fn has_forbidden_extension(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "app"
            | "bat"
            | "cmd"
            | "com"
            | "cpl"
            | "csh"
            | "desktop"
            | "dll"
            | "exe"
            | "hta"
            | "htm"
            | "html"
            | "jar"
            | "js"
            | "jse"
            | "lnk"
            | "mjs"
            | "msi"
            | "ps1"
            | "scr"
            | "sh"
            | "svg"
            | "url"
            | "vbs"
            | "wsf"
    )
}

fn validate_live2d_package(
    inventory: &PackageInventory,
    package_name: &str,
) -> Result<AiAvatarManagedModel, &'static str> {
    let mut package_bytes = 0_u64;
    for path in &inventory.files {
        package_bytes = package_bytes
            .checked_add(
                fs::metadata(path)
                    .map_err(|_| "ai_avatar.model_package_unavailable")?
                    .len(),
            )
            .ok_or("ai_avatar.live2d_package_budget_exceeded")?;
        if package_bytes > MAX_LIVE2D_PACKAGE_BYTES {
            return Err("ai_avatar.live2d_package_budget_exceeded");
        }
    }
    let manifests = inventory
        .files
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.to_ascii_lowercase().ends_with(".model3.json"))
        })
        .collect::<Vec<_>>();
    let [manifest] = manifests.as_slice() else {
        return Err("ai_avatar.live2d_single_model3_required");
    };
    let value = read_json(manifest)?;
    if value.get("Version").and_then(Value::as_u64) != Some(3) {
        return Err("ai_avatar.live2d_version_unsupported");
    }
    let references_value = value
        .get("FileReferences")
        .ok_or("ai_avatar.live2d_file_references_invalid")?;
    let references = references_value
        .as_object()
        .ok_or("ai_avatar.live2d_file_references_invalid")?;
    let moc = references
        .get("Moc")
        .and_then(Value::as_str)
        .ok_or("ai_avatar.live2d_moc_required")?;
    if !moc.to_ascii_lowercase().ends_with(".moc3") {
        return Err("ai_avatar.live2d_moc_invalid");
    }
    let textures = references
        .get("Textures")
        .and_then(Value::as_array)
        .ok_or("ai_avatar.live2d_textures_required")?;
    if textures.is_empty() || textures.len() > MAX_LIVE2D_TEXTURE_COUNT {
        return Err("ai_avatar.live2d_textures_required");
    }
    let mut paths = Vec::new();
    collect_live2d_references(references_value, None, &mut paths)?;
    let base = manifest
        .parent()
        .ok_or("ai_avatar.live2d_manifest_invalid")?;
    for reference in paths {
        let path = resolve_package_reference(&inventory.root, base, reference)?;
        let (_, maximum_bytes) =
            model_resource_content_type(AiAvatarManagedModelMode::Live2d, &path)
                .ok_or("ai_avatar.live2d_resource_format_unsupported")?;
        let length = fs::metadata(path)
            .map_err(|_| "ai_avatar.model_reference_missing")?
            .len();
        if length == 0 || length > maximum_bytes {
            return Err("ai_avatar.live2d_resource_budget_exceeded");
        }
    }
    let mut texture_pixels = 0_u64;
    for texture in textures {
        let reference = texture
            .as_str()
            .ok_or("ai_avatar.live2d_file_references_invalid")?;
        let path = resolve_package_reference(&inventory.root, base, reference)?;
        let (width, height) = read_live2d_png_dimensions(&path)?;
        if width > MAX_LIVE2D_TEXTURE_DIMENSION || height > MAX_LIVE2D_TEXTURE_DIMENSION {
            return Err("ai_avatar.live2d_texture_dimensions_exceeded");
        }
        texture_pixels = texture_pixels
            .checked_add(u64::from(width) * u64::from(height))
            .ok_or("ai_avatar.live2d_texture_budget_exceeded")?;
        if texture_pixels > MAX_LIVE2D_TEXTURE_PIXELS {
            return Err("ai_avatar.live2d_texture_budget_exceeded");
        }
    }
    Ok(AiAvatarManagedModel {
        id: package_name.to_owned(),
        display_name: package_name.to_owned(),
        entry_file: relative_resource_key(&inventory.root, manifest)?,
        format: "live2d-cubism3".to_owned(),
        validation_level: "structural",
        release_gate: Some(AiAvatarModelReleaseGate {
            code: "live2d.expandable_application_publication_license_review_required",
            blocking: true,
        }),
    })
}

fn collect_live2d_references<'a>(
    value: &'a Value,
    key: Option<&str>,
    output: &mut Vec<&'a str>,
) -> Result<(), &'static str> {
    let scalar_reference = matches!(
        key,
        Some("Moc" | "File" | "Sound" | "Physics" | "Pose" | "UserData" | "DisplayInfo")
    );
    if scalar_reference && !value.is_string() {
        return Err("ai_avatar.live2d_file_references_invalid");
    }
    if key == Some("Textures") && !value.is_array() && !value.is_string() {
        return Err("ai_avatar.live2d_file_references_invalid");
    }
    match value {
        Value::Object(object) => {
            for (name, child) in object {
                collect_live2d_references(child, Some(name), output)?;
            }
        }
        Value::Array(array) => {
            for child in array {
                collect_live2d_references(child, key, output)?;
            }
        }
        Value::String(reference)
            if matches!(
                key,
                Some(
                    "Moc"
                        | "File"
                        | "Sound"
                        | "Physics"
                        | "Pose"
                        | "UserData"
                        | "DisplayInfo"
                        | "Textures"
                )
            ) =>
        {
            output.push(reference);
        }
        Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
    Ok(())
}

fn resolve_package_reference(
    package_root: &Path,
    base: &Path,
    reference: &str,
) -> Result<PathBuf, &'static str> {
    validate_relative_reference(reference)?;
    let path = base.join(reference);
    reject_link_or_reparse(&path)?;
    let canonical = fs::canonicalize(&path).map_err(|_| "ai_avatar.model_reference_missing")?;
    if !canonical.starts_with(package_root) {
        return Err("ai_avatar.model_reference_boundary_rejected");
    }
    if !fs::metadata(&canonical)
        .map_err(|_| "ai_avatar.model_reference_missing")?
        .is_file()
    {
        return Err("ai_avatar.model_reference_file_required");
    }
    Ok(canonical)
}

fn read_live2d_png_dimensions(path: &Path) -> Result<(u32, u32), &'static str> {
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("png"))
    {
        return Err("ai_avatar.live2d_texture_format_unsupported");
    }
    let metadata = fs::metadata(path).map_err(|_| "ai_avatar.live2d_texture_invalid")?;
    if metadata.len() < 33 || metadata.len() > MAX_LIVE2D_TEXTURE_BYTES {
        return Err("ai_avatar.live2d_texture_invalid");
    }
    let mut file = File::open(path).map_err(|_| "ai_avatar.live2d_texture_invalid")?;
    let mut header = [0_u8; 24];
    file.read_exact(&mut header)
        .map_err(|_| "ai_avatar.live2d_texture_invalid")?;
    if &header[0..8] != b"\x89PNG\r\n\x1a\n"
        || u32::from_be_bytes(header[8..12].try_into().unwrap_or_default()) != 13
        || &header[12..16] != b"IHDR"
    {
        return Err("ai_avatar.live2d_texture_invalid");
    }
    let width = u32::from_be_bytes(header[16..20].try_into().unwrap_or_default());
    let height = u32::from_be_bytes(header[20..24].try_into().unwrap_or_default());
    if width == 0 || height == 0 {
        return Err("ai_avatar.live2d_texture_invalid");
    }
    Ok((width, height))
}

fn validate_relative_reference(reference: &str) -> Result<(), &'static str> {
    if reference.is_empty()
        || reference.len() > 512
        || reference.contains('\\')
        || reference.contains(':')
        || reference.contains('?')
        || reference.contains('#')
        || reference.contains('\0')
        || reference.starts_with('/')
        || reference.contains("://")
    {
        return Err("ai_avatar.model_reference_invalid");
    }
    let path = Path::new(reference);
    if path.components().any(|component| {
        !matches!(component, Component::Normal(_))
            || component
                .as_os_str()
                .to_string_lossy()
                .ends_with(['.', ' '])
    }) {
        return Err("ai_avatar.model_reference_invalid");
    }
    if path
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .any(is_windows_reserved_name)
    {
        return Err("ai_avatar.model_reference_invalid");
    }
    Ok(())
}

fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem.strip_prefix("COM").is_some_and(|suffix| {
            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
        || stem.strip_prefix("LPT").is_some_and(|suffix| {
            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
}

fn validate_vrm_package(
    inventory: &PackageInventory,
    package_name: &str,
) -> Result<AiAvatarManagedModel, &'static str> {
    let vrm_files = inventory
        .files
        .iter()
        .filter(|path| {
            path.extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("vrm"))
        })
        .collect::<Vec<_>>();
    let [vrm] = vrm_files.as_slice() else {
        return Err("ai_avatar.vrm_single_file_required");
    };
    let gltf = read_glb_json(vrm)?;
    if gltf
        .get("asset")
        .and_then(|asset| asset.get("version"))
        .and_then(Value::as_str)
        != Some("2.0")
    {
        return Err("ai_avatar.vrm_gltf_version_unsupported");
    }
    validate_vrm_embedded_resources(&gltf)?;
    let extensions = gltf
        .get("extensions")
        .and_then(Value::as_object)
        .ok_or("ai_avatar.vrm_metadata_required")?;
    let (format, display_name) = if let Some(vrm1) = extensions.get("VRMC_vrm") {
        let specification = vrm1
            .get("specVersion")
            .and_then(Value::as_str)
            .ok_or("ai_avatar.vrm_metadata_required")?;
        if !specification.starts_with("1.") {
            return Err("ai_avatar.vrm_version_unsupported");
        }
        let meta = vrm1
            .get("meta")
            .and_then(Value::as_object)
            .ok_or("ai_avatar.vrm_metadata_required")?;
        let name = meta
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(package_name);
        validate_vrm1_standard_profile(vrm1)?;
        ("vrm1", validate_display_name(name, package_name))
    } else if let Some(vrm0) = extensions.get("VRM") {
        let meta = vrm0
            .get("meta")
            .and_then(Value::as_object)
            .ok_or("ai_avatar.vrm_metadata_required")?;
        let name = meta
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(package_name);
        validate_vrm0_standard_profile(vrm0)?;
        ("vrm0", validate_display_name(name, package_name))
    } else {
        return Err("ai_avatar.vrm_metadata_required");
    };
    Ok(AiAvatarManagedModel {
        id: package_name.to_owned(),
        display_name,
        entry_file: relative_resource_key(&inventory.root, vrm)?,
        format: format.to_owned(),
        validation_level: "structural",
        release_gate: None,
    })
}

fn validate_vrm_embedded_resources(gltf: &Value) -> Result<(), &'static str> {
    if gltf
        .get("buffers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|buffer| buffer.get("uri").is_some())
    {
        return Err("ai_avatar.vrm_external_buffer_uri_rejected");
    }
    for image in gltf
        .get("images")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if image.get("uri").is_some() {
            return Err("ai_avatar.vrm_external_image_uri_rejected");
        }
        if image.get("bufferView").and_then(Value::as_u64).is_none()
            || !matches!(
                image.get("mimeType").and_then(Value::as_str),
                Some("image/png" | "image/jpeg")
            )
        {
            return Err("ai_avatar.vrm_embedded_image_invalid");
        }
    }
    Ok(())
}

fn validate_vrm1_standard_profile(vrm: &Value) -> Result<(), &'static str> {
    const REQUIRED_BONES: [&str; 11] = [
        "hips",
        "spine",
        "chest",
        "neck",
        "head",
        "leftUpperArm",
        "leftLowerArm",
        "leftHand",
        "rightUpperArm",
        "rightLowerArm",
        "rightHand",
    ];
    let bones = vrm
        .get("humanoid")
        .and_then(|value| value.get("humanBones"))
        .and_then(Value::as_object)
        .ok_or("ai_avatar.vrm_standard_humanoid_required")?;
    if REQUIRED_BONES.iter().any(|bone| {
        bones
            .get(*bone)
            .and_then(|value| value.get("node"))
            .and_then(Value::as_u64)
            .is_none()
    }) {
        return Err("ai_avatar.vrm_standard_humanoid_required");
    }
    let expressions = vrm
        .get("expressions")
        .and_then(Value::as_object)
        .ok_or("ai_avatar.vrm_standard_mouth_expression_required")?;
    let has_mouth = ["preset", "custom"].iter().any(|group| {
        expressions
            .get(*group)
            .and_then(Value::as_object)
            .is_some_and(|entries| {
                ["aa", "a"].iter().any(|name| {
                    entries
                        .get(*name)
                        .and_then(|value| value.get("morphTargetBinds"))
                        .and_then(Value::as_array)
                        .is_some_and(|binds| !binds.is_empty())
                })
            })
    });
    if !has_mouth {
        return Err("ai_avatar.vrm_standard_mouth_expression_required");
    }
    Ok(())
}

fn validate_vrm0_standard_profile(vrm: &Value) -> Result<(), &'static str> {
    const REQUIRED_BONES: [&str; 11] = [
        "hips",
        "spine",
        "chest",
        "neck",
        "head",
        "leftUpperArm",
        "leftLowerArm",
        "leftHand",
        "rightUpperArm",
        "rightLowerArm",
        "rightHand",
    ];
    let bones = vrm
        .get("humanoid")
        .and_then(|value| value.get("humanBones"))
        .and_then(Value::as_array)
        .ok_or("ai_avatar.vrm_standard_humanoid_required")?;
    if REQUIRED_BONES.iter().any(|required| {
        !bones.iter().any(|bone| {
            bone.get("bone").and_then(Value::as_str) == Some(*required)
                && bone.get("node").and_then(Value::as_u64).is_some()
        })
    }) {
        return Err("ai_avatar.vrm_standard_humanoid_required");
    }
    let groups = vrm
        .get("blendShapeMaster")
        .and_then(|value| value.get("blendShapeGroups"))
        .and_then(Value::as_array)
        .ok_or("ai_avatar.vrm_standard_mouth_expression_required")?;
    let has_mouth = groups.iter().any(|group| {
        group
            .get("presetName")
            .and_then(Value::as_str)
            .or_else(|| group.get("name").and_then(Value::as_str))
            .is_some_and(|name| matches!(name.to_ascii_lowercase().as_str(), "aa" | "a"))
            && group
                .get("binds")
                .and_then(Value::as_array)
                .is_some_and(|binds| !binds.is_empty())
    });
    if !has_mouth {
        return Err("ai_avatar.vrm_standard_mouth_expression_required");
    }
    Ok(())
}

fn read_glb_json(path: &Path) -> Result<Value, &'static str> {
    let metadata = fs::metadata(path).map_err(|_| "ai_avatar.vrm_read_failed")?;
    if metadata.len() < 20 || metadata.len() > MAX_VRM_BYTES {
        return Err("ai_avatar.vrm_container_invalid");
    }
    let mut file = File::open(path).map_err(|_| "ai_avatar.vrm_read_failed")?;
    let mut header = [0_u8; 12];
    file.read_exact(&mut header)
        .map_err(|_| "ai_avatar.vrm_container_invalid")?;
    let magic = u32::from_le_bytes(header[0..4].try_into().unwrap_or_default());
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap_or_default());
    let declared_length = u32::from_le_bytes(header[8..12].try_into().unwrap_or_default());
    if magic != GLB_MAGIC || version != 2 || u64::from(declared_length) != metadata.len() {
        return Err("ai_avatar.vrm_container_invalid");
    }
    let mut chunk_header = [0_u8; 8];
    file.read_exact(&mut chunk_header)
        .map_err(|_| "ai_avatar.vrm_container_invalid")?;
    let json_length = u32::from_le_bytes(chunk_header[0..4].try_into().unwrap_or_default()) as u64;
    let chunk_type = u32::from_le_bytes(chunk_header[4..8].try_into().unwrap_or_default());
    if chunk_type != GLB_JSON_CHUNK || json_length == 0 || json_length > MAX_JSON_BYTES {
        return Err("ai_avatar.vrm_container_invalid");
    }
    let mut json = vec![0_u8; usize::try_from(json_length).unwrap_or_default()];
    file.read_exact(&mut json)
        .map_err(|_| "ai_avatar.vrm_container_invalid")?;
    while matches!(json.last(), Some(b' ' | 0)) {
        json.pop();
    }
    serde_json::from_slice(&json).map_err(|_| "ai_avatar.vrm_json_invalid")
}

fn validate_desktop_pet_package(
    inventory: &PackageInventory,
    package_name: &str,
) -> Result<AiAvatarManagedModel, &'static str> {
    validate_codex_v2_runtime_contract()?;
    validate_codex_pet_id(package_name)?;
    if inventory.files.len() != 2 {
        return Err("ai_avatar.desktop_pet_two_file_package_required");
    }
    let manifest = inventory.root.join("pet.json");
    let spritesheet = inventory.root.join("spritesheet.webp");
    if !inventory.files.iter().any(|path| path == &manifest)
        || !inventory.files.iter().any(|path| path == &spritesheet)
    {
        return Err("ai_avatar.desktop_pet_two_file_package_required");
    }
    let value = read_json(&manifest)?;
    if value.get("spriteVersionNumber").and_then(Value::as_u64) != Some(2)
        || value.get("spritesheetPath").and_then(Value::as_str) != Some("spritesheet.webp")
        || value.get("id").and_then(Value::as_str) != Some(package_name)
    {
        return Err("ai_avatar.desktop_pet_manifest_invalid");
    }
    let display_name = value
        .get("displayName")
        .and_then(Value::as_str)
        .ok_or("ai_avatar.desktop_pet_manifest_invalid")?;
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .ok_or("ai_avatar.desktop_pet_manifest_invalid")?;
    if !valid_display_text(display_name, 80) || !valid_display_text(description, 500) {
        return Err("ai_avatar.desktop_pet_manifest_invalid");
    }
    let (width, height) = read_webp_dimensions(&spritesheet)?;
    if (width, height) != (CODEX_V2_WIDTH, CODEX_V2_HEIGHT) {
        return Err("ai_avatar.desktop_pet_atlas_dimensions_invalid");
    }
    Ok(AiAvatarManagedModel {
        id: package_name.to_owned(),
        display_name: validate_display_name(display_name, package_name),
        entry_file: relative_resource_key(&inventory.root, &manifest)?,
        format: "codex-pet-v2".to_owned(),
        validation_level: "structural",
        release_gate: None,
    })
}

fn read_webp_dimensions(path: &Path) -> Result<(u32, u32), &'static str> {
    let metadata = fs::metadata(path).map_err(|_| "ai_avatar.desktop_pet_atlas_invalid")?;
    if metadata.len() < 30 || metadata.len() > MAX_PET_ATLAS_BYTES {
        return Err("ai_avatar.desktop_pet_atlas_invalid");
    }
    let mut file = File::open(path).map_err(|_| "ai_avatar.desktop_pet_atlas_invalid")?;
    let mut header = [0_u8; 30];
    file.read_exact(&mut header)
        .map_err(|_| "ai_avatar.desktop_pet_atlas_invalid")?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return Err("ai_avatar.desktop_pet_atlas_invalid");
    }
    let declared_length =
        u32::from_le_bytes(header[4..8].try_into().unwrap_or_default()) as u64 + 8;
    if declared_length != metadata.len() {
        return Err("ai_avatar.desktop_pet_atlas_invalid");
    }
    match &header[12..16] {
        b"VP8X" => Ok((
            1 + u32::from(header[24])
                + (u32::from(header[25]) << 8)
                + (u32::from(header[26]) << 16),
            1 + u32::from(header[27])
                + (u32::from(header[28]) << 8)
                + (u32::from(header[29]) << 16),
        )),
        b"VP8L" if header[20] == 0x2f => Ok((
            1 + u32::from(header[21]) + ((u32::from(header[22]) & 0x3f) << 8),
            1 + ((u32::from(header[22]) & 0xc0) >> 6)
                + (u32::from(header[23]) << 2)
                + ((u32::from(header[24]) & 0x0f) << 10),
        )),
        b"VP8 " if &header[23..26] == b"\x9d\x01\x2a" => Ok((
            u32::from(u16::from_le_bytes([header[26], header[27]]) & 0x3fff),
            u32::from(u16::from_le_bytes([header[28], header[29]]) & 0x3fff),
        )),
        _ => Err("ai_avatar.desktop_pet_atlas_invalid"),
    }
}

fn validate_codex_pet_id(value: &str) -> Result<(), &'static str> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes.first().is_some_and(u8::is_ascii_lowercase)
            && !bytes.first().is_some_and(u8::is_ascii_digit)
        || !bytes.last().is_some_and(u8::is_ascii_lowercase)
            && !bytes.last().is_some_and(u8::is_ascii_digit)
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err("ai_avatar.desktop_pet_manifest_invalid");
    }
    Ok(())
}

fn valid_display_text(value: &str, maximum_length: usize) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= maximum_length
        && !trimmed.chars().any(|character| {
            character.is_control()
                || matches!(
                    character as u32,
                    0x202a..=0x202e | 0x2066..=0x2069
                )
        })
}

fn validate_codex_v2_runtime_contract() -> Result<(), &'static str> {
    if CODEX_V2_USED_COLUMNS.len() != CODEX_V2_STANDARD_ROWS
        || CODEX_V2_STANDARD_ROW_NAMES.len() != CODEX_V2_STANDARD_ROWS
        || CODEX_V2_FRAME_DURATIONS_MS.len() != CODEX_V2_STANDARD_ROWS
        || CODEX_V2_LOOK_DIRECTION_NAMES.len() != CODEX_V2_LOOK_DIRECTIONS
        || CODEX_V2_USED_COLUMNS
            .iter()
            .zip(CODEX_V2_FRAME_DURATIONS_MS)
            .any(|(columns, durations)| {
                *columns == 0
                    || *columns > 8
                    || durations.len() != *columns
                    || durations
                        .iter()
                        .any(|duration| !(16..=10_000).contains(duration))
            })
    {
        return Err("ai_avatar.desktop_pet_runtime_contract_invalid");
    }
    Ok(())
}

fn read_json(path: &Path) -> Result<Value, &'static str> {
    let metadata = fs::metadata(path).map_err(|_| "ai_avatar.model_manifest_read_failed")?;
    if metadata.len() == 0 || metadata.len() > MAX_JSON_BYTES {
        return Err("ai_avatar.model_manifest_size_invalid");
    }
    let file = File::open(path).map_err(|_| "ai_avatar.model_manifest_read_failed")?;
    serde_json::from_reader(file.take(MAX_JSON_BYTES + 1))
        .map_err(|_| "ai_avatar.model_manifest_invalid")
}

fn validate_display_name(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 || trimmed.chars().any(char::is_control) {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn relative_resource_key(root: &Path, entry: &Path) -> Result<String, &'static str> {
    let relative = entry
        .strip_prefix(root)
        .map_err(|_| "ai_avatar.model_package_boundary_rejected")?;
    let parts = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    if parts.is_empty() {
        return Err("ai_avatar.model_entry_invalid");
    }
    Ok(parts.join("/"))
}

fn open_directory(directory: &Path) -> Result<(), &'static str> {
    #[cfg(target_os = "windows")]
    {
        // Canonical Windows paths use the verbatim prefix, which Explorer does
        // not accept as a normal shell location. Keep native validation intact.
        yichen_platform_windows::WindowsResourceLocationOpener::new()
            .open_directory(directory)
            .map_err(|_| "ai_avatar.model_directory_open_failed")
    }
    #[cfg(not(target_os = "windows"))]
    {
        #[cfg(target_os = "macos")]
        let mut command = Command::new("open");
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut command = Command::new("xdg-open");
        command
            .arg(directory)
            .spawn()
            .map(|_| ())
            .map_err(|_| "ai_avatar.model_directory_open_failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "yichen-ai-avatar-models-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir_all(&root).expect("root");
            ensure_managed_directories(&root).expect("managed directories");
            Self { root }
        }

        fn package(&self, mode: AiAvatarManagedModelMode, name: &str) -> PathBuf {
            let package = self.root.join(mode.directory_name()).join(name);
            fs::create_dir_all(&package).expect("package");
            package
        }
    }

    #[test]
    fn add_model_directory_targets_preserve_each_managed_mode_and_data_boundary() {
        let fixture = Fixture::new();
        let anchor = fs::canonicalize(&fixture.root).unwrap();
        for mode in AiAvatarManagedModelMode::ALL {
            let directory = managed_model_directory_target(&fixture.root, mode).unwrap();
            assert_eq!(directory, anchor.join(mode.directory_name()));
            assert!(directory.is_dir());
            assert_eq!(directory.parent(), Some(anchor.as_path()));
            assert_eq!(scan_managed_model_library(&fixture.root, mode).unwrap().models.len(), 0);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write_glb(path: &Path, json: &Value) {
        let mut json = serde_json::to_vec(json).expect("json");
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let declared = 12 + 8 + json.len();
        let mut bytes = Vec::with_capacity(declared);
        bytes.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        bytes.extend_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(&u32::try_from(declared).expect("length").to_le_bytes());
        bytes.extend_from_slice(
            &u32::try_from(json.len())
                .expect("json length")
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&GLB_JSON_CHUNK.to_le_bytes());
        bytes.extend_from_slice(&json);
        fs::write(path, bytes).expect("glb");
    }

    fn write_lossless_webp_header(path: &Path, width: u32, height: u32) {
        let width_minus_one = width - 1;
        let height_minus_one = height - 1;
        let packed = width_minus_one | (height_minus_one << 14);
        let mut bytes = vec![0_u8; 30];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[4..8].copy_from_slice(&22_u32.to_le_bytes());
        bytes[8..12].copy_from_slice(b"WEBP");
        bytes[12..16].copy_from_slice(b"VP8L");
        bytes[16..20].copy_from_slice(&10_u32.to_le_bytes());
        bytes[20] = 0x2f;
        bytes[21..25].copy_from_slice(&packed.to_le_bytes());
        fs::write(path, bytes).expect("webp");
    }

    fn write_png_header(path: &Path, width: u32, height: u32) {
        let mut bytes = vec![0_u8; 33];
        bytes[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes[8..12].copy_from_slice(&13_u32.to_be_bytes());
        bytes[12..16].copy_from_slice(b"IHDR");
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        fs::write(path, bytes).expect("png");
    }

    #[test]
    fn scans_valid_live2d_model3_and_records_release_gate() {
        let fixture = Fixture::new();
        let package = fixture.package(AiAvatarManagedModelMode::Live2d, "custom-hiyori");
        fs::create_dir_all(package.join("textures")).expect("textures");
        fs::write(package.join("model.moc3"), b"moc").expect("moc");
        write_png_header(&package.join("textures/main.png"), 2_048, 2_048);
        fs::write(
            package.join("model.model3.json"),
            br#"{
              "Version": 3,
              "FileReferences": {
                "Moc": "model.moc3",
                "Textures": ["textures/main.png"]
              }
            }"#,
        )
        .expect("manifest");

        let result = scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Live2d)
            .expect("scan");
        assert_eq!(result.rejected, Vec::new());
        assert_eq!(result.models.len(), 1);
        assert_eq!(result.models[0].entry_file, "model.model3.json");
        assert_eq!(
            result.models[0].release_gate,
            Some(AiAvatarModelReleaseGate {
                code: "live2d.expandable_application_publication_license_review_required",
                blocking: true,
            })
        );
    }

    #[test]
    fn rejects_live2d_traversal_url_and_scripts() {
        for (name, reference, script) in [
            ("traversal", "../outside.moc3", false),
            ("url", "https://example.com/model.moc3", false),
            ("script", "model.moc3", true),
        ] {
            let fixture = Fixture::new();
            let package = fixture.package(AiAvatarManagedModelMode::Live2d, name);
            fs::write(package.join("model.moc3"), b"moc").expect("moc");
            write_png_header(&package.join("texture.png"), 2_048, 2_048);
            if script {
                fs::write(package.join("install.ps1"), b"Write-Host unsafe").expect("script");
            }
            fs::write(
                package.join("model.model3.json"),
                format!(
                    r#"{{"Version":3,"FileReferences":{{"Moc":"{reference}","Textures":["texture.png"]}}}}"#
                ),
            )
            .expect("manifest");
            let result =
                scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Live2d)
                    .expect("scan");
            assert!(result.models.is_empty());
            assert_eq!(result.rejected.len(), 1);
        }
    }

    #[test]
    fn rejects_live2d_texture_dimension_and_decoded_pixel_budget_overruns() {
        let oversized_fixture = Fixture::new();
        let oversized =
            oversized_fixture.package(AiAvatarManagedModelMode::Live2d, "oversized-texture");
        fs::write(oversized.join("model.moc3"), b"moc").expect("moc");
        write_png_header(
            &oversized.join("texture.png"),
            MAX_LIVE2D_TEXTURE_DIMENSION + 1,
            1,
        );
        fs::write(
            oversized.join("model.model3.json"),
            br#"{"Version":3,"FileReferences":{"Moc":"model.moc3","Textures":["texture.png"]}}"#,
        )
        .expect("manifest");
        let oversized_result =
            scan_managed_model_library(&oversized_fixture.root, AiAvatarManagedModelMode::Live2d)
                .expect("scan");
        assert_eq!(
            oversized_result.rejected[0].code,
            "ai_avatar.live2d_texture_dimensions_exceeded"
        );

        let budget_fixture = Fixture::new();
        let budget =
            budget_fixture.package(AiAvatarManagedModelMode::Live2d, "texture-pixel-budget");
        fs::write(budget.join("model.moc3"), b"moc").expect("moc");
        let texture_names = (0..5)
            .map(|index| {
                let name = format!("texture-{index}.png");
                write_png_header(
                    &budget.join(&name),
                    MAX_LIVE2D_TEXTURE_DIMENSION,
                    MAX_LIVE2D_TEXTURE_DIMENSION,
                );
                name
            })
            .collect::<Vec<_>>();
        fs::write(
            budget.join("model.model3.json"),
            serde_json::to_vec(&serde_json::json!({
                "Version": 3,
                "FileReferences": {
                    "Moc": "model.moc3",
                    "Textures": texture_names,
                }
            }))
            .expect("json"),
        )
        .expect("manifest");
        let budget_result =
            scan_managed_model_library(&budget_fixture.root, AiAvatarManagedModelMode::Live2d)
                .expect("scan");
        assert_eq!(
            budget_result.rejected[0].code,
            "ai_avatar.live2d_texture_budget_exceeded"
        );
    }

    #[test]
    fn rejects_live2d_compressed_package_budget_overrun() {
        let fixture = Fixture::new();
        let package = fixture.package(AiAvatarManagedModelMode::Live2d, "oversized-package");
        fs::write(package.join("model.moc3"), b"moc").expect("moc");
        write_png_header(&package.join("texture.png"), 2_048, 2_048);
        File::create(package.join("unused.bin"))
            .expect("sparse file")
            .set_len(MAX_LIVE2D_PACKAGE_BYTES + 1)
            .expect("sparse length");
        fs::write(
            package.join("model.model3.json"),
            br#"{"Version":3,"FileReferences":{"Moc":"model.moc3","Textures":["texture.png"]}}"#,
        )
        .expect("manifest");
        let result = scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Live2d)
            .expect("scan");
        assert_eq!(
            result.rejected[0].code,
            "ai_avatar.live2d_package_budget_exceeded"
        );
    }

    #[test]
    fn protocol_resource_limits_are_type_specific() {
        assert_eq!(
            model_resource_content_type(AiAvatarManagedModelMode::Live2d, Path::new("model.moc3")),
            Some(("application/octet-stream", MAX_LIVE2D_MOC_BYTES))
        );
        assert_eq!(
            model_resource_content_type(AiAvatarManagedModelMode::Live2d, Path::new("texture.png")),
            Some(("image/png", MAX_LIVE2D_TEXTURE_BYTES))
        );
        assert_eq!(
            model_resource_content_type(
                AiAvatarManagedModelMode::DesktopPet,
                Path::new("spritesheet.webp")
            ),
            Some(("image/webp", MAX_PET_ATLAS_BYTES))
        );
        assert_eq!(
            model_resource_content_type(
                AiAvatarManagedModelMode::DesktopPet,
                Path::new("unexpected.png")
            ),
            None
        );
    }

    #[test]
    fn protocol_permits_and_pending_guards_release_capacity() {
        let limiter = protocol_concurrency().clone();
        let first = limiter.clone().try_acquire_owned().expect("first permit");
        let second = limiter.clone().try_acquire_owned().expect("second permit");
        assert!(
            limiter.clone().try_acquire_owned().is_err(),
            "the protocol must not exceed its blocking read concurrency"
        );
        drop(first);
        let replacement = limiter
            .clone()
            .try_acquire_owned()
            .expect("released permit");
        drop(replacement);
        drop(second);

        let before = PROTOCOL_PENDING_REQUESTS.fetch_add(1, Ordering::SeqCst);
        {
            let _pending = PendingProtocolRequest;
        }
        assert_eq!(
            PROTOCOL_PENDING_REQUESTS.load(Ordering::SeqCst),
            before,
            "dropping a queued request must release its pending capacity"
        );
    }

    #[test]
    fn model_scans_are_serial_and_pending_guards_release_capacity() {
        let limiter = model_scan_concurrency().clone();
        let first = limiter.clone().try_acquire_owned().expect("scan permit");
        assert!(
            limiter.clone().try_acquire_owned().is_err(),
            "model-library scans must remain serial"
        );
        drop(first);
        let replacement = limiter
            .clone()
            .try_acquire_owned()
            .expect("released scan permit");
        drop(replacement);

        let before = MODEL_SCAN_PENDING_REQUESTS.fetch_add(1, Ordering::SeqCst);
        {
            let _pending = PendingModelScan;
        }
        assert_eq!(
            MODEL_SCAN_PENDING_REQUESTS.load(Ordering::SeqCst),
            before,
            "dropping a queued scan must release its pending capacity"
        );
    }

    #[test]
    fn model_library_commands_are_owned_by_the_main_renderer() {
        let app = tauri::test::mock_app();
        let (main, child) = crate::ipc_caller::mock_main_with_child(&app);
        assert_eq!(require_model_library_owner_window(main.as_ref()), Ok(()));
        assert_eq!(
            require_model_library_owner_window(&child),
            Err("ai_avatar.model_library_owner_window_required")
        );
    }

    #[test]
    fn validates_vrm_glb_and_vrm_metadata_without_loading_binary_payload() {
        let fixture = Fixture::new();
        let package = fixture.package(AiAvatarManagedModelMode::Vrm3d, "sample-vrm");
        write_glb(
            &package.join("sample.vrm"),
            &serde_json::json!({
                "asset": {"version": "2.0"},
                "extensions": {
                    "VRMC_vrm": {
                        "specVersion": "1.0",
                        "meta": {"name": "Sample VRM"},
                        "humanoid": {
                            "humanBones": {
                                "hips": {"node": 0},
                                "spine": {"node": 1},
                                "chest": {"node": 2},
                                "neck": {"node": 3},
                                "head": {"node": 4},
                                "leftUpperArm": {"node": 5},
                                "leftLowerArm": {"node": 6},
                                "leftHand": {"node": 7},
                                "rightUpperArm": {"node": 8},
                                "rightLowerArm": {"node": 9},
                                "rightHand": {"node": 10}
                            }
                        },
                        "expressions": {
                            "preset": {
                                "aa": {
                                    "morphTargetBinds": [
                                        {"node": 4, "index": 0, "weight": 1.0}
                                    ]
                                }
                            }
                        }
                    }
                }
            }),
        );
        let result = scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Vrm3d)
            .expect("scan");
        assert_eq!(result.rejected, Vec::new());
        assert_eq!(result.models[0].format, "vrm1");
        assert_eq!(result.models[0].display_name, "Sample VRM");
    }

    #[test]
    fn vrm_standard_profile_requires_bilateral_arm_chains() {
        let mut vrm = serde_json::json!({
            "humanoid": {
                "humanBones": {
                    "hips": {"node": 0},
                    "spine": {"node": 1},
                    "chest": {"node": 2},
                    "neck": {"node": 3},
                    "head": {"node": 4},
                    "leftUpperArm": {"node": 5},
                    "leftLowerArm": {"node": 6},
                    "leftHand": {"node": 7},
                    "rightUpperArm": {"node": 8},
                    "rightLowerArm": {"node": 9},
                    "rightHand": {"node": 10}
                }
            },
            "expressions": {
                "preset": {
                    "aa": {
                        "morphTargetBinds": [
                            {"node": 4, "index": 0, "weight": 1.0}
                        ]
                    }
                }
            }
        });
        validate_vrm1_standard_profile(&vrm).expect("bilateral VRM1 profile");
        vrm["humanoid"]["humanBones"]
            .as_object_mut()
            .expect("human bones")
            .remove("rightLowerArm");
        assert_eq!(
            validate_vrm1_standard_profile(&vrm),
            Err("ai_avatar.vrm_standard_humanoid_required")
        );

        let mut vrm0 = serde_json::json!({
            "humanoid": {
                "humanBones": [
                    {"bone": "hips", "node": 0},
                    {"bone": "spine", "node": 1},
                    {"bone": "chest", "node": 2},
                    {"bone": "neck", "node": 3},
                    {"bone": "head", "node": 4},
                    {"bone": "leftUpperArm", "node": 5},
                    {"bone": "leftLowerArm", "node": 6},
                    {"bone": "leftHand", "node": 7},
                    {"bone": "rightUpperArm", "node": 8},
                    {"bone": "rightLowerArm", "node": 9},
                    {"bone": "rightHand", "node": 10}
                ]
            },
            "blendShapeMaster": {
                "blendShapeGroups": [
                    {"presetName": "a", "binds": [{"mesh": 0, "index": 0}]}
                ]
            }
        });
        validate_vrm0_standard_profile(&vrm0).expect("bilateral VRM0 profile");
        vrm0["humanoid"]["humanBones"]
            .as_array_mut()
            .expect("VRM0 human bones")
            .retain(|bone| bone["bone"] != "rightUpperArm");
        assert_eq!(
            validate_vrm0_standard_profile(&vrm0),
            Err("ai_avatar.vrm_standard_humanoid_required")
        );
    }

    #[test]
    fn rejects_plain_glb_without_vrm_metadata() {
        let fixture = Fixture::new();
        let package = fixture.package(AiAvatarManagedModelMode::Vrm3d, "plain-gltf");
        write_glb(
            &package.join("plain.vrm"),
            &serde_json::json!({"asset": {"version": "2.0"}}),
        );
        let result = scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Vrm3d)
            .expect("scan");
        assert!(result.models.is_empty());
        assert_eq!(result.rejected[0].code, "ai_avatar.vrm_metadata_required");
    }

    #[test]
    fn rejects_every_external_or_data_uri_before_runtime_import() {
        for uri in [
            "../../outside.bin",
            "C:/outside.bin",
            "file:///C:/outside.bin",
            "data:application/octet-stream;base64,AAAA",
        ] {
            let value = serde_json::json!({"buffers": [{"uri": uri}]});
            assert_eq!(
                validate_vrm_embedded_resources(&value),
                Err("ai_avatar.vrm_external_buffer_uri_rejected")
            );
            let value = serde_json::json!({"images": [{"uri": uri}]});
            assert_eq!(
                validate_vrm_embedded_resources(&value),
                Err("ai_avatar.vrm_external_image_uri_rejected")
            );
        }
    }

    #[test]
    fn accepts_only_exact_codex_v2_two_file_package() {
        let fixture = Fixture::new();
        let package = fixture.package(AiAvatarManagedModelMode::DesktopPet, "custom-pet");
        fs::write(
            package.join("pet.json"),
            br#"{
              "id": "custom-pet",
              "displayName": "Custom Pet",
              "description": "Custom Pet",
              "spriteVersionNumber": 2,
              "spritesheetPath": "spritesheet.webp"
            }"#,
        )
        .expect("manifest");
        write_lossless_webp_header(
            &package.join("spritesheet.webp"),
            CODEX_V2_WIDTH,
            CODEX_V2_HEIGHT,
        );
        let result =
            scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::DesktopPet)
                .expect("scan");
        assert_eq!(result.rejected, Vec::new());
        assert_eq!(result.models[0].format, "codex-pet-v2");

        fs::write(package.join("README.txt"), b"extra").expect("extra");
        let rejected =
            scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::DesktopPet)
                .expect("scan");
        assert!(rejected.models.is_empty());
        assert_eq!(
            rejected.rejected[0].code,
            "ai_avatar.desktop_pet_two_file_package_required"
        );
    }

    #[test]
    fn rejects_invalid_reference_forms_and_reserved_names() {
        for value in [
            "../model.moc3",
            "/model.moc3",
            r"folder\model.moc3",
            "https://example.com/model.moc3",
            "model.moc3?download=1",
            "NUL.png",
            "folder/COM1.png",
            "folder/texture.png.",
        ] {
            assert_eq!(
                validate_relative_reference(value),
                Err("ai_avatar.model_reference_invalid")
            );
        }
        assert_eq!(validate_relative_reference("folder/texture.png"), Ok(()));
    }

    #[test]
    fn stops_top_level_scan_at_the_package_capacity() {
        let fixture = Fixture::new();
        let directory = fixture
            .root
            .join(AiAvatarManagedModelMode::DesktopPet.directory_name());
        for index in 0..=MAX_PACKAGES {
            fs::create_dir(directory.join(format!("pet-{index:03}"))).expect("package");
        }
        assert_eq!(
            scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::DesktopPet),
            Err("ai_avatar.model_library_capacity_reached")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symbolic_links() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new();
        let package = fixture.package(AiAvatarManagedModelMode::Live2d, "linked");
        let outside = fixture.root.join("outside.moc3");
        fs::write(&outside, b"outside").expect("outside");
        symlink(outside, package.join("model.moc3")).expect("symlink");
        fs::write(package.join("texture.png"), b"png").expect("texture");
        fs::write(
            package.join("model.model3.json"),
            br#"{"Version":3,"FileReferences":{"Moc":"model.moc3","Textures":["texture.png"]}}"#,
        )
        .expect("manifest");
        let result = scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Live2d)
            .expect("scan");
        assert_eq!(
            result.rejected[0].code,
            "ai_avatar.model_package_link_rejected"
        );
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_junction_packages() {
        let fixture = Fixture::new();
        let target = fixture.root.join("junction-target");
        fs::create_dir_all(&target).expect("target");
        fs::write(target.join("model.moc3"), b"moc").expect("moc");
        fs::write(target.join("texture.png"), b"png").expect("texture");
        fs::write(
            target.join("model.model3.json"),
            br#"{"Version":3,"FileReferences":{"Moc":"model.moc3","Textures":["texture.png"]}}"#,
        )
        .expect("manifest");
        let junction = fixture
            .root
            .join(AiAvatarManagedModelMode::Live2d.directory_name())
            .join("junction");
        let status = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .status()
            .expect("mklink");
        assert!(status.success());

        let result = scan_managed_model_library(&fixture.root, AiAvatarManagedModelMode::Live2d)
            .expect("scan");
        assert_eq!(
            result.rejected[0].code,
            "ai_avatar.model_package_link_rejected"
        );
        fs::remove_dir(&junction).expect("junction cleanup");
    }

    #[cfg(windows)]
    #[test]
    fn rejects_a_reparse_point_above_the_models_root() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "yichen-ai-avatar-parent-link-{}-{nonce}",
            std::process::id()
        ));
        let app_local_data = base.join("app-data");
        let outside = base.join("outside");
        fs::create_dir_all(&app_local_data).expect("app local data");
        fs::create_dir_all(&outside).expect("outside");
        let avatar_root = app_local_data.join("ai-avatar");
        let status = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&avatar_root)
            .arg(&outside)
            .status()
            .expect("mklink");
        assert!(status.success());

        assert_eq!(
            ensure_managed_root(&app_local_data, &avatar_root.join("models")),
            Err("ai_avatar.model_package_link_rejected")
        );
        fs::remove_dir(&avatar_root).expect("junction cleanup");
        fs::remove_dir_all(&base).expect("fixture cleanup");
    }

    #[test]
    fn validates_checked_in_xiaochen_package() {
        let package = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join("assets/ai-avatar/desktop-pet/xiaochen/default");
        let inventory = inventory_package(&package).expect("inventory");
        let model = validate_desktop_pet_package(&inventory, "xiaochen").expect("valid package");
        assert_eq!(model.display_name, "小辰");
    }

    #[test]
    fn validates_checked_in_default_vrm_metadata() {
        let package = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join("assets/ai-avatar/vrm/default");
        let inventory = inventory_package(&package).expect("inventory");
        let model = validate_vrm_package(&inventory, "default-vrm").expect("valid package");
        assert!(matches!(model.format.as_str(), "vrm0" | "vrm1"));
    }

    #[test]
    fn recognizes_optional_sample_only_as_a_local_managed_package() {
        let fixture = Fixture::new();
        let mode = AiAvatarManagedModelMode::Live2d;
        assert!(scan_managed_model_library(&fixture.root, mode)
            .expect("empty library")
            .models
            .is_empty());

        let package = fixture.package(mode, "hiyori");
        let entry_file = "hiyori_pro_t11.model3.json";
        fs::write(package.join("model.moc3"), b"fixture").expect("moc fixture");
        write_png_header(&package.join("texture.png"), 16, 16);
        fs::write(
            package.join(entry_file),
            br#"{"Version":3,"FileReferences":{"Moc":"model.moc3","Textures":["texture.png"]}}"#,
        )
        .expect("manifest fixture");

        let result = scan_managed_model_library(&fixture.root, mode).expect("managed library");
        assert!(result.rejected.is_empty());
        assert_eq!(result.models.len(), 1);
        let model = &result.models[0];
        assert_eq!(model.id, "hiyori");
        assert_eq!(model.entry_file, entry_file);
        assert_eq!(model.format, "live2d-cubism3");
    }

    #[test]
    fn managed_runtime_url_is_scoped_and_percent_encoded() {
        let url = managed_model_entry_url(
            AiAvatarManagedModelMode::Live2d,
            "custom-hiyori",
            "nested/model file.model3.json",
        )
        .expect("runtime url");
        assert!(url.contains("/live2d/custom%2Dhiyori/nested/model%20file%2Emodel3%2Ejson"));
        assert_eq!(
            decode_protocol_segments("/live2d/custom%2Dhiyori/nested/model%20file%2Emodel3%2Ejson"),
            Ok(vec![
                "live2d".to_owned(),
                "custom-hiyori".to_owned(),
                "nested".to_owned(),
                "model file.model3.json".to_owned(),
            ])
        );
        assert_eq!(
            decode_protocol_segments("/live2d/custom/%2E%2E/model.moc3"),
            Err("ai_avatar.model_resource_key_invalid")
        );
        assert_eq!(
            decode_protocol_segments("/live2d/custom/nested%2Fescape.moc3"),
            Err("ai_avatar.model_resource_key_invalid")
        );
    }

    #[test]
    fn codex_v2_layout_contract_matches_nine_rows_and_sixteen_looks() {
        assert_eq!(validate_codex_v2_runtime_contract(), Ok(()));
        assert_eq!(CODEX_V2_USED_COLUMNS.len(), 9);
        assert_eq!(
            CODEX_V2_STANDARD_ROW_NAMES,
            [
                "idle",
                "running-right",
                "running-left",
                "waving",
                "jumping",
                "failed",
                "waiting",
                "running",
                "review",
            ]
        );
        assert_eq!(CODEX_V2_FRAME_DURATIONS_MS.len(), 9);
        assert_eq!(
            CODEX_V2_LOOK_DIRECTION_NAMES,
            [
                "000", "022.5", "045", "067.5", "090", "112.5", "135", "157.5", "180", "202.5",
                "225", "247.5", "270", "292.5", "315", "337.5",
            ]
        );
        for (columns, durations) in CODEX_V2_USED_COLUMNS
            .iter()
            .zip(CODEX_V2_FRAME_DURATIONS_MS)
        {
            assert_eq!(*columns, durations.len());
        }
    }

    #[test]
    fn webp_reader_accepts_exact_codex_v2_container_dimensions() {
        let fixture = Fixture::new();
        let path = fixture.root.join("atlas.webp");
        write_lossless_webp_header(&path, CODEX_V2_WIDTH, CODEX_V2_HEIGHT);
        assert_eq!(
            read_webp_dimensions(&path),
            Ok((CODEX_V2_WIDTH, CODEX_V2_HEIGHT))
        );
    }

    #[test]
    fn rejects_vrm_above_managed_size_limit_before_reading_payload() {
        let fixture = Fixture::new();
        let path = fixture.root.join("oversize.vrm");
        let file = File::create(&path).expect("file");
        file.set_len(MAX_VRM_BYTES + 1).expect("sparse length");
        assert_eq!(read_glb_json(&path), Err("ai_avatar.vrm_container_invalid"));
    }
}
