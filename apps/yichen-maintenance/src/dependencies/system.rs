#[derive(Clone, Debug, Default)]
pub(super) struct SystemObservation {
    pub webview2_version: Option<String>,
    pub vc_version: Option<String>,
}

#[cfg(not(windows))]
pub(super) fn observe() -> SystemObservation {
    SystemObservation::default()
}

#[cfg(windows)]
pub(super) fn observe() -> SystemObservation {
    SystemObservation {
        webview2_version: yichen_webview_native::runtime::available_system_version().ok(),
        vc_version: {
            let key =
                "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\VisualStudio\\14.0\\VC\\Runtimes\\x64";
            registry_output(key, "Installed")
                .filter(|raw| parse_installed(raw))
                .and_then(|_| registry_version(key, "Version"))
        },
    }
}

#[cfg(windows)]
fn registry_version(key: &str, value: &str) -> Option<String> {
    parse_version(&registry_output(key, value)?, value)
}

#[cfg(windows)]
fn registry_output(key: &str, value: &str) -> Option<String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let system_root = std::env::var_os("SystemRoot")?;
    let command = std::path::PathBuf::from(system_root).join("System32/reg.exe");
    if !command.is_absolute() || !command.is_file() {
        return None;
    }
    let mut child = Command::new(command)
        .args(["query", key, "/v", value])
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if started.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut raw = Vec::new();
    child.stdout.take()?.take(8193).read_to_end(&mut raw).ok()?;
    if raw.len() > 8192 {
        return None;
    }
    Some(String::from_utf8_lossy(&raw).into_owned())
}

#[cfg(any(windows, test))]
fn parse_installed(raw: &str) -> bool {
    raw.lines().any(|line| {
        let words = line.split_whitespace().collect::<Vec<_>>();
        words.len() == 3
            && words[0] == "Installed"
            && words[1] == "REG_DWORD"
            && words[2]
                .strip_prefix("0x")
                .and_then(|value| u32::from_str_radix(value, 16).ok())
                == Some(1)
    })
}

#[cfg(any(windows, test))]
fn parse_version(raw: &str, field: &str) -> Option<String> {
    raw.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        if words.next()? != field || words.next()? != "REG_SZ" {
            return None;
        }
        let value = words.next()?.trim_start_matches('v');
        let components = value.split('.').collect::<Vec<_>>();
        if words.next().is_some()
            || components.len() != 4
            || value.len() > 64
            || components
                .iter()
                .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
            || components
                .iter()
                .all(|part| part.bytes().all(|byte| byte == b'0'))
        {
            return None;
        }
        Some(value.to_string())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn registry_only_accepts_the_named_nonzero_numeric_version() {
        assert_eq!(
            super::parse_version("pv REG_SZ 150.0.1.2", "pv").as_deref(),
            Some("150.0.1.2")
        );
        assert_eq!(
            super::parse_version("Version REG_SZ v14.50.1234.0", "Version").as_deref(),
            Some("14.50.1234.0")
        );
        for raw in [
            "pv REG_SZ 0.0.0.0",
            "pv REG_SZ PRIVATE-STRING",
            "other REG_SZ 150.0.1.2",
            "pv REG_SZ 1.2.3.4 extra",
        ] {
            assert_eq!(super::parse_version(raw, "pv"), None);
        }
        assert!(super::parse_installed("Installed REG_DWORD 0x1"));
        assert!(!super::parse_installed("Installed REG_DWORD 0x0"));
    }
}
