#![forbid(unsafe_code)]

mod connection;
mod authentication;
mod authorization;
mod capability;
mod component_file_assets;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod component_media_sources;
mod component_projection;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod component_userdata_bulk;
mod conversation;
mod diagnostics;
mod feedback;
mod forum;
mod forum_mutation;
mod identity;
mod lifecycle;
mod logout;
mod local_files;
mod maintenance_schedule;
mod metadata;
mod native_files;
mod platform;
mod pixel_room;
mod received_cache;
mod state;
mod transfers;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod workspace_file_transfer;
mod workspace_page;

#[cfg(all(windows, feature = "owned-consumer-fixture"))]
pub mod owned_component_consumer;
#[cfg(all(windows, feature = "owned-consumer-fixture"))]
pub mod owned_workspace_file_consumer;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub use native_files::ReceiverMaintenanceConfig;
#[cfg(all(windows, feature = "owned-consumer-fixture"))]
pub use native_files::{OwnedReceiverRecovery, OwnedReceiverBeforeCommit,
    OwnedReceiverCapacityCeiling, OwnedReceiverRecoverySnapshot, OwnedReceiverMaintenanceStep};

#[cfg(feature = "shell")]
pub mod shell;

pub use diagnostics::{FeedbackPackage, FeedbackStage};
pub use conversation::{ConversationMutation, ConversationRead, ConversationTarget, ConversationThreadCursor};
pub use forum::{ForumBoards, ForumPosts, ForumRead, ForumThreads};
pub use forum_mutation::{ForumMutation, ForumReplyCreated, ForumThreadCreated};
pub use lifecycle::ClientMaintenance;
pub use pixel_room::{PixelRoomMutation, PixelRoomRead};
pub use logout::LogoutFactStatus;
pub use local_files::{LocalFilesRead, LocalFilesResult};
pub use state::{ClientSnapshot, ConnectionStatus, IdentitySummary, RemoteClient, SourceSelection, SourceSummary};

#[cfg(test)]
mod tests;
