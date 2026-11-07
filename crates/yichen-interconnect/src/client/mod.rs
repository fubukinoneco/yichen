//! Outbound client algorithms shared by the full desktop and the thin client.

mod capability;
mod authorization;
mod credentials;
mod error;
mod keepalive;
mod member_auth;
mod member_card;
mod request;
mod read;
mod session;
mod wire;
mod transport;
mod transfer;

pub use capability::{capability_request, capability_result, session_matches_member_card};
pub use authorization::{authorization_effect_and_key, authorization_request, authorization_result, authorization_mutation_result};
pub use credentials::{
    AccountCredentialBinding, AccountGrantStore, credential_reference, load_account_authentication,
    persist_account_grant,
};
pub use error::ClientError;
pub use keepalive::{
    KEEPALIVE_INTERVAL, KEEPALIVE_OPERATION, keepalive_request, keepalive_result,
    session_requires_authentication,
};
pub use member_auth::{
    MemberAuthenticationInput, MemberAuthenticationPort, authenticate_member, authenticate_member_with,
};
pub use member_card::{
    SERVER_CLIENT_CLOCK_SKEW_MS, MemberCardError, server_timestamp_within_clock_tolerance,
    verify_member_card, verify_server_authentication,
};
pub use request::{LOCAL_FILES_METADATA_CAPABILITY, member_hello, random_hex, unix_time_ms};
pub use read::read_with_reauthentication;
pub use session::{ClientSessionState, remote_session_key};
pub use wire::{exchange, exchange_raw, exchange_raw_observed, session_response};
pub use transport::transport_error_code;
pub use transfer::{decode_transfer_response, transfer_effect_and_key, transfer_mutation_result,
    transfer_request, transfer_task_view, validate_transfer_response};
pub use transfer::{PersonalAppearanceTransferExpectation, decode_personal_appearance_transfer_response,
    validate_personal_appearance_transfer_response, personal_appearance_transfer_request};
pub use transfer::{ConversationMediaTransferExpectation,decode_conversation_media_transfer_response,
    validate_conversation_media_transfer_response,personal_conversation_media_transfer_request};

#[cfg(test)]
mod tests;
mod account;
pub use account::{account_management_request, account_management_result};
