//! Host-authored declarations, never imported code. Only a name and an
//! idempotency key cross the creation boundary; the manifest is compiled here.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{State, Webview};
use yichen_components::{
    ComponentRegistrationCandidate, ComponentRegistrationSource, compile_author_manifest,
};
use yichen_contracts::ComponentAuthorManifest;

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::component_instance_persistence::{
    ComponentInstanceMetadataStore, activation_unsafe_entry,
};
use crate::component_user_data::DesktopComponentUserDataState;

#[cfg(test)]
#[path = "component_blank_tests.rs"]
mod tests;

pub(crate) const SCHEMA: &str = "yichen.blank";
const INVALID: &str = "component.blank_declaration_invalid";
const UNAVAILABLE: &str = "component.blank_unavailable";
const MAX: usize = 128;

#[derive(Debug, Serialize)]
pub(crate) struct BlankReceipt {
    pub component_id: String,
    pub name: String,
    pub data_path: String,
}

#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declarations {
    entries: BTreeMap<String, String>,
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

pub(crate) fn reserved(id: &str) -> bool {
    id.strip_prefix("user.blank_").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.len() <= 128
        && name.chars().count() <= 64
        && !name.chars().any(char::is_control)
}

fn id_for(person: &str, workspace: &str, request: &str) -> Result<String, &'static str> {
    if request.len() != 36
        || !request.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("component.blank_request_invalid");
    }
    let hash =
        digest(format!("{person}\0{workspace}\0{}", request.to_ascii_lowercase()).as_bytes());
    Ok(format!("user.blank_{}", &hash[..32]))
}

fn file_name(workspace: &str) -> String {
    format!(
        "blank-declarations-v1-{}.json",
        digest(workspace.as_bytes())
    )
}

impl Declarations {
    pub(crate) fn read(
        store: &ComponentInstanceMetadataStore,
        person: &str,
        workspace: &str,
    ) -> Result<Self, &'static str> {
        let Some(dir) = store.activation_directory(person, false)? else {
            return Ok(Self::default());
        };
        let path = dir.join(file_name(workspace));
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err(UNAVAILABLE),
        };
        if !metadata.is_file() || activation_unsafe_entry(&metadata) || metadata.len() > 131072 {
            return Err(INVALID);
        }
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|_| UNAVAILABLE)?
            .take(131073)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        let records: Self = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        if bytes.len() > 131072
            || records.entries.len() > MAX
            || records
                .entries
                .iter()
                .any(|(id, name)| !reserved(id) || !valid_name(name))
        {
            return Err(INVALID);
        }
        Ok(records)
    }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&String, &String)> {
        self.entries.iter()
    }
    pub(crate) fn name(&self, id: &str) -> Option<&String> {
        self.entries.get(id)
    }

    pub(crate) fn create(
        &mut self,
        store: &ComponentInstanceMetadataStore,
        data: &DesktopComponentUserDataState,
        person: &str,
        workspace: &str,
        request: &str,
        name: &str,
        preflight: impl FnOnce(&Self, &str) -> Result<(), &'static str>,
    ) -> Result<BlankReceipt, &'static str> {
        if !valid_name(name) {
            return Err("component.blank_name_invalid");
        }
        let id = id_for(person, workspace, request)?;
        if let Some(original) = self.entries.get(&id) {
            if original != name {
                return Err("component.blank_request_conflict");
            }
        } else {
            if self.entries.len() >= MAX {
                return Err("component.blank_capacity_reached");
            }
            // An interrupted attempt may leave only an empty owned data directory.
            // Replaying the original request completes that same declaration.
            self.entries.insert(id.clone(), name.to_owned());
            preflight(self, &id)?;
            let dir = store
                .activation_directory(person, true)?
                .ok_or(UNAVAILABLE)?;
            let target = dir.join(file_name(workspace));
            let temp = dir.join(format!(".blank-{}.tmp", crate::ipc::random_hex(16)?));
            let bytes = serde_json::to_vec(self).map_err(|_| INVALID)?;
            let data_path = data.blank_data_path(person, &id, true)?;
            publish(temp, target, &bytes)?;
            return Ok(BlankReceipt {
                component_id: id,
                name: name.into(),
                data_path,
            });
        }
        let data_path = data.blank_data_path(person, &id, false)?;
        Ok(BlankReceipt {
            component_id: id,
            name: name.into(),
            data_path,
        })
    }
}

fn publish(temp: PathBuf, target: PathBuf, bytes: &[u8]) -> Result<(), &'static str> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| UNAVAILABLE)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| {
        #[cfg(windows)]
        {
            yichen_webview_native::durable_move(&temp, &target, true)
        }
        #[cfg(not(windows))]
        {
            fs::rename(&temp, &target)
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result.map_err(|_| "component.blank_write_outcome_unknown")
}

pub(crate) fn manifest(
    id: &str,
    name: &str,
) -> Result<(ComponentAuthorManifest, ComponentRegistrationCandidate), &'static str> {
    if !reserved(id) || !valid_name(name) {
        return Err(INVALID);
    }
    let surface = format!("{id}.surface.main");
    let style = format!("{id}.style.main");
    let author: ComponentAuthorManifest = serde_json::from_value(serde_json::json!({
        "manifest_version":2,"component_id":id,"component_version":"1.0.0","display_name":name,
        "summary":"Local component","icon_ref":"icon.component","provider_id":"provider.yichen_blank","trust_level":"declarative",
        "content":{"manual_ref":"manual.component.blank","style_scope":format!(".blank-{}", id.trim_start_matches("user.blank_")),
            "render_targets":[{"render_target_id":"blank.target.main","kind":"declarative","schema_id":SCHEMA}],
            "surfaces":[{"surface_id":surface,"host_kinds":["window"],"render_target_id":"blank.target.main",
                "tool_feature_slices":[],"visible_fields":[],"submit_commands":[],"activity_projection":[]}],
            "tool_requirements":[],"backend_capability_requirements":[],"content_tools":[]},
        "instance_rules":{"scope":"workspace","cardinality":{"kind":"singleton"},"service_mode":"local_only",
            "temporary_identity_allowed":false,"instance_persistence":"metadata","content_persistence":"none",
            "unsaved_close_policy":"discard","background_policy":"stop",
            "status_summary":{"schema_version":1,"schema_ref":"schemas/instance-status.schema.json","max_bytes":128,"update_debounce_ms":300,"fields":["title"]},
            "resource_budget":{"initialization":"lazy","max_background_tasks":0,"media_policy":"not_applicable"}},
        "viewport_styles":{"default_style_id":style,
            "surface_defaults":[{"surface_id":surface,"host_kind":"window","style_profile_id":style}],
            "profiles":[{"style_profile_id":style,"display_name":"Default","purpose":"Local component","target_surface_id":surface,
            "host_kinds":["window"],"information_fields":[],"geometry":{"min_width":240,"min_height":160,"default_width":480,
            "default_height":240,"max_width":null,"max_height":null,"resizable":true},"information_density":"compact","background_policy":"none","effect_ids":[]}]}
    })).map_err(|_| INVALID)?;
    let candidate = ComponentRegistrationCandidate {
        manifest: compile_author_manifest(&author).map_err(|_| INVALID)?,
        source: ComponentRegistrationSource::DeclarativeLocal {
            installation_id: id.into(),
            provider_id: author.provider_id.clone(),
            package_hash: digest(&serde_json::to_vec(&author).map_err(|_| INVALID)?),
            schema_id: SCHEMA.into(),
        },
        enabled: true,
    };
    Ok((author, candidate))
}

#[tauri::command]
pub(crate) fn component_blank_create(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    host: State<'_, DesktopComponentState>,
    data: State<'_, DesktopComponentUserDataState>,
    request_id: String,
    name: String,
) -> Result<BlankReceipt, &'static str> {
    if !crate::ipc_caller::is_main_renderer(&caller) {
        return Err("component.blank_local_only");
    }
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    host.create_blank(
        &scope.native.owner_person_id,
        &scope.native.personal_workspace_id,
        &request_id,
        name.trim(),
        &data,
        || identity.enter_interconnect_commit(&scope),
    )
}

#[tauri::command]
pub(crate) fn component_blank_info(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    host: State<'_, DesktopComponentState>,
    data: State<'_, DesktopComponentUserDataState>,
    component_id: String,
    binding_id: String,
    revision: u64,
) -> Result<BlankReceipt, &'static str> {
    if !crate::ipc_caller::is_main_renderer(&caller) {
        return Err("component.blank_local_only");
    }
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let result = host.blank_info(
        &scope.native.owner_person_id,
        &scope.native.personal_workspace_id,
        &component_id,
        &binding_id,
        revision,
        &data,
    )?;
    identity.check_interconnect_scope(&scope)?;
    Ok(result)
}
