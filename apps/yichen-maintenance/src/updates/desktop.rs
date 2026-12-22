//! Detached desktop workflow. The signed package and maintenance transaction still own all writes.
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::Path;

use yichen_file_native::NativeDirectory;

use crate::installer_upgrade::progress;
use crate::managed::ManagedContext;
use crate::repair::{RepairPrompt, RepairPromptKind};
use crate::{BackupRetentionApproval, MaintenanceResult, PriorBackupRetirement, tree};
use super::{github, package};

mod dialog;
mod proof;
use dialog::{Dialog, Message, Reply};
use proof::{Applied, Expected, Original, Selection};

pub(super) const COMMAND: &str = "update-online-desktop";
pub(super) const READY_ENV: &str = "YICHEN_DESKTOP_UPDATE_READY";
pub(super) const READY_BYTES: &[u8] = b"YiChen.desktop-upgrade.ready.v1\n";
pub(super) const PERMIT_BYTES: &[u8] = b"YiChen.desktop-upgrade.go.v1\n";
const CANCEL: &str = "取消升级";
const RESTART: &str = "重启易辰";
const CLOSE: &str = "关闭";
const MODEL_REPAIR_ENTRY: &str = "升级未恢复内置模型。如有需要，重启后可在「设置 → 版本管理 → 检查当前版本修复」单独核对。";

pub fn recognizes(args: &[OsString]) -> bool {
    args.first().is_some_and(|value| value == COMMAND)
}

pub fn run_cli(args: &[OsString]) -> i32 {
    match run(args) {
        Ok(()) => 0,
        Err(error) => { eprintln!("{error}"); 2 }
    }
}

fn ready_name(value: &OsStr) -> MaintenanceResult<&str> {
    let value = value.to_str().ok_or("maintenance.update.desktop_handoff_invalid")?;
    if !value.strip_prefix("desktop-ready-").and_then(|tail| tail.strip_suffix(".txt"))
        .is_some_and(|id| crate::manifest::lower_hex(id, 32)) {
        return Err("maintenance.update.desktop_handoff_invalid".into());
    }
    Ok(value)
}

fn run(args: &[OsString]) -> MaintenanceResult<()> {
    let [_, installation, version, target, offer_id, operation] = args else { return Err("maintenance.update.desktop_arguments_invalid".into()); };
    let version = version.to_str().filter(|value| value.len() <= 128 && semver::Version::parse(value).is_ok())
        .ok_or("maintenance.update.desktop_arguments_invalid")?;
    let target = target.to_str().filter(|value| crate::manifest::lower_hex(value, 64))
        .ok_or("maintenance.update.desktop_arguments_invalid")?;
    let offer_id = offer_id.to_str().filter(|value| crate::manifest::lower_hex(value, 64))
        .ok_or("maintenance.update.desktop_arguments_invalid")?;
    let repair = match operation.to_str() {
        Some("repair") => true,
        Some("upgrade") => false,
        _ => return Err("maintenance.update.desktop_arguments_invalid".into()),
    };
    let receipt = std::env::var_os(READY_ENV).ok_or("maintenance.update.desktop_handoff_invalid")?;
    let receipt = ready_name(&receipt)?;
    let executable = std::env::current_exe().map_err(|_| "maintenance.update.helper_path_unavailable")?;
    let helper = tree::canonical_root(executable.parent().ok_or("maintenance.update.helper_path_unavailable")?)?;
    let working = std::env::current_dir().map_err(|_| "maintenance.update.desktop_handoff_invalid")?;
    if tree::canonical_root(&working)? != helper || !matches!(helper.join(receipt).symlink_metadata(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
        return Err("maintenance.update.desktop_handoff_invalid".into());
    }
    let context = ManagedContext::open(Path::new(installation))?;
    if (target == context.build_id) != repair || (version == context.version) != repair {
        return Err("maintenance.update.offer_changed".into());
    }
    crate::managed::cli::require_independent_update_helper(&context, &executable)?;
    let original = if repair { None } else { Some(Original::capture(&context)?) };
    let dialog = Dialog::open()?;
    publish_ready(&helper, receipt)?;
    require_parent_permit(std::io::stdin().lock())?;

    let queue = dialog.progress_sink();
    let _progress = progress::observe_stages(move |stage| {
        let (title, detail) = if repair {
            let title = match stage {
                "checking_builtin_models" => "正在核对内置模型",
                "restoring_builtin_models" => "正在恢复所选内置模型",
                "downloading_update" => "正在获取待修复的文件",
                _ => "正在核对框架程序",
            };
            (title, "请保持此窗口打开，勿手动启动易辰。")
        } else { stage_text(stage) };
        let _ = queue.try_send(Message::Progress { title, detail });
    });
    progress::stage("checking_update_offer");
    if repair {
        let mut advertised_models = false;
        let mut approved_models = false;
        let result = match github::run_online_repair(&context, Some(offer_id), |prompt| {
            advertised_models |= prompt.kind == RepairPromptKind::CheckBuiltinModels;
            let apply_models = prompt.kind == RepairPromptKind::ApplyBuiltinModels;
            let (message, action) = repair_message(prompt);
            let approved = dialog.ask(message, action)?;
            approved_models |= apply_models && approved;
            Ok(approved)
        }) {
            Ok(true) => ResultView { title: "当前版本的框架程序已校验",
                detail: repair_complete_detail(advertised_models, approved_models), restart: None },
            Ok(false) => ResultView { title: "已取消修复", detail: "本次没有应用修复。".into(), restart: None },
            Err(error) if error.starts_with("maintenance.repair.framework_complete_model_repair_failed:") => {
                let mut detail = "框架程序已按清单校验。未能确认内置模型核对或恢复完成，请保留诊断，不要反复执行。".into();
                diagnostics(&mut detail, error.split_once(':').map(|(_, cause)| cause), None);
                ResultView { title: "框架已校验，模型核对或恢复未完成", detail, restart: None }
            }
            Err(error) => {
                let mut detail = "未能确认修复完成。请保留诊断，不要在修复状态未核对前重复操作。".into();
                diagnostics(&mut detail, Some(&error), None);
                ResultView { title: "修复未完成", detail, restart: None }
            }
        };
        return dialog.ask(Message::Finished { title: result.title, detail: result.detail, restart: false, primary: CLOSE }, Reply::Restart)
            .map(|_| ());
    }
    let original = original.ok_or("maintenance.update.desktop_handoff_invalid")?;
    let result = match github::prepare_reviewed_latest(&context, version, target, offer_id) {
        Ok(github::LatestUpdate::AlreadyCurrent) => unchanged(&original, &context, "已是最新版本",
            "当前版本已经是这次检查的版本，未替换程序。".into(), None),
        Ok(github::LatestUpdate::Prepared(mut prepared)) => review_and_apply(&dialog, &context, &original, &mut prepared),
        Err(error) => unchanged(&original, &context, "未能准备升级",
            "本次未替换程序，原版本保持不变。".into(), Some(&error)),
    };
    present_result(&dialog, &context, &original, result)
}

fn repair_message(prompt: RepairPrompt<'_>) -> (Message, Reply) {
    let (title, primary, cancel, action) = match prompt.kind {
        RepairPromptKind::RecoverPrevious => ("恢复上次中断的修复", "恢复上次修复状态", "取消修复", Reply::RecoverRepair),
        RepairPromptKind::Framework => ("确认修复当前版本的框架程序", "确认修复", "取消修复", Reply::Apply),
        RepairPromptKind::CheckBuiltinModels => ("框架已校验，是否另外检查内置模型？", "核对模型", "跳过模型", Reply::CheckModels),
        RepairPromptKind::RestoreBuiltinModel => ("选择要恢复的内置模型", "选中此项", "跳过此项", Reply::SelectModel),
        RepairPromptKind::ApplyBuiltinModels => ("确认恢复已选内置模型", "恢复所选模型", "取消模型恢复", Reply::RestoreModels),
    };
    let detail = prompt.detail.lines().collect::<Vec<_>>().join("\r\n");
    (Message::Confirm { title, detail, action, primary, cancel }, action)
}

fn repair_complete_detail(advertised_models: bool, approved_models: bool) -> String {
    let models = if approved_models {
        "已恢复并校验所选内置模型，未改动未选项。"
    } else if advertised_models {
        "本次未恢复内置模型。"
    } else {
        "本次未恢复内置模型。如需核对或恢复，请使用当前构建的安装包，选择「修复此版本」。"
    };
    format!("已按清单处理需要修复的框架文件。\r\n\r\n{models}\r\n\r\n可手动启动易辰。")
}

fn require_parent_permit(mut pipe: impl Read) -> MaintenanceResult<()> {
    let mut received = [0; PERMIT_BYTES.len()];
    if pipe.read_exact(&mut received).is_err() || received.as_slice() != PERMIT_BYTES {
        return Err("maintenance.update.desktop_handoff_not_approved".into());
    }
    Ok(())
}

fn publish_ready(helper: &Path, receipt: &str) -> MaintenanceResult<()> {
    let mut file = NativeDirectory::open_trusted(helper).and_then(|directory| directory.create_file(receipt))
        .map_err(|_| "maintenance.update.desktop_handoff_invalid")?;
    file.write_range(0, READY_BYTES).and_then(|()| file.sync())
        .map_err(|_| "maintenance.update.desktop_handoff_invalid".into())
}

fn stage_text(stage: &str) -> (&'static str, &'static str) {
    let title = match stage {
        "checking_update_offer" => "正在核对选定的升级",
        "downloading_update" => "正在获取升级文件",
        "assembling_volumes" | "verifying_update_archive" => "正在验证目标程序文件",
        "checking_shutdown_state" | "waiting_for_cold_stop" => "正在确认易辰已正常退出",
        "scanning_program_release" | "scanning_data_release" | "staging" | "verifying_program" => "正在检查程序和数据",
        "backing_up" | "backing_up_program" | "backing_up_data" => "正在备份受保护数据",
        "verifying_backup" | "backup_complete" => "正在校验恢复点",
        "replacing_program" | "copying_program" => "正在部署新版程序",
        "preserving_builtin_models" => "正在保留本机内置模型",
        "preserving_prior_backup" => "正在核对旧版专项恢复材料",
        "verifying_installation" | "activated_without_data_migration" => "正在验证升级结果",
        "preserving_failed_state" | "restoring" | "rolled_back" => "正在确认旧版已恢复",
        _ => "正在处理升级",
    };
    (title, "请保持此窗口打开，勿手动启动易辰。")
}

struct ResultView {
    title: &'static str,
    detail: String,
    restart: Option<Selection>,
}

fn diagnostics(detail: &mut String, error: Option<&str>, journal: Option<&Path>) {
    if let Some(code) = error.and_then(|error| error.split([':', ';', '\r', '\n']).next())
        .filter(|code| code.len() <= 128 && code.starts_with("maintenance.")
            && code.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_'))) {
        if code == super::network::SYSTEM_PROXY_UNAVAILABLE {
            detail.push_str("\r\n\r\n无法使用系统代理，未自动改为直连。请在易辰的网络设置中选择手动代理或直连。");
        }
        detail.push_str(&format!("\r\n\r\n诊断：{code}"));
    }
    if let Some(journal) = journal { detail.push_str(&format!("\r\n\r\n记录：{}", journal.display())); }
}

fn unproved(error: Option<&str>, journal: Option<&Path>) -> ResultView {
    let mut detail = "无法确认程序和数据处于可安全启动的状态。请保留升级记录，不要重试升级或手动启动易辰。".to_owned();
    diagnostics(&mut detail, error, journal);
    ResultView { title: "升级结果需要检查", detail, restart: None }
}

fn prove(original: &Original, context: &ManagedContext, expected: Expected<'_>, title: &'static str, mut detail: String,
    error: Option<&str>, journal: Option<&Path>) -> ResultView {
    match original.prove_restart(context, expected) {
        Ok(restart) => {
            diagnostics(&mut detail, error, journal);
            ResultView { title, detail, restart: Some(restart) }
        }
        Err(proof_error) => unproved(Some(&proof_error), journal),
    }
}

fn unchanged(original: &Original, context: &ManagedContext, title: &'static str, detail: String, error: Option<&str>) -> ResultView {
    prove(original, context, Expected::Unchanged, title, detail, error, None)
}

fn confirm_message(prepared: &package::PreparedUpdate) -> Message {
    let browser = if prepared.retained_browser_scope {
        "旧版浏览器资料和新版浏览器个人配置原位保留，不纳入备份；新版浏览器服务资料仍会备份。"
    } else { "浏览器缓存、共享字典缓存及指定的 UUID 临时文件不纳入恢复点。" };
    let mut detail = format!("已验证新版 {}，尚未替换当前程序。\r\n\r\n\
        本次升级替换易辰随发行版提供的程序文件，你对这些文件的手动修改不会沿用到新版。\r\n\
        通过易辰添加的组件、工具和个人数据不在替换范围。直接放入程序目录的自定义文件不属于受保护的用户数据，请先备份。\r\n\r\n\
        数据和外部依赖留在原位；更新工具不会迁移数据库。新的恢复点保留原程序并备份受保护数据。{browser}\r\n",
        prepared.notice.version);
    if prepared.has_detached_builtin_models() {
        detail.push_str("\r\n升级不会自动核对或恢复内置模型。同一路径的模型，已删除的不会补回，已修改的不会被还原。\r\n");
    }
    let primary = if let Some(offer) = &prepared.retention_offer {
        detail.push_str(&format!("\r\n上一份自动备份\r\n版本：{}\r\n构建：{}\r\n位置：{}",
            offer.backup_version, offer.backup_build_id, offer.backup_session.display()));
        if let Some(slot) = &offer.inactive_slot { detail.push_str(&format!("\r\n旧程序槽：{}", slot.display())); }
        if let Some(path) = offer.preserved_program_path() {
            let reason = if offer.preserves_local_023_to_024_recovery && offer.preserves_unresolved_cleanup {
                "上次清理未确认。本次保留专项冷备、恢复工具、旧文件和记录，不重试清理"
            } else if offer.preserves_unresolved_cleanup {
                "旧备份的清理结果未确认。本次保留旧文件及记录，不重试清理"
            } else { "本次保留旧版冷备和恢复工具" };
            detail.push_str(&format!("\r\n转存位置：{}\r\n\r\n请先确认当前版本可正常使用，数据完整。{reason}，仅将上述旧程序转存，为新版腾出活动槽。升级后请勿直接启动转存程序；提交不提供任意降级。\r\n", path.display()));
            "同意转存旧程序并升级"
        } else {
            detail.push_str("\r\n\r\n请先确认当前版本可正常使用，数据完整。仅在新的恢复点完整校验后，才允许替换上面列出的旧备份。\r\n");
            "同意替换旧备份并升级"
        }
    } else { "应用升级" };
    detail.push_str("\r\n发布说明\r\n");
    detail.push_str(&prepared.notice.notice.lines().collect::<Vec<_>>().join("\r\n"));
    if !prepared.notice.known_risks.is_empty() {
        detail.push_str("\r\n\r\n已知风险\r\n");
        for risk in &prepared.notice.known_risks {
            detail.push_str(&format!("- {}\r\n", risk.lines().collect::<Vec<_>>().join("\r\n")));
        }
    }
    Message::Confirm { title: "确认升级程序", detail, action: Reply::Apply, primary, cancel: CANCEL }
}

fn review_and_apply(dialog: &Dialog, context: &ManagedContext, original: &Original, prepared: &mut package::PreparedUpdate)
    -> ResultView {
    let cancelled = || unchanged(original, context, "已取消升级", "本次没有更改程序或已有恢复点。".into(), None);
    match dialog.ask(confirm_message(prepared), Reply::Apply) {
        Ok(true) => {}
        Ok(false) => return cancelled(),
        Err(error) => return unproved(Some(&error), None),
    }
    let waive = prepared.retention_offer.as_ref().is_some_and(|offer| offer.removes_p17_recovery);
    if waive {
        let offer = prepared.retention_offer.as_ref().expect("waiver requires a retention offer");
        let waiver = Message::Confirm { title: "单独确认放弃旧恢复点", detail: format!(
            "仅在已登录当前版本并确认旧记忆及其他数据都能读取时继续。\r\n\r\n继续即同意在验证新恢复点后替换升级前 PG schema 35 恢复点与旧程序槽。新的恢复点不能回到该版本或 schema 35。\r\n\r\n旧恢复点：{}{}",
            offer.backup_session.display(), offer.inactive_slot.as_ref().map_or_else(String::new, |slot| format!("\r\n旧程序槽：{}", slot.display()))),
            action: Reply::Waive, primary: "明确放弃旧恢复点", cancel: CANCEL };
        match dialog.ask(waiver, Reply::Waive) {
            Ok(true) => {}
            Ok(false) => return cancelled(),
            Err(error) => return unproved(Some(&error), None),
        }
    }
    if let Err(error) = original.require_unchanged(context) { return unproved(Some(&error), None); }
    let digest = prepared.retention_offer.as_ref().map(|offer| offer.confirmation_sha256.clone());
    let approval = digest.as_deref().map(|confirmation_sha256| BackupRetentionApproval { confirmation_sha256, waive_p17_recovery: waive });
    progress::stage("checking_shutdown_state");
    let result = package::apply_confirmed_deferred(context, prepared, approval, || original.require_unchanged(context));
    let path = prepared.request.journal_path();
    let (applied, journal) = match proof::classify_apply(&prepared.request, result.as_ref().ok()) {
        Ok(value) => value,
        Err(proof_error) => return unproved(result.as_ref().err().map(String::as_str).or(Some(&proof_error)), Some(&path)),
    };
    let detail_error = journal.error_code.as_deref().or_else(|| result.as_ref().err().map(String::as_str));
    match applied {
        Applied::Committed => {
            let Some(receipt) = journal.activation.as_ref() else { return unproved(detail_error, Some(&path)); };
            let (retirement, warning) = crate::prior_backup_retirement(&journal);
            let text = match retirement {
                PriorBackupRetirement::Retired => "新版已提交，旧备份已按确认替换，新恢复点已保留。",
                PriorBackupRetirement::RetainedProtected => "新版已提交，本次恢复点和预览所列的旧备份、记录均已保留。",
                PriorBackupRetirement::RetainedWarning => "新版已提交，新恢复点已保留；未能确认旧备份清理完成。请检查记录，不要重试升级。",
                PriorBackupRetirement::NotRequested => "新版已提交，恢复点已保留。",
            };
            let mut detail = format!("{}\r\n{text}", prepared.notice.version);
            if prepared.has_detached_builtin_models() { detail.push_str(&format!("\r\n\r\n{MODEL_REPAIR_ENTRY}")); }
            prove(original, context, Expected::Committed { candidate: &receipt.candidate, manifest: &prepared.notice.manifest_sha256 },
                "升级完成", detail, warning.as_deref(), Some(&path))
        }
        Applied::Restored => {
            let Some(receipt) = journal.activation.as_ref() else { return unproved(detail_error, Some(&path)); };
            prove(original, context, Expected::Restored { previous: &receipt.previous, session: &prepared.request.session_id },
                "升级未完成，旧版已恢复", format!("已恢复版本 {}，并确认升级未改动受保护数据。", context.version), detail_error, Some(&path))
        }
        Applied::Blocked => prove(original, context, Expected::Unchanged, "升级已停止",
            format!("本次未替换程序，原版本 {} 保持不变。", context.version), detail_error, Some(&path)),
    }
}

fn present_result(dialog: &Dialog, context: &ManagedContext, original: &Original, result: ResultView) -> MaintenanceResult<()> {
    let show = |result: ResultView| {
        let can_restart = result.restart.is_some();
        dialog.ask(Message::Finished { title: result.title, detail: result.detail,
            restart: can_restart, primary: if can_restart { RESTART } else { CLOSE } }, Reply::Restart)
            .map(|requested| result.restart.filter(|_| requested))
    };
    if let Some(restart) = show(result)? {
        if let Err(error) = original.restart(context, &restart) {
            let mut detail = "未能启动易辰，系统未自动重试。若安装状态在升级后发生了变化，请先检查记录。".to_owned();
            diagnostics(&mut detail, Some(&error), None);
            let _ = show(ResultView { title: "未能重启易辰", detail, restart: None })?;
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_proxy_failure_explains_the_next_choice_without_disclosing_settings() {
        let mut detail = String::new();
        diagnostics(&mut detail, Some("maintenance.network.system_proxy_unavailable:private.example"), None);
        assert!(detail.contains("未自动改为直连") && detail.contains("手动代理或直连"));
        assert!(!detail.contains("private.example"));
    }

    #[test]
    fn desktop_handoff_requires_actual_parent_permit_after_window_is_ready() {
        assert!(require_parent_permit(PERMIT_BYTES).is_ok());
        for denied in [b"".as_slice(), READY_BYTES, &PERMIT_BYTES[..PERMIT_BYTES.len() - 1]] {
            assert!(require_parent_permit(denied).is_err());
        }
    }

    #[test]
    fn desktop_handoff_accepts_only_a_unique_relative_receipt_name() {
        let valid = "desktop-ready-abcdef0123456789abcdef0123456789.txt";
        assert_eq!(ready_name(OsStr::new(valid)).unwrap(), valid);
        for name in [format!("../{valid}"), format!("C:\\{valid}"), format!("{valid}:stream"),
            valid.to_uppercase(), "desktop-ready-123.txt".into(), "desktop-ready-abcdefgh23456789abcdef0123456789.txt".into()] {
            assert!(ready_name(OsStr::new(&name)).is_err(), "{name}");
        }
    }

    #[test]
    fn repair_messages_keep_model_selection_separate_from_framework_consent() {
        let prompt = |kind| repair_message(RepairPrompt { kind, detail: "verified detail" });
        assert!(matches!(prompt(RepairPromptKind::Framework), (Message::Confirm { .. }, Reply::Apply)));
        assert!(matches!(prompt(RepairPromptKind::CheckBuiltinModels), (Message::Confirm { .. }, Reply::CheckModels)));
        let (message, action) = prompt(RepairPromptKind::RestoreBuiltinModel);
        assert!(matches!(action, Reply::SelectModel));
        assert_eq!(serde_json::to_value(message).unwrap()["cancel"], "跳过此项");
        assert!(matches!(prompt(RepairPromptKind::ApplyBuiltinModels), (Message::Confirm { .. }, Reply::RestoreModels)));
        assert!(repair_complete_detail(false, false).contains("当前构建的安装包"));
        assert!(repair_complete_detail(true, false).contains("未恢复内置模型"));
        assert!(repair_complete_detail(true, true).contains("已恢复并校验所选内置模型"));
    }
}
