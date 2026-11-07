use sha2::{Digest, Sha256};
use yichen_contracts::{ServerAccountAuthentication, ServerAccountGrant, ServerMemberCard};
use yichen_identity::{ProtectedSecretRef, SecretBytes};

pub struct AccountCredentialBinding<'a> {
    pub person_id: &'a str,
    pub device_id: &'a str,
    pub workspace_id: &'a str,
}

pub trait AccountGrantStore {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str>;
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes)
        -> Result<(), &'static str>;
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str>;
}

pub fn credential_reference(
    person_id: &str,
    device_id: &str,
    workspace_id: &str,
    account_name: &str,
) -> Result<ProtectedSecretRef, &'static str> {
    for (value, length) in [(person_id, 64), (device_id, 32), (workspace_id, 32)] {
        if value.len() != length || !value.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("server.account_credential_binding_invalid");
        }
    }
    if account_name.is_empty() || account_name.len() > 128
        || account_name.chars().any(char::is_control)
    {
        return Err("server.account_credential_binding_invalid");
    }
    let mut digest = Sha256::new();
    digest.update(b"yichen.server.account.credential.v1\0");
    for field in [person_id, device_id, workspace_id, account_name] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    ProtectedSecretRef::new(format!("serveraccount.{:x}", digest.finalize()))
        .map_err(|_| "server.account_credential_binding_invalid")
}

pub fn persist_account_grant(
    binding: &AccountCredentialBinding<'_>,
    grant: &ServerAccountGrant,
    application_id: Option<&str>,
    now: u64,
    store: &(impl AccountGrantStore + ?Sized),
) -> Result<(), &'static str> {
    grant.validate().map_err(|_| "remote.account_grant_invalid")?;
    if grant.expires_at_unix_ms <= now {
        return Err("remote.account_grant_expired");
    }
    let secret = SecretBytes::from_bytes(
        serde_json::to_vec(grant).map_err(|_| "remote.account_grant_invalid")?,
    ).map_err(|_| "remote.account_grant_invalid")?;
    for selector in std::iter::once(grant.member_id.as_str()).chain(application_id) {
        store.replace(&credential_reference(
            binding.person_id, binding.device_id, binding.workspace_id, selector,
        )?, &secret)?;
    }
    Ok(())
}

pub fn load_account_authentication(
    binding: &AccountCredentialBinding<'_>,
    member_card: Option<&ServerMemberCard>,
    application_id: Option<&str>,
    now: u64,
    store: &(impl AccountGrantStore + ?Sized),
) -> Result<Option<ServerAccountAuthentication>, &'static str> {
    let selector = member_card.map(|card| card.claims.member_id.as_str()).or(application_id);
    let Some(selector) = selector else { return Ok(None); };
    let reference = credential_reference(
        binding.person_id, binding.device_id, binding.workspace_id, selector,
    )?;
    let Some(secret) = store.load(&reference)? else {
        if member_card.is_some_and(|card| card.claims.account_authorization.is_some()) {
            return Err("server.account_login_required");
        }
        return Ok(None);
    };
    let grant: ServerAccountGrant = serde_json::from_slice(secret.expose())
        .map_err(|_| "server.account_credential_invalid")?;
    grant.validate().map_err(|_| "server.account_credential_invalid")?;
    if member_card.is_some_and(|card| card.claims.member_id != grant.member_id)
        || grant.expires_at_unix_ms <= now
    {
        return Err("server.account_login_required");
    }
    Ok(Some(ServerAccountAuthentication::Refresh {
        member_id: grant.member_id, grant_id: grant.grant_id, secret: grant.secret,
    }))
}
