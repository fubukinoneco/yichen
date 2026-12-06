use std::cell::Cell;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use serde::Serialize;

use crate::{MaintenanceResult, tree};

const UNAVAILABLE: &str = "maintenance.update.desktop_window_unavailable";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Message {
    Progress { title: &'static str, detail: &'static str },
    Confirm { title: &'static str, detail: String, action: Reply, primary: &'static str, cancel: &'static str },
    Finished { title: &'static str, detail: String, restart: bool, primary: &'static str },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reply { Ready, Apply, Waive, Cancel, Restart, RecoverRepair, CheckModels, SelectModel, RestoreModels, CancelModels }

impl Reply {
    fn parse(line: &[u8]) -> Option<Self> {
        match line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n"))? {
            b"ready" => Some(Self::Ready),
            b"apply" => Some(Self::Apply),
            b"waive" => Some(Self::Waive),
            b"cancel" => Some(Self::Cancel),
            b"restart" => Some(Self::Restart),
            b"recover_repair" => Some(Self::RecoverRepair),
            b"check_models" => Some(Self::CheckModels),
            b"select_model" => Some(Self::SelectModel),
            b"restore_models" => Some(Self::RestoreModels),
            b"cancel_models" => Some(Self::CancelModels),
            _ => None,
        }
    }

    fn is_model_approval(self) -> bool {
        matches!(self, Self::CheckModels | Self::SelectModel | Self::RestoreModels)
    }
}

pub(super) struct Dialog {
    messages: SyncSender<Message>,
    replies: Receiver<Reply>,
    models_cancelled: Cell<bool>,
}

impl Dialog {
    pub(super) fn open() -> MaintenanceResult<Self> {
        let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(UNAVAILABLE)?);
        let powershell = system.join("System32/WindowsPowerShell/v1.0/powershell.exe");
        tree::canonical_root(powershell.parent().ok_or(UNAVAILABLE)?)?;
        // Serviced Windows binaries can be hard-linked to WinSxS.
        tree::plain_file(&powershell)?;
        let mut child = Command::new(powershell)
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-STA", "-Command", include_str!("dialog.ps1")])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(|_| UNAVAILABLE)?;
        let mut input = child.stdin.take().ok_or(UNAVAILABLE)?;
        let mut output = BufReader::new(child.stdout.take().ok_or(UNAVAILABLE)?);
        let (messages, work) = mpsc::sync_channel(32);
        let (replies, choices) = mpsc::sync_channel(4);
        // A window that stops reading must not hold the transaction thread in a pipe write.
        std::thread::Builder::new().spawn(move || {
            for message in work {
                if serde_json::to_writer(&mut input, &message).is_err()
                    || input.write_all(b"\n").and_then(|()| input.flush()).is_err() { break; }
            }
        }).map_err(|_| UNAVAILABLE)?;
        std::thread::Builder::new().spawn(move || {
            loop {
                let mut line = Vec::new();
                if (&mut output).take(32).read_until(b'\n', &mut line).is_err() { break; }
                let Some(reply) = Reply::parse(&line) else { break; };
                if replies.send(reply).is_err() { break; }
            }
            // Drop the pipe before reaping: a malformed reply cannot stall the Rust workflow.
            drop(output);
            drop(replies);
            let _ = child.wait();
        }).map_err(|_| UNAVAILABLE)?;
        if choices.recv_timeout(Duration::from_secs(8)).ok() != Some(Reply::Ready) {
            return Err(UNAVAILABLE.into());
        }
        Ok(Self { messages, replies: choices, models_cancelled: Cell::new(false) })
    }

    pub(super) fn progress_sink(&self) -> SyncSender<Message> { self.messages.clone() }

    pub(super) fn ask(&self, message: Message, affirmative: Reply) -> MaintenanceResult<bool> {
        let optional_models = affirmative.is_model_approval();
        if optional_models && self.models_cancelled.get() { return Ok(false); }
        self.messages.try_send(message).map_err(|_| UNAVAILABLE)?;
        match self.replies.recv() {
            Ok(reply) if reply == affirmative => Ok(true),
            Ok(Reply::CancelModels) if optional_models => {
                self.models_cancelled.set(true);
                Ok(false)
            }
            Err(_) => {
                if optional_models { self.models_cancelled.set(true); }
                Ok(false)
            }
            Ok(Reply::Cancel) => Ok(false),
            _ => Err(UNAVAILABLE.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_private_pipe_tokens_are_actions() {
        assert!(Reply::parse(b"restart\r\n") == Some(Reply::Restart));
        assert!(Reply::parse(b"apply\n") == Some(Reply::Apply));
        assert!(Reply::parse(b"waive\n") == Some(Reply::Waive));
        assert!(Reply::parse(b"recover_repair\n") == Some(Reply::RecoverRepair));
        assert!(Reply::parse(b"check_models\n") == Some(Reply::CheckModels));
        assert!(Reply::parse(b"select_model\r\n") == Some(Reply::SelectModel));
        assert!(Reply::parse(b"restore_models\r\n") == Some(Reply::RestoreModels));
        assert!(Reply::parse(b"cancel_models\r\n") == Some(Reply::CancelModels));
        for invalid in [b"restart".as_slice(), b" restart\n", b"RESTART\n", b"ready\nrestart\n"] {
            assert!(Reply::parse(invalid).is_none());
        }
    }

    #[test]
    fn a_closed_window_or_another_phase_cannot_authorize_model_restoration() {
        let message = || Message::Confirm { title: "models", detail: String::new(), action: Reply::RestoreModels,
            primary: "restore selected", cancel: "cancel" };
        for reply in [None, Some(Reply::Cancel), Some(Reply::CancelModels), Some(Reply::Apply), Some(Reply::SelectModel), Some(Reply::RestoreModels)] {
            let (messages, _work) = mpsc::sync_channel(1);
            let (replies, choices) = mpsc::sync_channel(1);
            if let Some(reply) = reply { replies.send(reply).unwrap(); }
            drop(replies);
            let decision = Dialog { messages, replies: choices, models_cancelled: Cell::new(false) }
                .ask(message(), Reply::RestoreModels);
            match reply {
                None | Some(Reply::Cancel | Reply::CancelModels) => assert!(!decision.unwrap()),
                Some(Reply::RestoreModels) => assert!(decision.unwrap()),
                _ => assert!(decision.is_err()),
            }
        }
    }

    #[test]
    fn cancelling_the_optional_phase_suppresses_further_model_prompts_but_not_the_result() {
        let (messages, work) = mpsc::sync_channel(1);
        let (replies, choices) = mpsc::sync_channel(1);
        let dialog = Dialog { messages, replies: choices, models_cancelled: Cell::new(false) };
        let message = |action| Message::Confirm { title: "models", detail: String::new(), action,
            primary: "select", cancel: "skip" };
        replies.send(Reply::CancelModels).unwrap();
        assert!(!dialog.ask(message(Reply::SelectModel), Reply::SelectModel).unwrap());
        assert!(work.try_recv().is_ok());
        assert!(!dialog.ask(message(Reply::RestoreModels), Reply::RestoreModels).unwrap());
        assert!(matches!(work.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(replies);
        assert!(!dialog.ask(Message::Finished { title: "framework verified", detail: String::new(), restart: false, primary: "close" }, Reply::Restart).unwrap());
        assert!(matches!(work.try_recv(), Ok(Message::Finished { .. })));
    }
}
