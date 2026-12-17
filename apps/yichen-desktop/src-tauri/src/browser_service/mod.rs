mod admission;
pub(crate) mod artifacts;
pub(crate) mod backend;
mod conversation_scope;
mod conversation_delivery;
pub(crate) use conversation_delivery::PageOffer;
mod host;
pub(crate) mod navigation;
pub(crate) mod network;
pub(crate) mod operation_store;
pub(crate) mod public_read;
#[cfg(all(feature = "browser-service-real-e2e", windows))]
pub(crate) mod real_e2e;
pub(crate) mod recipes;
mod scripts;
pub(crate) mod sessions;
pub(crate) mod settings;
mod surface;
mod tool_port;
pub(crate) mod yichen_tools;

#[allow(unused_imports)]
pub(crate) use admission::{
    BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice, BrowserServiceHostAuthorization,
};
pub(crate) use host::BrowserServiceHost;
pub(crate) use conversation_scope::{
    ConversationBrowserScope, ConversationBrowserViewer, close_conversation_browser, is_native_beichen_session_id,
};
#[cfg(test)]
pub(crate) use conversation_scope::{test_scope as test_conversation_scope, test_native_beichen_scope};
#[allow(unused_imports)]
pub(crate) use tool_port::{
    BrowserServiceArtifactEgressFailure, BrowserServiceMaterializedArtifact,
    BrowserServiceToolFailure, BrowserServiceToolInvocation, BrowserServiceToolOutput,
    STANDARD_TOOL_HANDLER_REFS,
};
