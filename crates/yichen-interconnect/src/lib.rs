#![forbid(unsafe_code)]

pub mod binary_data;
mod admission_budget;
mod challenge;
mod control_pool;
mod invitation;
mod pdi_client;
mod strict_json;
mod tls;
mod transport;
mod transfer_proofs;
mod trusted_device;

// Remote issuance may lead the local clock; expiration remains strict.
pub const PERSONAL_LINK_CLOCK_SKEW_MS: u64 = 5 * 60 * 1_000;
pub const PERSONAL_LINK_ENROLLMENT_TTL_MS: u64 = 10 * 60 * 1_000;

pub use admission_budget::{
    RemoteAdmissionBudget, RemoteAdmissionError, RemoteAdmissionLimits, RemoteHandshakePermit,
    RemotePendingPermit, RemoteRequestPermit, RemoteWindowLimit,
};

pub use challenge::{
    ChallengeError, ChallengeErrorKind, RemoteChallengeService, create_device_challenge_proof,
};
pub use pdi_client::{
    VerifiedPdiClient, verify_pdi_client_credential_signature, verify_pdi_client_presentation,
};
pub use strict_json::{
    REMOTE_JSON_MAX_DEPTH, REMOTE_JSON_MAX_NODES, StrictJsonError, decode_strict_json,
};
pub use control_pool::{
    ControlLane, ControlPoolError, ControlPoolLimits, RemoteControlKey, RemoteControlLease,
    RemoteControlPool,
};
pub use invitation::{
    InvitationError, InvitationErrorKind, VerifiedPersonalDeviceLinkInvitation,
    VerifiedTrustedDeviceInvitation, create_personal_device_link_invitation,
    create_trusted_device_invitation, decode_invitation_code, encode_invitation_code,
    personal_device_link_secret_digest, verify_known_server_license,
    verify_known_trusted_device_invitation, verify_personal_device_link_invitation,
    verify_personal_device_link_invitation_public, verify_personal_device_link_secret,
    verify_server_license, verify_server_license_signature, verify_trusted_device_invitation,
};
pub use tls::{
    GeneratedTlsIdentity, PinnedServerCertificate, ServerCertificateFingerprint, TlsConfigError,
    TlsConfigErrorKind, build_h2_pinned_client_config, build_h2_server_config,
    build_multiplexed_server_config, build_pinned_client_config, build_server_config, generate_tls_identity,
    tls_identity_from_material,
};
pub use transport::{
    RemoteFrameError, RemoteFrameErrorKind, RemoteFrameReceivePhase, RemoteTlsClient, RemoteTlsConnection,
    RemoteNegotiatedConnection, RemoteTlsListener, RemoteTlsPendingConnection, RemoteTransportDiagnostic, RemoteTransportError,
    RemoteTransportErrorKind, RemoteTransportTimeouts, install_transport_observer, read_json_frame,
    write_json_frame,
};
pub use transfer_proofs::{sign_transfer_received_stream, sign_transfer_receiver_receipt,
    verify_transfer_received_stream, verify_transfer_receiver_receipt};
pub use trusted_device::{
    PersonalTrustError, PersonalTrustErrorKind, TrustedDeviceGrantError,
    TrustedDeviceGrantErrorKind, VerifiedPersonalDeviceLinkCredentialPair,
    VerifiedPersonalDeviceLinkJoinProof, VerifiedPersonalTrustBundle,
    create_personal_device_link_credential, create_personal_device_link_credential_pair,
    create_personal_device_link_join_proof, create_personal_device_link_receipt,
    create_personal_device_revocation, create_personal_device_trust_proof,
    create_personal_workspace_descriptor, create_trusted_device_grant,
    merge_personal_trust_bundles, personal_device_license_record,
    personal_device_link_join_proof_sha256, verify_personal_device_link_connection,
    verify_personal_device_link_credential, verify_personal_device_link_credential_pair,
    verify_personal_device_link_join_proof, verify_personal_device_link_receipt,
    verify_personal_device_revocation, verify_personal_device_trust_proof,
    verify_personal_trust_bundle, verify_personal_trust_bundle_with_local_rejections,
    verify_personal_workspace_descriptor, verify_trusted_device_grant,
};
pub mod client;
