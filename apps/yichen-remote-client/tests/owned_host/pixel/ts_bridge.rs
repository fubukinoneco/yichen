use super::*;
use serde::Deserialize;
use std::{io::{BufRead, BufReader, Write}, process::{Child, ChildStdin, Command, Stdio}, sync::mpsc};
use yichen_contracts::{ServerPixelRoomMapUploadAbort, ServerPixelRoomMapWritePart};
use yichen_remote_client::{PixelRoomMutation, PixelRoomRead};

const MAX_LINE: u64 = 128 * 1024;
const MAX_REQUESTS: u16 = 128;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Read { id: u16, payload: PixelRoomRead },
    RefreshPage { id: u16 },
    Map { id: u16, payload: ServerPixelRoomMapWritePart },
    Abort { id: u16, payload: ServerPixelRoomMapUploadAbort },
    Done { id: u16, payload: Evidence },
}
impl Request {
    fn id(&self) -> u16 {
        match self { Self::Read { id, .. } | Self::RefreshPage { id } | Self::Map { id, .. }
            | Self::Abort { id, .. } | Self::Done { id, .. } => *id }
    }

    fn action(&self) -> &'static str {
        match self { Self::Read { .. } => "world_read", Self::RefreshPage { .. } => "page_refresh",
            Self::Map { .. } => "map_part", Self::Abort { .. } => "map_abort", Self::Done { .. } => "done" }
    }
}

fn diagnostic_failure(code: &str) -> &'static str {
    match code {
        "client.pixel_room_arguments_invalid" => "client.pixel_room_arguments_invalid",
        "client.state_unavailable" => "client.state_unavailable",
        "identity.authentication_required" => "identity.authentication_required",
        "remote.content_unavailable" => "remote.content_unavailable",
        "remote.capability_forbidden" => "remote.capability_forbidden",
        "remote.capability_arguments_invalid" => "remote.capability_arguments_invalid",
        "remote.capability_response_invalid" => "remote.capability_response_invalid",
        "remote.capability_internal_failure" => "remote.capability_internal_failure",
        "remote.request_context_changed" => "remote.request_context_changed",
        "remote.request_rejected" => "remote.request_rejected",
        "remote.idempotency_conflict" => "remote.idempotency_conflict",
        "remote.mutation_outcome_unknown" => "remote.mutation_outcome_unknown",
        "server.policy_generation_changed" => "server.policy_generation_changed",
        "server.authorization_denied" => "server.authorization_denied",
        "server.authorization_not_active" => "server.authorization_not_active",
        "server.authorization_unavailable" => "server.authorization_unavailable",
        "server.authorization_effect_uncertain" => "server.authorization_effect_uncertain",
        "server.runtime_credential_unavailable" => "server.runtime_credential_unavailable",
        "server.signing_material_unavailable" => "server.signing_material_unavailable",
        "server.tls_material_unavailable" => "server.tls_material_unavailable",
        "server.runtime_binding_invalid" => "server.runtime_binding_invalid",
        "pixel_room.space_capacity_reached" => "pixel_room.space_capacity_reached",
        "pixel_room.published_source_unavailable" => "pixel_room.published_source_unavailable",
        "pixel_room.owner_mismatch" => "pixel_room.owner_mismatch",
        "pixel_room.world_invalid" => "pixel_room.world_invalid",
        "pixel_room.no_legal_initial_tile" => "pixel_room.no_legal_initial_tile",
        "pixel_room.storage_busy" => "pixel_room.storage_busy",
        "pixel_room.storage_corrupt" => "pixel_room.storage_corrupt",
        "pixel_room.content_forbidden" => "pixel_room.content_forbidden",
        "pixel_room.revision_conflict" => "pixel_room.revision_conflict",
        "pixel_room.map_edit_denied" => "pixel_room.map_edit_denied",
        _ => "other_failure",
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    pub passed: bool,
    pub stage: EditorStage,
    pub initial_revision: u64,
    pub final_revision: u64,
    pub private_map_id: String,
    pub public_map_id: String,
    pub saved_maps: Vec<String>,
    pub draft_survived_close: bool,
}

#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum EditorStage { Bootstrap, RefreshPage, LoadWorld, SaveMaps, ReopenView, Complete }

pub(super) struct ResultEvidence {
    pub evidence: Evidence,
    pub mutations: Vec<(ServerPixelRoomMapWritePart, Value)>,
    pub request_count: u16,
}

struct OwnedNode {
    child: Child,
    input: Option<ChildStdin>,
    reader: Option<thread::JoinHandle<()>>,
    exited: bool,
}

impl OwnedNode {
    fn finish(&mut self) -> bool {
        self.input.take();
        let success = self.child.wait().expect("owned Node actual exit").success();
        self.exited = true;
        if let Some(reader) = self.reader.take() { reader.join().expect("bounded Node stdout reader actual join"); }
        success
    }
}
impl Drop for OwnedNode {
    fn drop(&mut self) {
        if !self.exited { self.finish(); }
    }
}

fn read_line(reader: &mut impl BufRead) -> Result<Option<Vec<u8>>, &'static str> {
    let mut bytes = vec![];
    std::io::Read::take(reader, MAX_LINE + 1).read_until(b'\n', &mut bytes).map_err(|_| "fixture.pixel_stdio_read_failed")?;
    if bytes.is_empty() { return Ok(None); }
    if bytes.len() as u64 > MAX_LINE || bytes.last() != Some(&b'\n') { return Err("fixture.pixel_stdio_line_invalid"); }
    Ok(Some(bytes))
}

pub(super) fn run(workspace: &Path, client: &client::OwnedClient, target: &str, member: &str,
    stages: &mut Stages) -> ResultEvidence {
    let selected = client.selected(target);
    let mut child = Command::new("node")
        .arg(workspace.join("apps/yichen-remote-client/tests/owned_host/pixel/editor.mjs"))
        .current_dir(workspace).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
        .expect("only the self-owned fixed TS editor process starts");
    let input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (send, receive) = mpsc::sync_channel(4);
    let reader = thread::spawn(move || {
        let mut reader = BufReader::new(output);
        loop {
            match read_line(&mut reader) {
                Ok(Some(line)) => { if send.try_send(Ok(line)).is_err() { return; } },
                Ok(None) => return,
                Err(code) => { let _ = send.try_send(Err(code)); return; },
            }
        }
    });
    let mut node = OwnedNode { child, input: Some(input), reader: Some(reader), exited: false };
    writeln!(node.input.as_mut().unwrap(), "{}", json!({"selection":selected,"member_id":member})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(135);
    let mut total = 0;
    let mut mutations = vec![];
    stages.mark("original_ts_editor_started");
    for id in 1..=MAX_REQUESTS {
        let remaining = deadline.checked_duration_since(Instant::now()).expect("fixed TS bridge total deadline");
        let line = receive.recv_timeout(remaining).expect("owned TS bridge returns or exits within its process budget").unwrap();
        total += line.len(); assert!(total <= MAX_BYTES);
        let request: Request = serde_json::from_slice(&line).expect("only the strict fixed fixture actions are admitted");
        assert_eq!(request.id(), id, "request/response order is correlated, not a generic invocation port");
        let action = request.action();
        let result = match request {
            Request::Read { payload: read @ PixelRoomRead::World { .. }, .. } =>
                client.client.pixel_room_read(&selected, read).map(|result| serde_json::to_value(result).unwrap()),
            Request::Read { .. } => panic!("the editor fixture only reads the published world"),
            Request::RefreshPage { .. } => client.client.refresh_workspace_page(&selected).map(|_| Value::Null),
            Request::Map { payload: part, .. } => {
                part.validate().unwrap();
                let result = client.client.pixel_room_mutate(&selected, PixelRoomMutation::MapPart { part: part.clone() })
                    .map(|result| serde_json::to_value(result).unwrap());
                if let Ok(value) = &result { mutations.push((part, value.clone())); }
                result
            }
            Request::Abort { payload: abort, .. } => {
                abort.validate().unwrap();
                client.client.pixel_room_mutate(&selected, PixelRoomMutation::Abort { abort })
                    .map(|result| serde_json::to_value(result).unwrap())
            }
            Request::Done { payload: evidence, .. } => {
                let exited = node.finish();
                assert!(evidence.passed, "fixed TS editor failed at {:?}", evidence.stage);
                assert!(exited, "Node actually exits before the native client or Host releases resources");
                stages.mark("original_ts_editor_actual_exit");
                return ResultEvidence { evidence, mutations, request_count: id };
            }
        };
        let response = match result {
            Ok(data) => json!({"id":id,"ok":true,"data":data}),
            Err(error) => {
                eprintln!("pixel_editor_call action={action} result={}", diagnostic_failure(error.code()));
                json!({"id":id,"ok":false,"code":error.code()})
            },
        };
        let encoded = serde_json::to_vec(&response).unwrap();
        assert!(encoded.len() as u64 + 1 <= MAX_LINE);
        total += encoded.len() + 1; assert!(total <= MAX_BYTES);
        let input = node.input.as_mut().unwrap();
        input.write_all(&encoded).unwrap(); input.write_all(b"\n").unwrap(); input.flush().unwrap();
    }
    panic!("fixed TS bridge request budget exhausted");
}

#[test]
fn fixed_editor_stdio_rejects_extra_fields_generic_calls_and_unbounded_lines() {
    let read = br#"{"id":1,"action":"read","payload":{"kind":"world","byte_offset":0,"max_bytes":1024,"expected_revision":null,"expected_source_revision":null}}"#;
    assert!(serde_json::from_slice::<Request>(read).is_ok());
    for value in [json!({"id":1,"action":"invoke","payload":{}}),
        json!({"id":1,"action":"refresh_page","path":"must-not-exist"}),
        json!({"id":1,"action":"read","payload":{"kind":"world","byte_offset":0,"max_bytes":1024,
            "expected_revision":null,"expected_source_revision":null,"native_owner":true}})] {
        assert!(serde_json::from_value::<Request>(value).is_err());
    }
    assert!(read_line(&mut BufReader::new(&b"{}\n"[..])).unwrap().is_some());
    assert!(read_line(&mut BufReader::new(&vec![b'x'; MAX_LINE as usize + 1][..])).is_err());
    assert_eq!(diagnostic_failure("remote.capability_response_invalid"), "remote.capability_response_invalid");
    assert_eq!(diagnostic_failure("pixel_room.owner_mismatch"), "pixel_room.owner_mismatch");
    assert_eq!(diagnostic_failure("canary-secret-body-with-private-path"), "other_failure");
}
