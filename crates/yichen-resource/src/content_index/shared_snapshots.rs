//! Verified web snapshots use one package-owned file rather
//! than one copy per item. The existing pending/approved rows still own every reference.

use super::*;
use std::io::Read;

const SNAPSHOTS_DIR: &str = "快照";
const ROUTES: &str = ".urls.json";
const INFO: &str = "infoSources";
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_METADATA: usize = 16 * 1024;
const MAX_ROUTE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PREP_BYTES: usize = 48 * 1024;
const MAX_PREP_LINKS: usize = 256;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Route {
    file: String,
    url: String,
    kind: String,
}

type Routes = BTreeMap<String, Route>;

fn directory_ref() -> String {
    format!("{RESOURCE_DATABASE_MANAGED_ROOT}/{SOURCES_DIR}/{SNAPSHOTS_DIR}")
}

fn valid_name(file: &str) -> bool {
    file.strip_suffix(".md").is_some_and(|stem| {
        (16..=64).contains(&stem.len())
            && stem.len() % 8 == 0
            && stem
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

pub(super) fn is_reference(reference: &str) -> bool {
    reference
        .rsplit_once('/')
        .is_some_and(|(directory, file)| directory == directory_ref() && valid_name(file))
}

fn ordinary_file(path: &Path, maximum: usize) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_file()
            && !metadata_is_link_like(&meta)
            && (1..=maximum as u64).contains(&meta.len())
    })
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path, maximum: usize) -> Option<T> {
    if !ordinary_file(path, maximum) {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take((maximum + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= maximum).then_some(())?;
    serde_json::from_slice(&bytes).ok()
}

fn live_route(directory: &Path, route: &Route) -> bool {
    matches!(route.kind.as_str(), "wiki" | "official")
        && valid_name(&route.file)
        && ordinary_file(&directory.join(&route.file), MAX_BODY)
        && read_json::<Cells>(&directory.join(metadata_name(&route.file)), MAX_METADATA)
            .is_some_and(|meta| {
                meta.get("snapshot_url").and_then(Value::as_str) == Some(route.url.as_str())
                    && matches!(
                        meta.get("kind").and_then(Value::as_str),
                        Some("wiki" | "official")
                    )
            })
}

pub(super) fn retain_live(
    root: &Path,
    registered: &[ContentSourceReference],
    visible: &mut BTreeMap<String, ContentSourceReference>,
) {
    let directory = directory_ref();
    if !registered
        .iter()
        .any(|reference| is_reference(&reference.relative_ref))
    {
        return;
    }
    let Ok(Some(path)) = search_directory(root, &directory) else {
        return;
    };
    for reference in registered {
        if let Some((parent, file)) = reference.relative_ref.rsplit_once('/')
            && parent == directory
            && valid_name(file)
            && ordinary_file(&path.join(file), MAX_BODY)
        {
            visible.insert(reference.relative_ref.clone(), reference.clone());
        }
    }
}

impl ContentIndexStore {
    /// Called during the ordinary native prepare, not a second request. Only the
    /// resource owner receives these URL hints; the model gets none of this inventory.
    pub fn shared_snapshot_urls(&self, credential_path: &Path) -> Vec<String> {
        let Ok(path) = fs::canonicalize(credential_path) else {
            return Vec::new();
        };
        let Some(root) = path.parent() else {
            return Vec::new();
        };
        let Ok(Some(directory)) = search_directory(root, &directory_ref()) else {
            return Vec::new();
        };
        let Some(routes) = read_json::<Routes>(&directory.join(ROUTES), MAX_ROUTE_BYTES) else {
            return Vec::new();
        };
        let mut used = 0;
        let mut checked = BTreeMap::new();
        routes
            .into_iter()
            .take(MAX_PREP_LINKS * 2)
            .filter_map(|(url, route)| {
                let cost = url.len() + 4;
                if cost + used > MAX_PREP_BYTES {
                    return None;
                }
                let key = (route.file.clone(), route.url.clone());
                if !*checked
                    .entry(key)
                    .or_insert_with(|| live_route(&directory, &route))
                {
                    return None;
                }
                used += cost;
                Some(url)
            })
            .take(MAX_PREP_LINKS)
            .collect()
    }
}

fn write_routes(directory: &Path, routes: &Routes) {
    let Ok(bytes) = serde_json::to_vec(routes) else {
        return;
    };
    if bytes.len() > MAX_ROUTE_BYTES {
        return;
    }
    if let Ok(tmp) = write_temp(directory, &bytes) {
        // A damaged/unavailable retrieval cache must not invalidate a saved document.
        let _ = tmp.persist(directory.join(ROUTES));
    }
}

fn preserve_body(
    directory: &Path,
    mut metadata: Cells,
    url: &str,
    text: &str,
    kind: &str,
) -> Option<Route> {
    if text.len() > MAX_BODY {
        return None;
    }
    let hash = sha256_hex(&[url.as_bytes(), b"\0", text.as_bytes()].concat());
    metadata.insert("snapshot_url".into(), Value::String(url.to_owned()));
    for prefix in (16..=64).step_by(8) {
        let file = format!("{}.md", &hash[..prefix]);
        let sidecar = metadata_name(&file);
        let document = directory.join(&file);
        let sidepath = directory.join(&sidecar);
        let route = Route {
            file,
            url: url.to_owned(),
            kind: kind.to_owned(),
        };
        // A collision, edited source or missing metadata cannot be reused, and
        // an existing file never gets overwritten during another delivery.
        if ordinary_file(&document, MAX_BODY) {
            if live_route(directory, &route)
                && fs::read(&document).ok().as_deref() == Some(text.as_bytes())
            {
                return Some(route);
            }
            continue;
        }
        if !fs::symlink_metadata(&document)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        if !fs::symlink_metadata(&sidepath)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            // A deleted bookmark stays deleted. A new delivery can save a new
            // immutable file without making another row's old reference reappear.
            continue;
        }
        let bytes = serde_json::to_vec(&metadata).ok()?;
        if bytes.len() > MAX_METADATA {
            return None;
        }
        write_document_file(directory, &sidecar, &bytes).ok()?;
        write_document_file(directory, &route.file, text.as_bytes()).ok()?;
        return Some(route);
    }
    None
}

fn archive_marker(meta: &Cells) -> Option<(&str, &str, &str)> {
    let kind = meta.get("kind")?.as_str()?;
    let from = meta.get("snapshot_source")?.as_str()?;
    let url = meta.get("snapshot_url")?.as_str()?;
    (matches!(kind, "wiki" | "official" | "reference")
        && from.starts_with("https://")
        && url.starts_with("https://")
        && !url.contains('#'))
    .then_some((kind, from, url))
}

fn channel_link(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value.get("url").and_then(Value::as_str))
}

fn source_value(values: &mut Cells, saved: BTreeSet<String>, fallback: BTreeMap<String, String>) {
    if saved.is_empty() && fallback.is_empty() {
        return;
    }
    let mut known = BTreeSet::new();
    let mut kept = Vec::new();
    match values.remove(INFO) {
        Some(Value::String(text)) => {
            kept.extend(text.lines().map(|line| Value::String(line.to_owned())));
        }
        Some(Value::Array(entries)) => kept = entries,
        Some(cell) if !cell.is_null() => kept.push(cell),
        _ => {}
    }
    kept.retain(|entry| {
        channel_link(entry)
            .is_none_or(|link| !saved.contains(link) && known.insert(link.to_owned()))
    });
    for (url, kind) in fallback {
        if !saved.contains(&url) && known.insert(url.clone()) {
            kept.push(if kind == "reference" {
                Value::String(url)
            } else {
                serde_json::json!({"kind": kind, "url": url})
            });
        }
    }
    // An explicitly archived cell must also replace an old URL-only cell on approval.
    values.insert(INFO.to_owned(), Value::Array(kept));
}

pub(super) fn replaces_archives(values: &Cells) -> bool {
    // Absence keeps the previous answer. An explicit sources cell owns all the
    // attached web snapshot choices, but not the ordinary comments/articles.
    values.contains_key(INFO)
}

pub(super) fn keep_approved(reference: &ContentSourceReference, replaces: bool) -> bool {
    !(replaces && is_reference(&reference.relative_ref))
}

pub(super) fn write_delivery(
    root: &Path,
    slot: u32,
    previous_bucket: u32,
    values: &mut Cells,
    documents: Vec<DocumentToWrite>,
    attached: &BTreeSet<&str>,
) -> Result<(Option<u32>, Vec<ContentSourceReference>)> {
    let (snapshots, ordinary): (Vec<_>, Vec<_>) = documents
        .into_iter()
        .partition(|doc| archive_marker(&doc.metadata).is_some());
    let (bucket, mut references) = write_delivery_files(root, slot, previous_bucket, ordinary)?;
    if snapshots.is_empty() {
        return Ok((bucket, references));
    }
    let directory = if snapshots.iter().all(|doc| doc.text.trim().is_empty()) {
        search_directory(root, &directory_ref()).ok().flatten()
    } else {
        ensure_directory(
            root,
            &[RESOURCE_DATABASE_MANAGED_ROOT, SOURCES_DIR, SNAPSHOTS_DIR],
        )
        .ok()
    };
    let routes = directory
        .as_ref()
        .and_then(|dir| read_json::<Routes>(&dir.join(ROUTES), MAX_ROUTE_BYTES));
    let may_write_routes = routes.is_some()
        || directory.as_ref().is_some_and(|dir| {
            fs::symlink_metadata(dir.join(ROUTES))
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        });
    let mut routes = routes.unwrap_or_default();
    let mut saved = BTreeSet::new();
    let mut fallback = BTreeMap::new();
    let mut visible = BTreeMap::new();
    let mut changed = false;
    for mut doc in snapshots {
        let Some((kind, from, url)) = archive_marker(&doc.metadata) else {
            continue;
        };
        let (kind, from, url) = (kind.to_owned(), from.to_owned(), url.to_owned());
        let cell_kind = if doc
            .metadata
            .remove("snapshot_cell_kind")
            .as_ref()
            .and_then(Value::as_str)
            == Some("reference")
        {
            "reference".to_owned()
        } else {
            kind.clone()
        };
        let (alias, fragment) = from
            .split_once('#')
            .map_or((from.as_str(), None), |(base, fragment)| {
                (base, (!fragment.is_empty()).then(|| fragment.to_owned()))
            });
        let route = directory.as_ref().and_then(|dir| {
            if kind != "reference" && !doc.text.trim().is_empty() {
                doc.metadata.remove("snapshot_source");
                if let Some(route) = preserve_body(dir, doc.metadata, &url, &doc.text, &kind) {
                    for key in [alias, url.as_str()] {
                        if routes.get(key) != Some(&route) {
                            routes.insert(key.to_owned(), route.clone());
                            changed = true;
                        }
                    }
                    return Some(route);
                }
            }
            let route = [&url, alias].into_iter().find_map(|key| {
                routes
                    .get(key)
                    // A write can leave the retrieval cache behind before
                    // the package commits. A link-only row must not adopt it.
                    .filter(|route| {
                        let relative = format!("{}/{}", directory_ref(), route.file);
                        attached.contains(relative.as_str()) || visible.contains_key(&relative)
                    })
                    .filter(|route| live_route(dir, route))
                    .cloned()
            });
            // A trusted marker with a distinct final address records an observed
            // redirect, not a speculative lookup of an unrelated URL.
            if alias != url
                && let Some(route) = &route
                && route.url == url
                && routes.get(alias) != Some(route)
            {
                routes.insert(alias.to_owned(), route.clone());
                changed = true;
            }
            route
        });
        if let Some(route) = route {
            let relative_ref = format!("{}/{}", directory_ref(), route.file);
            if let Some(previous) = visible.get(&relative_ref) {
                if previous != &from {
                    fallback.insert(from, cell_kind);
                }
            } else {
                visible.insert(relative_ref.clone(), from.clone());
                let kind = if cell_kind == "reference" {
                    route.kind
                } else {
                    kind
                };
                references.push(ContentSourceReference {
                    relative_ref,
                    kind: Some(kind),
                    source_fragment: fragment,
                });
                saved.insert(from);
            }
        } else {
            fallback.insert(from, cell_kind);
        }
    }
    if changed
        && may_write_routes
        && let Some(dir) = directory
    {
        write_routes(&dir, &routes);
    }
    source_value(values, saved, fallback);
    Ok((bucket, references))
}
