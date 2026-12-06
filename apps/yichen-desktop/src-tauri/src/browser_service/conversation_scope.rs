use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BrowserServiceCallerAuthorityRef, BrowserServiceGeneration, BrowserServiceLeaseRef,
    BrowserServiceOperationCorrelationRef, BrowserServicePageRef,
    TraceContext,
};

use super::{BrowserServiceAuthenticatedCaller, BrowserServiceHost, BrowserServiceToolInvocation};
use super::admission::BrowserServiceCommandSlice;
use super::conversation_delivery::PageOffer;
use super::host::page_ops::public_navigation_grant;
use super::navigation::{self, NavigationContext, NavigationError};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::mode::DesktopModeState;

pub(super) const CONVERSATION_BROWSER_NAMESPACE: &str = "llm.workbench.conversation.browser_service";
pub(super) const BEICHEN_CONVERSATION_BROWSER_NAMESPACE: &str = "module.beichen.conversation.browser_service";
const OFFER_UNAVAILABLE: &str = "browser_service.conversation_offer_unavailable";
const OFFER_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Private authenticated sidecar route only. Browser tool arguments cannot
/// construct this authority, and a claim's namespace alone is insufficient.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationBrowserScope {
    owner_person_id: String,
    subject_id: String,
    workspace_id: String,
    identity_epoch: String,
    project_id: String,
    conversation_id: String,
    owner_epoch: u64,
    // The Workbench wire never sets this native-only source.
    #[serde(skip)]
    beichen_worker_generation: Option<u64>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConversationBrowserViewer {
    owner_person_id: String,
    subject_id: String,
    workspace_id: String,
    identity_epoch: String,
    native_session: Option<String>,
}

impl ConversationBrowserViewer {
    pub(crate) fn from_authenticated(identity: &AuthenticatedInterconnectScope) -> Self {
        Self {
            owner_person_id: identity.native.owner_person_id.clone(),
            subject_id: identity.native.native_principal_id.clone(),
            workspace_id: identity.native.personal_workspace_id.clone(),
            identity_epoch: identity.epoch.clone(),
            native_session: None,
        }
    }

    pub(crate) fn for_native_session(identity: &AuthenticatedInterconnectScope, session_id: &str) -> Self {
        Self { native_session: Some(session_id.to_owned()), ..Self::from_authenticated(identity) }
    }

    pub(crate) fn same_identity(&self, other: &Self) -> bool {
        self.owner_person_id == other.owner_person_id && self.subject_id == other.subject_id
            && self.workspace_id == other.workspace_id && self.identity_epoch == other.identity_epoch
    }

    pub(crate) fn view_key(&self) -> Option<String> {
        self.native_session.as_ref().map(|session|
            serde_json::json!(["native", self.workspace_id, session]).to_string())
    }

    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.native_session.as_deref()
    }
}

impl ConversationBrowserScope {
    pub(crate) fn from_authenticated(
        identity: &AuthenticatedInterconnectScope,
        project_id: &str,
        conversation_id: &str,
        owner_epoch: u64,
    ) -> Result<Self, &'static str> {
        let viewer = ConversationBrowserViewer::from_authenticated(identity);
        let scope = Self {
            owner_person_id: viewer.owner_person_id,
            subject_id: viewer.subject_id,
            workspace_id: viewer.workspace_id,
            identity_epoch: viewer.identity_epoch,
            project_id: project_id.to_owned(),
            conversation_id: conversation_id.to_owned(),
            owner_epoch,
            beichen_worker_generation: None,
        };
        scope.check_viewer(identity)?;
        Ok(scope)
    }

    pub(crate) fn from_native_beichen(
        identity: &AuthenticatedInterconnectScope,
        session_id: &str,
        worker_generation: u64,
    ) -> Result<Self, &'static str> {
        let viewer = ConversationBrowserViewer::from_authenticated(identity);
        let scope = Self {
            owner_person_id: viewer.owner_person_id,
            subject_id: viewer.subject_id,
            workspace_id: viewer.workspace_id,
            identity_epoch: viewer.identity_epoch,
            project_id: String::new(),
            conversation_id: session_id.to_owned(),
            owner_epoch: 0,
            beichen_worker_generation: Some(worker_generation),
        };
        scope.check_viewer(identity)?;
        Ok(scope)
    }

    pub(crate) fn check_viewer(
        &self,
        identity: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        let viewer = ConversationBrowserViewer::from_authenticated(identity);
        let valid_source = if self.beichen_worker_generation.is_some() {
            self.project_id.is_empty() && is_native_beichen_session_id(&self.conversation_id)
        } else {
            is_directory_id(&self.project_id) && is_directory_id(&self.conversation_id)
        };
        if !self.same_identity(&viewer)
            || !valid_source
            || self.generation().is_err()
        {
            return Err("browser_service.conversation_scope_invalid");
        }
        Ok(())
    }

    pub(crate) fn check_live(&self, identity: &DesktopIdentityState) -> Result<(), &'static str> {
        let expected = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        self.check_viewer(&expected)?;
        identity.check_interconnect_scope(&expected)
    }

    pub(crate) fn check_current_beichen(&self, app: &AppHandle) -> Result<(), &'static str> {
        let Some(generation) = self.beichen_worker_generation else { return Ok(()); };
        let (owner, _, current_generation) = app.state::<crate::beichen::DesktopBeichenState>()
            .xingshi_formal_memory_source_scope()?;
        if owner != self.owner_person_id || current_generation != generation {
            return Err("browser_service.beichen_conversation_scope_retired");
        }
        Ok(())
    }

    pub(crate) fn visible_to(&self, viewer: &ConversationBrowserViewer) -> bool {
        self.same_identity(viewer) && if self.beichen_worker_generation.is_some() {
            viewer.native_session.as_deref() == Some(&self.conversation_id)
        } else {
            viewer.native_session.is_none()
        }
    }

    pub(crate) fn native_session_matches(&self, viewer: &ConversationBrowserViewer) -> bool {
        self.beichen_worker_generation.is_some() && self.visible_to(viewer)
    }

    fn same_identity(&self, viewer: &ConversationBrowserViewer) -> bool {
        self.owner_person_id == viewer.owner_person_id
            && self.subject_id == viewer.subject_id
            && self.workspace_id == viewer.workspace_id
            && self.identity_epoch == viewer.identity_epoch
    }

    pub(crate) fn view_key(&self) -> String {
        serde_json::json!([
            if self.beichen_worker_generation.is_some() { "native" } else { "workbench" },
            self.workspace_id, self.conversation_id,
        ]).to_string()
    }

    pub(crate) fn owner_person_id(&self) -> &str {
        &self.owner_person_id
    }

    #[cfg(test)]
    pub(crate) fn test_viewer(&self, identity_epoch: Option<&str>) -> ConversationBrowserViewer {
        ConversationBrowserViewer {
            owner_person_id: self.owner_person_id.clone(),
            subject_id: self.subject_id.clone(),
            workspace_id: self.workspace_id.clone(),
            identity_epoch: identity_epoch.unwrap_or(&self.identity_epoch).to_owned(),
            native_session: self.beichen_worker_generation.map(|_| self.conversation_id.clone()),
        }
    }

    pub(super) fn claim(
        &self,
        correlation_ref: BrowserServiceOperationCorrelationRef,
    ) -> Result<BrowserServiceCallerAuthorityRef, &'static str> {
        let owner = if let Some(generation) = self.beichen_worker_generation {
            serde_json::json!(["native", self.owner_person_id, self.subject_id, self.workspace_id,
                self.identity_epoch, self.conversation_id, generation])
        } else {
            serde_json::json!([self.owner_person_id, self.subject_id, self.workspace_id, self.identity_epoch,
                self.project_id, self.conversation_id, self.owner_epoch])
        };
        Ok(BrowserServiceCallerAuthorityRef {
            authority_namespace: if self.beichen_worker_generation.is_some() {
                BEICHEN_CONVERSATION_BROWSER_NAMESPACE
            } else {
                CONVERSATION_BROWSER_NAMESPACE
            }.to_owned(),
            subject_ref: format!("conversation-{:x}", Sha256::digest(owner.to_string().as_bytes())),
            correlation_ref,
            generation: self.generation()?,
        })
    }

    fn generation(&self) -> Result<BrowserServiceGeneration, &'static str> {
        self.beichen_worker_generation.or_else(|| self.owner_epoch.checked_add(1))
            .and_then(|value| BrowserServiceGeneration::new(value).ok())
            .ok_or("browser_service.conversation_scope_invalid")
    }
}

pub(crate) fn is_native_beichen_session_id(value: &str) -> bool {
    let (stamp, suffix) = value.split_once('-').map_or((value, None), |(stamp, suffix)| (stamp, Some(suffix)));
    stamp.len() == 12 && stamp.bytes().all(|digit| digit.is_ascii_digit())
        && suffix.is_none_or(|suffix| (1..=16).contains(&suffix.len())
            && suffix.as_bytes()[0] != b'0' && suffix.bytes().all(|digit| digit.is_ascii_digit()))
}

pub(super) fn is_conversation_browser_namespace(namespace: &str) -> bool {
    matches!(namespace, CONVERSATION_BROWSER_NAMESPACE | BEICHEN_CONVERSATION_BROWSER_NAMESPACE)
}

fn is_directory_id(value: &str) -> bool {
    value.len() == 32
        && value.bytes().all(|item| item.is_ascii_digit() || matches!(item, b'a'..=b'f'))
}

// A deletion fence must outlive the bounded private tool request. New calls
// cannot reissue a framework binding once deletion has begun.
const RETIRED_SCOPE_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_TRACKED_SCOPES: usize = 4096;

#[derive(Default)]
pub(super) struct ConversationBrowserActivity {
    scopes: Mutex<BTreeMap<ConversationBrowserScope, ScopeActivity>>,
}

#[derive(Default)]
struct ScopeActivity {
    active: usize,
    retired: Option<Instant>,
}

pub(crate) struct ConversationBrowserCall<'a> {
    activity: &'a ConversationBrowserActivity,
    scope: ConversationBrowserScope,
}

impl ConversationBrowserCall<'_> {
    fn require_current(&self) -> Result<(), &'static str> {
        let scopes = self.activity.scopes.lock().map_err(|_| "browser_service.conversation_activity_unavailable")?;
        if scopes.get(&self.scope).is_some_and(|entry| entry.active != 0 && entry.retired.is_none()) {
            Ok(())
        } else {
            Err("browser_service.conversation_scope_retired")
        }
    }
}

impl ConversationBrowserActivity {
    pub(super) fn begin(
        &self,
        scope: &ConversationBrowserScope,
    ) -> Result<ConversationBrowserCall<'_>, &'static str> {
        self.update(scope, |entry| {
            if entry.retired.is_some() {
                return Err("browser_service.conversation_scope_retired");
            }
            entry.active = entry.active.checked_add(1)
                .ok_or("browser_service.conversation_activity_unavailable")?;
            Ok(())
        })?;
        Ok(ConversationBrowserCall { activity: self, scope: scope.clone() })
    }

    pub(super) fn retire(&self, scope: &ConversationBrowserScope) -> Result<(), &'static str> {
        self.update(scope, |entry| {
            entry.retired = Some(Instant::now());
            if entry.active != 0 {
                return Err("browser_service.surface_cleanup_required");
            }
            Ok(())
        })
    }

    fn update<T>(
        &self,
        scope: &ConversationBrowserScope,
        action: impl FnOnce(&mut ScopeActivity) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let mut scopes = self.scopes.lock()
            .map_err(|_| "browser_service.conversation_activity_unavailable")?;
        let now = Instant::now();
        scopes.retain(|_, entry| {
            entry.active != 0
                || entry.retired.is_some_and(|retired| now.duration_since(retired) < RETIRED_SCOPE_TTL)
        });
        if scopes.len() >= MAX_TRACKED_SCOPES && !scopes.contains_key(scope) {
            return Err("browser_service.conversation_activity_unavailable");
        }
        action(scopes.entry(scope.clone()).or_default())
    }
}

impl Drop for ConversationBrowserCall<'_> {
    fn drop(&mut self) {
        if let Ok(mut scopes) = self.activity.scopes.lock()
            && let Some(entry) = scopes.get_mut(&self.scope)
        {
            entry.active -= 1;
            if entry.active == 0 && entry.retired.is_none() {
                scopes.remove(&self.scope);
            }
        }
    }
}

pub(crate) async fn close_conversation_browser(
    app: &AppHandle,
    expected: &AuthenticatedInterconnectScope,
    project_id: &str,
    conversation_id: &str,
    owner_epoch: u64,
) -> Result<usize, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(expected)?;
    let scope = ConversationBrowserScope::from_authenticated(
        expected, project_id, conversation_id, owner_epoch,
    )?;
    let host = app.state::<BrowserServiceHost>();
    host.conversation_activity.retire(&scope)?;
    let correlation = BrowserServiceOperationCorrelationRef::new("conversation-cleanup".to_owned())
        .map_err(|_| "browser_service.conversation_scope_invalid")?;
    let caller = BrowserServiceAuthenticatedCaller::from_conversation_adapter(scope.clone(), correlation)?;
    let released = tokio::time::timeout(
        Duration::from_secs(4), host.release_conversation_tool_owner(app, &identity, caller),
    ).await.map_err(|_| "browser_service.surface_cleanup_required")??;
    if let Some(workbench) = app.try_state::<crate::llm_workbench::DesktopLlmWorkbenchState>() {
        workbench.forget_conversation_browser_receipts(&scope)?;
    }
    identity.check_interconnect_scope(expected)?;
    Ok(released)
}

impl BrowserServiceHost {
    pub(crate) async fn offer_conversation_tool_page(
        &self,
        app: &AppHandle,
        caller: BrowserServiceAuthenticatedCaller,
        lease: &BrowserServiceLeaseRef,
        page: &BrowserServicePageRef,
        document_generation: u64,
        before_publish: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<PageOffer, &'static str> {
        let scope = caller.conversation_scope().ok_or(OFFER_UNAVAILABLE)?.clone();
        let identity = app.state::<DesktopIdentityState>();
        scope.check_live(&identity)?;
        scope.check_current_beichen(app)?;
        let activity = self.begin_conversation_browser(&scope)?;
        let runtime = self.existing_conversation_runtime(&identity)?.ok_or(OFFER_UNAVAILABLE)?;
        let claim = caller.claim().clone();
        let authority = runtime.admission.issue(caller, BrowserServiceCommandSlice::Observe);
        let caller = runtime.admission.admit(&authority, &claim, BrowserServiceCommandSlice::Observe)
            .map_err(|_| OFFER_UNAVAILABLE)?;
        let cancelled = AtomicBool::new(false);
        let context = NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies,
            OFFER_READ_TIMEOUT, &cancelled);
        let offer = navigation::prepare_conversation_page_offer(&context, &caller, lease, page,
            document_generation, &runtime.page_offers, || {
                before_publish()?;
                activity.require_current()
            }).await
            .map_err(|_| OFFER_UNAVAILABLE)?;
        crate::browser::chat_scoped::emit_public_page_offers_changed(app);
        Ok(offer)
    }

    pub(crate) fn conversation_public_page_offers(
        &self, app: &AppHandle, scope: &ConversationBrowserScope,
    ) -> Result<Vec<PageOffer>, &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        scope.check_live(&identity)?;
        scope.check_current_beichen(app)?;
        let _activity = self.begin_conversation_browser(scope)?;
        if !app.state::<DesktopModeState>().personal_browser_available()? { return Err(OFFER_UNAVAILABLE); }
        match self.existing_conversation_runtime(&identity)? {
            Some(runtime) => runtime.page_offers.list(scope, Instant::now()),
            None => Ok(Vec::new()),
        }
    }

    /// Keeps an exact ready tool document in a separate user-owned tab. The
    /// renderer supplies only the displayed tab ID, never a destination or lease.
    pub(crate) async fn keep_local_conversation_tab(
        &self,
        app: &AppHandle,
        scope: &ConversationBrowserScope,
        instance_id: &str,
        command_id: &str,
    ) -> Result<String, &'static str> {
        const UNAVAILABLE: &str = "browser_service.conversation_offer_unavailable";
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        scope.check_live(&identity)?;
        scope.check_current_beichen(app)?;
        let activity = self.begin_conversation_browser(scope)?;
        let runtime = self.existing_conversation_runtime(&identity)?.ok_or(UNAVAILABLE)?;
        if !mode.personal_browser_available()? { return Err(UNAVAILABLE); }
        if runtime.surfaces.is_user_delivery(instance_id, scope)? { return Ok(instance_id.to_owned()); }

        let action = serde_json::json!(["keep-ready-page", command_id, instance_id]);
        let correlation = BrowserServiceOperationCorrelationRef::new(format!("keep-{:x}", Sha256::digest(action.to_string())))
            .map_err(|_| UNAVAILABLE)?;
        let caller = BrowserServiceAuthenticatedCaller::from_conversation_adapter(scope.clone(), correlation)?;
        let (lease, page) = runtime.sessions.local_conversation_page(caller.claim(), instance_id)
            .map_err(|_| UNAVAILABLE)?.ok_or(UNAVAILABLE)?;
        let claim = caller.claim().clone();
        let authority = runtime.admission.issue(caller, BrowserServiceCommandSlice::Observe);
        let caller = runtime.admission.admit(&authority, &claim, BrowserServiceCommandSlice::Observe)
            .map_err(|_| UNAVAILABLE)?;
        let command = runtime.sessions.page_command(&caller, &lease, &page, crate::ipc::unix_time_ms()?)
            .map_err(|_| UNAVAILABLE)?;
        let cancelled = AtomicBool::new(false);
        let context = NavigationContext::new(app, &runtime.surfaces, &runtime.sessions, &runtime.policies,
            OFFER_READ_TIMEOUT, &cancelled);
        let offer = navigation::prepare_conversation_page_offer(&context, &caller, &lease, &page,
            command.document_generation, &runtime.page_offers, || activity.require_current()).await.map_err(|_| UNAVAILABLE)?;
        self.open_conversation_public_page_offer(app, scope, &offer.id).await
    }

    pub(crate) async fn open_conversation_public_page_offer(
        &self, app: &AppHandle, scope: &ConversationBrowserScope, offer_id: &str,
    ) -> Result<String, &'static str> {
        const READY_TIMEOUT: Duration = Duration::from_secs(30);
        let identity = app.state::<DesktopIdentityState>();
        let mode = app.state::<DesktopModeState>();
        scope.check_live(&identity)?;
        scope.check_current_beichen(app)?;
        let activity = self.begin_conversation_browser(scope)?;
        let runtime = self.existing_conversation_runtime(&identity)?.ok_or(OFFER_UNAVAILABLE)?;
        let check_owner = || {
            activity.require_current().map_err(NavigationError::Browser)?;
            scope.check_live(&identity).map_err(NavigationError::Browser)?;
            scope.check_current_beichen(app).map_err(NavigationError::Browser)?;
            if !mode.personal_browser_available().map_err(NavigationError::Browser)?
                || runtime.surfaces.is_closing().map_err(NavigationError::Browser)?
            { return Err(NavigationError::Browser(OFFER_UNAVAILABLE)); }
            Ok(())
        };
        check_owner().map_err(|_| OFFER_UNAVAILABLE)?;
        let destination = runtime.page_offers.destination(scope, offer_id, Instant::now())?;
        let grant = public_navigation_grant(destination.as_str()).await.map_err(|_| OFFER_UNAVAILABLE)?;
        check_owner().map_err(|_| OFFER_UNAVAILABLE)?;
        navigation::require_current_read_policy(&runtime.policies, destination.as_str()).map_err(|_| OFFER_UNAVAILABLE)?;
        let destination = runtime.page_offers.take(scope, offer_id, Instant::now())?;
        crate::browser::chat_scoped::emit_public_page_offers_changed(app);
        let id = runtime.surfaces.open_user_delivery(app, scope, destination.as_str(), grant.clone(), || {
            check_owner()?;
            navigation::require_current_read_policy(&runtime.policies, destination.as_str())
        }).await.map_err(|failure| match failure.error {
            NavigationError::Browser(code) => code,
            NavigationError::CleanupRequired => "browser_service.surface_cleanup_required",
            _ => OFFER_UNAVAILABLE,
        })?;
        let ready = async {
            let meta = navigation::wait_until_ready(app, &runtime.surfaces, &id, &grant, None,
                READY_TIMEOUT, check_owner).await?;
            navigation::require_current_read_policy(&runtime.policies, &meta.url)?;
            let actual = runtime.surfaces.webview(app, &id).map_err(NavigationError::Browser)?
                .url().map_err(|_| NavigationError::OutcomeUnknown)?;
            grant.validate_navigation(&actual).map_err(NavigationError::Network)?;
            if actual.as_str() != meta.url { return Err(NavigationError::OutcomeUnknown); }
            check_owner()?;
            runtime.surfaces.publish_conversation(app, &id, scope).map_err(NavigationError::Browser)
        }.await;
        if ready.is_err() {
            navigation::close_surface_confirmed(app, &runtime.surfaces, &id).await
                .map_err(|_| "browser_service.surface_cleanup_required")?;
            return Err(OFFER_UNAVAILABLE);
        }
        Ok(id)
    }

    /// A human's existing chat-tab controls act on the original guarded page.
    /// The renderer provides neither the BrowserService lease nor its owner.
    pub(crate) async fn operate_local_conversation_tab(
        &self,
        app: &AppHandle,
        scope: &ConversationBrowserScope,
        instance_id: &str,
        command_id: &str,
        trace: TraceContext,
        destination: Option<String>,
    ) -> Result<(), &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        scope.check_live(&identity)?;
        if destination.is_some() {
            scope.check_current_beichen(app)?;
        }
        let _activity = self.begin_conversation_browser(scope)?;
        let mode = app.state::<DesktopModeState>();
        let runtime = self.existing_conversation_runtime(&identity)?
            .ok_or("browser.chat_tab_not_found")?;
        if runtime.surfaces.is_user_delivery(instance_id, scope)? {
            if destination.is_some() { return Err("browser_service.user_delivery_address_locked"); }
            return navigation::close_surface_confirmed(app, &runtime.surfaces, instance_id).await
                .map_err(|_| "browser_service.surface_cleanup_required");
        }
        let handler_ref = if destination.is_some() { "browser_service.navigate" } else { "browser_service.close" };
        let operation_hash = Sha256::digest(
            serde_json::json!([command_id, instance_id, handler_ref, destination]).to_string().as_bytes(),
        );
        let operation_id = format!("conversation-native-{operation_hash:x}");
        let correlation = BrowserServiceOperationCorrelationRef::new(operation_id.clone())
            .map_err(|_| "browser.request_invalid")?;
        let caller = BrowserServiceAuthenticatedCaller::from_conversation_adapter(scope.clone(), correlation)?;
        let target = runtime.sessions.local_conversation_page(caller.claim(), instance_id)
            .map_err(|_| "browser.chat_tab_not_found")?;
        let Some((lease, page)) = target else {
            if destination.is_none() && !runtime.surfaces.contains(instance_id)? {
                return Ok(());
            }
            return Err("browser.chat_tab_not_found");
        };
        let mut arguments = serde_json::json!({"lease": lease, "page": page});
        if let Some(destination) = destination {
            arguments["destination"] = serde_json::Value::String(destination);
        }
        let output = self.invoke_standard_tool(app, &identity, &mode, caller,
            BrowserServiceToolInvocation {
                handler_ref: handler_ref.to_owned(),
                arguments,
                trace,
                command_id: operation_id,
                idempotency_key: Some(format!("{operation_hash:x}")),
            },
        ).await?;
        scope.check_live(&identity)?;
        let outcome = output.response.get("outcome").ok_or("browser.chat_operation_failed")?;
        if outcome.get("status").and_then(serde_json::Value::as_str) != Some("succeeded")
            || outcome.pointer("/data/context/disposition").and_then(serde_json::Value::as_str) != Some("succeeded")
        {
            return Err("browser.chat_operation_failed");
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn test_scope() -> ConversationBrowserScope {
    ConversationBrowserScope {
        owner_person_id: "owner".to_owned(),
        subject_id: "principal".to_owned(),
        workspace_id: "workspace".to_owned(),
        identity_epoch: "authenticated-session".to_owned(),
        project_id: "0".repeat(32),
        conversation_id: "1".repeat(32),
        owner_epoch: 2,
        beichen_worker_generation: None,
    }
}

#[cfg(test)]
pub(crate) fn test_native_beichen_scope(session: &str, generation: u64) -> ConversationBrowserScope {
    ConversationBrowserScope {
        project_id: String::new(),
        conversation_id: session.to_owned(),
        owner_epoch: 0,
        beichen_worker_generation: Some(generation),
        ..test_scope()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_browser_owner_is_stable_across_turns_but_not_across_scopes() {
        let scope = test_scope();
        let correlation = |value: &str| BrowserServiceOperationCorrelationRef::new(value).unwrap();
        let first = scope.claim(correlation("turn-one")).unwrap();
        let next = scope.claim(correlation("turn-two")).unwrap();
        assert_eq!(first.subject_ref, next.subject_ref);
        assert_eq!(first.generation, next.generation);
        assert_ne!(first.correlation_ref, next.correlation_ref);
        assert!(BrowserServiceAuthenticatedCaller::from_local_adapter(first.clone()).is_err());
        for other in [
            ConversationBrowserScope { project_id: "2".repeat(32), ..scope.clone() },
            ConversationBrowserScope { conversation_id: "3".repeat(32), ..scope.clone() },
            ConversationBrowserScope { identity_epoch: "next-login".into(), ..scope.clone() },
            ConversationBrowserScope { owner_epoch: 3, ..scope.clone() },
        ] {
            assert_ne!(first.subject_ref, other.claim(correlation("turn-one")).unwrap().subject_ref);
        }
        assert_eq!(scope.view_key(), format!("[\"workbench\",\"workspace\",\"{}\"]", "1".repeat(32)));
    }

    #[test]
    fn conversation_browser_retirement_stops_new_calls_before_waiting_for_active_calls() {
        let activity = ConversationBrowserActivity::default();
        let scope = test_scope();
        let call = activity.begin(&scope).unwrap();
        assert!(call.require_current().is_ok());
        assert_eq!(activity.retire(&scope), Err("browser_service.surface_cleanup_required"));
        assert!(call.require_current().is_err());
        assert!(activity.begin(&scope).is_err());
        drop(call);
        assert!(activity.retire(&scope).is_ok());
        assert!(activity.begin(&scope).is_err());
    }

    #[test]
    fn native_beichen_scope_cannot_be_minted_by_the_workbench_wire_or_reused_by_another_view() {
        let scope = test_native_beichen_scope("261113134256-2", 7);
        let correlation = BrowserServiceOperationCorrelationRef::new("capture").unwrap();
        let claim = scope.claim(correlation.clone()).unwrap();
        assert_eq!(claim.authority_namespace, BEICHEN_CONVERSATION_BROWSER_NAMESPACE);
        assert!(!super::super::admission::is_beichen_browser_namespace(&claim.authority_namespace));
        assert!(BrowserServiceAuthenticatedCaller::from_local_adapter(claim.clone()).is_err());
        assert!(scope.visible_to(&scope.test_viewer(None)));
        assert!(!scope.visible_to(&scope.test_viewer(Some("relogged"))));
        assert!(!scope.visible_to(&test_scope().test_viewer(None)));
        assert!(!scope.visible_to(&test_native_beichen_scope("261113134257", 7).test_viewer(None)));
        let successor_scope = test_native_beichen_scope("261113134256-2", 8);
        assert!(scope.visible_to(&successor_scope.test_viewer(None)));
        assert_eq!(scope.view_key(), successor_scope.view_key());
        let successor = successor_scope.claim(correlation).unwrap();
        assert_ne!(successor.subject_ref, claim.subject_ref);
        assert_ne!(successor.generation, claim.generation);
        assert_eq!(scope.view_key(), r#"["native","workspace","261113134256-2"]"#);
        let mut wire = serde_json::json!({"owner_person_id":"owner", "subject_id":"principal",
            "workspace_id":"workspace", "identity_epoch":"authenticated-session",
            "project_id":"0".repeat(32), "conversation_id":"1".repeat(32), "owner_epoch":0});
        let workbench: ConversationBrowserScope = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(workbench.generation().unwrap().get(), 1);
        wire["beichen_worker_generation"] = 7.into();
        assert!(serde_json::from_value::<ConversationBrowserScope>(wire).is_err());
        for invalid in ["261113134256-0", "261113134256-01", "261113134256-", "other-session", "261113134256-1-2"] {
            assert!(!is_native_beichen_session_id(invalid));
        }
    }
}
