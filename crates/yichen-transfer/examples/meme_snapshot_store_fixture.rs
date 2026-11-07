//! Local test transport for the real attachment owner, not a production server.
use std::io::{self, BufRead, Write};
use std::sync::Arc;

use serde::Deserialize;
use yichen_files::ControlledFileRegistry;
use yichen_transfer::{ConversationAttachmentStore, ConversationMemeSnapshotRefV2,
    ConversationMemeSnapshotRequestV2, ConversationSubmittedMediaRunHold,
    ConversationGeneratedChartRequestV1, ConversationGeneratedChartRefV1};

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Freeze { person: String, request: ConversationMemeSnapshotRequestV2, now: u64 },
    Resume { person: String, request: ConversationMemeSnapshotRequestV2, now: u64 },
    Holds { person: String, now: u64 },
    Release { person: String, hold: ConversationSubmittedMediaRunHold, now: u64 },
    Resolve { person: String, snapshot: ConversationMemeSnapshotRefV2, now: u64 },
    ChartFreeze { person: String, request: ConversationGeneratedChartRequestV1, now: u64 },
    ChartResume { person: String, request: ConversationGeneratedChartRequestV1, now: u64 },
    ChartResolve { person: String, generated_chart_ref: ConversationGeneratedChartRefV1, now: u64 },
}

fn main() {
    let root = std::env::args_os().nth(1).expect("isolated fixture root");
    let store = ConversationAttachmentStore::new(root, Arc::new(ControlledFileRegistry::default())).expect("real store");
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request: Request = serde_json::from_str(&line.expect("fixture command")).expect("typed fixture command");
        let result = match request {
            Request::Freeze { person, request, now } => store.freeze_meme_snapshot(&person, &request, now).map(|value| serde_json::to_value(value).unwrap()),
            Request::Resume { person, request, now } => store.resume_meme_snapshot(&person, &request, now).map(|value| serde_json::to_value(value).unwrap()),
            Request::Holds { person, now } => store.submitted_media_run_holds(&person, now).map(|value| serde_json::to_value(value).unwrap()),
            Request::Release { person, hold, now } => store.release_submitted_media_run(&person, &hold, now).map(|()| serde_json::json!({"released": true})),
            Request::Resolve { person, snapshot, now } => store.resolve_meme_snapshot(&person, &snapshot, now).map(|value| serde_json::to_value(value).unwrap()),
            Request::ChartFreeze { person, request, now } => store.freeze_generated_chart(&person, &request, now).map(|value| serde_json::to_value(value).unwrap()),
            Request::ChartResume { person, request, now } => store.resume_generated_chart(&person, &request, now).map(|value| serde_json::to_value(value).unwrap()),
            Request::ChartResolve { person, generated_chart_ref, now } => store.resolve_generated_chart(&person, &generated_chart_ref, now).map(|value| serde_json::to_value(value).unwrap()),
        };
        let response = match result { Ok(value) => serde_json::json!({"result": value}), Err(error) => serde_json::json!({"error": format!("{:?}", error.kind())}) };
        writeln!(output, "{response}").expect("fixture response");
        output.flush().expect("fixture flush");
    }
}
