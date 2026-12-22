//! External resource collection owns durable references to remote resources.
//!
//! It deliberately does not depend on the local resource catalog, the staged
//! index pipeline, media players, WebView, or the LLM Workbench.

mod adapter;
mod index_v2;
mod model;
mod postgres_store;
mod registry;
mod service;

pub(crate) use adapter::validate_connection_plan;
pub use adapter::{
    ExternalHttpRequest, ExternalHttpResponse, ExternalNetworkAdapter,
    build_external_network_request,
};
pub use index_v2::*;
pub use model::*;
pub use postgres_store::{
    ExternalIndexV2KnowledgeSubjects, ExternalIndexV2RebuildError, PostgresExternalCollectionStore,
    external_collection_migration_set, v2_content_fingerprint,
};
pub use registry::{ExternalModuleRegistry, builtin_external_module_registry};
pub(crate) use service::validate_collect_entry_request;
pub use service::{
    build_generic_web_draft, external_network_request_for_entry, prepare_external_launch,
    resolve_external_link,
};
