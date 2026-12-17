//! Live read dependencies of an interactive Furnace check, not a tool execution route.

use super::*;
use super::super::{BackgroundHostRequestHandler, HOST_GATEWAY_UNAVAILABLE_CODE};

const SCHEDULE: &str = "conversation-framework-schedule-effect";
const CONTROL: &str = "conversation.framework.sequence_control.access";
const BROWSER: &str = "llm-workbench-conversation-browser";
const SKILL: &str = "llm-workbench-sequence-skill";
const MCP: &str = "llm-workbench-sequence-mcp";
const ROUTES: [&str; 5] = [SCHEDULE, CONTROL, BROWSER, SKILL, MCP];

pub(super) struct CheckScope {
    person: String,
    epoch: String,
    conversation: String,
}

impl CheckScope {
    pub(super) fn from_request(payload: &Value, worker: u64) -> Option<Self> {
        let binding = payload.get("binding")?;
        if binding.get("workbench_generation")?.as_u64()? != worker
            || binding.pointer("/scope/kind")?.as_str()? != "interactive" { return None; }
        Some(Self { person: binding.get("person_id")?.as_str()?.into(),
            epoch: binding.get("identity_epoch")?.as_str()?.into(),
            conversation: binding.pointer("/scope/parent_id")?.as_str()?.into() })
    }

    fn matches(&self, request: &SidecarHostRequest) -> bool {
        // This predicate has no caller-supplied identity. Its installed native
        // closure owns the exact login/workspace and worker; it always rechecks both.
        if request.parent_request_id == SCHEDULE { return true; }
        let scope = request.payload.get("scope").unwrap_or(&request.payload["conversation_scope"]);
        scope["owner_person_id"].as_str() == Some(self.person.as_str())
            && scope["identity_epoch"].as_str() == Some(self.epoch.as_str())
            && scope["conversation_id"].as_str() == Some(self.conversation.as_str())
    }
}

fn interactive_scope(scope: Option<&Value>) -> bool {
    scope.and_then(Value::as_object).is_some_and(|scope| scope.len() == 7
        && ["owner_person_id", "subject_id", "workspace_id", "identity_epoch", "project_id", "conversation_id"]
            .iter().all(|key| scope.get(*key).and_then(Value::as_str).is_some_and(|v| !v.is_empty() && v.len() <= 256))
        && scope.get("owner_epoch").and_then(Value::as_u64).is_some())
}

fn is_read(request: &SidecarHostRequest) -> bool {
    let Some(fields) = request.payload.as_object() else { return false };
    let kind = fields.get("kind").and_then(Value::as_str);
    match (request.parent_request_id.as_str(), request.operation.as_str()) {
        (SCHEDULE, "conversation.framework.schedule.effect.current") => fields.is_empty(),
        (CONTROL, CONTROL) => fields.len() == 2 && interactive_scope(fields.get("scope"))
            && matches!(fields.get("resource").and_then(Value::as_str), Some("guide" | "schedule" | "conversation")),
        (BROWSER, "llm.workbench.tool_packages.call") => kind == Some("sequence_visibility")
            && interactive_scope(fields.get("conversation_scope")) && (fields.len() == 2
                || (fields.len() == 3 && fields.get("kind_group").and_then(Value::as_str) == Some("engineering"))),
        // The parent rechecks its offers; the child rechecks the selected pin.
        // The original Skill owner still validates that pin and its live revision.
        (SKILL, "llm.workbench.sequence.skill") => interactive_scope(fields.get("scope")) && match kind {
            Some("offer") => fields.len() == 2,
            Some("check") => fields.len() == 3 && fields.get("pin").and_then(Value::as_object)
                .is_some_and(|pin| pin.len() == 3
                    && ["package_id", "version"].iter().all(|key| pin.get(*key).and_then(Value::as_str)
                        .is_some_and(|v| !v.is_empty() && v.chars().count() <= 128))
                    && pin.get("content_pin").and_then(Value::as_str).is_some_and(|v|
                        v.len() == 64 && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))),
            _ => false,
        },
        (MCP, "llm.workbench.sequence.mcp") => kind == Some("offer") && fields.len() == 3
            && fields.get("package_id") == Some(&Value::Null) && interactive_scope(fields.get("scope")),
        _ => false,
    }
}

struct Route {
    handler: BackgroundHostRequestHandler,
    worker: ManagedSidecarRuntimeWitness,
}

struct Read {
    route: Arc<Route>,
    request: SidecarHostRequest,
    original_checks: Vec<String>,
}

type Reply = (Read, WriteFrame, WriteFrame);

#[derive(Default)]
pub(super) struct ReadMailbox {
    routes: BTreeMap<&'static str, Arc<Route>>,
    queued: VecDeque<Read>,
    replies: VecDeque<Reply>,
    running: bool,
}

impl ReadMailbox {
    pub(super) fn has_reply(&self) -> bool { !self.replies.is_empty() }
}

impl Queue {
    fn read_current(&self, read: &Read) -> bool {
        !self.closed && !self.furnace_revoked && read.route.worker.is_current()
            && self.workbench_reads.routes.get(read.request.parent_request_id.as_str())
                .is_some_and(|registered| Arc::ptr_eq(registered, &read.route))
            && read.original_checks.iter().any(|id| self.furnace_pending.contains_key(id))
    }

    pub(super) fn take_workbench_reply(&mut self) -> Option<WriteFrame> {
        let (read, reply, denied) = self.workbench_reads.replies.pop_front()?;
        Some(if self.read_current(&read) { reply } else { denied })
    }
}

impl PriorityPipe {
    pub(in super::super) fn receive_workbench_recheck(self: &Arc<Self>, frame: &SidecarOutboundFrame) -> bool {
        let SidecarOutboundFrame::HostRequest(request) = frame else { return false };
        if !is_read(request) { return false; }
        {
            let Ok(mut queue) = self.queue.lock() else { return true };
            let Some(route) = queue.workbench_reads.routes.get(request.parent_request_id.as_str()).cloned()
                else { return false };
            let original_checks: Vec<_> = queue.furnace_pending.iter()
                .filter(|(_, call)| call.interactive_check.as_ref().is_some_and(|scope| scope.matches(request)))
                .map(|(id, _)| id.clone()).collect();
            if original_checks.is_empty() { return false; } // Preserve ordinary application routing.
            let reads = &mut queue.workbench_reads;
            if reads.queued.len() + reads.replies.len() + usize::from(reads.running) >= FURNACE_CONTROL_SLOTS {
                return true; // Bounded loss fails the original check closed, never resubmits.
            }
            reads.queued.push_back(Read { route, request: request.clone(), original_checks });
            if reads.running { return true; }
            reads.running = true;
        }
        let pipe = Arc::clone(self);
        if thread::Builder::new().name("workbench-check-reads".into()).spawn(move || pipe.run_workbench_reads()).is_err()
            && let Ok(mut queue) = self.queue.lock()
        {
            queue.workbench_reads.queued.clear();
            queue.workbench_reads.running = false;
        }
        true
    }

    fn run_workbench_reads(&self) {
        loop {
            let Ok(mut queue) = self.queue.lock() else { return };
            let Some(read) = queue.workbench_reads.queued.pop_front() else {
                queue.workbench_reads.running = false;
                return;
            };
            let current = queue.read_current(&read);
            drop(queue);
            let deny = || Err(HOST_GATEWAY_UNAVAILABLE_CODE.to_owned());
            let result = if current { invoke_host_request_handler(|| (read.route.handler)(&read.request)) } else { deny() };
            let encode = |value| {
                let response = host_response_frame(&read.request, value).frame;
                encode_frame(&response, SIDECAR_MAX_FRAME_BYTES)
                    .map(|bytes| WriteFrame { bytes, requires_ready: false, sent: None })
            };
            if let (Ok(reply), Ok(denied)) = (encode(result), encode(deny()))
                && let Ok(mut queue) = self.queue.lock() && !queue.closed && !queue.furnace_revoked
            {
                queue.workbench_reads.replies.push_back((read, reply, denied));
                self.queued.notify_one();
            }
        }
    }
}

impl PriorityInput {
    pub(in super::super) fn set_recheck_handler(&self, parent: &str,
        handler: Option<(BackgroundHostRequestHandler, ManagedSidecarRuntimeWitness)>) {
        let Some(key) = ROUTES.into_iter().find(|key| *key == parent) else { return };
        if let Ok(mut queue) = self.pipe.queue.lock() {
            if let Some((handler, worker)) = handler {
                queue.workbench_reads.routes.insert(key, Arc::new(Route { handler, worker }));
            } else {
                queue.workbench_reads.routes.remove(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_recheck_only_schedules_the_existing_interactive_pin_lookup() {
        let scope = json!({"owner_person_id":"p","subject_id":"u","workspace_id":"w","identity_epoch":"e",
            "project_id":"project","conversation_id":"target","owner_epoch":0});
        let pin = json!({"package_id":"beichen.notes.organize","version":"1.1.0","content_pin":"a".repeat(64)});
        let read = |payload| is_read(&SidecarHostRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION, parent_request_id: SKILL.into(),
            gateway_request_id: "original-callback".into(), operation: "llm.workbench.sequence.skill".into(), payload,
        });
        assert!(read(json!({"kind":"check","scope":scope,"pin":pin})));
        for kind in ["activate", "read", "terminal", "offer"] {
            assert!(!read(json!({"kind":kind,"scope":scope,"pin":pin})));
        }
        assert!(!read(json!({"kind":"check","scope":scope})));
        assert!(!read(json!({"kind":"check","scope":{"call_id":"task"},"pin":pin})));
        assert!(!read(json!({"kind":"check","scope":scope,"pin":pin,"revision":17})));
        let mut invalid = pin.clone();
        invalid["content_pin"] = json!("not-a-digest");
        assert!(!read(json!({"kind":"check","scope":scope,"pin":invalid})));
    }

    #[test]
    fn furnace_check_lane_never_accepts_tools_admission_mutations_or_task_scope() {
        let scope = json!({"owner_person_id":"p","subject_id":"u","workspace_id":"w","identity_epoch":"e",
            "project_id":"project","conversation_id":"target","owner_epoch":0});
        let read = |parent: &str, op: &str, payload| is_read(&SidecarHostRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION, parent_request_id: parent.into(),
            gateway_request_id: "original-callback".into(), operation: op.into(), payload,
        });
        for (parent, op, payload) in [
            (SCHEDULE, "conversation.framework.schedule.authorize", json!({})),
            (SCHEDULE, "conversation.framework.schedule.effect.current", json!({"grant":true})),
            (CONTROL, CONTROL, json!({"resource":"send","scope":scope})),
            (CONTROL, CONTROL, json!({"resource":"conversation","scope":scope,"operation_id":"original"})),
            (BROWSER, "llm.workbench.tool_packages.call", json!({"kind":"attempt","conversation_scope":scope})),
            (BROWSER, "llm.workbench.tool_packages.call", json!({"kind":"sequence_visibility","conversation_scope":scope,"request":{}})),
            (SKILL, "llm.workbench.sequence.skill", json!({"kind":"activate","scope":scope})),
            (SKILL, "llm.workbench.sequence.skill", json!({"kind":"offer","scope":{"call_id":"module-task"}})),
            (MCP, "llm.workbench.sequence.mcp", json!({"kind":"submit","scope":scope,"package_id":null})),
            (MCP, "llm.workbench.sequence.mcp", json!({"kind":"offer","scope":scope,"package_id":"chosen-package"})),
        ] {
            assert!(!read(parent, op, payload), "{parent} / {op}");
        }
        let binding = json!({"binding":{"person_id":"p","identity_epoch":"e","workbench_generation":3,
            "scope":{"kind":"interactive","id":"one-snapshot","parent_id":"target"}}});
        let original = CheckScope::from_request(&binding, 3).unwrap();
        assert!(CheckScope::from_request(&binding, 4).is_none());
        let mut request = SidecarHostRequest { protocol_version: SIDECAR_PROTOCOL_VERSION,
            parent_request_id: CONTROL.into(), gateway_request_id: "original-callback".into(),
            operation: CONTROL.into(), payload: json!({"resource":"conversation","scope":scope}) };
        assert!(original.matches(&request));
        for field in ["owner_person_id", "identity_epoch", "conversation_id"] {
            let previous = std::mem::replace(&mut request.payload["scope"][field], json!("another"));
            assert!(!original.matches(&request));
            request.payload["scope"][field] = previous;
        }
    }
}
