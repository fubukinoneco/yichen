use yichen_contracts::{
    RemoteAuthenticationComplete, RemoteAuthenticationResult, RemoteChallengeProof,
    RemoteHandshakeChallenge, RemoteHandshakeHello, RemoteRegistrationSecret, RemoteWireRequest,
    RemoteWireResponse, ServerAccountAuthentication, ServerAccountGrant, ServerMemberCard,
    RemoteHandshakeIntent, ServerLicense,
};

use crate::RemoteTlsConnection;

use super::{ClientError, exchange, unix_time_ms, verify_server_authentication};

pub struct MemberAuthenticationInput {
    pub hello: RemoteHandshakeHello,
    /// The exact already-verified license used to pin this connection.
    pub server_license: ServerLicense,
    pub device_license_base64: String,
    pub member_card: Option<ServerMemberCard>,
    pub join_password: Option<RemoteRegistrationSecret>,
    pub account_auth: Option<ServerAccountAuthentication>,
}

/// The composition root supplies current native scope and its existing signer/store.
pub trait MemberAuthenticationPort {
    fn check_current(&self, person_id: &str, device_id: &str) -> Result<(), &'static str>;
    fn challenge_proof(
        &self,
        hello: &RemoteHandshakeHello,
        challenge: &RemoteHandshakeChallenge,
    ) -> Result<RemoteChallengeProof, &'static str>;
    fn persist_grant(&self, workspace_id: &str, grant: &ServerAccountGrant)
        -> Result<(), &'static str>;
}

pub fn authenticate_member(
    connection: &mut RemoteTlsConnection,
    input: MemberAuthenticationInput,
    port: &impl MemberAuthenticationPort,
) -> Result<RemoteAuthenticationResult, ClientError> {
    authenticate_member_with(input, port, |request| exchange(connection, request))
}

/// Allows a composition root to retain its correlated transport diagnostics.
pub fn authenticate_member_with(
    input: MemberAuthenticationInput,
    port: &impl MemberAuthenticationPort,
    mut call: impl FnMut(RemoteWireRequest) -> Result<RemoteWireResponse, ClientError>,
) -> Result<RemoteAuthenticationResult, ClientError> {
    let MemberAuthenticationInput {
        hello, server_license, device_license_base64, member_card, join_password, account_auth,
    } = input;
    hello.validate().map_err(|_| "remote.request_invalid")?;
    if hello.intent != RemoteHandshakeIntent::MemberAuthentication { return Err("remote.authentication_rejected".into()); }
    if hello.target_workspace_id != server_license.claims.workspace_id {
        return Err("remote.authentication_binding_invalid".into());
    }
    port.check_current(&hello.person_id, &hello.device_id)?;
    let expected_person = hello.person_id.clone();
    let expected_device = hello.device_id.clone();
    let expected_workspace = hello.target_workspace_id.clone();
    let response = call(RemoteWireRequest::AuthenticationBegin {
        hello: Box::new(hello.clone()),
    })?;
    let RemoteWireResponse::Challenge { challenge } = response else {
        return Err("remote.challenge_rejected".into());
    };
    let proof = port.challenge_proof(&hello, &challenge)?;
    let completion = RemoteAuthenticationComplete {
        hello,
        challenge: *challenge,
        proof,
        device_license_base64,
        member_card,
        join_password,
        personal_trust: None,
        account_auth,
    };
    let response = call(RemoteWireRequest::AuthenticationComplete {
        completion: Box::new(completion),
    })?;
    match response {
        RemoteWireResponse::AuthenticationResult { result } => {
            result.validate().map_err(|_| "remote.authentication_result_invalid")?;
            if result.session.person_id != expected_person
                || result.session.device_id != expected_device
                || result.session.workspace_id != expected_workspace
            {
                return Err("remote.authentication_binding_invalid".into());
            }
            port.check_current(&expected_person, &expected_device)?;
            verify_server_authentication(&server_license, &result, unix_time_ms()?)?;
            if let Some(grant) = &result.account_grant {
                let card = result.member_card.as_ref().ok_or("remote.member_card_missing")?;
                let authorization = card.claims.account_authorization.as_ref()
                    .ok_or("remote.account_grant_binding_invalid")?;
                if result.session.member_id.as_deref() != Some(grant.member_id.as_str())
                    || card.claims.member_id != grant.member_id
                    || authorization.grant_id != grant.grant_id
                    || authorization.credential_generation != grant.credential_generation
                {
                    return Err("remote.account_grant_binding_invalid".into());
                }
                port.check_current(&expected_person, &expected_device)?;
                port.persist_grant(&expected_workspace, grant)?;
            }
            port.check_current(&expected_person, &expected_device)?;
            Ok(*result)
        }
        RemoteWireResponse::MembershipPending { pending } => {
            pending.validate().map_err(|_| "remote.authentication_result_invalid")?;
            if pending.workspace_id != expected_workspace {
                return Err("remote.authentication_binding_invalid".into());
            }
            Err("server.membership_required".into())
        }
        RemoteWireResponse::Failure { error } => Err(ClientError::Remote(error)),
        _ => Err("remote.authentication_rejected".into()),
    }
}
