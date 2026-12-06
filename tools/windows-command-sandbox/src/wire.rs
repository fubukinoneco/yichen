use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

pub const PROTOCOL: &str = "yichen.windows-command-sandbox.v1";
pub const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_ENV_WORDS: usize = 16 * 1024;
const MAX_ROOTS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub volume_serial: u32,
    pub file_index: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    protocol: String,
    pub host_pid: u32,
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub scratch: String,
    pub read_roots: Vec<String>,
    pub write_roots: Vec<String>,
    pub deny_roots: Vec<String>,
    pub protected_roots: Vec<String>,
    pub identities: BTreeMap<String, Identity>,
    pub env: BTreeMap<String, String>,
    pub timeout_ms: u32,
    pub max_output_bytes: usize,
}

pub fn decode(bytes: &[u8]) -> Result<Request, &'static str> {
    // serde diagnostics can contain request data, which is not safe to relay.
    let request: Request = serde_json::from_slice(bytes).map_err(|_| "invalid request JSON")?;
    if request.protocol != PROTOCOL {
        return Err("unsupported command sandbox protocol");
    }
    if request.host_pid == 0
        || !(1..=600_000).contains(&request.timeout_ms)
        || !(1..=1_048_576).contains(&request.max_output_bytes)
        || request.args.len() > 512
    {
        return Err("invalid command or resource limits");
    }
    let roots = request.read_roots.len()
        + request.write_roots.len()
        + request.deny_roots.len()
        + request.protected_roots.len();
    if roots > MAX_ROOTS || request.identities.len() > MAX_ROOTS + 2 {
        return Err("too many filesystem roots or identities");
    }
    if request.protected_roots.is_empty() {
        return Err("protected filesystem roots are required");
    }
    let mut env_keys = std::collections::BTreeSet::new();
    let mut env_words = 1;
    for (key, value) in &request.env {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'(' || b == b')')
            || value.contains('\0')
            || !env_keys.insert(key.to_ascii_uppercase())
        {
            return Err("invalid or duplicate child environment key");
        }
        env_words += key.len() + value.encode_utf16().count() + 2;
    }
    if env_words > MAX_ENV_WORDS {
        return Err("child environment exceeds size limit");
    }
    Ok(request)
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    Exited,
    TimedOut,
    OutputLimited,
    PolicyDenied,
    SandboxUnavailable,
    InternalError,
    Cancelled,
}

#[derive(Serialize)]
pub struct Evidence {
    phase: &'static str,
    backend: &'static str,
    psec_required: bool,
    deny_paths: bool,
    network_blocked: bool,
    allow_dacl_mutation: bool,
    job_kill_on_close: bool,
}

#[derive(Serialize)]
pub struct Response {
    protocol: &'static str,
    helper_version: &'static str,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    stdout_b64: String,
    stderr_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<Evidence>,
}

impl Response {
    pub fn error(status: Status, detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..Self::new(status)
        }
    }

    pub fn ready() -> Self {
        let mut response = Self::new(Status::Ready);
        response.evidence = Some(Self::psec_evidence("capability_probe"));
        response
    }

    pub fn completed(status: Status, exit_code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Self {
        Self {
            exit_code,
            stdout_b64: STANDARD.encode(stdout),
            stderr_b64: STANDARD.encode(stderr),
            evidence: Some(Self::psec_evidence("executed")),
            ..Self::new(status)
        }
    }

    fn new(status: Status) -> Self {
        Self {
            protocol: PROTOCOL,
            helper_version: HELPER_VERSION,
            status,
            detail: None,
            exit_code: None,
            stdout_b64: String::new(),
            stderr_b64: String::new(),
            evidence: None,
        }
    }

    fn psec_evidence(phase: &'static str) -> Evidence {
        Evidence {
            phase,
            backend: "windows_psec",
            psec_required: true,
            deny_paths: true,
            network_blocked: true,
            allow_dacl_mutation: false,
            job_kill_on_close: true,
        }
    }
}

#[cfg(test)]
pub fn fixture_request() -> Request {
    Request {
        protocol: PROTOCOL.to_owned(),
        host_pid: std::process::id(),
        executable: String::new(),
        args: Vec::new(),
        cwd: String::new(),
        scratch: String::new(),
        read_roots: Vec::new(),
        write_roots: Vec::new(),
        deny_roots: Vec::new(),
        protected_roots: vec!["protected".to_owned()],
        identities: BTreeMap::new(),
        env: BTreeMap::new(),
        timeout_ms: 1000,
        max_output_bytes: 1024,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strictly_rejects_protocol_shape_and_limits() {
        let mut value = serde_json::to_value(fixture_request()).unwrap();
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_ok());
        for (key, bad) in [
            ("network", json!("allow")),
            ("protocol", json!("v0")),
            ("host_pid", json!(0)),
            ("max_output_bytes", json!(1_048_577)),
            ("timeout_ms", json!(0)),
            ("protected_roots", json!([])),
            ("env", json!({"PATH":"one","Path":"two"})),
            ("env", json!({"KEY=INJECT":"one"})),
        ] {
            let mut bad_value = value.clone();
            bad_value[key] = bad;
            assert!(
                decode(&serde_json::to_vec(&bad_value).unwrap()).is_err(),
                "{key}"
            );
        }
        value.as_object_mut().unwrap().remove("identities");
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
    }

    #[test]
    fn absent_backend_never_claims_runtime_evidence() {
        let value =
            serde_json::to_value(Response::error(Status::SandboxUnavailable, "unavailable"))
                .unwrap();
        assert!(value.get("evidence").is_none());
        assert!(value.get("exit_code").is_none());
        assert_eq!(value["status"], "sandbox_unavailable");
    }
}
