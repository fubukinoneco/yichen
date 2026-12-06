//! Local, non-activating distribution. An outer navigation file may describe
//! only the original ZIP; it cannot select a path, installer, or effect.
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Webview};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, ModPackageKind};
use yichen_mod_store::distribution::{self as codec, DistributionKind, DistributionNavigation, DistributionSource};

use super::{CapturedInstallationHost, local_installation_command, store_error, valid_ref, zip_input};
use crate::auth::DesktopIdentityState;
use crate::component_package_install::{DesktopComponentPackageInstallState, verify_runtime_zip};
use crate::desktop_instance::DesktopDataRootWriterLease;
use crate::mod_store_owned_archive::{distribution_plugin_source, stage_picked_archive};

const INVALID: &str = "mod_store.distribution_invalid";
const CHANGED: &str = "mod_store.distribution_source_changed";
const BUSY: &str = "mod_store.distribution_busy";
static PICKER: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportRequest { contract_version: u16 }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportRequest {
    contract_version: u16,
    pending_id: String,
    expected_zip_sha256: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum DistributionResult {
    Cancelled,
    Saved { name: String, original_sha256: String },
    Candidate { pending_id: String, name: String, original_sha256: String },
}

fn describe_original(kind: DistributionKind, bytes: &[u8]) -> Result<DistributionSource, &'static str> {
    match kind {
        DistributionKind::ConversationPlugin => distribution_plugin_source(bytes),
        DistributionKind::Component => {
            let checked = verify_runtime_zip(bytes)?;
            let package = checked.author_package();
            let author = package.author_manifest();
            Ok(DistributionSource {
                kind, package_id: package.descriptor().package_id.clone(),
                display_name: author.display_name.clone(), version: author.component_version.clone(),
                components: vec![author.component_id.clone()],
                windows: author.content.surfaces.iter().map(|item| item.surface_id.clone()).collect(),
                declared_skills: Vec::new(),
            })
        }
    }
}

fn checked_original(raw: &[u8]) -> Result<(DistributionNavigation, Vec<u8>), &'static str> {
    let (nav, bytes) = codec::decode(raw)?;
    if describe_original(nav.source.kind, &bytes)? != nav.source { return Err(CHANGED); }
    Ok((nav, bytes))
}

fn original_export(host: &CapturedInstallationHost, input: &ExportRequest) -> Result<(DistributionSource, Arc<[u8]>), &'static str> {
    if !valid_ref(&input.pending_id, 128) || input.expected_zip_sha256.len() != 64
        || !input.expected_zip_sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) { return Err(INVALID); }
    let store = &host.original_store;
    let record = store.pending_install_record(&input.pending_id).map_err(store_error)?.package;
    if record.zip_sha256 != input.expected_zip_sha256 { return Err(CHANGED); }
    let (kind, bytes): (_, Arc<[u8]>) = match record.package_kind {
        ModPackageKind::Component => {
            let raw = match store.runtime_pending_snapshot(&host.owner(), &input.pending_id) {
                Ok(snapshot) => snapshot.zip_bytes,
                Err(error) if error.kind() == yichen_mod_store::ModStoreErrorKind::NotFound =>
                    store.pending_repository_zip(&input.pending_id).map_err(store_error)?.into(),
                Err(error) => return Err(store_error(error)),
            };
            (DistributionKind::Component, raw)
        }
        ModPackageKind::ConversationPlugin => (DistributionKind::ConversationPlugin,
            store.pending_owned_archive_zip(&host.owner(), &input.pending_id).map_err(store_error)?.into()),
        _ => return Err(INVALID),
    };
    use sha2::{Digest, Sha256};
    if record.zip_size_bytes != bytes.len() as u64 || format!("{:x}", Sha256::digest(bytes.as_ref())) != record.zip_sha256 { return Err(CHANGED); }
    let source = describe_original(kind, &bytes)?;
    if source.package_id != record.package_id || source.version != record.version_label { return Err(CHANGED); }
    Ok((source, bytes))
}

fn preview_text(nav: &DistributionNavigation) -> String {
    fn listed(items: &[String]) -> String {
        if items.is_empty() { "无".into() } else { items.join("、") }
    }
    let item = &nav.source;
    let kind = match item.kind { DistributionKind::Component => "组件", DistributionKind::ConversationPlugin => "对话插件" };
    format!("{} · {}\n类型：{}\n包标识：{}\n声明的组件：{}\n声明的窗口：{}\n包内 Skill 材料：{}\n附带的项目目录：无\n聊天记录：无\n原包 SHA-256：{}\n\n仅加入本机仓库待审，不安装，不启用，不绑定目录。",
        item.display_name, item.version, kind, item.package_id, listed(&item.components), listed(&item.windows),
        listed(&item.declared_skills), nav.original_sha256)
}

#[tauri::command]
pub(crate) async fn mod_store_distribution_import(app: AppHandle, caller: Webview, request: CommandEnvelope<ImportRequest>)
    -> Result<CommandResponseEnvelope<DistributionResult>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(app, caller, request, "mod_store.distribution.import", version, |app, _, host, _| {
        let _picker = PICKER.try_lock().map_err(|_| BUSY)?;
        let Some(raw) = zip_input::pick_archive_bytes(app, host, "导入易辰分发 ZIP",
            "modstore.distribution.import", codec::MAX_DISTRIBUTION_BYTES as u64)? else { return Ok(DistributionResult::Cancelled); };
        let (nav, inner) = checked_original(&raw)?;
        drop(raw);
        host.require_current(app)?;
        if !app.dialog().message(preview_text(&nav)).title("分发包预览").kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::YesNo).blocking_show() { return Ok(DistributionResult::Cancelled); }
        host.require_current(app)?;
        let pending_id = match nav.source.kind {
            DistributionKind::Component => app.state::<DesktopComponentPackageInstallState>()
                .import_zip(&app.state::<DesktopIdentityState>(), &host.scope, &app.state::<DesktopDataRootWriterLease>(),
                    &host.original_store, &format!("distribution:{}", nav.original_sha256), &inner)?.pending_id,
            DistributionKind::ConversationPlugin =>
                stage_picked_archive(&host.original_store, &host.scope, &inner)?.pending_id,
        };
        Ok(DistributionResult::Candidate { pending_id, name: nav.source.display_name, original_sha256: nav.original_sha256 })
    }).await
}

#[tauri::command]
pub(crate) async fn mod_store_distribution_export(app: AppHandle, caller: Webview, request: CommandEnvelope<ExportRequest>)
    -> Result<CommandResponseEnvelope<DistributionResult>, &'static str> {
    let version = request.payload.contract_version;
    local_installation_command(app, caller, request, "mod_store.distribution.export", version, |app, _, host, input| {
        let _picker = PICKER.try_lock().map_err(|_| BUSY)?;
        let (source, raw) = original_export(host, &input)?;
        let bytes = codec::encode(source, &raw)?;
        drop(raw);
        host.require_current(app)?;
        let Some(selected) = app.dialog().file().set_title("导出易辰分发 ZIP（仅新建）")
            .add_filter("ZIP", &["zip"]).set_file_name(format!("yichen-{}.zip", &input.expected_zip_sha256[..12]))
            .blocking_save_file() else { return Ok(DistributionResult::Cancelled); };
        host.require_current(app)?;
        let target = selected.into_path().map_err(|_| INVALID)?;
        let name = publish_new(app, host, &target, &bytes)?;
        Ok(DistributionResult::Saved { name, original_sha256: input.expected_zip_sha256 })
    }).await
}

#[cfg(windows)]
fn publish_new(app: &AppHandle, host: &CapturedInstallationHost, target: &std::path::Path, bytes: &[u8]) -> Result<String, &'static str> {
    use std::{ffi::OsStr, path::{Component, Prefix}};
    use yichen_file_native::{NativeDirectory, NativeError, validate_new_name};
    const TARGET: &str = "mod_store.distribution_target_unavailable";
    const UNKNOWN: &str = "mod_store.distribution_publication_unknown";
    let Some(Component::Prefix(prefix)) = target.components().next() else { return Err(TARGET); };
    let name = target.file_name().and_then(OsStr::to_str).ok_or(TARGET)?;
    if !target.is_absolute() || !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        || !target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip")) || validate_new_name(name).is_err()
        || name.contains('~') { return Err(TARGET); }
    let parent = NativeDirectory::open_trusted(target.parent().ok_or(TARGET)?).map_err(|_| TARGET)?;
    if !matches!(parent.open_file(OsStr::new(name), false), Err(NativeError::NotFound)) { return Err(TARGET); }
    let temp = format!(".yichen-distribution-{}.tmp", crate::ipc::random_hex(16)?);
    let mut file = parent.create_file(&temp).map_err(|_| TARGET)?;
    let result = (|| {
        for (i, chunk) in bytes.chunks(1_048_576).enumerate() {
            host.require_current(app)?;
            file.write_range((i * 1_048_576) as u64, chunk).map_err(|_| TARGET)?;
        }
        file.sync().map_err(|_| TARGET)?;
        let sealed = file.snapshot().map_err(|_| TARGET)?;
        if sealed.length != bytes.len() as u64 { return Err(TARGET); }
        for (i, chunk) in bytes.chunks(1_048_576).enumerate() {
            if file.read_range(sealed, (i * 1_048_576) as u64, chunk.len() as u32).map_err(|_| TARGET)? != chunk { return Err(TARGET); }
        }
        // Publish by the same handle while the native actor is current.
        app.state::<DesktopIdentityState>().with_current_interconnect_scope(&host.scope, |_| {
            file.rename_to(&parent, name).map_err(|error| match error {
                NativeError::EffectUncertain => UNKNOWN, _ => TARGET,
            })?;
            Ok(name.to_owned())
        })
    })();
    if result.is_err() && result != Err(UNKNOWN) {
        let owned = file.snapshot().map_err(|_| UNKNOWN)?;
        drop(file);
        parent.remove_owned_child(OsStr::new(&temp), owned).map_err(|_| UNKNOWN)?;
    }
    result
}

#[cfg(not(windows))]
fn publish_new(_: &AppHandle, _: &CapturedInstallationHost, _: &std::path::Path, _: &[u8]) -> Result<String, &'static str> {
    Err("mod_store.distribution_platform_unsupported")
}

#[cfg(all(test, windows))]
#[path = "mod_store_distribution_headless_tests.rs"]
mod headless_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    #[test]
    fn distribution_checks_the_original_plugin_not_the_navigation_claims() {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [
            ("yichen-plugin.json", include_bytes!("../../../../tools/verify/fixtures/round2-installed/plugins/workbench/yichen-plugin.json").as_slice()),
            ("page.json", include_bytes!("../../../../tools/verify/fixtures/round2-installed/plugins/workbench/page.json").as_slice()),
        ] {
            zip.start_file(name, SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let inner = zip.finish().unwrap().into_inner();
        let mut source = describe_original(DistributionKind::ConversationPlugin, &inner).unwrap();
        assert_eq!(source.windows.len(), 1);
        let outer = codec::encode(source.clone(), &inner).unwrap();
        let (checked, original) = checked_original(&outer).unwrap();
        assert_eq!(checked.source, source);
        assert_eq!(original, inner);
        source.windows.clear();
        assert!(checked_original(&codec::encode(source.clone(), &inner).unwrap()).is_err());
        source.kind = DistributionKind::Component;
        assert!(checked_original(&codec::encode(source, &inner).unwrap()).is_err());
    }
}
