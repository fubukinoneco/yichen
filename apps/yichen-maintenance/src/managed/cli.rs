use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use crate::MaintenanceResult;
use super::{ManagedContext, deps, download};

pub fn recognizes(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()).is_some_and(|arg| matches!(arg,
        "check-deps" | "dependency-cache" | "update-deps" | "github-login" | "update-online" | "update-offline"))
}

fn print(value: &impl serde::Serialize) -> MaintenanceResult<()> {
    println!("{}", serde_json::to_string_pretty(value).map_err(|_| "maintenance.output_failed")?);
    Ok(())
}

enum ConfirmationCase {
    Exact,
    AsciiInsensitive,
}

impl ConfirmationCase {
    fn accepts(self, answer: &str) -> bool {
        let answer = answer.trim();
        match self {
            Self::Exact => answer == "YES",
            Self::AsciiInsensitive => answer.eq_ignore_ascii_case("YES"),
        }
    }

    fn instructions(&self) -> &'static str {
        match self {
            Self::Exact => "仅接受大写 YES（忽略首尾空白）。直接回车或输入其他内容均取消。\n\
                Only uppercase YES confirms (ignoring surrounding whitespace). Pressing Enter alone or typing anything else cancels.",
            Self::AsciiInsensitive => "输入 YES 确认（不区分大小写，忽略首尾空白）。直接回车或输入其他内容均取消。\n\
                Type YES to confirm (case-insensitive, ignoring surrounding whitespace). Pressing Enter alone or typing anything else cancels.",
        }
    }
}

fn confirm(prompt: &str, case: ConfirmationCase) -> MaintenanceResult<bool> {
    print!("{prompt}\n{}\n确认 / Confirm: ", case.instructions());
    io::stdout().flush().map_err(|_| "maintenance.console_unavailable")?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).map_err(|_| "maintenance.console_unavailable")?;
    Ok(case.accepts(&answer))
}

fn dependency_preparation_prompt() -> &'static str {
    "是否检查或准备 GPT-SoVITS 的 CPU/GPU 共用隔离环境？此操作不会修改显卡驱动或系统 Python。\n\
     Check or prepare the isolated GPT-SoVITS environment shared by CPU and GPU? This will not change graphics drivers or system Python.\n\
     共用环境包含从官方来源下载的 PyTorch CUDA 12.8 和 cuDNN 9.10.2 运行库，即使选择 CPU 也会准备这些依赖。\n\
     The shared environment includes PyTorch CUDA 12.8 and cuDNN 9.10.2 libraries downloaded from official sources, even when CPU execution is selected.\n\
     请先阅读适用条款；仅在你有权并同意这些条款时确认，否则取消。确认不是依赖安装或语音合成已成功的证明。\n\
     Review the applicable terms before confirming. Confirm only if you have authority and agree to them; otherwise cancel. Confirmation is not proof of successful installation or synthesis.\n\
     PyTorch: https://github.com/pytorch/pytorch/blob/v2.10.0/LICENSE\n\
     CUDA 12.8: https://docs.nvidia.com/cuda/archive/12.8.0/eula/index.html\n\
     cuDNN 9.10.2: https://docs.nvidia.com/deeplearning/cudnn/backend/v9.10.2/reference/eula.html"
}

fn dependency_interactive(args: &[OsString]) -> MaintenanceResult<bool> {
    match args.get(3).and_then(|arg| arg.to_str()) {
        Some("--non-interactive") => Ok(false),
        Some("--interactive") => Ok(true),
        None if args.len() < 4 => Ok(true),
        _ => Err("maintenance.dependencies.arguments_invalid".into()),
    }
}

pub fn run(args: &[OsString]) -> MaintenanceResult<()> {
    if !(2..=4).contains(&args.len()) { return Err("Usage: yichen-updater <check-deps|dependency-cache|update-deps|github-login|update-online|update-offline> <installation-root> [family|offline-folder] [--interactive|--non-interactive]".into()); }
    let context = ManagedContext::open(&PathBuf::from(&args[1]))?;
    match args[0].to_str() {
        Some("dependency-cache") if args.len() == 2 => print(&deps::read_cache(&context)?),
        Some("check-deps") if args.len() == 2 => {
            let view = deps::check_all_and_cache(&context)?;
            print(&view)?;
            if view.last_error.is_some() { Err("maintenance.dependencies.check_failed_previous_result_retained".into()) }
            else { Ok(()) }
        }
        Some("update-deps") => {
            let interactive = dependency_interactive(args)?;
            let family = if args.len() >= 3 { args[2].to_str().ok_or("maintenance.dependencies.family_invalid")? }
                else { deps::SOVITS_FAMILY };
            let family = deps::update_family(family)?;
            if !interactive && std::env::var_os(deps::EXPECTED_DEPENDENCY_BUILD)
                .is_some_and(|expected| expected != context.build_id.as_str()) {
                return Err("maintenance.managed.active_build_changed".into());
            }
            let blockers = deps::preparation_blockers(&context, family)?;
            if !blockers.is_empty() {
                print_dependency_blockers(&blockers);
                return Err("maintenance.dependencies.release_lock_not_admitted".into());
            }
            if interactive { download::transfer_heading(format_args!("确认依赖准备 / Confirm dependency preparation")); }
            if !interactive || confirm(dependency_preparation_prompt(), ConfirmationCase::AsciiInsensitive)? {
                download::transfer_heading(format_args!("准备 SoVITS 依赖 / Preparing SoVITS dependencies"));
                let prepared = deps::prepare(&context, family)?;
                if interactive { print(&prepared)?; }
                println!("依赖环境准备完成，尚未验证语音合成。若有新环境待启用，请正常退出 YiChen，再手动重新打开。工具不会强制关闭或重启 YiChen。\n\
                    Dependency preparation is complete; speech synthesis has not been verified. To activate a new environment, exit YiChen normally and reopen it manually. This tool will not force YiChen to exit or restart it.");
            } else {
                println!("已取消，未执行依赖准备。\nCancelled. No dependency preparation was performed.");
            }
            Ok(())
        }
        Some("github-login") if args.len() == 2 => crate::updates::github::authorize(&context),
        Some("update-online") if args.len() == 2 => {
            require_independent_update_helper(&context, &current_executable()?)?;
            download::transfer_heading(format_args!("检查更新 / Checking for updates"));
            println!("正在检查在线更新。只获取变化或无法复用的文件；确认前不会替换当前程序。\n\
                Checking for an online update. Only changed or unusable files will be downloaded. The current program will not be replaced before you confirm.");
            match crate::updates::github::prepare_latest(&context) {
                Ok(crate::updates::github::LatestUpdate::AlreadyCurrent) => {
                    println!("已是当前发布版本；未下载更新包，也未替换程序。\nAlready on the current release. No update package was downloaded and no program files were replaced.");
                    Ok(())
                }
                Ok(crate::updates::github::LatestUpdate::Prepared(mut prepared)) => apply_prompt(&context, &mut prepared),
                Err(error) if error == crate::updates::github::NO_SIGNED_SUCCESSOR => {
                    println!("未发现适用的签名升级包；未下载更新包，也未替换程序。\nNo applicable signed update was found. No update package was downloaded and no program files were replaced.");
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
        Some("update-offline") if args.len() == 3 => {
            require_independent_update_helper(&context, &current_executable()?)?;
            download::transfer_heading(format_args!("准备本地更新 / Preparing a local update"));
            println!("正在校验并准备本地更新包。校验通过后才会询问是否应用。\n\
                Verifying and preparing the local update package. You will only be asked to apply it after verification.");
            let mut prepared = crate::updates::offline_prepare(&context, &PathBuf::from(&args[2]))?;
            apply_prompt(&context, &mut prepared)
        }
        _ => Err("maintenance.managed.arguments_invalid".into()),
    }
}

fn print_dependency_blockers(blockers: &[String]) {
    println!("当前版本尚不支持准备此依赖环境。本次未下载依赖，也未创建环境。\n\
        Dependency preparation is not enabled in this release. This run did not download dependencies or create an environment.");
    for code in blockers {
        let (zh, en) = dependency_blocker_message(code);
        println!("- {}\n  {zh}\n  {en}", code.escape_debug());
    }
    println!("请等待包含已验收依赖的正式版本。请勿通过全局 pip 安装这些依赖或修改依赖锁。\n\
        Wait for an official release with an approved dependency configuration. Do not install these dependencies with global pip or edit the dependency lock.");
}

fn dependency_blocker_message(code: &str) -> (&'static str, &'static str) {
    match code {
        "legacy_cpu_family_not_a_separate_managed_install" => (
            "旧版 CPU 依赖组不是独立的托管安装项。",
            "The legacy CPU dependency group is not a separate managed installation.",
        ),
        "publisher_wheel_asset_binding_required" => (
            "发布方尚需绑定所需 Python wheel 的发布资产及其校验信息。",
            "The publisher still needs to bind the required Python wheel release assets to their verification metadata.",
        ),
        "distance_redistribution_review_required" => (
            "Python 包 distance 的再分发仍需审核。",
            "Redistribution of the distance Python package still needs review.",
        ),
        "cuda_runtime_redistribution_review_required" => (
            "CUDA 运行库的再分发仍需审核。",
            "Redistribution of the CUDA runtime still needs review.",
        ),
        "cuda_vendor_runtime_terms_review_required" => (
            "从官方来源下载的 CUDA 运行库仍需核对适用条款和组件版本。",
            "The applicable terms and component versions of the vendor-downloaded CUDA runtime still need review.",
        ),
        "third_party_notice_and_license_review_required" => (
            "第三方依赖的许可和版权告知仍需核对。",
            "Third-party dependency licenses and notices still need review.",
        ),
        "managed_bat_install_and_activation_acceptance_required" => (
            "通过 BAT 准备并启用托管环境的流程仍需验收。",
            "The BAT workflow for preparing and activating the managed environment still needs acceptance testing.",
        ),
        _ => ("发布包还报告了其他未满足的条件。", "The release reports another unmet prerequisite."),
    }
}

fn current_executable() -> MaintenanceResult<PathBuf> {
    std::env::current_exe().map_err(|_| "maintenance.update.helper_path_unavailable".into())
}

pub(crate) fn require_independent_update_helper(context: &ManagedContext, executable: &Path) -> MaintenanceResult<()> {
    crate::tree::safe_file(executable)?;
    crate::tree::canonical_root(executable.parent().ok_or("maintenance.update.helper_path_unavailable")?)?;
    if crate::tree::overlaps(executable, &context.installation_root)?
        || (context.data_root.try_exists().map_err(|_| "maintenance.update.data_scope_unavailable")?
            && crate::tree::overlaps(executable, &context.data_root)?)
    {
        return Err("maintenance.update.independent_helper_required; use update.bat or maintenance.ps1 -Operation update-offline -OfflineFolder <path>".into());
    }
    Ok(())
}

fn apply_prompt(context: &ManagedContext, prepared: &mut crate::updates::package::PreparedUpdate) -> MaintenanceResult<()> {
    download::transfer_heading(format_args!("确认程序更新 / Review the update"));
    println!("更新包已通过校验，尚未替换当前程序。\nUpdate package verified; the current program has not been replaced.\n\
        版本 / Version: {}\n发布说明 / Release notes:\n{}\n已知风险 / Known risks: {:?}\n\
        本次升级替换易辰随发行版提供的程序文件，你对这些文件的手动修改不会沿用到新版。\n\
        通过易辰添加的组件、工具和个人数据不在替换范围。直接放入程序目录的自定义文件不属于受保护的用户数据，请先备份。\n\
        用户数据和外部依赖留在原位。更新工具本身不迁移数据库；新版启动后的数据兼容性以本次发布说明为准。\n\
        This replaces YiChen's shipped program files. Manual changes to those files will not carry over. Components, tools, and personal data added through YiChen are not replaced. Back up any custom files placed directly in the program folder; they are not protected user data.\n\
        User data and external dependencies stay in place. The updater itself does not migrate databases; see this release's notes for data compatibility when the new program starts.",
        prepared.notice.version, prepared.notice.notice, prepared.notice.known_risks);
    let models_are_optional = prepared.has_detached_builtin_models();
    if models_are_optional {
        println!("升级不会自动核对或恢复内置模型。同一路径的模型，已删除的不会补回，已修改的不会被还原。\n\
            No built-in model checks or repairs are performed. At matching paths, local models keep their current state, including modifications or removals.");
    }
    println!("易辰停止后，恢复点备份受保护数据，保留原程序供恢复。下列浏览器缓存及 UUID 临时文件留在原位，不备份，回滚不覆盖。\n\
        With YiChen closed, the recovery point backs up protected data and keeps the current program. The browser cache items and UUID temp files below stay in place; they are not backed up or overwritten by rollback.\n\
        相对 Data 的位置 / Paths relative to Data: identities/<identity>/browser-profile/EBWebView/Default/\n\
        - Cache/Cache_Data\n\
        - Cache/No_Vary_Search\n\
        - Shared Dictionary/cache\n\
        - Shared Dictionary/db, Shared Dictionary/db-journal\n\
        - Shared Dictionary/db-wal, Shared Dictionary/db-shm\n\
        - Network/SCT Auditing Pending Reports<UUID>.tmp\n\
        - Network/TransportSecurity<UUID>.tmp");
    let prompt = if let Some(offer) = &prepared.retention_offer {
        println!("检测到上一份自动升级备份 / Previous automatic upgrade backup:\n版本 / Version: {}\n构建 / Build: {}\n备份位置 / Backup: {:?}",
            offer.backup_version, offer.backup_build_id, offer.backup_session);
        if let Some(slot) = &offer.inactive_slot { println!("旧程序槽 / Inactive program slot: {slot:?}"); }
        if let Some(path) = offer.preserved_program_path() {
            println!("转存位置 / Preserved program: {path:?}");
            if offer.preserves_local_023_to_024_recovery && offer.preserves_unresolved_cleanup {
                "上次清理未确认。将保留专项冷备、恢复工具、旧文件和记录，不重试清理。请确认当前版本和数据正常，是否只转存所列旧程序并升级？提交后不能直接降级。\n\
                 Prior cleanup is unconfirmed and will not be retried. The protected backup, recovery tool, old files and records will stay. Confirm your version and data work. Archive only the listed program and update? No direct downgrade after commit."
            } else if offer.preserves_unresolved_cleanup {
                "旧备份的清理结果未确认，本次不重试清理。确认当前版本和数据正常，仅转存旧程序并保留旧记录后升级？\n\
                 Prior cleanup is unconfirmed and will not be retried. Confirm that the current version and data work. Archive the old program, preserve the earlier records and update?"
            } else {
            "请先确认当前版本可用、数据完整。旧冷备和恢复工具不会删除。是否将旧程序移出活动槽并升级？提交后不提供任意降级。\n\
             Confirm that the current version and data work. Move only the old program out of the live slots and apply the update? The old cold backup and recovery tool will stay; commit does not allow arbitrary downgrades."
            }
        } else {
            "请先确认当前版本可以正常使用，且数据未损坏。是否应用更新，并允许在完整校验新的恢复点后替换上述旧备份？\n\
             First confirm that the current version works and its data is intact. Apply the update and allow replacement of the backup shown above only after the new recovery point is fully verified?"
        }
    } else { "是否应用此次整包更新？\nApply this complete program update?" };
    if !confirm(prompt, ConfirmationCase::Exact)? {
        println!("已取消，保留已校验的更新包；当前安装未更改。\n\
            Cancelled. The verified candidate remains available; no installation was changed.");
        return Ok(());
    }
    let waive_p17_recovery = prepared.retention_offer.as_ref().is_some_and(|offer| offer.removes_p17_recovery);
    if waive_p17_recovery && !confirm(
        "我已登录当前版本，确认旧记忆和数据可读。我同意替换上面列出的升级前 PG schema 35 恢复点和旧程序槽；新的恢复点不能回到旧版本或 schema 35。是否明确放弃该恢复点？\n\
         I have signed in to the current release and verified that my existing memories and data can be read. I agree to retire the pre-upgrade PG schema 35 recovery point and old program slot shown above. The new recovery point cannot return to that release or to schema 35. Explicitly waive this recovery point?",
        ConfirmationCase::Exact,
    )? {
        println!("已取消；旧恢复点和当前安装未更改。\nCancelled. The previous recovery point and current installation were not changed.");
        return Ok(());
    }
    download::transfer_heading(format_args!("应用更新 / Applying the update"));
    println!("如果 YiChen 仍在运行，请使用应用的正常退出功能。更新工具将等待并确认 YiChen 已退出，不会强制结束任何进程。\n\
        If YiChen is still running, close it using the application's normal exit command. The updater will wait and verify that YiChen has stopped; it will not forcibly terminate any process.");
    let digest = prepared.retention_offer.as_ref().map(|offer| offer.confirmation_sha256.clone());
    let confirmation = digest.as_deref().map(|confirmation_sha256| crate::BackupRetentionApproval { confirmation_sha256, waive_p17_recovery });
    let journal = match crate::updates::package::apply_confirmed(context, prepared, confirmation) {
        Ok(journal) => journal,
        Err(error) => {
            if error.starts_with("maintenance.committed_launch_failed:") {
                eprintln!("新版已经提交，但未能启动应用；请检查记录后手动启动。\nThe update was committed, but the app did not start. Check the record before starting it manually.");
            } else if error.starts_with("maintenance.committed_pending_cleanup_failed:") {
                eprintln!("新版已经提交，但恢复保护未解除；不要重试更新，请检查记录。\nThe update was committed, but recovery protection is still in place. Do not retry the update; check the record.");
            } else if error.starts_with("maintenance.retention_approval_changed") || error.starts_with("maintenance.retention_confirmation_required")
                || error.starts_with("maintenance.retention_approval_unexpected") || error.starts_with("maintenance.retention_p17_waiver_") {
                eprintln!("备份确认已失效；本次未获准替换旧备份，请重新检查。\nThe backup confirmation is no longer valid. Replacement of the previous backup was not authorized; check again.");
            }
            return Err(error);
        }
    };
    print(&journal)?;
    let (retirement, error, diagnostic) = crate::transaction::prior_backup_retirement_status(&journal);
    match retirement {
        crate::PriorBackupRetirement::Retired => println!("旧备份已按确认替换，新恢复点保留。\nThe approved previous backup was replaced. The new recovery point was retained."),
        crate::PriorBackupRetirement::RetainedProtected => println!("本次恢复点和预览所列的旧备份、记录均已保留。\nThe new recovery point and the listed older backup and records were retained."),
        crate::PriorBackupRetirement::RetainedWarning => eprintln!("更新已提交，新恢复点保留，但未能确认旧备份清理完成。请先检查记录，不要重试更新。\nThe update was committed and the new recovery point retained, but cleanup of the previous backup was not confirmed. Check the record before trying another update.\n{}",
            error.as_deref().unwrap_or("maintenance.retention_reconciliation_required")),
        crate::PriorBackupRetirement::NotRequested => {}
    }
    if let Some(detail) = diagnostic {
        detail.write_to(std::io::stderr().lock());
    }
    println!("整包更新已应用，已启动新版 YiChen 进程。若应用未打开，可手动启动 YiChen。\n\
        The complete program update was applied and the updated YiChen process was started. If the app did not open, start YiChen manually.");
    if models_are_optional {
        println!("升级未恢复内置模型。如有需要，可在「设置 → 版本管理 → 检查当前版本修复」单独核对。\n\
            The update did not restore built-in models. You can check them separately from version management in YiChen settings.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shared_dependency_prompt_discloses_vendor_terms_before_confirmation() {
        let prompt = dependency_preparation_prompt();
        for required in [
            "即使选择 CPU", "even when CPU execution is selected",
            "否则取消", "otherwise cancel",
            "https://github.com/pytorch/pytorch/blob/v2.10.0/LICENSE",
            "https://docs.nvidia.com/cuda/archive/12.8.0/eula/index.html",
            "https://docs.nvidia.com/deeplearning/cudnn/backend/v9.10.2/reference/eula.html",
        ] {
            assert!(prompt.contains(required), "missing disclosure: {required}");
        }
    }

    #[test]
    fn dependency_confirmation_requires_trimmed_yes_regardless_of_case() {
        let instructions = ConfirmationCase::AsciiInsensitive.instructions();
        assert!(instructions.contains("不区分大小写，忽略首尾空白"));
        assert!(instructions.contains("case-insensitive, ignoring surrounding whitespace"));
        assert!(instructions.contains("直接回车或输入其他内容均取消"));
        assert!(instructions.contains("Pressing Enter alone or typing anything else cancels"));
        for answer in ["YES\n", "yes\r\n", "YeS", " \tyEs \r\n"] {
            assert!(ConfirmationCase::AsciiInsensitive.accepts(answer), "{answer:?}");
        }
        for answer in ["no\n", "\r\n", "", " \t", "y", "yes please", "anything"] {
            assert!(!ConfirmationCase::AsciiInsensitive.accepts(answer), "{answer:?}");
        }
    }

    #[test]
    fn dependency_settings_explicitly_select_noninteractive_without_changing_the_legacy_default() {
        let flags = |args: &[&str]| dependency_interactive(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert!(flags(&["update-deps", "root"]).unwrap());
        assert!(flags(&["update-deps", "root", "cpu", "--interactive"]).unwrap());
        assert!(!flags(&["update-deps", "root", "shared-gpu", "--non-interactive"]).unwrap());
        assert!(flags(&["update-deps", "root", "shared-gpu", "--yes"]).is_err());
    }

    #[test]
    fn program_update_confirmation_still_requires_uppercase_yes() {
        let instructions = ConfirmationCase::Exact.instructions();
        assert!(instructions.contains("仅接受大写 YES（忽略首尾空白）"));
        assert!(instructions.contains("Only uppercase YES confirms (ignoring surrounding whitespace)"));
        assert!(instructions.contains("直接回车或输入其他内容均取消"));
        assert!(instructions.contains("Pressing Enter alone or typing anything else cancels"));
        assert!(ConfirmationCase::Exact.accepts(" YES\r\n"));
        assert!(!ConfirmationCase::Exact.accepts("yes\r\n"));
        assert!(!ConfirmationCase::Exact.accepts("YeS"));
        assert!(!ConfirmationCase::Exact.accepts("\r\n"));
        assert!(!ConfirmationCase::Exact.accepts("anything"));
    }

    #[test]
    fn known_and_shipped_dependency_blockers_have_specific_bilingual_messages() {
        let lock: deps::DependencyLock = serde_json::from_slice(
            include_bytes!("../../../../assets/maintenance/dependencies.json"),
        ).unwrap();
        let assert_bilingual = |code: &str| {
            let (zh, en) = dependency_blocker_message(code);
            let is_han = |ch| matches!(ch, '\u{4e00}'..='\u{9fff}');
            assert!(zh.chars().any(is_han), "{code}: missing Chinese explanation");
            assert!(en.bytes().any(|b| b.is_ascii_alphabetic()) && !en.chars().any(is_han),
                "{code}: missing English explanation");
            (zh, en)
        };
        let fallback = assert_bilingual("fixture_unknown_blocker");
        let known = [
            "legacy_cpu_family_not_a_separate_managed_install",
            "publisher_wheel_asset_binding_required",
            "distance_redistribution_review_required",
            "cuda_runtime_redistribution_review_required",
            "cuda_vendor_runtime_terms_review_required",
            "third_party_notice_and_license_review_required",
            "managed_bat_install_and_activation_acceptance_required",
        ];
        let shipped = lock.families.iter().flat_map(|family| family.blockers.iter().map(String::as_str));
        for code in known.into_iter().chain(shipped) {
            let (zh, en) = assert_bilingual(code);
            assert_ne!(zh, fallback.0, "{code}: missing specific Chinese explanation");
            assert_ne!(en, fallback.1, "{code}: missing specific English explanation");
        }
    }

    #[test]
    fn update_helper_must_be_outside_program_and_data() {
        let workspace = crate::tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let root = workspace.join(format!(".update-helper-{}", crate::new_session_id()));
        fs::create_dir(&root).unwrap();
        let program = root.join("program");
        let data = root.join("data");
        fs::create_dir(&program).unwrap();
        fs::create_dir(&data).unwrap();
        let files = [program.join("helper.exe"), data.join("helper.exe"), root.join("helper.exe")];
        for file in &files { fs::write(file, b"fixture bytes, not executed").unwrap(); }
        let context = ManagedContext { installation_root: program.clone(), resource_root: program.clone(),
            state_root: root.join("unused"), data_root: data.clone(), build_id: String::new(), version: String::new() };
        for file in &files[..2] {
            assert!(require_independent_update_helper(&context, file).unwrap_err()
                .starts_with("maintenance.update.independent_helper_required"));
        }
        require_independent_update_helper(&context, &files[2]).unwrap();
        for file in &files { fs::remove_file(file).unwrap(); }
        for directory in [program, data, root] { fs::remove_dir(directory).unwrap(); }
    }
}
