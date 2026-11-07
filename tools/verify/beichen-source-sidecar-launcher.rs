use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CONTROL_FILE_LIMIT: u64 = 4 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn read_control_file(path: &Path, required: bool) -> Result<Option<String>, &'static str> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot read control file"),
    };
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > CONTROL_FILE_LIMIT {
        return Err("invalid control file");
    }

    let bytes = fs::read(path).map_err(|_| "cannot read control file")?;
    let text = String::from_utf8(bytes).map_err(|_| "control file is not UTF-8")?;
    let value = text.trim();
    if value.is_empty() || value.contains('\0') || value.contains('\r') || value.contains('\n') {
        return Err("invalid control file value");
    }
    Ok(Some(value.to_owned()))
}

fn source_root(launcher_dir: &Path) -> Result<PathBuf, &'static str> {
    let value = read_control_file(&launcher_dir.join("source-root.txt"), true)?
        .ok_or("missing source root")?;
    let configured = PathBuf::from(value);
    if !configured.is_absolute() {
        return Err("source root must be absolute");
    }
    let canonical = configured
        .canonicalize()
        .map_err(|_| "source root is unavailable")?;
    if !canonical.is_dir() {
        return Err("source root is not a directory");
    }
    Ok(canonical)
}

fn python_command(launcher_dir: &Path) -> Result<OsString, &'static str> {
    let Some(value) = read_control_file(&launcher_dir.join("python-command.txt"), false)? else {
        return Ok(OsString::from("python"));
    };
    let path = Path::new(&value);
    if path.is_absolute() {
        let canonical = path
            .canonicalize()
            .map_err(|_| "python command is unavailable")?;
        if !canonical.is_file() {
            return Err("python command is not a file");
        }
        return Ok(canonical.into_os_string());
    }

    let mut components = path.components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err("python command must be a name or absolute path");
    }
    Ok(OsString::from(value))
}

fn run() -> Result<i32, &'static str> {
    let executable = env::current_exe().map_err(|_| "cannot locate launcher")?;
    let launcher_dir = executable
        .parent()
        .ok_or("cannot locate launcher directory")?;
    let source_root = source_root(launcher_dir)?;
    let python = python_command(launcher_dir)?;
    let entrypoint = source_root.join("tools/sidecar/beichen-sidecar-entry.py");
    if !entrypoint.is_file() {
        return Err("sidecar entrypoint is unavailable");
    }
    let mut python_paths = vec![source_root.clone()];
    if let Some(existing) = env::var_os("PYTHONPATH") {
        python_paths.extend(env::split_paths(&existing));
    }
    let python_path = env::join_paths(python_paths).map_err(|_| "invalid Python source path")?;

    let mut command = Command::new(python);
    command
        .arg(entrypoint)
        .args(env::args_os().skip(1))
        .current_dir(source_root)
        .env("PYTHONPATH", python_path)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let status = command.status().map_err(|_| "cannot start sidecar")?;
    Ok(status.code().unwrap_or(1))
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(message) => {
            eprintln!("beichen source launcher: {message}");
            std::process::exit(1);
        }
    }
}
