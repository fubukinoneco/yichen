use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use yichen_contracts::{ServerLicense, ServerMemberCard, WorkspaceFixedModuleKind, WorkspaceModuleServiceMode,
    WorkspacePageAvailability, WorkspacePageDeclaration};
use yichen_interconnect::client::{random_hex, verify_member_card};

use crate::{logout::{LogoutFact, LogoutFactStatus}, state::{ConnectionStatus, SourceSummary}};

const MAX_METADATA_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SOURCES: usize = 128;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceRecord {
    pub license: ServerLicense,
    pub member_card: Option<ServerMemberCard>,
    pub page: Option<WorkspacePageDeclaration>,
    #[serde(default)]
    pub logout_fact: Option<LogoutFact>,
}

impl SourceRecord {
    fn validate(&self) -> Result<(), &'static str> {
        yichen_interconnect::verify_known_server_license(&self.license)
            .map_err(|_| "client.source_invalid")?;
        if let Some(card) = &self.member_card {
            verify_member_card(card, &self.license.claims.server_public_key)
                .map_err(|_| "client.source_invalid")?;
            if card.claims.workspace_id != self.license.claims.workspace_id
                || card.claims.server_id != self.license.claims.server_id {
                return Err("client.source_invalid");
            }
        }
        if let Some(page) = &self.page {
            page.validate().map_err(|_| "client.source_invalid")?;
            if page.workspace_id != self.license.claims.workspace_id || self.member_card.is_none() {
                return Err("client.source_invalid");
            }
        }
        if let Some(fact) = &self.logout_fact { fact.validate()?; }
        Ok(())
    }

    pub fn forum_available(&self) -> bool {
        self.page.as_ref().is_some_and(|page| page.fixed_modules.iter().any(|module|
            module.module_id == "server.forum" && module.kind == WorkspaceFixedModuleKind::Forum
                && module.availability == WorkspacePageAvailability::Available
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)))
    }

    pub fn conversation_available(&self) -> bool {
        self.page.as_ref().is_some_and(|page| page.fixed_modules.iter().any(|module|
            module.module_id == "server.conversation" && module.kind == WorkspaceFixedModuleKind::Conversation
                && module.availability == WorkspacePageAvailability::Available
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)))
    }

    pub fn pixel_room_available(&self) -> bool {
        self.page.as_ref().is_some_and(|page| page.fixed_modules.iter().any(|module|
            module.module_id == "server.pixel_room" && module.kind == WorkspaceFixedModuleKind::PixelRoom
                && module.availability == WorkspacePageAvailability::Available
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)))
    }

    pub fn local_files_available(&self) -> bool {
        self.page.as_ref().is_some_and(|page| page.fixed_modules.iter().any(|module|
            module.module_id == "server.local_files" && module.kind == WorkspaceFixedModuleKind::LocalFiles
                && module.availability == WorkspacePageAvailability::Available
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)))
    }
}

pub(crate) struct Source {
    pub record: SourceRecord,
    pub revision: String,
    pub status: ConnectionStatus,
}

#[derive(Default)]
pub(crate) struct Sources { records: BTreeMap<String, Source>, file_revision: u64 }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire { schema_version: u16, revision: u64, records: Vec<SourceRecord> }

impl Sources {
    pub fn get(&self, workspace: &str) -> Option<&Source> { self.records.get(workspace) }
    pub fn get_mut(&mut self, workspace: &str) -> Option<&mut Source> { self.records.get_mut(workspace) }
    pub fn remove(&mut self, workspace: &str) { self.records.remove(workspace); }

    pub fn insert(&mut self, record: SourceRecord) -> Result<String, &'static str> {
        record.validate()?;
        let workspace = record.license.claims.workspace_id.clone();
        if let Some(current) = self.get(&workspace) {
            if current.record.license != record.license { return Err("client.source_trust_changed"); }
            return Ok(workspace);
        }
        if self.records.len() >= MAX_SOURCES { return Err("client.source_limit"); }
        let status = if record.logout_fact.as_ref().is_some_and(|fact| fact.state == LogoutFactStatus::Pending) {
            ConnectionStatus::EffectUnknown
        } else { ConnectionStatus::Disconnected };
        self.records.insert(workspace.clone(), Source { record, revision: random_hex::<16>()?, status });
        Ok(workspace)
    }

    pub fn summaries(&self) -> Vec<SourceSummary> {
        self.records.iter().map(|(workspace, source)| SourceSummary {
            workspace_id: workspace.clone(), name: source.record.license.claims.display_name.clone(),
            status: source.status,
            source_revision: source.revision.clone(),
            logout_fact_status: source.record.logout_fact.as_ref().map(|fact| fact.state),
            // Persisted pages are metadata, not current authority or visible offline content.
            forum_available: source.status == ConnectionStatus::Connected && source.record.forum_available(),
            conversation_available: source.status == ConnectionStatus::Connected && source.record.conversation_available(),
            pixel_room_available: source.status == ConnectionStatus::Connected && source.record.pixel_room_available(),
            components: if source.status == ConnectionStatus::Connected {
                source.record.page.as_ref().map(|page| page.components.clone()).unwrap_or_default()
            } else { Vec::new() },
        }).collect()
    }

    pub fn load(directory: &Path) -> Result<Self, &'static str> {
        let mut found = false;
        let mut candidates = Vec::new();
        for slot in ["client-sources-a.json", "client-sources-b.json"] {
            let path = directory.join(slot);
            if !path.exists() { continue; }
            found = true;
            let bytes = read_owned(&path)?;
            if let Ok(wire) = serde_json::from_slice::<Wire>(&bytes)
                && wire.schema_version == 1 && wire.revision > 0 && wire.records.len() <= MAX_SOURCES
                && wire.records.iter().all(|record| record.validate().is_ok()) {
                candidates.push(wire);
            }
        }
        let mut sources = Self::default();
        candidates.sort_by_key(|wire| wire.revision);
        if let Some(wire) = candidates.pop() {
            if candidates.last().is_some_and(|other| other.revision == wire.revision
                && serde_json::to_vec(other).ok() != serde_json::to_vec(&wire).ok()) {
                return Err("client.source_metadata_invalid");
            }
            sources.file_revision = wire.revision;
            for record in wire.records {
                let workspace = record.license.claims.workspace_id.clone();
                if sources.records.contains_key(&workspace) { return Err("client.source_metadata_invalid"); }
                sources.insert(record)?;
            }
        } else if found { return Err("client.source_metadata_invalid"); }
        Ok(sources)
    }

    // The inactive slot may be partial on failure; the prior complete slot is retained.
    // This is a metadata durability boundary, not an atomic credential/network commit.
    pub fn save(&mut self, directory: &Path) -> Result<(), &'static str> {
        let revision = self.file_revision.checked_add(1).ok_or("client.source_limit")?;
        let wire = Wire { schema_version: 1, revision,
            records: self.records.values().map(|source| source.record.clone()).collect() };
        let bytes = serde_json::to_vec(&wire).map_err(|_| "client.source_metadata_invalid")?;
        if bytes.len() as u64 > MAX_METADATA_BYTES { return Err("client.source_limit"); }
        let path = directory.join(if revision % 2 == 1 { "client-sources-a.json" } else { "client-sources-b.json" });
        reject_link(&path)?;
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(&path)
            .map_err(|_| "client.storage_unavailable")?;
        file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| "client.storage_unavailable")?;
        if read_owned(&path)? != bytes { return Err("client.storage_unavailable"); }
        self.file_revision = revision;
        Ok(())
    }
}

fn reject_link(path: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err("client.source_metadata_invalid"),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("client.storage_unavailable"),
    }
}

fn read_owned(path: &Path) -> Result<Vec<u8>, &'static str> {
    reject_link(path)?;
    let file = std::fs::File::open(path).map_err(|_| "client.storage_unavailable")?;
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_BYTES + 1).read_to_end(&mut bytes).map_err(|_| "client.storage_unavailable")?;
    if bytes.len() as u64 > MAX_METADATA_BYTES { return Err("client.source_metadata_invalid"); }
    Ok(bytes)
}
