use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use base64ct::{Base64, Encoding};
use serde_json::Value;
use super::{RendererLifetime, WakeSnapshot};
use yichen_webview_native::KillOnCloseJob;

const HOST_SOURCE: &str = include_str!("sapi-host.ps1");
const MAX_OUTPUT: u64 = 3 * 1024 * 1024;

pub(super) struct WakeProcess {
    pub session_id: String,
    snapshot: Arc<(Mutex<WakeSnapshot>, Condvar)>,
    stop: Arc<AtomicBool>,
}

impl WakeProcess {
    pub fn start(session_id: String, keyword: &str, language: &str, renderer: Arc<RendererLifetime>, generation: u64,
        closed: impl Fn(WakeSnapshot) + Send + 'static) -> Result<Self, &'static str> {
        let (mut child, job) = spawn_host(&serde_json::json!({"action": "wake", "keyword": keyword, "language": language}))?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill(); let _ = child.wait();
            return Err("speech.wake_host_unavailable");
        };
        let (sender, receiver) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).take(16 * 1024).lines() {
                let Ok(line) = line else { break; };
                let Ok(value) = serde_json::from_str::<Value>(&line) else { continue; };
                if sender.send(value).is_err() { break; }
            }
        });
        let snapshot = Arc::new((Mutex::new(WakeSnapshot::starting(session_id.clone())), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_snapshot = Arc::clone(&snapshot);
        let worker_stop = Arc::clone(&stop);
        std::thread::spawn(move || supervise(&mut child, job, receiver, worker_snapshot, worker_stop, renderer, generation, closed));
        Ok(Self { session_id, snapshot, stop })
    }

    pub fn poll(&self) -> Result<WakeSnapshot, &'static str> {
        self.snapshot.0.lock().map(|snapshot| snapshot.clone()).map_err(|_| "speech.wake_state_unavailable")
    }

    pub fn stop(&self) -> Result<WakeSnapshot, &'static str> {
        self.stop.store(true, Ordering::Release);
        let snapshot = self.snapshot.0.lock().map_err(|_| "speech.wake_state_unavailable")?;
        let (snapshot, _) = self.snapshot.1.wait_timeout_while(snapshot, Duration::from_secs(3), |snapshot| !snapshot.microphone_released)
            .map_err(|_| "speech.wake_state_unavailable")?;
        if !snapshot.microphone_released { return Err("speech.wake_release_failed"); }
        Ok(snapshot.clone())
    }
}

impl Drop for WakeProcess { fn drop(&mut self) { self.stop.store(true, Ordering::Release); } }

fn supervise(child: &mut Child, _job: KillOnCloseJob, receiver: mpsc::Receiver<Value>, shared: Arc<(Mutex<WakeSnapshot>, Condvar)>, stop: Arc<AtomicBool>, renderer: Arc<RendererLifetime>, generation: u64,
    closed: impl Fn(WakeSnapshot)) {
    let mut terminal = None;
    let mut killed = false;
    let mut kill_code = None;
    loop {
        while let Ok(event) = receiver.try_recv() {
            match event.get("phase").and_then(Value::as_str) {
                Some("listening") => {
                    if let Ok(mut snapshot) = shared.0.lock() { snapshot.phase = "listening".into(); }
                }
                Some("woke") | Some("failed") => terminal = Some(event),
                _ => {}
            }
        }
        if !killed && (stop.load(Ordering::Acquire) || !renderer.owns(generation)) {
            killed = true;
            kill_code = if stop.load(Ordering::Acquire) { None } else { Some("speech.wake_renderer_unavailable") };
            let _ = child.kill();
        }
        match child.try_wait() {
            Ok(Some(exit)) => {
                // The stdout reader can deliver the final line just after process exit.
                while let Ok(event) = receiver.recv_timeout(Duration::from_millis(50)) {
                    if matches!(event.get("phase").and_then(Value::as_str), Some("woke" | "failed")) { terminal = Some(event); }
                }
                complete(&shared, terminal.as_ref(), exit.success(), killed, kill_code, &closed);
                break;
            }
            Err(_) => {
                // Never advertise release from an I/O error alone: confirm process death.
                let _ = child.kill();
                if child.wait().is_ok() {
                    complete(&shared, None, false, false, Some("speech.wake_host_failed"), &closed);
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn complete(shared: &(Mutex<WakeSnapshot>, Condvar), terminal: Option<&Value>, success: bool, killed: bool, code: Option<&str>,
    closed: &impl Fn(WakeSnapshot)) {
    let completed = shared.0.lock().ok().map(|mut snapshot| {
        finish_snapshot(&mut snapshot, terminal, success, killed, code);
        shared.1.notify_all();
        snapshot.clone()
    });
    if let Some(snapshot) = completed { closed(snapshot); }
}

pub(super) fn finish_snapshot(snapshot: &mut WakeSnapshot, terminal: Option<&Value>, success: bool, killed: bool, code: Option<&str>) {
    snapshot.microphone_released = true;
    snapshot.phase = if killed { "stopped" } else if success && terminal.and_then(|v| v.get("phase")).and_then(Value::as_str) == Some("woke") { "woke" } else { "failed" }.into();
    snapshot.code = code.map(str::to_owned).or_else(|| terminal.and_then(|v| v.get("code")).and_then(Value::as_str).map(str::to_owned));
    if snapshot.phase == "failed" && snapshot.code.is_none() { snapshot.code = Some("speech.wake_host_failed".into()); }
}

pub(super) fn run_host(request: Value) -> Result<Value, &'static str> {
    let (mut child, _job) = spawn_host(&request)?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill(); let _ = child.wait();
        return Err("speech.wake_host_unavailable");
    };
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let read = stdout.take(MAX_OUTPUT + 1).read_to_end(&mut output);
        let _ = sender.send((read.is_ok(), output));
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Err(_) => {
                let _ = child.kill(); let _ = child.wait();
                return Err("speech.wake_host_failed");
            }
            Ok(None) => {}
        }
        if Instant::now() >= deadline {
            let _ = child.kill(); let _ = child.wait();
            return Err("speech.wake_host_timed_out");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let (read, output) = receiver.recv_timeout(Duration::from_secs(1)).map_err(|_| "speech.wake_host_failed")?;
    if !read || output.len() as u64 > MAX_OUTPUT { return Err("speech.cue_output_invalid"); }
    let value: Value = serde_json::from_slice(&output).map_err(|_| "speech.wake_host_failed")?;
    if let Some(code) = value.get("code").and_then(Value::as_str) {
        if value.get("phase").and_then(Value::as_str) == Some("failed") { return Err(host_error(code)); }
    }
    Ok(value)
}

fn host_error(code: &str) -> &'static str {
    match code {
        "speech.cue_voice_unavailable" => "speech.cue_voice_unavailable",
        "speech.wake_language_unavailable" => "speech.wake_language_unavailable",
        _ => "speech.wake_engine_unavailable",
    }
}

fn spawn_host(request: &Value) -> Result<(Child, KillOnCloseJob), &'static str> {
    use std::os::windows::process::CommandExt;
    let source: Vec<u8> = HOST_SOURCE.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut command = Command::new(std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("speech.wake_host_unavailable")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe"));
    command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", &Base64::encode_string(&source)])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(|_| "speech.wake_host_unavailable")?;
    let job = match KillOnCloseJob::assign(&child) {
        Ok(job) => job,
        Err(_) => {
            let _ = child.kill(); let _ = child.wait();
            return Err("speech.wake_lifecycle_unavailable");
        }
    };
    let result = child.stdin.take().ok_or("speech.wake_host_unavailable").and_then(|mut stdin| {
        serde_json::to_writer(&mut stdin, request).map_err(|_| "speech.wake_request_invalid")?;
        stdin.write_all(b"\n").map_err(|_| "speech.wake_host_unavailable")
    });
    if let Err(code) = result { let _ = child.kill(); let _ = child.wait(); return Err(code); }
    Ok((child, job))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wake_release_requires_confirmed_exit_and_successful_wake() {
        let mut snapshot = WakeSnapshot::starting("session".into());
        assert!(!snapshot.microphone_released);
        finish_snapshot(&mut snapshot, Some(&serde_json::json!({"phase": "woke"})), true, false, None);
        assert_eq!(snapshot.phase, "woke"); assert!(snapshot.microphone_released);
        finish_snapshot(&mut snapshot, Some(&serde_json::json!({"phase": "woke"})), false, false, None);
        assert_eq!(snapshot.phase, "failed");
        finish_snapshot(&mut snapshot, None, true, true, Some("speech.wake_renderer_unavailable"));
        assert_eq!(snapshot.phase, "stopped"); assert_eq!(snapshot.code.as_deref(), Some("speech.wake_renderer_unavailable"));
    }
    #[test]
    fn wake_host_is_fixed_source_and_stdin_data_without_execution_policy_override() {
        assert!(HOST_SOURCE.contains("[Console]::ReadLine() | ConvertFrom-Json"));
        assert!(!HOST_SOURCE.contains("Invoke-Expression")); assert!(!HOST_SOURCE.contains("DictationGrammar"));
        assert!(HOST_SOURCE.find("$recognizer.Dispose()\n                $recognizer = $null\n                Emit").is_some());
    }
}
