use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::Path;

use reqwest::{StatusCode, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use crate::{MaintenanceResult, manifest::PortableRelease, managed::download::{client, https_url}, tree};

const SOURCES: &str = "runtime/maintenance/builtin-model-sources.json";
const INVALID: &str = "maintenance.models.source_catalog_invalid";
const SOURCE_LOCK: &[u8] = include_bytes!("../../../architecture/windows_builtin_model_assets.json");

#[derive(Deserialize)]
struct Lock {
    sources: BTreeMap<String, Origin>,
    files: Vec<Leaf>,
}
#[derive(Deserialize)]
struct Leaf {
    path: String, size_bytes: u64, sha256: String, source_id: String, source_member: Option<String>,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Origin {
    Direct { url: String },
    FileRepo { base_url: String },
    Zip { url: String, size_bytes: u64, sha256: String },
}
pub(crate) struct ModelSource {
    url: Url, size: u64, hash: String, archive: Option<(u64, String, String)>,
}

pub(crate) fn source_for(program: &Path, release: &PortableRelease, leaf: &str)
    -> MaintenanceResult<Option<ModelSource>> {
    let Some(seal) = release.program_files.iter().find(|item| item.path == SOURCES) else { return Ok(None); };
    let file = program.join(SOURCES);
    tree::canonical_root(file.parent().ok_or(INVALID)?)?;
    tree::safe_file(&file)?;
    if seal.size_bytes != SOURCE_LOCK.len() as u64 || seal.sha256 != format!("{:x}", Sha256::digest(SOURCE_LOCK))
        || fs::metadata(&file).map_err(|_| INVALID)?.len() != seal.size_bytes
        || fs::read(file).map_err(|_| INVALID)? != SOURCE_LOCK { return Err(INVALID.into()); }
    let mut lock: Lock = serde_json::from_slice(SOURCE_LOCK).map_err(|_| INVALID)?;
    let Some(row) = lock.files.into_iter().find(|item| item.path == leaf) else { return Ok(None); };
    let (url, archive) = match lock.sources.remove(&row.source_id).ok_or(INVALID)? {
        Origin::Direct { url } => (https_url(&url)?, None),
        Origin::FileRepo { base_url } => {
            let base = https_url(&base_url)?;
            let joined = base.join(row.source_member.as_deref().ok_or(INVALID)?).map_err(|_| INVALID)?;
            if !joined.as_str().starts_with(base.as_str()) { return Err(INVALID.into()); }
            (joined, None)
        }
        Origin::Zip {url, size_bytes, sha256} =>
            (https_url(&url)?, Some((size_bytes, sha256, row.source_member.ok_or(INVALID)?))),
    };
    if !matches!(url.host_str(),Some("huggingface.co" | "dl.fbaipublicfiles.com")) || url.query().is_some() {
        return Err(INVALID.into());
    }
    Ok(Some(ModelSource {url, size: row.size_bytes, hash: row.sha256, archive}))
}

fn redirect(first: &Url, current: &Url, location: &str) -> MaintenanceResult<Url> {
    let joined = current.join(location).map_err(|_| INVALID)?;
    let next = https_url(joined.as_str())?;
    let allowed = next.host_str() == first.host_str() || first.host_str() == Some("huggingface.co")
        && matches!(next.host_str(), Some("cas-bridge.xethub.hf.co" | "cdn-lfs.huggingface.co"
            | "cdn-lfs.hf.co" | "cdn-lfs-us-1.hf.co" | "cdn-lfs-eu-1.hf.co" | "us.aws.cdn.hf.co"));
    if !allowed { return Err("maintenance.models.redirect_not_admitted".into()); }
    Ok(next)
}
fn response(source: &Url) -> MaintenanceResult<reqwest::blocking::Response> {
    let client = client()?;
    let mut current = source.clone();
    for _ in 0..6 {
        let reply = client.get(current.clone()).send().map_err(|_| "maintenance.models.upstream_unavailable")?;
        if reply.status() == StatusCode::OK { return Ok(reply); }
        if !reply.status().is_redirection() { break; }
        let location = reply.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).ok_or(INVALID)?;
        current = redirect(source, &current, location)?;
    }
    Err("maintenance.models.upstream_unavailable".into())
}

fn copy_pinned(mut input: impl Read, out: &mut impl Write, size: u64, hash: &str) -> MaintenanceResult<()> {
    let mut digest = Sha256::new();
    let mut remaining = size;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = input.read(&mut buffer).map_err(|_| "maintenance.models.read_failed")?;
        if count == 0 { break; }
        remaining = remaining.checked_sub(count as u64).ok_or("maintenance.models.size_mismatch")?;
        digest.update(&buffer[..count]);
        out.write_all(&buffer[..count]).map_err(|_| "maintenance.models.stage_write_failed")?;
    }
    if remaining != 0 || format!("{:x}",digest.finalize()) != hash { return Err("maintenance.models.content_mismatch".into()); }
    Ok(())
}

#[derive(Default)]
pub(crate) struct DownloadSession { archive: Option<(String, File)> }

impl ModelSource {
    pub(crate) fn fetch_in(&self, session: &mut DownloadSession, out: &mut impl Write) -> MaintenanceResult<()> {
        let Some((size, hash, member)) = &self.archive else {
            return copy_pinned(response(&self.url)?, out, self.size, &self.hash);
        };
        // One verified archive per repair session, never expand the archive into a directory.
        if session.archive.as_ref().is_none_or(|(id, _)| id != hash) {
            let mut file = tempfile::tempfile().map_err(|_| "maintenance.models.temp_unavailable")?;
            copy_pinned(response(&self.url)?, &mut file, *size, hash)?;
            session.archive = Some((hash.clone(), file));
        }
        let (_, file) = session.archive.as_mut().ok_or(INVALID)?;
        copy_member(file, member, self.size, &self.hash, out)
    }
}

fn copy_member(file: &mut (impl Read + Seek), member: &str, size: u64, hash: &str, out: &mut impl Write)
    -> MaintenanceResult<()> {
    file.rewind().map_err(|_| INVALID)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| INVALID)?;
    let entry = archive.by_name(member).map_err(|_| INVALID)?;
    if !entry.is_file() || entry.size() != size || entry.name() != member { return Err(INVALID.into()); }
    copy_pinned(entry, out, size, hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transport_only_accepts_publisher_and_pinned_content() {
        let first = Url::parse("https://huggingface.co/p/r/resolve/pin/file").unwrap();
        for bad in ["https://example.org/file", "http://huggingface.co/file", "https://user@huggingface.co/file",
            "https://cas-bridge.xethub.hf.co.example.org/file"] { assert!(redirect(&first, &first, bad).is_err()); }
        assert!(redirect(&first,&first,"https://cas-bridge.xethub.hf.co/object?ticket=temporary").is_ok());
        assert!(redirect(&first,&first,"https://us.aws.cdn.hf.co/object?ticket=temporary").is_ok());
        let hash = format!("{:x}", Sha256::digest(b"abc"));
        for input in [b"ab".as_slice(), b"abd", b"abcd"] { assert!(copy_pinned(input, &mut Vec::new(),3,&hash).is_err()); }
        assert!(copy_pinned(b"abc".as_slice(), &mut Vec::new(),3,&hash).is_ok());
        let lock: Lock = serde_json::from_slice(SOURCE_LOCK).unwrap();
        assert!(lock.files.len() > 1 && lock.files.iter().all(|f| lock.sources.contains_key(&f.source_id)));
    }

    #[test]
    fn verified_upstream_archive_emits_only_the_exact_pinned_member() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["elsewhere/model", "stock/model"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        let mut file = zip.finish().unwrap();
        let hash = format!("{:x}", Sha256::digest(b"stock/model"));
        let mut output = Vec::new();
        copy_member(&mut file, "stock/model", 11, &hash, &mut output).unwrap();
        assert_eq!(output, b"stock/model");
        for bad in ["model", "../stock/model", "elsewhere/model"] {
            assert!(copy_member(&mut file, bad, 11, &hash, &mut Vec::new()).is_err());
        }
    }
}
