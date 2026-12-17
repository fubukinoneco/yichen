//! Native file/credential authority for the resource worker. Its requester supplies item
//! identities, never an absolute source path, output directory or image filename.
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use yichen_contracts::{ResourceDatabaseIndexSection, ResourceManagerResourceInfo};
use yichen_resource::{
    PostgresResourceIdentityStore, read_manager_resource_at_credential_path,
    read_resource_database_publication_head, resource_database_item_projection_sha256,
    resource_database_single_file_ref,
};

#[cfg(windows)]
mod files;
#[cfg(windows)]
mod publication;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "resource_manager.database_request_invalid";
const UNAVAILABLE: &str = "resource_manager.database_source_unavailable";
const CHANGED: &str = "resource_manager.database_source_changed";

#[derive(Default)]
pub(crate) struct ResourceIndexSources {
    #[cfg(windows)]
    copies: files::Copies,
    #[cfg(windows)]
    image: publication::ImageCache,
}

#[derive(Deserialize)]
struct Target {
    entry_id: String,
    resource_id: u64,
    item_id: String,
}

#[derive(Deserialize)]
struct SourceRequest {
    #[serde(flatten)]
    target: Target,
    credential_revision: u64,
    relative_ref: String,
}

trait OwnerCatalog {
    fn rows_for(&self, owner: &str) -> Result<Vec<ResourceManagerResourceInfo>>;
}
impl OwnerCatalog for PostgresResourceIdentityStore {
    fn rows_for(&self, owner: &str) -> Result<Vec<ResourceManagerResourceInfo>> {
        Ok(self
            .load_catalog(owner)
            .map_err(|_| UNAVAILABLE)?
            .map(|catalog| catalog.resources)
            .unwrap_or_default())
    }
}
struct Catalog<'a> {
    identities: &'a dyn OwnerCatalog,
    owner: &'a str,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn decode<T: serde::de::DeserializeOwned>(args: Value) -> Result<T> {
    serde_json::from_value(args).map_err(|_| INVALID)
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn head(section: ResourceDatabaseIndexSection) -> Value {
    json!({"section_sha256":section.section_sha256,"publication_revision":section.publication_revision,
           "indexed_at_unix_ms":section.indexed_at_unix_ms,"classification_id":section.classification_id})
}

impl Catalog<'_> {
    fn rows(&self) -> Result<Vec<ResourceManagerResourceInfo>> {
        self.identities.rows_for(self.owner)
    }

    fn current(&self, target: &Target) -> Result<(PathBuf, ResourceManagerResourceInfo)> {
        let row = self
            .rows()?
            .into_iter()
            .find(|r| r.entry_id == target.entry_id && r.resource_id == target.resource_id)
            .ok_or(UNAVAILABLE)?;
        let (path, current) = open_current(&row)?;
        if !current
            .items
            .iter()
            .any(|item| item.item_id == target.item_id)
        {
            return Err(CHANGED);
        }
        Ok((path, current))
    }

    fn list(&self) -> Result<Value> {
        let mut resources = Vec::new();
        for row in self.rows()? {
            let Ok((path, current)) = open_current(&row) else {
                let mut stale = serde_json::to_value(&row).map_err(|_| INVALID)?;
                if stale["source_issue"].is_null() {
                    stale["source_issue"] = json!("source_unreadable");
                }
                stale["database_completed_item_ids"] = json!([]);
                resources.push(stale);
                continue;
            };
            let mut out = serde_json::to_value(&current).map_err(|_| INVALID)?;
            let mut completed = Vec::new();
            let (mut heads, issue) = if current.items.is_empty() {
                (std::collections::BTreeMap::new(), None)
            } else {
                match yichen_resource::read_resource_database_publication_heads(
                    &path,
                    current.resource_id,
                ) {
                    Ok(map) => (map, None),
                    Err(error) => (std::collections::BTreeMap::new(), Some(error.code())),
                }
            };
            for (value, item) in out["items"]
                .as_array_mut()
                .ok_or(INVALID)?
                .iter_mut()
                .zip(&current.items)
            {
                value["relative_ref"] =
                    json!(resource_database_single_file_ref(current.resource_id, item));
                value["item_projection_sha256"] =
                    json!(resource_database_item_projection_sha256(item).map_err(|e| e.code())?);
                match heads.remove(&item.item_id) {
                    Some(Ok(section)) => {
                        let same_item = value["item_projection_sha256"]
                            == section.source.item_projection_sha256;
                        value["publication_head"] = head(section);
                        if same_item {
                            completed.push(&item.item_id);
                        } else {
                            value["publication_error"] = json!(CHANGED);
                        }
                    }
                    Some(Err(_)) => {
                        value["publication_error"] =
                            json!("resource.database_index.section_invalid")
                    }
                    None if issue.is_some() => value["publication_error"] = json!(issue),
                    None => {}
                }
            }
            out["database_completed_item_ids"] = json!(completed);
            resources.push(out);
        }
        Ok(json!({"resources":resources}))
    }
}

fn open_current(
    row: &ResourceManagerResourceInfo,
) -> Result<(PathBuf, ResourceManagerResourceInfo)> {
    let path = PathBuf::from(&row.credential_absolute_path);
    if row.source_issue.is_some()
        || !path.is_absolute()
        || path.parent() != Some(Path::new(&row.absolute_folder_path))
    {
        return Err(UNAVAILABLE);
    }
    let mut current =
        read_manager_resource_at_credential_path(&path, now_ms()).map_err(|_| UNAVAILABLE)?;
    if current.resource_id != row.resource_id
        || Path::new(&current.credential_absolute_path) != path
        || current.absolute_folder_path != row.absolute_folder_path
        || current.source_issue.is_some()
    {
        return Err(CHANGED);
    }
    // Claiming a template renames the credential, but deliberately preserves its catalog entry ID.
    // A direct read derives a fresh ID from the current filename. The authenticated locator owns it.
    current.entry_id.clone_from(&row.entry_id);
    Ok((path, current))
}

impl ResourceIndexSources {
    pub(crate) fn dispatch(
        &self,
        identities: &PostgresResourceIdentityStore,
        owner: &str,
        root: &Path,
        operation: &str,
        args: Value,
        require_current: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        if operation == "publish_index" {
            return Err("resource_manager.database_commit_not_authorized");
        }
        self.dispatch_guarded(
            identities,
            owner,
            root,
            operation,
            args,
            require_current,
            || Err::<(), _>("resource_manager.database_commit_not_authorized"),
        )
    }
    pub(crate) fn dispatch_guarded<G>(
        &self,
        identities: &PostgresResourceIdentityStore,
        owner: &str,
        root: &Path,
        operation: &str,
        args: Value,
        require_current: &dyn Fn() -> Result<()>,
        enter: impl FnOnce() -> Result<G>,
    ) -> Result<Value> {
        require_current()?;
        let catalog = Catalog { identities, owner };
        if operation == "catalog" {
            return catalog.list();
        }
        #[cfg(windows)]
        {
            match operation {
                "inspect_source" => return files::inspect(&catalog, decode(args)?),
                "stage_source_begin" => return self.copies.begin(&catalog, root, decode(args)?),
                "stage_source_poll" => return self.copies.poll(decode(args)?),
                "publication_head" => {
                    let target: Target = decode(args)?;
                    let (path, _) = catalog.current(&target)?;
                    return Ok(read_resource_database_publication_head(
                        &path,
                        target.resource_id,
                        &target.item_id,
                    )
                    .map_err(|e| e.code())?
                    .map_or(Value::Null, head));
                }
                "read_publication" => return publication::read(&catalog, root, decode(args)?),
                "publish_index" => {
                    return publication::publish(
                        &catalog,
                        root,
                        decode(args)?,
                        require_current,
                        enter,
                    );
                }
                "read_publication_image" => return self.image.read(&catalog, decode(args)?),
                _ => {}
            }
        }
        Err("resource_manager.database_operation_unavailable")
    }
}

#[cfg(all(test, windows))]
mod tests;
