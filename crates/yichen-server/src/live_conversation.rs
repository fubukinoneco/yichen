use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use yichen_contracts::{ConversationLiveBody, ConversationLivePollResult};

struct Waiter {
    scope_key: String,
    thread_id: String,
    event: Option<ConversationLiveBody>,
}

#[derive(Default)]
struct HubState {
    next_waiter: u64,
    waiters: HashMap<u64, Waiter>,
}

#[derive(Default)]
struct LiveHub {
    state: Mutex<HubState>,
    changed: Condvar,
}

fn hub() -> &'static LiveHub {
    static HUB: OnceLock<LiveHub> = OnceLock::new();
    HUB.get_or_init(LiveHub::default)
}

/// Only the original conversation commit owner calls this. No replay is retained.
pub(crate) fn publish_committed_body(scope_key: &str, body: ConversationLiveBody) {
    if body.validate().is_err() {
        return;
    }
    let Ok(mut state) = hub().state.lock() else {
        return;
    };
    for waiter in state.waiters.values_mut() {
        if waiter.scope_key == scope_key
            && waiter.thread_id == body.conversation_id
        {
            waiter.event = Some(body.clone());
        }
    }
    hub().changed.notify_all();
}

pub(crate) fn poll_live_body(
    scope_key: &str,
    thread_id: &str,
    epoch: &str,
    timeout: Duration,
) -> Result<ConversationLivePollResult, ()> {
    let deadline = Instant::now() + timeout;
    let mut state = hub().state.lock().map_err(|_| ())?;
    if state.waiters.len() >= 256 {
        return Err(());
    }
    state.next_waiter = state.next_waiter.checked_add(1).ok_or(())?;
    let key = state.next_waiter;
    state.waiters.insert(
        key,
        Waiter {
            scope_key: scope_key.to_owned(),
            thread_id: thread_id.to_owned(),
            event: None,
        },
    );
    hub().changed.notify_all();
    while state
        .waiters
        .get(&key)
        .is_some_and(|waiter| waiter.event.is_none())
    {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let (next, _) = hub()
            .changed
            .wait_timeout(state, remaining)
            .map_err(|_| ())?;
        state = next;
    }
    let event = state.waiters.remove(&key).and_then(|waiter| waiter.event);
    Ok(ConversationLivePollResult {
        epoch: epoch.to_owned(),
        event,
    })
}

pub(crate) fn valid_live_epoch(epoch: &str) -> bool {
    !epoch.is_empty() && epoch.len() <= 128 && epoch.is_ascii()
        && !epoch.chars().any(|value| value.is_control() || value.is_whitespace())
}

pub(crate) fn server_message_body(workspace:&str,message:&yichen_contracts::ServerConversationMessage,role:&str)
    -> Option<ConversationLiveBody> {
    let body=ConversationLiveBody {sequence:message.workspace_event_sequence,
        channel:yichen_contracts::BeichenActivityChannel::ServerFramework,workspace_id:workspace.into(),
        conversation_id:message.thread_id.clone(),message_id:message.message_id.clone(),
        author_id:message.author_member_id.clone(),role:role.into(),text:message.body_text.clone()};
    body.validate().ok()?;
    Some(body)
}

#[cfg(test)]
pub(crate) fn wait_for_test_reader(scope:&str,thread:&str) {
    let state=hub().state.lock().unwrap();
    let (_state,timeout)=hub().changed.wait_timeout_while(state,Duration::from_secs(2),|state|
        !state.waiters.values().any(|waiter|waiter.scope_key==scope && waiter.thread_id==thread)).unwrap();
    assert!(!timeout.timed_out(),"the exact test reader did not register");
}

#[cfg(test)]
pub(crate) fn assert_test_reader_has_no_event(scope:&str,thread:&str) {
    let state=hub().state.lock().unwrap();
    let readers:Vec<_>=state.waiters.values().filter(|waiter|waiter.scope_key==scope && waiter.thread_id==thread).collect();
    assert_eq!(readers.len(),1,"the exact reader must remain registered, not be incorrectly woken/consumed");
    assert!(readers[0].event.is_none(),"a non-fresh operation published an event");
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::BeichenActivityChannel;

    fn body(workspace: &str, sequence: u64) -> ConversationLiveBody {
        ConversationLiveBody {
            sequence,
            channel: BeichenActivityChannel::ServerFramework,
            workspace_id: workspace.to_owned(),
            conversation_id: "thread".to_owned(),
            message_id: "message".to_owned(),
            author_id: "beichen".to_owned(),
            role: "assistant".to_owned(),
            text: "body".to_owned(),
        }
    }

    #[test]
    fn committed_live_waiters_do_not_replay_or_cross_scope_or_thread() {
        let workspace = "live-test-no-replay";
        publish_committed_body(workspace, body(workspace, 1));
        assert!(
            poll_live_body(workspace, "thread", "new", Duration::ZERO)
                .unwrap()
                .event
                .is_none()
        );
        let hub = hub();
        let mut state = hub.state.lock().unwrap();
        state.next_waiter += 1;
        let key = state.next_waiter;
        state.waiters.insert(
            key,
            Waiter {
                scope_key: workspace.to_owned(),
                thread_id: "thread".to_owned(),
                event: None,
            },
        );
        drop(state);
        publish_committed_body("other-data-binding", body(workspace, 3));
        let mut wrong_thread = body(workspace, 3);
        wrong_thread.conversation_id = "other-thread".into();
        publish_committed_body(workspace, wrong_thread);
        assert!(
            hub.state
                .lock()
                .unwrap()
                .waiters
                .get(&key)
                .unwrap()
                .event
                .is_none()
        );
        publish_committed_body(workspace, body(workspace, 3));
        assert_eq!(
            hub.state
                .lock()
                .unwrap()
                .waiters
                .remove(&key)
                .unwrap()
                .event
                .unwrap()
                .sequence,
            3
        );
        assert!(
            poll_live_body(
                workspace,
                "thread",
                "reconnect",
                Duration::ZERO
            )
            .unwrap()
            .event
            .is_none()
        );
    }

    #[test]
    fn committed_personal_body_keeps_wire_workspace_author_and_private_thread() {
        let scope = "private-native-data-scope";
        let mut state = hub().state.lock().unwrap();
        state.next_waiter += 1;
        let key = state.next_waiter;
        state.waiters.insert(key, Waiter { scope_key:scope.into(), thread_id:"private-thread".into(), event:None });
        drop(state);
        let mut fresh = body("actual-host-workspace", 8);
        fresh.channel = BeichenActivityChannel::PersonalFramework;
        fresh.conversation_id = "private-thread".into();
        fresh.author_id = "actual-native-author".into();
        publish_committed_body(scope, fresh.clone());
        assert_eq!(hub().state.lock().unwrap().waiters.remove(&key).unwrap().event, Some(fresh));
        assert!(poll_live_body(scope,"private-thread","closed",Duration::ZERO).unwrap().event.is_none());
    }

    #[test]
    fn live_epoch_is_bounded_and_cannot_contain_controls_or_whitespace() {
        assert!(valid_live_epoch("view-epoch_1"));
        for invalid in ["", "with space", "line\n", "nul\0", "视图"] {
            assert!(!valid_live_epoch(invalid));
        }
        assert!(!valid_live_epoch(&"a".repeat(129)));
    }
}
