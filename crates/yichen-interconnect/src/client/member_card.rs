use yichen_contracts::{
    RemoteAuthenticatedSessionKind, RemoteAuthenticationResult, ServerLicense, ServerMemberCard,
    ServerMemberStatus,
};
use yichen_identity::{PublicSigningKey, SignatureBytes, SignatureDomain};

use super::request::decode_hex;

pub const SERVER_CLIENT_CLOCK_SKEW_MS: u64 = 120_000;

/// Checks only future clock skew; callers still validate timestamps and strict expiry.
#[must_use]
pub fn server_timestamp_within_clock_tolerance(timestamp_unix_ms: u64, now_unix_ms: u64) -> bool {
    timestamp_unix_ms.saturating_sub(now_unix_ms) <= SERVER_CLIENT_CLOCK_SKEW_MS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberCardError {
    InvalidInput,
    CryptoFailed,
    SignatureInvalid,
}

pub fn verify_member_card(
    card: &ServerMemberCard,
    server_public_key_hex: &str,
) -> Result<(), MemberCardError> {
    card.validate().map_err(|_| MemberCardError::InvalidInput)?;
    let public_key = PublicSigningKey::from_bytes(
        decode_hex::<32>(server_public_key_hex).ok_or(MemberCardError::InvalidInput)?,
    ).map_err(|_| MemberCardError::InvalidInput)?;
    let signature = SignatureBytes::from_bytes(
        decode_hex::<64>(&card.signature).ok_or(MemberCardError::InvalidInput)?,
    );
    public_key.verify(
        &SignatureDomain::new("server.membercard").map_err(|_| MemberCardError::CryptoFailed)?,
        &serde_json::to_vec(&card.claims).map_err(|_| MemberCardError::InvalidInput)?,
        &signature,
    ).map_err(|_| MemberCardError::SignatureInvalid)
}

pub fn verify_server_authentication(
    license: &ServerLicense,
    result: &RemoteAuthenticationResult,
    now: u64,
) -> Result<(), &'static str> {
    if result.session.kind != RemoteAuthenticatedSessionKind::ServerMember
        || result.session.server_id.as_deref() != Some(&license.claims.server_id)
        || result.session.workspace_id != license.claims.workspace_id
    {
        return Err("remote.authentication_binding_invalid");
    }
    let card = result.member_card.as_ref().ok_or("remote.member_card_missing")?;
    verify_member_card(card, &license.claims.server_public_key)
        .map_err(|_| "remote.member_card_invalid")?;
    if card.claims.server_id != license.claims.server_id
        || card.claims.workspace_id != license.claims.workspace_id
        || card.claims.member_id != result.session.member_id.as_deref().unwrap_or_default()
        || card.claims.person_id != result.session.person_id
        || card.claims.status != ServerMemberStatus::Active
        || card.claims.policy_generation != result.session.policy_generation
        || !server_timestamp_within_clock_tolerance(card.claims.issued_at_unix_ms, now)
        || card.claims.expires_at_unix_ms <= now
        || !card.claims.allowed_devices.iter()
            .any(|device| device.device_id == result.session.device_id)
    {
        return Err("remote.member_card_binding_invalid");
    }
    if !server_timestamp_within_clock_tolerance(result.session.created_at_unix_ms, now)
        || result.session.expires_at_unix_ms <= now
        || result.session.idle_expires_at_unix_ms <= now
    {
        return Err("remote.session_expired");
    }
    Ok(())
}
