use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};
use yichen_file_native::{
    NativeDirectory, NativeError, NativeFile, ObjectSnapshot, validate_new_name,
};

pub(super) const CHUNK: u64 = 1024 * 1024;
const COPY_FAILED: &str = "resource_manager.database_source_copy_failed";
const CANCELLED: &str = "resource_manager.database_source_copy_cancelled";

pub(super) fn child(parent: &NativeDirectory, name: &str, create: bool) -> Result<NativeDirectory> {
    validate_new_name(name).map_err(|_| INVALID)?;
    match parent.open_directory(OsStr::new(name)) {
        Ok(dir) => Ok(dir),
        Err(NativeError::NotFound) if create => match parent.create_directory(name) {
            Ok(dir) => Ok(dir),
            Err(NativeError::Conflict) => parent
                .open_directory(OsStr::new(name))
                .map_err(|_| UNAVAILABLE),
            Err(_) => Err(UNAVAILABLE),
        },
        Err(_) => Err(UNAVAILABLE),
    }
}

pub(super) fn root_dir(root: &Path) -> Result<NativeDirectory> {
    NativeDirectory::open_trusted(root).map_err(|_| UNAVAILABLE)
}

pub(super) fn read_bytes(dir: &NativeDirectory, name: &str, limit: u64) -> Result<Vec<u8>> {
    validate_new_name(name).map_err(|_| INVALID)?;
    let mut file = dir
        .open_file(OsStr::new(name), false)
        .map_err(|_| UNAVAILABLE)?;
    let snapshot = file.snapshot().map_err(|_| UNAVAILABLE)?;
    read_open(&mut file, snapshot, limit)
}

pub(super) fn read_open(
    file: &mut NativeFile,
    snapshot: ObjectSnapshot,
    limit: u64,
) -> Result<Vec<u8>> {
    if snapshot.length > limit {
        return Err("resource_manager.database_artifact_too_large");
    }
    let mut bytes = Vec::with_capacity(snapshot.length as usize);
    while (bytes.len() as u64) < snapshot.length {
        let offset = bytes.len() as u64;
        let len = (snapshot.length - offset).min(CHUNK) as u32;
        let part = file
            .read_range(snapshot, offset, len)
            .map_err(|_| CHANGED)?;
        if part.len() != len as usize {
            return Err(CHANGED);
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

fn is_source_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    validate_new_name(name).is_ok()
        && name != yichen_resource::RESOURCE_DATABASE_MANAGED_ROOT
        && !lower.ends_with(".ycr")
        && !lower.ends_with(".ycr.bak")
        && !lower.ends_with(".yichen-backup")
        && !(lower.starts_with(".yb-") && lower.ends_with(".bak"))
}

pub(super) struct Source {
    pub(super) file: NativeFile,
    pub(super) snapshot: ObjectSnapshot,
    pub(super) extension: String,
    pub(super) projection: String,
    pub(super) credential: PathBuf,
}

pub(super) fn resolve(catalog: &Catalog<'_>, request: &SourceRequest) -> Result<Source> {
    let (credential, row) = catalog.current(&request.target)?;
    if row.credential_revision != request.credential_revision {
        return Err(CHANGED);
    }
    let item = row
        .items
        .iter()
        .find(|i| i.item_id == request.target.item_id)
        .ok_or(CHANGED)?;
    if resource_database_single_file_ref(row.resource_id, item).as_deref()
        != Some(&request.relative_ref)
    {
        return Err(CHANGED);
    }
    let mut parts = request.relative_ref.split('/').peekable();
    let mut parent = root_dir(credential.parent().ok_or(UNAVAILABLE)?)?;
    let name = loop {
        let part = parts
            .next()
            .filter(|part| is_source_name(part))
            .ok_or(UNAVAILABLE)?;
        if parts.peek().is_none() {
            break part;
        }
        parent = child(&parent, part, false)?;
    };
    let extension = Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .ok_or(UNAVAILABLE)?
        .to_ascii_lowercase();
    let file = parent
        .open_file(OsStr::new(name), false)
        .map_err(|_| UNAVAILABLE)?;
    let snapshot = file.snapshot().map_err(|_| UNAVAILABLE)?;
    let projection = resource_database_item_projection_sha256(item).map_err(|e| e.code())?;
    Ok(Source {
        file,
        snapshot,
        extension,
        projection,
        credential,
    })
}

pub(super) fn stamp(s: ObjectSnapshot) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!(
            "{:?}:{}:{}:{}:{}",
            s.identity, s.length, s.creation_time, s.last_write_time, s.change_time
        ))
    )
}

pub(super) fn inspect(catalog: &Catalog<'_>, request: SourceRequest) -> Result<Value> {
    let source = resolve(catalog, &request)?;
    Ok(json!({"stamp":stamp(source.snapshot),"item_projection_sha256":source.projection}))
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Purpose {
    Database,
    Knowledge,
}

#[derive(Deserialize)]
pub(super) struct Begin {
    purpose: Purpose,
    stage_id: String,
    source: SourceRequest,
}
#[derive(Deserialize)]
pub(super) struct Poll {
    purpose: Purpose,
    stage_id: String,
    #[serde(default)]
    cancel: bool,
}
struct CopyJob {
    result: Receiver<Result<Value>>,
    stop: Arc<AtomicBool>,
}
impl Drop for CopyJob {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(super) struct Copies(Mutex<BTreeMap<(Purpose, String), CopyJob>>);
impl Copies {
    pub(super) fn begin(&self, catalog: &Catalog<'_>, root: &Path, req: Begin) -> Result<Value> {
        if !lower_hex(&req.stage_id, 32) {
            return Err(INVALID);
        }
        let source = resolve(catalog, &req.source)?;
        if !matches!(
            source.extension.as_str(),
            "docx" | "pdf" | "txt" | "mobi" | "epub" | "azw3" | "wps" | "doc"
        ) && !(req.purpose == Purpose::Knowledge
            && matches!(
                source.extension.as_str(),
                "odt" | "rtf" | "md" | "csv" | "html" | "htm" | "tex"
            ))
        {
            return Err(UNAVAILABLE);
        }
        let mut jobs = self.0.lock().map_err(|_| COPY_FAILED)?;
        let key = (req.purpose, req.stage_id);
        if jobs.contains_key(&key) {
            return Err(CHANGED);
        }
        let parent = child(&root_dir(root)?, "incoming", true)?;
        let destination = parent.create_directory(&key.1).map_err(|_| COPY_FAILED)?;
        let (send, result) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        thread::Builder::new()
            .name("resource-source-copy".into())
            .spawn(move || {
                let _ = send.send(copy(source, destination, &flag));
            })
            .map_err(|_| COPY_FAILED)?;
        jobs.insert(key, CopyJob { result, stop });
        Ok(json!({"status":"copying"}))
    }

    pub(super) fn poll(&self, req: Poll) -> Result<Value> {
        let mut jobs = self.0.lock().map_err(|_| COPY_FAILED)?;
        let key = (req.purpose, req.stage_id);
        let job = jobs.get(&key).ok_or(UNAVAILABLE)?;
        if req.cancel {
            job.stop.store(true, Ordering::Release);
        }
        let result = match job.result.try_recv() {
            Ok(Ok(value)) => value,
            Ok(Err(CANCELLED)) => json!({"status":"cancelled","error":CANCELLED}),
            Ok(Err(error)) => json!({"status":"failed","error":error}),
            Err(TryRecvError::Disconnected) => json!({"status":"failed","error":COPY_FAILED}),
            Err(TryRecvError::Empty) => return Ok(json!({"status":"copying"})),
        };
        jobs.remove(&key);
        Ok(result)
    }
}

fn copy(mut source: Source, destination: NativeDirectory, stop: &AtomicBool) -> Result<Value> {
    let mut output = destination
        .create_staged_file_writer(
            &format!("source.{}", source.extension),
            source.snapshot.length,
        )
        .map_err(|_| COPY_FAILED)?;
    let mut digest = Sha256::new();
    let mut offset = 0;
    while offset < source.snapshot.length {
        if stop.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        let len = (source.snapshot.length - offset).min(CHUNK) as u32;
        let part = source
            .file
            .read_range(source.snapshot, offset, len)
            .map_err(|_| CHANGED)?;
        if part.len() != len as usize {
            return Err(CHANGED);
        }
        output.write_chunk(&part).map_err(|_| COPY_FAILED)?;
        digest.update(&part);
        offset += u64::from(len);
    }
    if stop.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    if source.file.snapshot().map_err(|_| COPY_FAILED)? != source.snapshot {
        return Err(CHANGED);
    }
    output.finish_buffered().map_err(|_| COPY_FAILED)?;
    Ok(
        json!({"status":"completed","stamp":stamp(source.snapshot),"item_projection_sha256":source.projection,
        "source_sha256":format!("{:x}",digest.finalize())}),
    )
}
