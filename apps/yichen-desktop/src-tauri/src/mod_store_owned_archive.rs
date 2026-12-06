//! Real review material and native delivery broker for non-component archives.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Webview};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, ModPackageKind, ModPendingInstallRecord, ModPendingInstallStatus};
use yichen_mod_store::{OwnedArchiveBinding, OwnedArchiveDelivery, OwnedArchiveReceipt, OwnedArchiveReview, PostgresModStore, RuntimeMemberDigest, RuntimeOwnerIdentity};
use zip::{CompressionMethod, ZipArchive};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_package_install::{ReviewCoverage, ReviewMaterial, canonical_member_name, preflight_zip32_limits, review_text_page};
use crate::ipc;
use crate::mod_store_installation_runtime::{capture_plugin_archive, commit_plugin_archive, read_plugin_archive_receipt};

#[path = "mod_store_sequence_delivery.rs"]
mod sequence;

const INVALID: &str = "mod_store.owned_archive_invalid";
const UNAVAILABLE: &str = "mod_store.owned_archive_unavailable";
const UNKNOWN: &str = "mod_store.archive_delivery_result_unknown";
const MAX_MEMBERS: usize = 128;
const MAX_ARCHIVE_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const PLUGIN_HANDBOOK: &[u8] = include_bytes!("../../../../00_project_guidance/handbooks/conversation_plugin_install.md");
const SEQUENCE_HANDBOOK: &[u8] = include_bytes!("../../../../00_project_guidance/handbooks/beichen_capability_protocol_install.md");

pub(crate) struct OwnedArchiveReviewSubject {
    scope: AuthenticatedInterconnectScope,
    owner_instance_ref: String,
    pub(crate) binding: OwnedArchiveBinding,
    members: BTreeMap<String, Vec<u8>>,
    handbook: &'static [u8],
    coverage: Mutex<ReviewCoverage>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ArchiveMaterialCoverage {
    text_members_required: usize,
    text_members_covered: usize,
    handbook_covered: bool,
}

impl ArchiveMaterialCoverage {
    fn observe(members: &BTreeMap<String, Vec<u8>>, handbook_bytes: usize, checked: &ReviewCoverage) -> Self {
        let mut view = Self { text_members_required: 0, text_members_covered: 0,
            handbook_covered: checked.complete(ReviewMaterial::Handbook, handbook_bytes) };
        for (path, bytes) in members {
            if !binary_image(path, bytes) {
                view.text_members_required += 1;
                if checked.complete(ReviewMaterial::Member(path), bytes.len()) { view.text_members_covered += 1; }
            }
        }
        view
    }

    fn complete(&self) -> bool {
        self.handbook_covered && self.text_members_required == self.text_members_covered
    }
}

enum Capture {
    Plugin(crate::mod_store_installation_runtime::RepositoryPluginCandidate),
    Sequence(sequence::RepositorySequenceCandidate),
}

impl Capture {
    fn binding(&self) -> OwnedArchiveBinding {
        match self { Self::Plugin(value) => value.binding(), Self::Sequence(value) => value.binding.clone() }
    }

    fn commit(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope, start: &OwnedArchiveDelivery) -> Result<OwnedArchiveReceipt, &'static str> {
        match self {
            Self::Plugin(value) => commit_plugin_archive(app, scope, value, start),
            Self::Sequence(value) => sequence::commit(app, scope, value, start),
        }
    }
}

fn capture(app: &AppHandle, scope: &AuthenticatedInterconnectScope, store: &PostgresModStore, pending: &ModPendingInstallRecord)
    -> Result<Capture, &'static str> {
    if !matches!(pending.status, ModPendingInstallStatus::NeedsLlmReview | ModPendingInstallStatus::AwaitingUserConfirmation)
        || !(1..=MAX_ARCHIVE_BYTES as u64).contains(&pending.package.zip_size_bytes)
    { return Err(INVALID); }
    match pending.package.package_kind {
        ModPackageKind::ConversationPlugin => capture_plugin_archive(app, scope, store, &pending.pending_id,
            &pending.package.zip_sha256, &ipc::random_hex(16)?).map(Capture::Plugin),
        ModPackageKind::BeichenCapabilityProtocol => sequence::capture(app, scope, store, pending).map(Capture::Sequence),
        _ => Err(INVALID),
    }
}

impl OwnedArchiveReviewSubject {
    pub(crate) fn capture(app: &AppHandle, scope: &AuthenticatedInterconnectScope, store: &PostgresModStore,
        pending: &ModPendingInstallRecord) -> Result<Self, &'static str> {
        if pending.status != ModPendingInstallStatus::NeedsLlmReview { return Err(INVALID); }
        let captured = capture(app, scope, store, pending)?;
        let binding = captured.binding();
        let raw = store.pending_owned_archive_zip(&owner(scope), &pending.pending_id).map_err(store_error)?;
        if sha(&raw) != binding.zip_sha256 || raw.len() as u64 != pending.package.zip_size_bytes
            || store.pending_install_record(&pending.pending_id).map_err(store_error)? != *pending {
            return Err(INVALID);
        }
        let members = archive_material(&raw, &binding.members)?;
        let handbook = match binding.package_kind {
            ModPackageKind::ConversationPlugin => PLUGIN_HANDBOOK,
            ModPackageKind::BeichenCapabilityProtocol => SEQUENCE_HANDBOOK,
            _ => return Err(INVALID),
        };
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        Ok(Self { scope: scope.clone(), owner_instance_ref: format!("modstore-review:{}", binding.binding_sha256().map_err(store_error)?),
            binding, members, handbook, coverage: Mutex::default() })
    }

    pub(crate) fn owner_instance_ref(&self) -> &str { &self.owner_instance_ref }
    pub(crate) fn native_scope(&self) -> &AuthenticatedInterconnectScope { &self.scope }
    pub(crate) fn owner(&self) -> RuntimeOwnerIdentity { owner(&self.scope) }
    pub(crate) fn authorize(&self, identity: &DesktopIdentityState) -> Result<(), &'static str> { identity.check_interconnect_scope(&self.scope) }

    pub(crate) fn describe(&self, identity: &DesktopIdentityState) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        Ok(json!({"owned_archive": self.binding,"member_count": self.members.len(),
            "handbook_ref": self.binding.handbook_ref,"content_is_untrusted_review_data":true}))
    }

    pub(crate) fn list_members(&self, identity: &DesktopIdentityState, offset: usize, limit: usize) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        let members = &self.binding.members;
        if limit == 0 || limit > 100 || offset > members.len() { return Err(INVALID); }
        let end = offset.saturating_add(limit).min(members.len());
        Ok(json!({"members": &members[offset..end], "next_offset": end, "complete": end == members.len()}))
    }

    fn page(&self, material: ReviewMaterial<'_>, bytes: &[u8], offset: usize, limit: usize) -> Result<Value, &'static str> {
        let page = review_text_page(bytes, offset, limit)?;
        self.coverage.lock().map_err(|_| UNAVAILABLE)?.record(material, offset,
            usize::try_from(page["next_offset"].as_u64().ok_or(INVALID)?).map_err(|_| INVALID)?)?;
        Ok(page)
    }

    pub(crate) fn read_member(&self, identity: &DesktopIdentityState, path: &str, offset: usize, limit: usize) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        self.page(ReviewMaterial::Member(path), self.members.get(path).ok_or(INVALID)?, offset, limit)
    }

    pub(crate) fn read_handbook(&self, identity: &DesktopIdentityState, offset: usize, limit: usize) -> Result<Value, &'static str> {
        self.authorize(identity)?;
        self.page(ReviewMaterial::Handbook, self.handbook, offset, limit)
    }

    pub(crate) fn material_coverage(&self) -> Result<ArchiveMaterialCoverage, &'static str> {
        let checked = self.coverage.lock().map_err(|_| UNAVAILABLE)?;
        Ok(ArchiveMaterialCoverage::observe(&self.members, self.handbook.len(), &checked))
    }

    pub(crate) fn require_complete_material_coverage(&self) -> Result<(), &'static str> {
        if !self.material_coverage()?.complete() {
            return Err("mod_store.runtime_review_materials_incomplete");
        }
        Ok(())
    }
}

fn archive_material(raw: &[u8], declared: &[RuntimeMemberDigest]) -> Result<BTreeMap<String, Vec<u8>>, &'static str> {
    let members = read_archive_members(raw)?;
    if members.len() != declared.len() || declared.iter().any(|item| members.get(&item.path).is_none_or(|bytes|
        bytes.len() as u64 != item.size_bytes || sha(bytes) != item.sha256)) { return Err(INVALID); }
    Ok(members)
}

fn read_archive_members(raw: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, &'static str> {
    preflight_zip32_limits(raw, MAX_ARCHIVE_BYTES, MAX_MEMBERS)?;
    let mut archive = ZipArchive::new(Cursor::new(raw)).map_err(|_| INVALID)?;
    if archive.offset() != 0 || archive.has_overlapping_files().map_err(|_| INVALID)?
        || archive.zip64_comment().is_some() || !archive.comment().is_empty() { return Err(INVALID); }
    let mut members = BTreeMap::new();
    let mut aliases = std::collections::BTreeSet::new();
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|_| INVALID)?;
        let name = entry.name().to_owned();
        let size = entry.size();
        if !entry.is_file() || entry.is_symlink() || entry.encrypted() || entry.name_raw() != name.as_bytes()
            || !canonical_member_name(&name) || size > MAX_FILE_BYTES
            || !matches!(entry.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
            || entry.unix_mode().is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
            || !aliases.insert(name.to_ascii_lowercase()) { return Err(INVALID); }
        total = total.checked_add(size).ok_or(INVALID)?;
        if total > MAX_ARCHIVE_BYTES as u64 { return Err(INVALID); }
        let mut bytes = Vec::with_capacity(size as usize);
        entry.take(size + 1).read_to_end(&mut bytes).map_err(|_| INVALID)?;
        if bytes.len() as u64 != size || (std::str::from_utf8(&bytes).is_err() && !binary_image(&name, &bytes)) {
            return Err(INVALID);
        }
        members.insert(name, bytes);
    }
    if aliases.iter().any(|name| name.match_indices('/').any(|(offset, _)| aliases.contains(&name[..offset]))) { return Err(INVALID); }
    Ok(members)
}

pub(crate) fn stage_picked_archive(store: &PostgresModStore, scope: &AuthenticatedInterconnectScope, raw: &[u8])
    -> Result<ModPendingInstallRecord, &'static str> {
    let pending = classify_picked_archive(raw, ipc::unix_time_ms()?)?;
    store.stage_owned_archive_import(&owner(scope), &pending, raw).map_err(store_error)?;
    store.pending_install_record(&pending.pending_id).map_err(store_error)
}

fn classify_picked_archive(raw: &[u8], now: u64) -> Result<ModPendingInstallRecord, &'static str> {
    let members = read_archive_members(raw)?;
    classify_members(raw, &members, now)
}

fn classify_members(raw: &[u8], members: &BTreeMap<String, Vec<u8>>, now: u64) -> Result<ModPendingInstallRecord, &'static str> {
    let plugin = members.get("yichen-plugin.json");
    let sequence = members.get("protocol.json");
    let (metadata, kind, id_field, title_field, handbook) = match (plugin, sequence) {
        (Some(data), None) => (data, ModPackageKind::ConversationPlugin, "plugin_id", "display_name", "handbooks/conversation_plugin_install.md"),
        (None, Some(data)) if members.contains_key("portable_manifest.json") && members.contains_key("candidate_manifest.json") =>
            (data, ModPackageKind::BeichenCapabilityProtocol, "protocol_id", "protocol_name", "handbooks/beichen_capability_protocol_install.md"),
        _ => return Err(INVALID),
    };
    let meta: Value = serde_json::from_slice(metadata).map_err(|_| INVALID)?;
    if kind == ModPackageKind::ConversationPlugin && meta["schema_id"] != "yichen.llm_workbench.plugin.v1" { return Err(INVALID); }
    let text = |field: &str| meta.get(field).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned).ok_or(INVALID);
    let zip_sha256 = sha(raw);
    let pending = ModPendingInstallRecord {
        pending_id: format!("archive.{zip_sha256}"), zip_reference_id: format!("archive.zip.{zip_sha256}"),
        package: yichen_contracts::ModPackageManifest {
            schema_version: yichen_contracts::MOD_REPOSITORY_SCHEMA_VERSION, package_id: text(id_field)?,
            package_kind: kind, display_name: text(title_field)?, version_label: text("version")?,
            description: "本机 ZIP 候选，尚未完成原宿主审查与登记。".into(), zip_sha256,
            zip_size_bytes: raw.len() as u64, install_handbook_ref: handbook.into(),
        },
        status: ModPendingInstallStatus::NeedsLlmReview, imported_at_unix_ms: now, llm_install_notes: None,
    };
    pending.validate().map_err(|_| INVALID)?;
    Ok(pending)
}

/// Declarative labels for a portable preview, not the plugin owner's admission.
pub(crate) fn distribution_plugin_source(raw: &[u8]) -> Result<yichen_mod_store::distribution::DistributionSource, &'static str> {
    use std::collections::BTreeSet;
    use yichen_mod_store::distribution::{DistributionKind, DistributionSource};
    #[derive(Deserialize)]
    struct Manifest {
        files: Vec<String>,
        #[serde(default)] skills: Vec<String>,
        #[serde(default)] pages: Vec<Page>,
        page: Option<String>,
        interactive_page: Option<String>,
        #[serde(default)] dependencies: Vec<Dependency>,
    }
    #[derive(Deserialize)]
    struct Page { page_id: String, slot: String, presentation: Presentation }
    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Presentation { Declarative { asset: String }, Component { component_id: String } }
    #[derive(Deserialize)]
    struct Dependency { kind: String, ref_id: String }

    let members = read_archive_members(raw)?;
    let record = classify_members(raw, &members, 1)?.package;
    if record.package_kind != ModPackageKind::ConversationPlugin { return Err(INVALID); }
    let manifest_bytes = members.get("yichen-plugin.json").ok_or(INVALID)?;
    if manifest_bytes.len() > 64 * 1024 { return Err(INVALID); }
    let manifest: Manifest = serde_json::from_slice(manifest_bytes).map_err(|_| INVALID)?;
    let declared: BTreeSet<_> = manifest.files.iter().map(String::as_str).collect();
    if declared.len() != manifest.files.len() || members.len() != declared.len() + 1
        || declared.contains("yichen-plugin.json") || declared.iter().any(|name| !members.contains_key(*name))
        || manifest.skills.len() > 32 || manifest.skills.iter().any(|name| !declared.contains(name.as_str()))
        || manifest.pages.len() > 16 || manifest.dependencies.len() > 32 { return Err(INVALID); }
    let mut components: BTreeSet<String> = manifest.dependencies.into_iter()
        .filter(|field| field.kind == "component").map(|field| field.ref_id).collect();
    let mut windows = Vec::new();
    for page in manifest.pages {
        if !matches!(page.slot.as_str(), "workbench_plugin" | "external_channel_control" | "plugin_settings") { return Err(INVALID); }
        match page.presentation {
            Presentation::Component { component_id } if page.slot == "workbench_plugin" => { components.insert(component_id); }
            Presentation::Declarative { asset } if declared.contains(asset.as_str()) => {}
            _ => return Err(INVALID),
        }
        windows.push(format!("{}: {}", page.slot, page.page_id));
    }
    match (manifest.page.as_deref(), manifest.interactive_page.as_deref()) {
        (None, None) => {}
        (Some(asset), None) if windows.is_empty() && declared.contains(asset)
            && matches!(asset.to_ascii_lowercase().rsplit_once('.'), Some((_, "html" | "htm"))) =>
            windows.push("workbench_plugin: legacy".into()),
        (None, Some(asset)) if windows.is_empty() && declared.contains(asset)
            && asset.to_ascii_lowercase().ends_with(".json") =>
            windows.push("workbench_plugin: legacy".into()),
        _ => return Err(INVALID),
    }
    Ok(DistributionSource { kind: DistributionKind::ConversationPlugin, package_id: record.package_id,
        version: record.version_label, display_name: record.display_name, components: components.into_iter().collect(),
        windows, declared_skills: manifest.skills })
}

fn binary_image(path: &str, bytes: &[u8]) -> bool {
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

fn owner(scope: &AuthenticatedInterconnectScope) -> RuntimeOwnerIdentity {
    RuntimeOwnerIdentity { person_id: scope.native.owner_person_id.clone(), workspace_id: scope.native.personal_workspace_id.clone() }
}

fn store_error(error: yichen_mod_store::ModStoreError) -> &'static str {
    use yichen_mod_store::ModStoreErrorKind as Kind;
    match error.kind() { Kind::EffectUncertain => UNKNOWN, Kind::IntegrityMismatch | Kind::InvalidInput => INVALID, _ => UNAVAILABLE }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchiveDeliveryCommand {
    pending_id: String,
    review_id: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ArchiveReviewSummary {
    binding: OwnedArchiveBinding,
    review_id: String,
    result_summary: Option<String>,
    accepted_ack_stored: bool,
}

impl From<OwnedArchiveReview> for ArchiveReviewSummary {
    fn from(value: OwnedArchiveReview) -> Self {
        Self { binding: value.binding, review_id: value.material.review_id,
            result_summary: value.material.original_report["result_summary"].as_str().map(str::to_owned),
            accepted_ack_stored: value.accepted_ack_stored }
    }
}

#[derive(Serialize)]
pub(crate) struct ArchiveDeliveryView {
    state: &'static str,
    reviews: Vec<ArchiveReviewSummary>,
    receipt: Option<OwnedArchiveReceipt>,
}

async fn native_command(app: AppHandle, caller: Webview, request: CommandEnvelope<ArchiveDeliveryCommand>, operation: &'static str,
    confirm: bool) -> Result<CommandResponseEnvelope<ArchiveDeliveryView>, &'static str> {
    if !crate::ipc_caller::is_main_renderer(&caller) || request.command != operation || request.validate().is_err()
        || confirm != request.payload.review_id.is_some() {
        return Err(INVALID);
    }
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&scope)?;
        let store: Arc<PostgresModStore> = app.state::<crate::postgres::DesktopPostgresState>()
            .mod_store_for_workspace(scope.profile.workspace_database_key())?;
        let result = deliver(&app, &scope, &store, request.payload, confirm)?;
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(request.trace, request.command_id, result).map_err(|_| UNAVAILABLE)
    }).await.map_err(|_| UNAVAILABLE)?
}

fn deliver(app: &AppHandle, scope: &AuthenticatedInterconnectScope, store: &PostgresModStore,
    input: ArchiveDeliveryCommand, confirm: bool) -> Result<ArchiveDeliveryView, &'static str> {
    let owner = owner(scope);
    if let Some((start, previous)) = store.owned_archive_delivery(&owner, &input.pending_id).map_err(store_error)? {
        let receipt = match previous {
            Some(value) => Some(value),
            None => {
                let review = store.owned_archive_review(&owner, &input.pending_id, &start.review_id).map_err(store_error)?;
                let observed = match review.binding.package_kind {
                    ModPackageKind::ConversationPlugin => read_plugin_archive_receipt(app, scope, &start.delivery_id),
                    ModPackageKind::BeichenCapabilityProtocol => sequence::receipt(app, scope, &start.delivery_id),
                    _ => Err(INVALID),
                }.map_err(|_| UNKNOWN)?;
                if let Some(receipt) = &observed {
                    store.complete_owned_archive_delivery(&owner, &start, receipt, ipc::unix_time_ms()?).map_err(store_error)?;
                }
                observed
            }
        };
        return Ok(ArchiveDeliveryView { state: if receipt.is_some() { "registered" } else { "unknown" }, reviews: Vec::new(), receipt });
    }
    if !confirm {
        if input.review_id.is_some() { return Err(INVALID); }
        let reviews = store.owned_archive_reviews(&owner, &input.pending_id).map_err(store_error)?;
        return Ok(ArchiveDeliveryView { state: "review", reviews: reviews.into_iter().map(Into::into).collect(), receipt: None });
    }
    let review = store.owned_archive_review(&owner, &input.pending_id, &input.review_id.ok_or(INVALID)?).map_err(store_error)?;
    if !review.accepted_ack_stored { return Err("mod_store.archive_review_required"); }
    let pending = store.pending_install_record(&input.pending_id).map_err(store_error)?;
    if pending.status != ModPendingInstallStatus::AwaitingUserConfirmation { return Err(INVALID); }
    let label = if review.binding.package_kind == ModPackageKind::ConversationPlugin { "对话插件（初始停用）" }
        else { "北辰序轨（不授予新的执行权限）" };
    let confirmed = app.dialog().message(format!("{}\n{} · {}\nZIP：{}\n内容：{}\n审阅：{}\n\n确认按以上原始审阅登记这个本机副本？",
        label, review.binding.package_id, review.binding.version, review.binding.zip_sha256, review.binding.owner_content_sha256,
        review.material.review_id)).title("批准仓库本机交付").kind(MessageDialogKind::Warning).buttons(MessageDialogButtons::YesNo).blocking_show();
    if !confirmed { return Ok(ArchiveDeliveryView { state: "cancelled", reviews: Vec::new(), receipt: None }); }
    app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
    let captured = capture(app, scope, store, &pending)?;
    if captured.binding() != review.binding { return Err(INVALID); }
    let start = store.begin_owned_archive_delivery(&owner, &review.binding, &review.material.review_id,
        &ipc::random_hex(16)?, ipc::unix_time_ms()?).map_err(store_error)?;
    let receipt = captured.commit(app, scope, &start).map_err(|_| UNKNOWN)?;
    app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
    store.complete_owned_archive_delivery(&owner, &start, &receipt, ipc::unix_time_ms()?).map_err(store_error)?;
    Ok(ArchiveDeliveryView { state: "registered", reviews: Vec::new(), receipt: Some(receipt) })
}

#[tauri::command]
pub(crate) async fn mod_store_owned_archive_status(app: AppHandle, caller: Webview, request: CommandEnvelope<ArchiveDeliveryCommand>)
    -> Result<CommandResponseEnvelope<ArchiveDeliveryView>, &'static str> {
    native_command(app, caller, request, "mod_store.owned_archive.status", false).await
}

#[tauri::command]
pub(crate) async fn mod_store_owned_archive_deliver(app: AppHandle, caller: Webview, request: CommandEnvelope<ArchiveDeliveryCommand>)
    -> Result<CommandResponseEnvelope<ArchiveDeliveryView>, &'static str> {
    native_command(app, caller, request, "mod_store.owned_archive.deliver", true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn archive_review_coverage_reads_original_intervals_without_projecting_names_or_bytes() {
        let members = BTreeMap::from([
            ("a.json".into(), b"one".to_vec()), ("b.json".into(), b"two".to_vec()),
            ("empty.txt".into(), Vec::new()),
            ("image.gif".into(), b"GIF89a".to_vec()),
        ]);
        let mut intervals = ReviewCoverage::default();
        intervals.record(ReviewMaterial::Member("a.json"), 0, 3).unwrap();
        intervals.record(ReviewMaterial::Member("b.json"), 1, 3).unwrap();
        let partial = ArchiveMaterialCoverage::observe(&members, 3, &intervals);
        assert_eq!(serde_json::to_value(&partial).unwrap(), json!({
            "text_members_required":3,"text_members_covered":1,"handbook_covered":false}));
        assert!(!partial.complete());
        intervals.record(ReviewMaterial::Member("b.json"), 0, 1).unwrap();
        assert!(!ArchiveMaterialCoverage::observe(&members, 3, &intervals).complete());
        intervals.record(ReviewMaterial::Handbook, 0, 3).unwrap();
        assert!(!ArchiveMaterialCoverage::observe(&members, 3, &intervals).complete());
        intervals.record(ReviewMaterial::Member("empty.txt"), 0, 0).unwrap();
        assert!(ArchiveMaterialCoverage::observe(&members, 3, &intervals).complete());
    }

    fn zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            writer.start_file(*name, SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)).unwrap();
            writer.write_all(data.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn distribution_legacy_window_requires_one_declared_page_of_the_expected_type() {
        let describe = |page: Value, interactive_page: Value| {
            let manifest = json!({
                "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "user.notes",
                "version": "1", "display_name": "Notes", "files": ["page.HTML", "form.json"],
                "page": page, "interactive_page": interactive_page,
            }).to_string();
            distribution_plugin_source(&zip(&[("yichen-plugin.json", &manifest), ("page.HTML", "<p>Notes</p>"), ("form.json", "{}")]))
        };
        for (page, interactive_page) in [(json!("page.HTML"), Value::Null), (Value::Null, json!("form.json"))] {
            assert_eq!(describe(page, interactive_page).unwrap().windows, ["workbench_plugin: legacy"]);
        }
        assert_eq!(describe(json!("page.HTML"), json!("form.json")).unwrap_err(), INVALID);
        assert_eq!(describe(json!("missing.html"), Value::Null).unwrap_err(), INVALID);
        assert_eq!(describe(json!("form.json"), Value::Null).unwrap_err(), INVALID);
        assert_eq!(describe(Value::Null, json!("page.HTML")).unwrap_err(), INVALID);
    }

    #[test]
    fn warehouse_local_zip_only_stages_owned_kinds_and_pins_exact_bytes() {
        let plugin = r#"{"schema_id":"yichen.llm_workbench.plugin.v1","plugin_id":"user.notes","version":"1","display_name":"Notes"}"#;
        let raw = zip(&[("yichen-plugin.json", plugin)]);
        let first = classify_picked_archive(&raw, 10).unwrap();
        let second = classify_picked_archive(&raw, 11).unwrap();
        assert_eq!(first.pending_id, second.pending_id);
        assert_eq!(first.package.package_kind, ModPackageKind::ConversationPlugin);
        assert_eq!(first.status, ModPendingInstallStatus::NeedsLlmReview);
        let seq = r#"{"protocol_id":"user.recipe","version":"1","protocol_name":"Recipe"}"#;
        assert_eq!(classify_picked_archive(&zip(&[("protocol.json", seq), ("portable_manifest.json", "{}"),
            ("candidate_manifest.json", "{}")]), 10).unwrap().package.package_kind, ModPackageKind::BeichenCapabilityProtocol);
        assert!(classify_picked_archive(&zip(&[("yichen-plugin.json", plugin), ("protocol.json", seq)]), 10).is_err());
        assert!(classify_picked_archive(&zip(&[("yichen-plugin.json", plugin), ("YICHEN-PLUGIN.JSON", "{}")] ), 10).is_err());
    }
}
