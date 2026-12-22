use super::{DesktopUpdateState, UpdateOwner, exact_context, owner_session, verify_caller};
use crate::{auth::DesktopIdentityState, desktop_instance::DesktopDataRootWriterLease, ipc};
use chrono::{DateTime, Local, Utc};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Webview};
use yichen_maintenance::upgrade_backups::{self, BackupProtection, BackupRow};

const BUSY: &str = "maintenance.backup_delete_busy";
const EXPIRED: &str = "maintenance.backup_delete_confirmation_expired";
const CHANGED: &str = "maintenance.backup_delete_evidence_changed";
const LIST_LIFETIME: Duration = Duration::from_secs(600);

pub(super) struct Listing {
    owner: UpdateOwner,
    source: String,
    id: String,
    listed: Instant,
    choices: Vec<BackupRow>,
}

impl Listing {
    fn selected(&self, owner: &UpdateOwner, source: &str, id: &str, backup: &str) -> Result<&BackupRow, &'static str> {
        if self.owner != *owner || self.source != source || self.id != id || self.listed.elapsed() >= LIST_LIFETIME {
            return Err(EXPIRED);
        }
        self.choices.iter().find(|row| row.protection == BackupProtection::Deletable
            && row.backup_id.as_deref() == Some(backup)).ok_or(EXPIRED)
    }
}

pub(super) fn list(app: &AppHandle, owner: &UpdateOwner, state: &DesktopUpdateState) -> Result<Value, String> {
    let mut slot = state.backups.try_lock().map_err(|_| BUSY)?;
    *slot = None;
    let context = exact_context(app)?;
    let catalog = upgrade_backups::list(&context)?;
    let id = ipc::random_hex(16)?;
    if owner_session(app)? != *owner { return Err(EXPIRED.into()); }
    let result = json!({ "listing_id": id, "rows": catalog.rows });
    *slot = Some(Listing {
        owner: owner.clone(), source: context.build_id, id, listed: Instant::now(),
        choices: catalog.rows.into_iter().filter(|row| row.backup_id.is_some()).collect(),
    });
    Ok(result)
}

fn confirmation_text(selected: &BackupRow, preview: &BackupRow) -> Result<String, &'static str> {
    if selected.protection != BackupProtection::Deletable || preview.protection != BackupProtection::Deletable
        || selected.backup_id.is_none() || selected.backup_id != preview.backup_id
        || selected.version != preview.version || selected.created_at_ms != preview.created_at_ms
        || selected.size_bytes.is_some() && selected.size_bytes != preview.size_bytes {
        return Err(CHANGED);
    }
    let version = preview.version.as_deref().ok_or(CHANGED)?;
    let when = preview.created_at_ms.and_then(|value| i64::try_from(value).ok())
        .and_then(DateTime::<Utc>::from_timestamp_millis).ok_or(CHANGED)?.with_timezone(&Local);
    let bytes = preview.size_bytes.ok_or(CHANGED)?;
    Ok(format!(
        "永久删除升级前的数据备份？\n\n原版本：{version}\n备份时间：{}\n数据大小：{bytes} 字节\n\n此操作影响这份安装下的所有本机账号。点击“确定”会永久删除这份备份，不放入回收站，所有账号都无法再用它恢复。当前数据和最近的恢复点会保留。",
        when.format("%Y-%m-%d %H:%M:%S")
    ))
}

fn confirm_removal(app: &AppHandle, message: &str) -> Result<bool, &'static str> {
    #[cfg(windows)]
    {
        let parent = crate::lifecycle::main_window(app)?.hwnd().map_err(|_| EXPIRED)?;
        yichen_webview_native::save_dialog::confirm_backup_removal(parent.0 as isize, message).ok_or(EXPIRED)
    }
    #[cfg(not(windows))]
    { let _ = (app, message); Err("maintenance.automatic_backup_platform_unsupported") }
}

pub(super) fn remove(app: &AppHandle, webview: &Webview, owner: &UpdateOwner, state: &DesktopUpdateState,
    listing_id: &str, backup_id: &str) -> Result<Value, String> {
    // No caller-provided path, owner or confirmation flag. A list is consumed even
    // on cancel or an ambiguous outcome; the native permit never crosses IPC.
    let mut slot = state.backups.try_lock().map_err(|_| BUSY)?;
    let _offer = state.offer.try_lock().map_err(|_| BUSY)?;
    let context = exact_context(app)?;
    let listing = slot.take().ok_or(EXPIRED)?;
    let selected = listing.selected(owner, &context.build_id, listing_id, backup_id)?;
    let writer = app.try_state::<DesktopDataRootWriterLease>().ok_or("maintenance.backup_delete_protected")?;
    let preview = upgrade_backups::preview(&context, backup_id)?;
    let message = confirmation_text(selected, &preview.row)?;
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity.authenticated_interconnect_scope()?.ok_or(EXPIRED)?;
    if scope.native.owner_person_id != owner.person || scope.epoch != owner.epoch { return Err(EXPIRED.into()); }
    let recheck = || -> Result<(), String> {
        verify_caller(webview)?;
        identity.check_interconnect_scope(&scope).map_err(|_| EXPIRED.into())
    };
    recheck()?;
    if !confirm_removal(app, &message)? {
        return Ok(json!({"status": "cancelled"}));
    }
    recheck()?;
    let receipt = upgrade_backups::delete(&context, &writer, preview.permit, || {
        verify_caller(webview)?;
        identity.enter_interconnect_commit(&scope).map_err(|_| EXPIRED.to_owned())
    })?;
    Ok(json!({"status": "deleted", "receipt": receipt}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> BackupRow {
        BackupRow { backup_id: Some("b".repeat(32)), version: Some("0.2.4".into()), created_at_ms: Some(1_800_000_000_000),
            size_bytes: Some(4096), protection: BackupProtection::Deletable }
    }

    #[test]
    fn backup_commands_do_not_accept_paths_identity_or_a_renderer_confirmation() {
        use super::super::UpdateOperation;
        for command in [
            json!({"operation":"backup_list"}),
            json!({"operation":"backup_delete", "listing_id":"a".repeat(32), "backup_id":"b".repeat(32)}),
        ] {
            assert!(serde_json::from_value::<UpdateOperation>(command.clone()).is_ok());
            for key in ["path", "installation_root", "backup_root", "owner", "confirmed", "permit"] {
                let mut invalid = command.clone();
                invalid[key] = json!(true);
                assert!(serde_json::from_value::<UpdateOperation>(invalid).is_err());
            }
        }
    }

    #[test]
    fn backup_choices_are_bound_to_the_list_login_build_and_exact_row() {
        let owner = UpdateOwner { person: "a".into(), epoch: "first".into() };
        let id = "b".repeat(32);
        let mut listing = Listing { owner: owner.clone(), source: "target".into(), id: "list".into(),
            listed: Instant::now(), choices: vec![row()] };
        let changed = UpdateOwner { epoch: "second".into(), ..owner.clone() };
        assert!(listing.selected(&changed, "target", "list", &id).is_err());
        assert!(listing.selected(&owner, "other", "list", &id).is_err());
        assert!(listing.selected(&owner, "target", "old", &id).is_err());
        assert!(listing.selected(&owner, "target", "list", "../old-data").is_err());
        let selected = listing.selected(&owner, "target", "list", &id).unwrap();
        let prompt = confirmation_text(selected, &row()).unwrap();
        assert!(prompt.contains("4096 字节") && prompt.contains("所有本机账号") && prompt.contains("永久删除"));
        #[cfg(windows)]
        assert_eq!(yichen_webview_native::save_dialog::confirm_backup_removal(0, &prompt), None);
        for invalid in [
            BackupRow { protection: BackupProtection::LatestRecoveryPoint, ..row() },
            BackupRow { size_bytes: Some(2048), ..row() },
            BackupRow { created_at_ms: None, ..row() },
            BackupRow { version: Some("0.2.3".into()), ..row() },
        ] {
            assert!(confirmation_text(selected, &invalid).is_err());
        }
        listing.listed -= LIST_LIFETIME;
        assert!(listing.selected(&owner, "target", "list", &id).is_err());
    }
}
