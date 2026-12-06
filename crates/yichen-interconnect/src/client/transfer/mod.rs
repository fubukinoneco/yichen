//! Fixed transfer control codecs. Native scope, session ownership and terminal
//! continuations remain with the calling composition root.
mod request;
mod response;
mod conversation_media;

pub use request::{transfer_effect_and_key, transfer_request, personal_appearance_transfer_request};
pub use response::{decode_transfer_response, transfer_mutation_result, transfer_task_view, validate_transfer_response};
pub use response::{PersonalAppearanceTransferExpectation, decode_personal_appearance_transfer_response,
    validate_personal_appearance_transfer_response};
pub use request::personal_conversation_media_transfer_request;
pub use conversation_media::{ConversationMediaTransferExpectation,decode_conversation_media_transfer_response,
    validate_conversation_media_transfer_response};

#[cfg(test)]
mod tests;
