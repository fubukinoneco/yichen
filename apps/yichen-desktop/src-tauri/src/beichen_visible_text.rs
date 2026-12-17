use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{State, Webview, ipc::Channel};

use crate::auth::DesktopIdentityState;
use crate::mode::DesktopModeState;

pub(crate) const VISIBLE_TEXT_OPT_IN: &str = "native_visible_text_stream";
const MAX_VISIBLE_TEXT_BYTES: usize = 64 * 1024;
const MAX_ATTEMPTS: usize = 128;

pub(crate) fn is_visible_text_frame(payload: &Value) -> bool {
    matches!(
        payload["kind"].as_str(),
        Some("visible_text_delta" | "visible_text_reset")
    )
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum VisibleTextFrame {
    VisibleTextDelta {
        request_id: String,
        run_id: String,
        attempt_id: String,
        text: String,
    },
    VisibleTextReset {
        request_id: String,
        run_id: String,
        attempt_id: String,
    },
}

// Never a conversation update or a terminal-inbox item. A view can reattach
// without replaying the chunks it missed while closed.
#[derive(Clone, Serialize)]
pub(crate) struct VisibleTextSnapshot {
    request_id: String,
    run_id: String,
    attempt_id: String,
    sequence: u32,
    prior_text_utf16: u32,
    text: String,
}

struct VisibleTextWatch {
    identity_epoch: String,
    session_id: String,
    channel: Channel<()>,
    pending: Option<Arc<VisibleTextSnapshot>>,
}

#[derive(Default)]
pub(crate) struct VisibleTextWatches(Mutex<HashMap<String, VisibleTextWatch>>);

impl VisibleTextWatches {
    pub(crate) fn publish(
        &self,
        identity_epoch: &str,
        session_id: &str,
        snapshot: VisibleTextSnapshot,
    ) {
        if let Ok(mut watches) = self.0.lock() {
            let snapshot = Arc::new(snapshot);
            watches.retain(|_, watch| {
                if watch.identity_epoch != identity_epoch {
                    return false;
                }
                if watch.session_id != session_id {
                    return true;
                }
                let wake = watch.pending.replace(Arc::clone(&snapshot)).is_none();
                // Only a wake-up goes on the channel. Text is fetched by an
                // authenticated IPC from the subscribing main renderer.
                !wake || watch.channel.send(()).is_ok()
            });
        }
    }
}

#[tauri::command]
pub(crate) fn beichen_visible_text_subscribe(
    webview: Webview,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    watches: State<'_, VisibleTextWatches>,
    view_id: String,
    workspace_id: String,
    session_id: String,
    channel: Channel<()>,
) -> Result<(), &'static str> {
    if !crate::ipc_caller::is_main_renderer(&webview)
        || !valid_hex_id(&view_id)
        || !crate::browser_service::is_native_beichen_session_id(&session_id)
    {
        return Err("beichen.visible_text_scope_denied");
    }
    crate::ensure_personal_beichen_available(&mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    if scope.native.personal_workspace_id != workspace_id {
        return Err("beichen.visible_text_scope_denied");
    }
    identity.with_current_interconnect_scope(&scope, |_| {
        let mut items = watches
            .0
            .lock()
            .map_err(|_| "beichen.visible_text_unavailable")?;
        items.retain(|_, watch| watch.identity_epoch == scope.epoch);
        if items.len() >= 8 || items.contains_key(&view_id) {
            return Err("beichen.visible_text_unavailable");
        }
        items.insert(
            view_id,
            VisibleTextWatch {
                identity_epoch: scope.epoch.clone(),
                session_id,
                channel,
                pending: None,
            },
        );
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn beichen_visible_text_read(
    webview: Webview,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    watches: State<'_, VisibleTextWatches>,
    view_id: String,
) -> Result<Option<VisibleTextSnapshot>, &'static str> {
    if !crate::ipc_caller::is_main_renderer(&webview) || !valid_hex_id(&view_id) {
        return Err("beichen.visible_text_scope_denied");
    }
    crate::ensure_personal_beichen_available(&mode)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    identity.with_current_interconnect_scope(&scope, |_| {
        let mut items = watches
            .0
            .lock()
            .map_err(|_| "beichen.visible_text_unavailable")?;
        let watch = items
            .get_mut(&view_id)
            .filter(|watch| watch.identity_epoch == scope.epoch)
            .ok_or("beichen.visible_text_scope_denied")?;
        Ok(watch.pending.take().as_deref().cloned())
    })
}

#[tauri::command]
pub(crate) fn beichen_visible_text_unsubscribe(
    webview: Webview,
    watches: State<'_, VisibleTextWatches>,
    view_id: String,
) -> Result<(), &'static str> {
    if !crate::ipc_caller::is_main_renderer(&webview) || !valid_hex_id(&view_id) {
        return Err("beichen.visible_text_scope_denied");
    }
    watches
        .0
        .lock()
        .map_err(|_| "beichen.visible_text_unavailable")?
        .remove(&view_id);
    Ok(())
}

pub(crate) struct VisibleTextStream<'a> {
    request_id: &'a str,
    run_id: Option<String>,
    active: Option<(String, String)>,
    retired: HashSet<String>,
    // An empty snapshot retires the last displayed attempt.
    reset: Option<String>,
    published_attempt: Option<String>,
    changed: bool,
    disabled: bool,
    sequence: u32,
    prior_text_utf16: u32,
}

impl<'a> VisibleTextStream<'a> {
    pub(crate) fn new(request_id: &'a str) -> Self {
        Self {
            request_id,
            run_id: None,
            active: None,
            retired: HashSet::new(),
            reset: None,
            published_attempt: None,
            changed: false,
            disabled: false,
            sequence: 0,
            prior_text_utf16: 0,
        }
    }

    pub(crate) fn bind_run(&mut self, result: &Value) {
        let Some(run_id) = result["run_id"].as_str() else {
            return;
        };
        if !valid_run_id(run_id) || self.run_id.as_deref().is_some_and(|id| id != run_id) {
            self.disabled = true;
            self.invalidate();
        } else if self.run_id.is_none() {
            self.run_id = Some(run_id.to_owned());
        }
    }

    pub(crate) fn accept(&mut self, payload: Value) {
        if self.disabled {
            return;
        }
        let Ok(frame) = serde_json::from_value::<VisibleTextFrame>(payload) else {
            return;
        };
        let (request_id, run_id, attempt_id, delta) = match frame {
            VisibleTextFrame::VisibleTextDelta {
                request_id,
                run_id,
                attempt_id,
                text,
            } => (request_id, run_id, attempt_id, Some(text)),
            VisibleTextFrame::VisibleTextReset {
                request_id,
                run_id,
                attempt_id,
            } => (request_id, run_id, attempt_id, None),
        };
        if request_id != self.request_id
            || self.run_id.as_deref() != Some(run_id.as_str())
            || !valid_attempt_id(&attempt_id)
        {
            return;
        }
        if self.retired.contains(&attempt_id) {
            // A tool turn can explicitly retire its preview even when that
            // same poll already delivered its canonical public text.
            if delta.is_none()
                && self.active.is_none()
                && self.published_attempt.as_ref() == Some(&attempt_id)
            {
                self.reset = Some(attempt_id);
                self.changed = true;
            }
            return;
        }
        let owns_active = self
            .active
            .as_ref()
            .is_some_and(|(id, _)| id == &attempt_id);
        let Some(delta) = delta else {
            if owns_active {
                self.retire_active();
            } else {
                self.retire(attempt_id);
            }
            return;
        };
        if delta.is_empty() || (self.active.is_some() && !owns_active) {
            return;
        }
        let (_, text) = self
            .active
            .get_or_insert_with(|| (attempt_id, String::new()));
        if text.len().saturating_add(delta.len()) > MAX_VISIBLE_TEXT_BYTES {
            self.retire_active();
            return;
        }
        text.push_str(&delta);
        self.changed = true;
    }

    pub(crate) fn confirmed_text(&mut self, text: &str) {
        if !text.is_empty() {
            // The canonical update already replaces these bytes. An additional
            // reset would unmount a matching, still read-only widget before
            // the ordered delivery grants its final controls.
            if let Some((id, _)) = self.active.take() {
                self.retire(id);
                self.changed = self.reset.is_some();
            }
            self.prior_text_utf16 = self
                .prior_text_utf16
                .saturating_add(text.encode_utf16().count() as u32);
        }
    }

    pub(crate) fn take_snapshot(&mut self) -> Option<VisibleTextSnapshot> {
        if !std::mem::take(&mut self.changed) {
            return None;
        }
        let reset = self.reset.take();
        let (attempt_id, text) = match &self.active {
            Some((id, text)) => (id.clone(), text.clone()),
            None => (reset?, String::new()),
        };
        self.sequence = self.sequence.checked_add(1)?;
        self.published_attempt = (!text.is_empty()).then(|| attempt_id.clone());
        Some(VisibleTextSnapshot {
            request_id: self.request_id.to_owned(),
            run_id: self.run_id.clone()?,
            attempt_id,
            sequence: self.sequence,
            prior_text_utf16: self.prior_text_utf16,
            text,
        })
    }

    fn retire(&mut self, id: String) {
        if self.retired.len() < MAX_ATTEMPTS {
            self.retired.insert(id);
        } else {
            self.disabled = true;
            if let Some((id, _)) = self.active.take() {
                self.reset = Some(id);
                self.changed = true;
            }
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.retire_active();
        if self.reset.is_none() {
            self.reset.clone_from(&self.published_attempt);
            self.changed = self.reset.is_some();
        }
    }

    fn retire_active(&mut self) {
        if let Some((id, _)) = self.active.take() {
            self.reset = Some(id.clone());
            self.changed = true;
            self.retire(id);
        }
    }
}

fn valid_run_id(value: &str) -> bool {
    value.strip_prefix("run_").is_some_and(valid_hex_id)
}

fn valid_hex_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_attempt_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const REQUEST: &str = "conversation-stream-1";
    const RUN: &str = "run_11111111111111111111111111111111";
    const ATTEMPT: &str = "inv_22222222222222222222222222222222:1";
    const RETRY: &str = "inv_22222222222222222222222222222222:2";

    fn frame(attempt: &str, text: Option<&str>) -> Value {
        match text {
            Some(text) => {
                json!({"kind":"visible_text_delta", "request_id":REQUEST, "run_id":RUN, "attempt_id":attempt, "text":text})
            }
            None => {
                json!({"kind":"visible_text_reset", "request_id":REQUEST, "run_id":RUN, "attempt_id":attempt})
            }
        }
    }

    #[test]
    fn native_visible_text_coalesces_without_making_a_second_transcript() {
        let mut stream = VisibleTextStream::new(REQUEST);
        stream.bind_run(&json!({"run_id": RUN}));
        stream.accept(frame(ATTEMPT, Some("before\n\n")));
        let first = stream.take_snapshot().unwrap();
        assert_eq!(first.text, "before\n\n");
        stream.accept(frame(ATTEMPT, Some("```yc1\n{}\n```\n")));
        stream.accept(frame(ATTEMPT, Some("after")));
        let second = stream.take_snapshot().unwrap();
        assert_eq!(second.text, "before\n\n```yc1\n{}\n```\nafter");
        assert_eq!(second.sequence, first.sequence + 1);
        assert!(stream.take_snapshot().is_none());
        stream.confirmed_text("\u{1f600}");
        stream.accept(frame(ATTEMPT, Some("late")));
        assert!(stream.take_snapshot().is_none());
        stream.accept(frame(RETRY, Some("later body")));
        assert_eq!(stream.take_snapshot().unwrap().prior_text_utf16, 2);
    }

    #[test]
    fn native_visible_text_rejects_wrong_scope_and_retired_attempt() {
        let mut stream = VisibleTextStream::new(REQUEST);
        stream.accept(frame(ATTEMPT, Some("unbound")));
        assert!(stream.take_snapshot().is_none());
        stream.bind_run(&json!({"run_id": RUN}));
        let mut wrong = frame(ATTEMPT, Some("wrong"));
        wrong["request_id"] = json!("other");
        stream.accept(wrong);
        let mut wrong = frame(ATTEMPT, Some("wrong"));
        wrong["run_id"] = json!("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        stream.accept(wrong);
        let mut wrong = frame(ATTEMPT, Some("wrong"));
        wrong["attachment"] = json!({"id": "not-renderable"});
        stream.accept(wrong);
        assert!(stream.take_snapshot().is_none());
        stream.accept(frame(ATTEMPT, Some("old")));
        stream.accept(frame(RETRY, Some("early")));
        assert_eq!(stream.take_snapshot().unwrap().text, "old");
        stream.accept(frame(ATTEMPT, None));
        stream.accept(frame(ATTEMPT, Some("late")));
        stream.accept(frame(RETRY, Some("new")));
        let snapshot = stream.take_snapshot().unwrap();
        assert_eq!(
            (snapshot.attempt_id.as_str(), snapshot.text.as_str()),
            (RETRY, "new")
        );
        stream.bind_run(&json!({"run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}));
        assert!(stream.take_snapshot().unwrap().text.is_empty());
        stream.accept(frame(RETRY, Some("late after rebind")));
        assert!(stream.take_snapshot().is_none());
    }

    #[test]
    fn native_visible_text_accepts_next_invocation_after_authoritative_progress_in_same_poll() {
        let mut stream = VisibleTextStream::new(REQUEST);
        stream.bind_run(&json!({"run_id": RUN}));
        stream.accept(frame(ATTEMPT, Some("old body")));
        assert_eq!(stream.take_snapshot().unwrap().text, "old body");
        stream.confirmed_text("old body");
        stream.accept(frame(ATTEMPT, None));
        stream.accept(frame(ATTEMPT, Some("stale")));
        stream.accept(frame(RETRY, Some("next body")));
        let snapshot = stream.take_snapshot().unwrap();
        assert_eq!(
            (
                snapshot.attempt_id.as_str(),
                snapshot.prior_text_utf16,
                snapshot.text.as_str()
            ),
            (RETRY, 8, "next body")
        );
        stream.confirmed_text("next body");
        assert!(stream.take_snapshot().is_none());
        stream.invalidate();
        assert!(stream.take_snapshot().unwrap().text.is_empty());
    }

    #[test]
    fn native_visible_text_overflow_retires_preview_without_truncating_unicode() {
        let mut stream = VisibleTextStream::new(REQUEST);
        stream.bind_run(&json!({"run_id": RUN}));
        stream.accept(frame(
            ATTEMPT,
            Some(&"x".repeat(MAX_VISIBLE_TEXT_BYTES - 1)),
        ));
        assert!(stream.take_snapshot().is_some());
        stream.accept(frame(ATTEMPT, Some("\u{1f600}")));
        assert!(stream.take_snapshot().unwrap().text.is_empty());
    }

    #[test]
    fn native_visible_text_watch_wakes_only_the_matching_view_and_coalesces_reads() {
        let watches = VisibleTextWatches::default();
        let watch = |epoch: &str, session_id: &str| {
            let pulses = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&pulses);
            (
                VisibleTextWatch {
                    identity_epoch: epoch.to_owned(),
                    session_id: session_id.to_owned(),
                    channel: Channel::new(move |_| {
                        count.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    }),
                    pending: None,
                },
                pulses,
            )
        };
        let (attached, exact) = watch("owner-epoch", "202612120830");
        let (different_session, other) = watch("owner-epoch", "202612120831");
        let (stale_identity, stale) = watch("previous-epoch", "202612120830");
        watches.0.lock().unwrap().extend([
            ("exact".to_owned(), attached),
            ("other".to_owned(), different_session),
            ("stale".to_owned(), stale_identity),
        ]);
        let mut stream = VisibleTextStream::new(REQUEST);
        stream.bind_run(&json!({"run_id": RUN}));
        for text in ["one", " two"] {
            stream.accept(frame(ATTEMPT, Some(text)));
            watches.publish(
                "owner-epoch",
                "202612120830",
                stream.take_snapshot().unwrap(),
            );
        }
        assert_eq!(exact.load(Ordering::Relaxed), 1);
        assert_eq!(other.load(Ordering::Relaxed), 0);
        assert_eq!(stale.load(Ordering::Relaxed), 0);
        let mut items = watches.0.lock().unwrap();
        assert!(!items.contains_key("stale"));
        let latest = items.get_mut("exact").unwrap().pending.take().unwrap();
        assert_eq!((latest.sequence, latest.text.as_str()), (2, "one two"));
        drop(items);
        stream.retire_active();
        watches.publish(
            "owner-epoch",
            "202612120830",
            stream.take_snapshot().unwrap(),
        );
        assert_eq!(exact.load(Ordering::Relaxed), 2);
    }
}
