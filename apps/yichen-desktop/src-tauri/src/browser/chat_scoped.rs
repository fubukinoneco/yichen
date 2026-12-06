use super::*;
use crate::browser_service::{BrowserServiceHost, ConversationBrowserScope, ConversationBrowserViewer, PageOffer};
use crate::mode::DesktopModeState;
use super::local_document::{self, DocumentOfferView, DocumentTarget};
use serde::{Deserialize, Serialize};
use yichen_contracts::{ConversationSessionAuthorityV1, ConversationSessionRefV1};

const CHAT_BROWSER_COMMAND: &str = "browser.chat_action";
const CHAT_BROWSER_CHANGED_CHANNEL: &str = "chat-browser:changed";
const CHAT_PUBLIC_PAGE_OFFERS_CHANNEL: &str = "chat-browser:public-offers-changed";
pub(super) const CHAT_BROWSER_SURFACE_FOCUSED_CHANNEL: &str = "chat-browser:surface-focused";
const CHAT_BROWSER_PREFIX: &str = "chat-browser-";
const CONTROLLED_CHAT_BROWSER_PREFIX: &str = "chat-browser-workbench-";
const CHAT_BROWSER_CAPACITY: usize = 5;
pub(crate) const CHAT_BROWSER_LIMIT_REACHED: &str = "browser.chat_limit_reached";

pub(super) fn is_chat_browser_instance_id(id: &str) -> bool {
    id.starts_with(CHAT_BROWSER_PREFIX)
}

pub(crate) fn is_controlled_chat_browser_instance_id(id: &str) -> bool {
    id.starts_with(CONTROLLED_CHAT_BROWSER_PREFIX)
}

pub(super) fn require_legacy_instance(id: &str) -> Result<(), &'static str> {
    if is_chat_browser_instance_id(id) {
        Err("browser.chat_owner_required")
    } else {
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct ChatBrowserPool {
    pages: BTreeMap<String, bool>,
    page_viewers: BTreeMap<String, ConversationBrowserViewer>,
    pub(super) conversation_presentations: BTreeMap<String, String>,
    tabs: BTreeMap<String, ChatTabOwner>,
    closing_tabs: BTreeSet<String>,
    pub(super) blocked_popups: VecDeque<BrowserBlockedPopupNotice>,
}

struct ChatTabOwner {
    view_key: String,
    authority: ChatTabAuthority,
}

enum ChatTabAuthority {
    Page(String),
    Conversation { scope: ConversationBrowserScope, ready: bool, delivered: bool },
    Document { page: String, scope: ConversationBrowserScope },
}

impl ChatBrowserPool {
    pub(super) fn require_drained(&self) -> Result<(), &'static str> {
        if self.tabs.is_empty() {
            Ok(())
        } else {
            Err("browser.chat_cleanup_pending")
        }
    }

    fn require_page(&self, page_id: &str) -> Result<(), &'static str> {
        match self.pages.get(page_id) {
            Some(false) => Ok(()),
            Some(true) => Err("browser.chat_page_closing"),
            None => Err("browser.chat_page_not_found"),
        }
    }

    fn require_tab(&self, page_id: &str, id: &str) -> Result<(), &'static str> {
        if self
            .tabs
            .get(id)
            .is_some_and(|owner| match &owner.authority {
                ChatTabAuthority::Page(owner_page) => owner_page == page_id,
                ChatTabAuthority::Document { page, scope } => page == page_id
                    && self.page_viewers.get(page_id).is_some_and(|viewer| scope.visible_to(viewer)),
                ChatTabAuthority::Conversation { scope, ready, .. } => *ready
                    && self.page_viewers.get(page_id).is_some_and(|viewer| scope.visible_to(viewer)),
            })
        {
            Ok(())
        } else {
            Err("browser.chat_tab_not_found")
        }
    }

    pub(super) fn require_access(
        &self,
        page_id: Option<&str>,
        id: &str,
    ) -> Result<(), &'static str> {
        let Some(page_id) = page_id else {
            return require_legacy_instance(id);
        };
        self.require_page(page_id)?;
        self.require_tab(page_id, id)?;
        if self.closing_tabs.contains(id) {
            return Err("browser.chat_tab_closing");
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum ChatBrowserRequest {
    Open,
    OpenNativeConversation(ChatBrowserNativeConversationRequest),
    Page(ChatBrowserPageRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChatBrowserNativeConversationRequest {
    session: ConversationSessionRefV1,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChatBrowserPageRequest {
    page_id: String,
    action: ChatBrowserAction,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum ChatBrowserAction {
    Snapshot,
    DocumentOffers(DocumentTarget),
    OpenDocument(OpenScopedOfferRequest),
    FocusDocument(BrowserCloseRequest),
    KeepReadyPage(BrowserCloseRequest),
    PublicPageOffers(DocumentTarget),
    OpenPublicPageOffer(OpenScopedOfferRequest),
    Create(ChatBrowserCreateRequest),
    Navigate(BrowserNavigateRequest),
    CloseTab(BrowserCloseRequest),
    ClosePage,
    SyncSurface(BrowserSurfaceSyncRequest),
    ReleaseSurface(BrowserSurfaceReleaseRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenScopedOfferRequest {
    target: DocumentTarget,
    intent_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatBrowserCreateRequest {
    view_key: String,
    initial_url: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ChatBrowserResponse {
    Opened {
        page_id: String,
    },
    Projection {
        snapshot: BrowserRuntimeSnapshot,
        used: usize,
        capacity: usize,
        created_id: Option<String>,
        view_keys: BTreeMap<String, String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        document_tabs: BTreeMap<String, String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_page_ids: Vec<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        retained_page_ids: Vec<String>,
    },
    DocumentOffers { offers: Vec<DocumentOfferView> },
    PublicPageOffers { offers: Vec<PageOffer> },
    Surface {
        result: BrowserSurfaceActionResult,
    },
    Closed,
}

#[tauri::command]
pub(crate) async fn chat_browser_action(
    app: AppHandle,
    webview: tauri::Webview,
    request: CommandEnvelope<ChatBrowserRequest>,
) -> Result<CommandResponseEnvelope<ChatBrowserResponse>, &'static str> {
    if webview.label() != MAIN_WEBVIEW_LABEL {
        return Err("browser.chat_local_owner_required");
    }
    validate_request(&request, CHAT_BROWSER_COMMAND)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let browser = app.state::<DesktopBrowserState>();
        let _operation = browser
            .chat_operation_gate
            .lock()
            .map_err(|_| "browser.state_unavailable")?;
        let identity = app.state::<DesktopIdentityState>();
        let authenticated = identity.authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        identity.check_interconnect_scope(&authenticated)?;
        let viewer = match &request.payload {
            ChatBrowserRequest::OpenNativeConversation(request) => {
                let session = &request.session;
                session.validate().map_err(|_| "browser.chat_session_invalid")?;
                crate::ensure_personal_beichen_available(&app.state::<DesktopModeState>())?;
                if session.authority != ConversationSessionAuthorityV1::Native
                    || session.source_workspace_id != authenticated.native.personal_workspace_id
                    || !crate::browser_service::is_native_beichen_session_id(&session.conversation_id)
                {
                    return Err("browser.chat_session_invalid");
                }
                ConversationBrowserViewer::for_native_session(&authenticated, &session.conversation_id)
            }
            _ => ConversationBrowserViewer::from_authenticated(&authenticated),
        };
        let context = authenticated_context(
            authenticated_browser_context(&identity)?,
            app.state::<DesktopModeState>()
                .personal_browser_available()?,
        )?;
        let result = browser.handle_chat_browser_action(
            &app, context, viewer, &authenticated, request.payload, &request.command_id, &trace, _operation,
        )?;
        identity.check_interconnect_scope(&authenticated)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "browser.chat_worker_unavailable")?
}

impl DesktopBrowserState {
    pub(crate) fn conversation_tab_pool_full(&self, context: &BrowserContext) -> Result<bool, &'static str> {
        let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        Ok(state.owner.as_ref() == Some(context) && state.chat.tabs.len() >= CHAT_BROWSER_CAPACITY)
    }

    fn handle_chat_browser_action(
        &self,
        app: &AppHandle,
        context: BrowserContext,
        viewer: ConversationBrowserViewer,
        authenticated: &crate::auth::AuthenticatedInterconnectScope,
        request: ChatBrowserRequest,
        command_id: &str,
        trace: &yichen_contracts::TraceContext,
        operation_guard: std::sync::MutexGuard<'_, ()>,
    ) -> Result<ChatBrowserResponse, &'static str> {
        let ChatBrowserRequest::Page(ChatBrowserPageRequest { page_id, action }) = request else {
            let pending = self.with_scope(context.clone(), |state| {
                state
                    .chat
                    .pages
                    .iter()
                    .filter(|(_, closing)| **closing)
                    .map(|(page, _)| page.clone())
                    .collect::<Vec<_>>()
            })?;
            for page in pending {
                let _ = self.close_chat_page(app, &context, &page);
                emit_chat_browser_changed(app);
            }
            return self.with_scope(context, |state| {
                let page_id = format!("chat-page-{}", ipc::random_hex(16)?);
                if state.chat.pages.contains_key(&page_id) {
                    return Err("browser.chat_page_unavailable");
                }
                state.chat.pages.insert(page_id.clone(), false);
                state.chat.page_viewers.insert(page_id.clone(), viewer);
                Ok(ChatBrowserResponse::Opened { page_id })
            })?;
        };
        self.with_scope(context.clone(), |state| {
            if state.chat.page_viewers.get(&page_id).is_some_and(|stored| stored.same_identity(&viewer)) {
                Ok(())
            } else {
                Err("browser.chat_page_not_found")
            }
        })??;

        match action {
            ChatBrowserAction::Snapshot => {
                self.with_scope(context, |state| state.chat_projection(&page_id, None))?
            }
            ChatBrowserAction::DocumentOffers(target) => {
                let scope = self.with_scope(context, |state|
                    state.document_scope(&page_id, authenticated, &target))??;
                let offers = if let Some(scope) = scope {
                    if scope.check_current_beichen(app).is_err() { Vec::new() }
                    else {
                        let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
                        state.document_offers.list(&scope, std::time::Instant::now())
                    }
                } else { Vec::new() };
                Ok(ChatBrowserResponse::DocumentOffers { offers })
            }
            ChatBrowserAction::OpenDocument(OpenScopedOfferRequest { target, intent_id }) => {
                if !local_document::hex_id(&intent_id, 32) { return Err(local_document::INVALID); }
                let scope = self.with_scope(context.clone(), |state|
                    state.document_scope(&page_id, authenticated, &target))??.ok_or(local_document::GONE)?;
                scope.check_current_beichen(app)?;
                let (result, opened) = self.with_scope(context, |state| {
                    if let Some(existing) = state.document_offers.existing_tab(&scope, &intent_id)? {
                        state.chat.require_access(Some(&page_id), &existing)?;
                        return Ok((state.chat_projection(&page_id, Some(existing))?, None));
                    }
                    let title = state.document_offers.display_name(&intent_id).ok_or(local_document::GONE)?.to_owned();
                    let id = state.insert_chat_tab(local_document::DOCUMENT_PREFIX, scope.view_key(),
                        ChatTabAuthority::Document { page: page_id.clone(), scope },
                        None, ipc::unix_time_ms()?)?;
                    let lease = match state.document_offers.open(&intent_id, id.clone()) {
                        Ok(lease) => lease,
                        Err(error) => { state.forget_chat_tab(&id); return Err(error); }
                    };
                    if let Some(instance) = state.instances.get_mut(&id) {
                        instance.title = title;
                    }
                    let projection = state.chat_projection(&page_id, Some(id.clone()))?;
                    Ok::<_, &'static str>((projection, Some((id, lease))))
                })??;
                if let Some((id, lease)) = opened {
                    self.expire_document(app, id, lease);
                    emit_chat_browser_changed(app);
                }
                Ok(result)
            }
            ChatBrowserAction::FocusDocument(request) => {
                request.validate().map_err(|_| "browser.request_invalid")?;
                if !local_document::is_document(&request.browser_instance_id) { return Err(local_document::GONE); }
                self.with_scope(context.clone(), |state|
                    state.chat.require_access(Some(&page_id), &request.browser_instance_id))??;
                self.focus_document_surface(app, &request.browser_instance_id)?;
                self.with_scope(context, |state| state.chat_projection(&page_id, None))?
            }
            ChatBrowserAction::KeepReadyPage(request) => {
                request.validate().map_err(|_| "browser.request_invalid")?;
                let id = request.browser_instance_id;
                let scope = self.controlled_chat_scope(&context, &page_id, &id)?
                    .ok_or("browser_service.conversation_offer_unavailable")?;
                drop(operation_guard);
                let kept = tauri::async_runtime::block_on(app.state::<BrowserServiceHost>()
                    .keep_local_conversation_tab(app, &scope, &id, command_id))?;
                self.with_scope(context, |state| state.chat_projection(&page_id, Some(kept)))?
            }
            ChatBrowserAction::PublicPageOffers(target) => {
                let scope = self.public_page_scope(app, context, &page_id, authenticated, &target)?;
                let offers = app.state::<BrowserServiceHost>().conversation_public_page_offers(app, &scope)?;
                Ok(ChatBrowserResponse::PublicPageOffers { offers })
            }
            ChatBrowserAction::OpenPublicPageOffer(OpenScopedOfferRequest { target, intent_id }) => {
                if !local_document::hex_id(&intent_id, 32) { return Err("browser.request_invalid"); }
                let scope = self.public_page_scope(app, context.clone(), &page_id, authenticated, &target)?;
                drop(operation_guard);
                let opened = tauri::async_runtime::block_on(app.state::<BrowserServiceHost>()
                    .open_conversation_public_page_offer(app, &scope, &intent_id))?;
                self.with_scope(context, |state| state.chat_projection(&page_id, Some(opened)))?
            }
            ChatBrowserAction::Create(ChatBrowserCreateRequest { view_key, initial_url }) => {
                if view_key.is_empty()
                    || view_key.len() > 1024
                    || view_key.chars().any(char::is_control)
                {
                    return Err("browser.request_invalid");
                }
                let destination = initial_url.as_deref().map(crate::conversation_desktop_targets::web_address)
                    .transpose().map_err(|_| "browser.request_invalid")?;
                if let Some(url) = &destination {
                    require_manual_destination(url.as_str())?;
                    if !browser_navigation_allowed(url, app.get_webview_window("main")
                        .and_then(|view| view.url().ok())
                        .map(|origin| origin.origin().ascii_serialization()).as_deref())
                    {
                        return Err("browser.request_invalid");
                    }
                }
                let response = self.with_scope(context, |state| {
                    let id = state.admit_chat_tab(&page_id, &view_key, destination.as_ref().map(Url::as_str), ipc::unix_time_ms()?)?;
                    state.chat_projection(&page_id, Some(id))
                })??;
                emit_chat_browser_changed(app);
                Ok(response)
            }
            ChatBrowserAction::Navigate(request) => {
                request.validate().map_err(|_| "browser.request_invalid")?;
                let BrowserNavigateRequest {
                    browser_instance_id,
                    url,
                } = request;
                if local_document::is_document(&browser_instance_id) { return Err(local_document::DENIED); }
                require_manual_destination(&url)?;
                if let Some(scope) = self.controlled_chat_scope(&context, &page_id, &browser_instance_id)? {
                    drop(operation_guard);
                    let host = app.state::<BrowserServiceHost>();
                    tauri::async_runtime::block_on(host.operate_local_conversation_tab(
                        app, &scope, &browser_instance_id, command_id, trace.clone(), Some(url),
                    ))?;
                    return self.with_scope(context, |state| state.chat_projection(&page_id, None))?;
                }
                let now = ipc::unix_time_ms()?;
                self.with_scope(context.clone(), |state| {
                    state
                        .chat
                        .require_access(Some(&page_id), &browser_instance_id)?;
                    let instance = state
                        .instances
                        .get_mut(&browser_instance_id)
                        .ok_or("browser.chat_tab_not_found")?;
                    instance.title = title_from_url(&url);
                    instance.current_url = Some(url.clone());
                    instance.navigation_state = BrowserNavigationState::Ready;
                    instance.last_used_at_unix_ms = now;
                    Ok::<_, &'static str>(())
                })??;
                self.navigate_surface(app, &browser_instance_id, &url)?;
                emit_chat_browser_changed(app);
                self.with_scope(context, |state| state.chat_projection(&page_id, None))?
            }
            ChatBrowserAction::SyncSurface(request) => {
                request.validate().map_err(|_| "browser.request_invalid")?;
                let result =
                    self.sync_surface_for_owner(app, request, context, Some(&page_id), &trace.trace_id)?;
                Ok(ChatBrowserResponse::Surface { result })
            }
            ChatBrowserAction::ReleaseSurface(request) => {
                request.validate().map_err(|_| "browser.request_invalid")?;
                let result =
                    self.release_surface_for_owner(app, request, context, Some(&page_id))?;
                Ok(ChatBrowserResponse::Surface { result })
            }
            ChatBrowserAction::CloseTab(request) => {
                request.validate().map_err(|_| "browser.request_invalid")?;
                let id = request.browser_instance_id;
                if let Some(scope) = self.controlled_chat_scope(&context, &page_id, &id)? {
                    drop(operation_guard);
                    let host = app.state::<BrowserServiceHost>();
                    tauri::async_runtime::block_on(host.operate_local_conversation_tab(
                        app, &scope, &id, command_id, trace.clone(), None,
                    ))?;
                } else {
                    self.close_chat_tab_with(&context, &page_id, &id, || {
                        self.close_native_chat_surface(app, &id)
                    })?;
                }
                emit_chat_browser_changed(app);
                self.with_scope(context, |state| state.chat_projection(&page_id, None))?
            }
            ChatBrowserAction::ClosePage => {
                let result = self.close_chat_page(app, &context, &page_id);
                emit_chat_browser_changed(app);
                result?;
                Ok(ChatBrowserResponse::Closed)
            }
        }
    }

    fn public_page_scope(&self, app: &AppHandle, context: BrowserContext, page_id: &str,
        identity: &crate::auth::AuthenticatedInterconnectScope, target: &DocumentTarget,
    ) -> Result<ConversationBrowserScope, &'static str> {
        const DENIED: &str = "browser_service.conversation_offer_unavailable";
        let viewer = self.with_scope(context, |state| {
            state.chat.require_page(page_id)?;
            state.chat.page_viewers.get(page_id).cloned().ok_or(DENIED)
        })??;
        let scope = match target {
            DocumentTarget::Workbench(scope) => local_document::workbench_scope(identity, scope)?,
            DocumentTarget::Native => {
                let session_id = viewer.native_session_id().ok_or(DENIED)?;
                let (_, _, generation) = app.state::<crate::beichen::DesktopBeichenState>()
                    .xingshi_formal_memory_source_scope()?;
                ConversationBrowserScope::from_native_beichen(identity, session_id, generation)?
            }
        };
        if !scope.visible_to(&viewer) { return Err(DENIED); }
        Ok(scope)
    }

    fn controlled_chat_scope(
        &self,
        context: &BrowserContext,
        page_id: &str,
        id: &str,
    ) -> Result<Option<ConversationBrowserScope>, &'static str> {
        if !is_controlled_chat_browser_instance_id(id) {
            return Ok(None);
        }
        self.with_scope(context.clone(), |state| {
            state.chat.require_access(Some(page_id), id)?;
            match state.chat.tabs.get(id).map(|owner| &owner.authority) {
                Some(ChatTabAuthority::Conversation { scope, ready: true, .. }) => Ok(Some(scope.clone())),
                _ => Err("browser.chat_tab_not_found"),
            }
        })?
    }

    pub(crate) fn reserve_conversation_tab(
        &self,
        context: &BrowserContext,
        scope: &ConversationBrowserScope,
        destination: &str,
    ) -> Result<String, &'static str> {
        self.reserve_scoped_browser_tab(context, scope, destination, false)
    }

    pub(crate) fn reserve_retained_page(
        &self,
        context: &BrowserContext,
        scope: &ConversationBrowserScope,
        origin: &str,
    ) -> Result<String, &'static str> {
        self.reserve_scoped_browser_tab(context, scope, origin, true)
    }

    fn reserve_scoped_browser_tab(
        &self,
        context: &BrowserContext,
        scope: &ConversationBrowserScope,
        address: &str,
        delivered: bool,
    ) -> Result<String, &'static str> {
        if context.person_id != scope.owner_person_id() {
            return Err("browser.scope_changed");
        }
        let now = ipc::unix_time_ms()?;
        self.with_scope(context.clone(), |state| state.insert_chat_tab(
            CONTROLLED_CHAT_BROWSER_PREFIX,
            scope.view_key(),
            ChatTabAuthority::Conversation { scope: scope.clone(), ready: false, delivered },
            Some(address),
            now,
        ))?
    }

    pub(crate) fn publish_conversation_tab(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        id: &str,
        scope: &ConversationBrowserScope,
    ) -> Result<(), &'static str> {
        scope.check_live(&app.state::<DesktopIdentityState>())?;
        self.with_scope(context.clone(), |state| {
            let owner = state.chat.tabs.get_mut(id).ok_or("browser.chat_tab_not_found")?;
            match &mut owner.authority {
                ChatTabAuthority::Conversation { scope: bound, ready, .. } if bound == scope => *ready = true,
                _ => return Err("browser.chat_tab_not_found"),
            }
            if let Some(instance) = state.instances.get_mut(id) {
                instance.execution_state = BrowserExecutionState::Running;
            }
            Ok(())
        })??;
        emit_chat_browser_changed(app);
        Ok(())
    }

    pub(crate) fn forget_conversation_tab(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        id: &str,
        scope: &ConversationBrowserScope,
    ) -> Result<(), &'static str> {
        let removed = {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            let owns = state.owner.as_ref() == Some(context)
                && matches!(state.chat.tabs.get(id).map(|owner| &owner.authority),
                    Some(ChatTabAuthority::Conversation { scope: bound, .. }) if bound == scope);
            if owns {
                state.forget_chat_tab(id);
            }
            owns
        };
        if removed {
            emit_chat_browser_changed(app);
        }
        Ok(())
    }

    fn close_chat_tab_with(
        &self,
        context: &BrowserContext,
        page_id: &str,
        id: &str,
        close: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context) {
                return Err("browser.scope_changed");
            }
            state.chat.require_tab(page_id, id)?;
            if is_controlled_chat_browser_instance_id(id) {
                return Err("browser.chat_controlled_instance");
            }
            state.chat.closing_tabs.insert(id.to_owned());
        }
        // The caller holds the chat operation gate. Do not hold the state
        // lock across UI dispatch, which can synchronously invoke callbacks.
        close()?;
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        if state.owner.as_ref() != Some(context) {
            return Err("browser.scope_changed");
        }
        state.forget_chat_tab(id);
        Ok(())
    }

    fn close_chat_page_with(
        &self,
        context: &BrowserContext,
        page_id: &str,
        mut close: impl FnMut(&str) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let tabs = {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context) {
                return Ok(());
            }
            let Some(closing) = state.chat.pages.get_mut(page_id) else {
                return Ok(());
            };
            *closing = true;
            state
                .chat
                .tabs
                .iter()
                    .filter(|(_, owner)| matches!(&owner.authority,
                    ChatTabAuthority::Page(owner_page) | ChatTabAuthority::Document { page: owner_page, .. }
                        if owner_page == page_id))
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        };
        let mut error = None;
        for id in tabs {
            if let Err(code) = self.close_chat_tab_with(context, page_id, &id, || close(&id)) {
                error.get_or_insert(code);
            }
        }
        if let Some(code) = error {
            return Err(code);
        }
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        if state.owner.as_ref() == Some(context) {
            state.chat.pages.remove(page_id);
            state.chat.page_viewers.remove(page_id);
        }
        Ok(())
    }

    fn close_chat_page(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        page_id: &str,
    ) -> Result<(), &'static str> {
        let detached = {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context) {
                return Ok(());
            }
            let Some(closing) = state.chat.pages.get_mut(page_id) else {
                return Ok(());
            };
            *closing = true;
            let ids = state.chat.conversation_presentations.iter()
                .filter(|(_, owner)| owner.as_str() == page_id)
                .map(|(id, _)| id.clone()).collect::<Vec<_>>();
            for id in &ids {
                state.surface_sessions.remove(id);
                state.surface_presentations.remove(id);
            }
            ids
        };
        // The view owns presentation, not the native page. A ClosePage
        // arriving before its ReleaseSurface must still hide the child.
        for id in detached {
            self.hide_surface(app, &id)?;
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() == Some(context) {
                state.chat.conversation_presentations.remove(&id);
            }
        }
        self.close_chat_page_with(context, page_id, |id| self.close_native_chat_surface(app, id))
    }

    pub(super) fn release_chat_owner(&self, app: &AppHandle) -> Result<(), &'static str> {
        // This is also called by synchronous identity/mode teardown on the
        // UI thread; never wait there on an operation dispatching to the UI.
        let _operation = self
            .chat_operation_gate
            .try_lock()
            .map_err(|_| "browser.chat_cleanup_pending")?;
        let (context, pages) = {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            let Some(context) = state.owner.clone() else {
                return Ok(());
            };
            (
                context,
                state.chat.pages.keys().cloned().collect::<Vec<_>>(),
            )
        };
        let mut error = None;
        for page in pages {
            if let Err(code) = self.close_chat_page(app, &context, &page) {
                error.get_or_insert(code);
            }
        }
        emit_chat_browser_changed(app);
        error.map_or(Ok(()), Err)
    }

    fn close_native_chat_surface(&self, app: &AppHandle, id: &str) -> Result<(), &'static str> {
        if local_document::is_document(id) {
            if let Some(lease) = self.inner.lock().map_err(|_| "browser.state_unavailable")?.document_offers.lease(id) {
                lease.retire();
            }
            return self.close_document_surface(app, id);
        }
        let label = surface_label(id);
        let app_handle = app.clone();
        let close = move || {
            if let Some(webview) = app_handle.get_webview(&label) {
                let _ = webview.hide();
                // On the runtime UI thread Tauri handles child Close in place,
                // before removing the manager entry and returning from close().
                webview
                    .close()
                    .map_err(|_| "browser.surface_close_failed")?;
            }
            Ok(())
        };
        if std::thread::current().id() == self.ui_thread {
            return close();
        }
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        app.run_on_main_thread(move || {
            let _ = send.send(close());
        })
        .map_err(|_| "browser.surface_close_failed")?;
        receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "browser.surface_close_unconfirmed")?
    }
}

impl BrowserRuntimeState {
    fn document_scope(&self, page_id: &str, identity: &crate::auth::AuthenticatedInterconnectScope,
        target: &DocumentTarget) -> Result<Option<ConversationBrowserScope>, &'static str> {
        self.chat.require_page(page_id)?;
        let viewer = self.chat.page_viewers.get(page_id).ok_or(local_document::DENIED)?;
        match target {
            DocumentTarget::Workbench(scope) => {
                let scope = local_document::workbench_scope(identity, scope)?;
                if !scope.visible_to(viewer) { return Err(local_document::DENIED); }
                Ok(Some(scope))
            }
            DocumentTarget::Native => {
                if viewer.view_key().is_none() { return Err(local_document::DENIED); }
                Ok(self.document_offers.native_scope(viewer))
            }
        }
    }

    fn admit_chat_tab(
        &mut self,
        page_id: &str,
        view_key: &str,
        destination: Option<&str>,
        now: u64,
    ) -> Result<String, &'static str> {
        self.chat.require_page(page_id)?;
        if self.chat.page_viewers.get(page_id).and_then(ConversationBrowserViewer::view_key)
            .is_some_and(|expected| expected != view_key)
        {
            return Err("browser.chat_session_invalid");
        }
        self.insert_chat_tab(
            CHAT_BROWSER_PREFIX, view_key.to_owned(), ChatTabAuthority::Page(page_id.to_owned()),
            destination, now,
        )
    }

    fn insert_chat_tab(
        &mut self,
        prefix: &str,
        view_key: String,
        authority: ChatTabAuthority,
        destination: Option<&str>,
        now: u64,
    ) -> Result<String, &'static str> {
        if self.chat.tabs.len() >= CHAT_BROWSER_CAPACITY {
            return Err(CHAT_BROWSER_LIMIT_REACHED);
        }
        let id = format!("{prefix}{}", ipc::random_hex(16)?);
        if self.instances.contains_key(&id) {
            return Err("browser.chat_tab_unavailable");
        }
        self.instances.insert(
            id.clone(),
            BrowserInstanceSnapshot {
                browser_instance_id: id.clone(),
                beichen_controlled: None,
                title: destination.map_or_else(|| "空白页".to_owned(), title_from_url),
                current_url: destination.map(str::to_owned),
                last_successful_url: None,
                navigation_state: BrowserNavigationState::Empty,
                execution_state: BrowserExecutionState::Unloaded,
                created_at_unix_ms: now,
                last_used_at_unix_ms: now,
            },
        );
        self.chat.tabs.insert(
            id.clone(),
            ChatTabOwner {
                view_key,
                authority,
            },
        );
        Ok(id)
    }

    pub(super) fn forget_chat_tab(&mut self, id: &str) {
        self.document_offers.release(id);
        self.chat.tabs.remove(id);
        self.chat.closing_tabs.remove(id);
        self.chat.conversation_presentations.remove(id);
        self.instances.remove(id);
        self.surface_sessions.remove(id);
        self.surface_presentations.remove(id);
        self.execution_controls.remove(id);
        self.chat.blocked_popups.retain(|notice| notice.browser_instance_id != id);
    }

    fn chat_projection(
        &self,
        page_id: &str,
        created_id: Option<String>,
    ) -> Result<ChatBrowserResponse, &'static str> {
        if !self.chat.pages.contains_key(page_id) {
            return Err("browser.chat_page_not_found");
        }
        let owns = |id: &str| self.chat.require_tab(page_id, id).is_ok()
            && (!local_document::is_document(id)
                || self.document_offers.lease(id).is_some_and(|lease| lease.live()));
        let delivered = |id: &str| matches!(self.chat.tabs.get(id).map(|tab| &tab.authority),
            Some(ChatTabAuthority::Conversation { delivered: true, .. }));
        let page_ids = |is_delivered: bool| self.chat.tabs.iter().filter_map(|(id, tab)| {
            (matches!(tab.authority, ChatTabAuthority::Conversation { delivered, .. } if delivered == is_delivered)
                && owns(id)).then(|| id.clone())
        }).collect();
        let mut instances = self
            .instances
            .values()
            .filter(|item| owns(&item.browser_instance_id))
            .cloned()
            .map(|mut item| {
                if delivered(&item.browser_instance_id) {
                    item.current_url = item.current_url.as_deref().and_then(browser_origin);
                    item.last_successful_url = item.last_successful_url.as_deref().and_then(browser_origin);
                    item.title = title_from_url(item.current_url.as_deref()
                        .or(item.last_successful_url.as_deref()).unwrap_or_default());
                }
                item
            })
            .collect::<Vec<_>>();
        instances.sort_by_key(|item| item.created_at_unix_ms);
        Ok(ChatBrowserResponse::Projection {
            snapshot: BrowserRuntimeSnapshot {
                schema_version: BROWSER_MODULE_SCHEMA_VERSION,
                scope: BrowserRuntimeScope::LocalPersonal,
                instances,
                blocked_popups: self
                    .chat
                    .blocked_popups
                    .iter()
                    .filter(|notice| owns(&notice.browser_instance_id))
                    .cloned()
                    .map(|mut notice| {
                        if delivered(&notice.browser_instance_id) { notice.requested_url = None; }
                        notice
                    })
                    .collect(),
            },
            used: self.chat.tabs.len(),
            capacity: CHAT_BROWSER_CAPACITY,
            created_id,
            document_tabs: instances_document_titles(&self.instances, owns),
            tool_page_ids: page_ids(false),
            retained_page_ids: page_ids(true),
            view_keys: self
                .chat
                .tabs
                .iter()
                .filter(|(id, _)| owns(id))
                .map(|(id, owner)| (id.clone(), owner.view_key.clone()))
                .collect(),
        })
    }
}

fn browser_origin(address: &str) -> Option<String> {
    address.parse::<tauri::Url>().ok().filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| url.origin().ascii_serialization())
}

fn instances_document_titles(instances: &BTreeMap<String, BrowserInstanceSnapshot>, owns: impl Fn(&str) -> bool)
    -> BTreeMap<String, String> {
    instances.iter().filter(|(id, _)| local_document::is_document(id) && owns(id))
        .map(|(id, instance)| (id.clone(), instance.title.clone())).collect()
}

pub(crate) fn emit_chat_browser_changed(app: &AppHandle) {
    // Invalidate only; a scoped read rechecks the page and local identity.
    let _ = app.emit_to(MAIN_WEBVIEW_LABEL, CHAT_BROWSER_CHANGED_CHANNEL, ());
}

pub(crate) fn emit_public_page_offers_changed(app: &AppHandle) {
    let _ = app.emit_to(MAIN_WEBVIEW_LABEL, CHAT_PUBLIC_PAGE_OFFERS_CHANNEL, ());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(person_id: &str) -> BrowserContext {
        BrowserContext {
            person_id: person_id.into(),
            device_id: "device-test".into(),
            identity_directory: PathBuf::from(format!("person/{person_id}")),
        }
    }

    fn command<T>(name: &str, payload: T) -> CommandEnvelope<T> {
        CommandEnvelope::new(ipc::fresh_trace().unwrap(), "command-test", name, payload).unwrap()
    }

    #[test]
    fn conversation_browser_shares_chat_slots_without_view_owning_the_tool_tab() {
        let browser = DesktopBrowserState::default();
        let owner = context("owner");
        let scope = crate::browser_service::test_conversation_scope();
        browser.with_scope(owner.clone(), |state| {
            for (page, epoch) in [("active-view", None), ("stale-view", Some("older-login"))] {
                state.chat.pages.insert(page.to_owned(), false);
                state.chat.page_viewers.insert(page.to_owned(), scope.test_viewer(epoch));
            }
        }).unwrap();
        let tool = browser.reserve_conversation_tab(&owner, &scope, "https://example.com/").unwrap();
        assert!(is_controlled_chat_browser_instance_id(&tool));
        assert!(require_legacy_instance(&tool).is_err());
        browser.with_scope(owner.clone(), |state| {
            assert!(state.chat.require_access(Some("active-view"), &tool).is_err());
            let ChatTabAuthority::Conversation { ready, .. } =
                &mut state.chat.tabs.get_mut(&tool).unwrap().authority
            else { panic!("expected bound tab"); };
            *ready = true;
            assert!(state.chat.require_access(Some("active-view"), &tool).is_ok());
            assert!(state.chat.require_access(Some("stale-view"), &tool).is_err());
            let ChatBrowserResponse::Projection { snapshot, view_keys, .. } =
                state.chat_projection("active-view", None).unwrap()
            else { panic!("expected projection"); };
            assert_eq!(snapshot.instances[0].browser_instance_id, tool);
            assert_eq!(view_keys.get(&tool), Some(&scope.view_key()));
            for _ in 1..CHAT_BROWSER_CAPACITY {
                state.admit_chat_tab("stale-view", "manual", None, 1).unwrap();
            }
            assert_eq!(state.admit_chat_tab("active-view", "extra", None, 1), Err("browser.chat_limit_reached"));
        }).unwrap();
        browser.close_chat_page_with(&owner, "active-view", |_| panic!("view hid a service-owned tab")).unwrap();
        browser.with_scope(owner, |state| {
            assert!(state.chat.tabs.contains_key(&tool));
            assert!(state.instances.contains_key(&tool));
        }).unwrap();
    }

    #[test]
    fn retained_public_page_projects_origin_only_to_its_authorized_view() {
        let browser = DesktopBrowserState::default();
        let owner = context("owner");
        let scope = crate::browser_service::test_native_beichen_scope("261113134256", 7);
        let other = crate::browser_service::test_native_beichen_scope("261113134257", 7);
        browser.with_scope(owner.clone(), |state| {
            for (id, scope) in [("current", &scope), ("other", &other)] {
                state.chat.pages.insert(id.into(), false);
                state.chat.page_viewers.insert(id.into(), scope.test_viewer(None));
            }
        }).unwrap();
        let kept = browser.reserve_retained_page(&owner, &scope, "https://example.com").unwrap();
        browser.with_scope(owner.clone(), |state| {
            assert!(state.chat.require_access(Some("current"), &kept).is_err());
            let ChatTabAuthority::Conversation { ready, .. } = &mut state.chat.tabs.get_mut(&kept).unwrap().authority
                else { panic!("expected a scoped retained page"); };
            *ready = true;
            assert!(state.chat.require_access(Some("current"), &kept).is_ok());
            assert!(state.chat.require_access(Some("other"), &kept).is_err());
        }).unwrap();
        let private_url = "https://example.com/private?test=opaque#section";
        browser.record_navigation_finished(&kept, private_url).unwrap();
        browser.record_document_title(&kept, private_url).unwrap();
        browser.with_scope(owner, |state| {
            let projection = state.chat_projection("current", Some(kept.clone())).unwrap();
            let encoded = serde_json::to_string(&projection).unwrap();
            let ChatBrowserResponse::Projection { snapshot, tool_page_ids, retained_page_ids, .. } = projection
                else { panic!("expected projection"); };
            assert_eq!(snapshot.instances[0].current_url.as_deref(), Some("https://example.com"));
            assert_eq!(snapshot.instances[0].last_successful_url.as_deref(), Some("https://example.com"));
            assert_eq!(snapshot.instances[0].title, "example.com");
            assert!(!encoded.contains("private?test=opaque#section"));
            assert!(tool_page_ids.is_empty());
            assert_eq!(retained_page_ids, [kept]);
        }).unwrap();
        assert!(serde_json::from_value::<ChatBrowserAction>(serde_json::json!({
            "action":"keep_ready_page", "payload":{"browser_instance_id":"fixture", "url":"https://example.com/"}
        })).is_err());
    }

    #[test]
    fn native_beichen_view_uses_exact_session_and_the_existing_per_owner_chat_quota() {
        let browser = DesktopBrowserState::default();
        let owner = context("owner");
        let native = crate::browser_service::test_native_beichen_scope("261113134256", 7);
        let other = crate::browser_service::test_native_beichen_scope("261113134257", 7);
        let workbench = crate::browser_service::test_conversation_scope();
        browser.with_scope(owner.clone(), |state| {
            for (id, scope) in [("native", &native), ("other", &other), ("workbench", &workbench)] {
                state.chat.pages.insert(id.to_owned(), false);
                state.chat.page_viewers.insert(id.to_owned(), scope.test_viewer(None));
            }
            assert_eq!(state.admit_chat_tab("native", &other.view_key(), Some("https://example.com/"), 1), Err("browser.chat_session_invalid"));
        }).unwrap();
        let tool = browser.reserve_conversation_tab(&owner, &native, "https://example.com").unwrap();
        let tabs_before = browser.with_scope(owner.clone(), |state| {
            let ChatTabAuthority::Conversation { ready, .. } = &mut state.chat.tabs.get_mut(&tool).unwrap().authority
                else { panic!("expected native session tool tab"); };
            *ready = true;
            assert!(state.chat.require_access(Some("native"), &tool).is_ok());
            assert!(state.chat.require_access(Some("other"), &tool).is_err());
            assert!(state.chat.require_access(Some("workbench"), &tool).is_err());
            assert!(state.chat.require_access(None, &tool).is_err());
            for _ in 1..CHAT_BROWSER_CAPACITY {
                state.admit_chat_tab("native", &native.view_key(), None, 1).unwrap();
            }
            assert_eq!(state.personal_instance_count(), 0);
            state.chat.tabs.keys().cloned().collect::<Vec<_>>()
        }).unwrap();
        assert_eq!(browser.reserve_conversation_tab(&owner, &workbench, "https://example.com"), Err("browser.chat_limit_reached"));
        browser.with_scope(owner.clone(), |state| {
            assert!(state.chat.tabs.keys().eq(tabs_before.iter()));
            assert!(tabs_before.iter().all(|id| state.instances.contains_key(id)));
            assert_eq!(state.personal_instance_count(), 0);
        }).unwrap();
        browser.close_chat_page_with(&owner, "native", |id| {
            assert_ne!(id, tool);  // The view closes manual tabs, not the model-owned page.
            Ok(())
        }).unwrap();
        assert!(browser.reserve_conversation_tab(&owner, &workbench, "https://example.com").is_ok());
        browser.with_scope(owner, |state| assert!(state.chat.tabs.contains_key(&tool))).unwrap();
    }

    #[test]
    fn browser_chat_pool_is_separate_and_not_restorable() {
        let browser = DesktopBrowserState::default();
        let owner = context("owner");
        for _ in 0..128 {
            browser
                .handle_create(
                    command(
                        BROWSER_CREATE_COMMAND,
                        BrowserCreateRequest { initial_url: None },
                    ),
                    Some(owner.clone()),
                    true,
                )
                .unwrap();
        }
        let chat_id = browser.with_scope(owner.clone(), |state| {
            state.chat.pages.insert("page-a".into(), false);
            state.chat.pages.insert("page-b".into(), false);
            for number in 0..3 {
                let url = "https://example.com/";
                let grant = Arc::new(Mutex::new(crate::browser_service::network::BrowserNavigationGrant::for_resolved_destination(
                    url, &["93.184.216.34".parse().unwrap()],
                ).unwrap()));
                state.register_controlled(&format!("beichen-browser-{number:016x}"), url, grant, 0).unwrap();
            }
            let first = state.admit_chat_tab("page-a", "view-a", Some("https://example.com/"), 1).unwrap();
            assert_eq!(state.instances[&first].current_url.as_deref(), Some("https://example.com/"));
            for now in 2..=5 {
                state.admit_chat_tab("page-b", "view-b", None, now).unwrap();
            }
            assert_eq!(state.admit_chat_tab("page-b", "view-b", None, 6), Err("browser.chat_limit_reached"));
            assert_eq!(state.personal_instance_count(), 128);
            assert_eq!(state.snapshot().instances.len(), 131);
            assert_eq!(state.execution_result().instances.len(), 131);
            let ChatBrowserResponse::Projection { snapshot, used, capacity, .. } = state.chat_projection("page-a", None).unwrap() else {
                panic!("expected a page projection")
            };
            assert_eq!((snapshot.instances.len(), used, capacity), (1, 5, 5));
            assert_eq!(state.chat.require_access(Some("page-b"), &first), Err("browser.chat_tab_not_found"));
            assert_eq!(state.chat.require_access(None, &first), Err("browser.chat_owner_required"));
            first
        }).unwrap();
        for browser_instance_id in [chat_id.clone(), format!("{CHAT_BROWSER_PREFIX}forged")] {
            let result = browser.handle_restore(
                command(
                    BROWSER_RESTORE_COMMAND,
                    BrowserRestoreRequest {
                        browser_instance_id,
                        initial_url: None,
                    },
                ),
                Some(owner.clone()),
                true,
            );
            assert!(matches!(result, Err("browser.chat_owner_required")));
        }
        assert!(matches!(
            browser.record_popup_blocked(&chat_id, None).unwrap(),
            Some(BrowserRuntimeChange::Chat)
        ));
        browser
            .with_scope(owner.clone(), |state| {
                assert!(state.snapshot().blocked_popups.is_empty());
                assert_eq!(state.chat.blocked_popups.len(), 1);
            })
            .unwrap();
        assert_eq!(
            browser.release_all_surfaces_with(|id| {
                assert!(!is_chat_browser_instance_id(id));
                Ok(())
            }),
            Ok(())
        );
        assert_eq!(browser.clear(), Err("browser.chat_cleanup_pending"));
        assert!(matches!(
            browser.with_scope(context("other"), |_| ()),
            Err("browser.chat_cleanup_pending")
        ));
        assert_eq!(
            browser.cleanup_owned_surface_with(&owner.person_id, &chat_id, || panic!(
                "ordinary cleanup touched chat"
            )),
            Err("browser.chat_owner_required")
        );
    }

    #[test]
    fn hiding_retains_slot_and_page_close_releases_only_confirmed_own_tabs() {
        let browser = DesktopBrowserState::default();
        let owner = context("owner");
        let (first, sibling, other) = browser
            .with_scope(owner.clone(), |state| {
                state.chat.pages.insert("page-a".into(), false);
                state.chat.pages.insert("page-b".into(), false);
                let first = state.admit_chat_tab("page-a", "view-a", None, 1).unwrap();
                let sibling = state.admit_chat_tab("page-a", "view-b", None, 2).unwrap();
                let other = state.admit_chat_tab("page-b", "view-a", None, 3).unwrap();
                state
                    .surface_sessions
                    .insert(first.clone(), "visible".into());
                assert!(state.release_surface_session(&first, "visible"));
                assert!(state.chat.tabs.contains_key(&first));
                (first, sibling, other)
            })
            .unwrap();

        assert_eq!(
            browser.close_chat_tab_with(&owner, "page-a", &other, || panic!(
                "foreign native surface"
            )),
            Err("browser.chat_tab_not_found")
        );
        assert_eq!(
            browser.close_chat_page_with(&owner, "page-a", |id| {
                if id == first {
                    Err("browser.surface_close_unconfirmed")
                } else {
                    Ok(())
                }
            }),
            Err("browser.surface_close_unconfirmed")
        );
        browser
            .with_scope(owner.clone(), |state| {
                assert!(state.instances.contains_key(&first));
                assert!(!state.instances.contains_key(&sibling));
                assert!(state.instances.contains_key(&other));
                assert_eq!(
                    state.admit_chat_tab("page-a", "view-a", None, 4),
                    Err("browser.chat_page_closing")
                );
            })
            .unwrap();
        browser
            .close_chat_page_with(&owner, "page-a", |id| {
                assert_eq!(id, first);
                Ok(())
            })
            .unwrap();
        browser
            .with_scope(owner, |state| {
                assert!(!state.chat.pages.contains_key("page-a"));
                assert_eq!(state.chat.tabs.keys().collect::<Vec<_>>(), vec![&other]);
            })
            .unwrap();
    }
}
