use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug)]
pub(crate) enum CommandRunError {
    Io(std::io::Error),
    TimedOut,
}

impl CommandRunError {
    pub(crate) fn into_io_error(self) -> std::io::Error {
        match self {
            Self::Io(error) => error,
            Self::TimedOut => {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "PostgreSQL command timed out")
            }
        }
    }
}

pub(crate) fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

pub(crate) fn path_for_process(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let value = path.as_os_str().to_string_lossy();
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub(crate) fn command_output_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<Output, CommandRunError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(CommandRunError::Io)?;
    wait_until_exit(&mut child, timeout)?;
    child.wait_with_output().map_err(CommandRunError::Io)
}

pub(crate) fn command_status_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<ExitStatus, CommandRunError> {
    let mut child = command.spawn().map_err(CommandRunError::Io)?;
    wait_until_exit(&mut child, timeout)
}

fn wait_until_exit(child: &mut Child, timeout: Duration) -> Result<ExitStatus, CommandRunError> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(CommandRunError::Io)? {
            return Ok(status);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CommandRunError::TimedOut);
        }
        thread::sleep(COMMAND_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_error_preserves_timed_out_io_kind() {
        assert_eq!(
            CommandRunError::TimedOut.into_io_error().kind(),
            std::io::ErrorKind::TimedOut
        );
    }
}
