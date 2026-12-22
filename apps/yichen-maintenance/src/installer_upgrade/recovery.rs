use std::ffi::OsString;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::installer_program::{InstallerRecoveryMedia, open_recovery_media};
use crate::manifest::lower_hex;
use crate::transaction::setup_recovery::{self, Action, CandidateState, Review, Scope};
use crate::{MaintenanceResult, PriorBackupRetirement, prior_backup_retirement, tree};

const NON_INTERACTIVE: &str = "installer.recovery_interactive_console_required";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome { CommitFinished, CommitRetainedWarning, RollbackFinished, Declined }

impl Outcome {
    fn exit_code(self) -> i32 {
        match self { Self::CommitFinished => 0, Self::CommitRetainedWarning => 10, Self::RollbackFinished => 20, Self::Declined => 3 }
    }
}

struct Failure {
    error: String,
    after_confirmation: bool,
}

impl From<String> for Failure {
    fn from(error: String) -> Self { Self { error, after_confirmation: false } }
}

pub(super) fn run_cli(args: &[OsString]) -> i32 {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    if !interactive {
        eprintln!("{NON_INTERACTIVE}");
        return 2;
    }
    let code = match run(args) {
        Ok(outcome) => {
            let message = match outcome {
                Outcome::CommitFinished => "\u{5df2}\u{63d0}\u{4ea4}\u{7684}\u{7248}\u{672c}\u{672a}\u{66f4}\u{6362}\u{ff1b}\u{4ec5}\u{5b8c}\u{6210}\u{8fd9}\u{6b21}\u{5207}\u{6362}\u{7684}\u{6536}\u{5c3e}\u{3002}",
                Outcome::CommitRetainedWarning => "\u{5df2}\u{63d0}\u{4ea4}\u{7684}\u{7248}\u{672c}\u{672a}\u{66f4}\u{6362}\u{ff1b}\u{5df2}\u{6536}\u{5c3e}\u{ff0c}\u{672a}\u{7ee7}\u{7eed}\u{6e05}\u{7406}\u{65e7}\u{5907}\u{4efd}\u{3002}",
                Outcome::RollbackFinished => "\u{672a}\u{63d0}\u{4ea4}\u{7684}\u{7a0b}\u{5e8f}\u{5207}\u{6362}\u{5df2}\u{6062}\u{590d}\u{81f3}\u{539f}\u{7248}\u{ff0c}\u{672a}\u{91cd}\u{8dd1}\u{5347}\u{7ea7}\u{3002}",
                Outcome::Declined => "\u{5df2}\u{53d6}\u{6d88}\u{ff0c}\u{672a}\u{4fee}\u{6539}\u{6240}\u{9009}\u{5b89}\u{88c5}\u{6216}\u{5176}\u{6062}\u{590d}\u{70b9}\u{3002}",
            };
            println!("{message}");
            outcome.exit_code()
        }
        Err(Failure { error, after_confirmation }) => {
            eprintln!("{error}");
            eprintln!("\u{8bf7}\u{4fdd}\u{7559}\u{539f}\u{5b89}\u{88c5}\u{3001}\u{6240}\u{6709}\u{6570}\u{636e}\u{548c}\u{6062}\u{590d}\u{6750}\u{6599}\u{ff0c}\u{4e0d}\u{8981}\u{8986}\u{76d6}\u{3001}\u{91cd}\u{8bd5}\u{5347}\u{7ea7}\u{6216}\u{624b}\u{5de5}\u{5220}\u{9664}\u{3002}");
            if after_confirmation { 30 } else { 2 }
        }
    };
    println!("\u{9000}\u{51fa}\u{63a7}\u{5236}\u{53f0}\u{4e0d}\u{4f1a}\u{542f}\u{52a8}\u{7a0b}\u{5e8f}\u{3002}\u{6309}\u{56de}\u{8f66}\u{5173}\u{95ed}\u{6b64}\u{7a97}\u{53e3}\u{3002}");
    let _ = io::stdin().lock().take(256).read_line(&mut String::new());
    code
}

struct Arguments<'a> {
    target: &'a Path,
    staging: &'a Path,
    assets: &'a Path,
    descriptor: &'a str,
}

fn parse(args: &[OsString]) -> MaintenanceResult<Arguments<'_>> {
    match args {
        [command, staging_flag, staging, assets_flag, assets, digest_flag, digest, target_flag, target]
            if command == "installer-recover" && staging_flag == "--staging-root" && assets_flag == "--asset-root"
                && digest_flag == "--descriptor-sha256" && target_flag == "--target-root" =>
        {
            let descriptor = digest.to_str().filter(|value| lower_hex(value, 64)).ok_or("installer.recovery_arguments_invalid")?;
            Ok(Arguments { staging: Path::new(staging), assets: Path::new(assets), target: Path::new(target), descriptor })
        }
        _ => Err("installer.recovery_arguments_invalid".into()),
    }
}

fn run(args: &[OsString]) -> Result<Outcome, Failure> {
    let args = parse(args)?;
    let scope = Scope::open(args.target)?;
    let staging = tree::canonical_root(args.staging)?;
    let assets = tree::canonical_container(args.assets)?;
    for protected in [&scope.installation, &scope.data] {
        if tree::overlaps(protected, &staging)? || tree::overlaps(protected, &assets)? {
            return Err("installer.recovery_media_overlaps_installation".to_owned().into());
        }
    }
    let executable = std::env::current_exe().map_err(|_| "installer.helper_unavailable".to_owned())?;
    println!("\u{6b63}\u{5728}\u{9a8c}\u{8bc1}\u{6b64} Setup \u{7684}\u{5b8c}\u{6574}\u{7a0b}\u{5e8f}\u{5206}\u{5377}\u{ff0c}\u{4e0d}\u{4f1a}\u{5b89}\u{88c5}\u{6216}\u{4e0b}\u{8f7d}\u{7a0b}\u{5e8f}\u{3002}");
    let media = open_recovery_media(&staging, &assets, args.descriptor, &executable)?;
    recover(&scope, &media, args.descriptor, Duration::from_secs(180), |review| confirm(&scope, review))
}

fn recover(scope: &Scope, media: &InstallerRecoveryMedia, descriptor: &str, timeout: Duration,
    confirm: impl FnOnce(&Review) -> MaintenanceResult<bool>) -> Result<Outcome, Failure> {
    let candidate = media.archive.release();
    let approved = setup_recovery::review(scope, candidate, descriptor)?;
    if !confirm(&approved)? { return Ok(Outcome::Declined); }
    let done = setup_recovery::execute(scope, candidate, descriptor, &approved, timeout)
        .map_err(|error| Failure { error, after_confirmation: true })?;
    Ok(match approved.action {
        Action::FinishCommit if done.error_code.is_some() || prior_backup_retirement(&done).0 == PriorBackupRetirement::RetainedWarning =>
            Outcome::CommitRetainedWarning,
        Action::FinishCommit => Outcome::CommitFinished,
        Action::FinishRollback | Action::RestorePrevious => Outcome::RollbackFinished,
    })
}

fn confirm(scope: &Scope, review: &Review) -> MaintenanceResult<bool> {
    let action = match review.action {
        Action::RestorePrevious => "\u{8fd9}\u{6b21}\u{5207}\u{6362}\u{5c1a}\u{672a}\u{63d0}\u{4ea4}\u{3002}\u{6062}\u{590d}\u{539f}\u{5df2}\u{9a8c}\u{8bc1}\u{7a0b}\u{5e8f}\u{9009}\u{62e9}\u{ff0c}\u{4fdd}\u{5168}\u{5019}\u{9009}\u{548c}\u{5907}\u{4efd}\u{ff1b}\u{4e0d}\u{91cd}\u{65b0}\u{6267}\u{884c}\u{5347}\u{7ea7}\u{3002}",
        Action::FinishRollback => "\u{7a0b}\u{5e8f}\u{5df2}\u{6062}\u{590d}\u{81f3}\u{539f}\u{7248}\u{3002}\u{53ea}\u{7ed3}\u{6e05}\u{5f53}\u{524d}\u{4f1a}\u{8bdd}\u{4ecd}\u{4fdd}\u{7559}\u{7684}\u{7ef4}\u{62a4}\u{6807}\u{8bb0}\u{3002}",
        Action::FinishCommit => "\u{76ee}\u{6807}\u{7248}\u{672c}\u{5df2}\u{63d0}\u{4ea4}\u{3002}\u{53ea}\u{5b8c}\u{6210}\u{6536}\u{5c3e}\u{ff0c}\u{4e0d}\u{56de}\u{9000}\u{3001}\u{4e0d}\u{5b89}\u{88c5}\u{3001}\u{4e0d}\u{7ee7}\u{7eed}\u{6e05}\u{7406}\u{65e7}\u{5907}\u{4efd}\u{3002}",
    };
    let state = match review.candidate_state {
        CandidateState::NotInstalled => "\u{5019}\u{9009}\u{5c1a}\u{672a}\u{8fdb}\u{5165}\u{6b63}\u{5f0f}\u{7a0b}\u{5e8f}\u{69fd}",
        CandidateState::InactiveSlot => "\u{5019}\u{9009}\u{69fd}\u{5b58}\u{5728}\u{ff0c}\u{4f46}\u{5c1a}\u{672a}\u{88ab}\u{9009}\u{4e2d}",
        CandidateState::SelectedSlot => "\u{5019}\u{9009}\u{69fd}\u{5f53}\u{524d}\u{5df2}\u{88ab}\u{9009}\u{4e2d}",
        CandidateState::Preserved => "\u{5019}\u{9009}\u{5df2}\u{79fb}\u{81f3}\u{6062}\u{590d}\u{4f1a}\u{8bdd}\u{4fdd}\u{5168}",
    };
    println!("{action}\n{state} ({:?})", review.phase);
    println!("\u{5b89}\u{88c5}\u{ff1a}{:?}\nData\u{ff1a}{:?}\n\u{4e8b}\u{52a1}\u{ff1a}{}\n\u{8bb0}\u{5f55}\u{ff1a}{:?}", scope.installation, scope.data, review.session_id, review.journal_path);
    println!("\u{539f}\u{7248}\u{ff1a}{} ({})\n\u{76ee}\u{6807}\u{ff1a}{} ({})", review.previous_version, review.previous_build_id, review.candidate_version, review.candidate_build_id);
    println!("Setup descriptor SHA-256: {}", review.descriptor_sha256);
    println!("\u{4e0d}\u{4f1a}\u{542f}\u{52a8}\u{6613}\u{8fb0}\u{3001}\u{6062}\u{590d}\u{4e1a}\u{52a1}\u{6570}\u{636e}\u{6216}\u{5220}\u{9664}\u{65e7}\u{6062}\u{590d}\u{70b9}\u{3002}\u{7cbe}\u{786e}\u{8f93}\u{5165} RECOVER \u{624d}\u{6267}\u{884c}\u{ff0c}\u{56de}\u{8f66}\u{6216}\u{5176}\u{4ed6}\u{8f93}\u{5165}\u{53d6}\u{6d88}\u{3002}");
    io::stdout().flush().map_err(|_| "installer.recovery_confirmation_unavailable")?;
    let mut answer = String::new();
    io::stdin().lock().take(16).read_line(&mut answer).map_err(|_| "installer.recovery_confirmation_unavailable")?;
    Ok(accepted(&answer))
}

fn accepted(answer: &str) -> bool { matches!(answer, "RECOVER\n" | "RECOVER\r\n") }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_setup_recovery_requires_exact_interactive_answer_and_has_no_consent_option() {
        for answer in ["", "\n", "RECOVER", "recover\n", "YES\n", " RECOVER\n", "RECOVER \n", "RECOVER\nNEXT"] {
            assert!(!accepted(answer), "unexpected acceptance of {answer:?}");
        }
        assert!(accepted("RECOVER\n") && accepted("RECOVER\r\n"));
        let mut args = ["installer-recover", "--staging-root", "staging", "--asset-root", "assets", "--descriptor-sha256",
            &"a".repeat(64), "--target-root", "installation"].into_iter().map(OsString::from).collect::<Vec<_>>();
        assert!(parse(&args).is_ok());
        for option in ["--confirm", "--yes", "--data-root", "--journal", "--resume-receipt", "--silent"] {
            args.push(option.into());
            assert!(parse(&args).is_err());
            args.pop();
        }
    }
}
