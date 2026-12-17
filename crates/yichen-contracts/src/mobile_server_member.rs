//! The fixed mobile projection is a request contract, never an authorization grant.
use crate::RemoteRequestEffect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobileOperationKind {
    Capability,
    Resource,
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobileOperationRecovery {
    /// A classified recoverable read may use one shared recovery budget.
    ReadOnlyOnce,
    /// No automatic replay after dispatch, including maintenance mutations.
    NeverReplay,
}

impl MobileOperationRecovery {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnlyOnce => "read_only_once",
            Self::NeverReplay => "never_replay",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MobileServerMemberOperationSpec {
    pub action: &'static str,
    pub content_id: &'static str,
    pub kind: MobileOperationKind,
    pub effect: RemoteRequestEffect,
    pub required_capability: &'static str,
    pub recovery: MobileOperationRecovery,
}

macro_rules! operations {
    ($( $variant:ident => ($action:literal, $content:literal, $kind:ident, $effect:ident, $capability:literal) ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum MobileServerMemberOperation { $( $variant ),+ }

        impl MobileServerMemberOperation {
            pub const ALL: &'static [Self] = &[$( Self::$variant ),+];

            pub fn from_action(action: &str) -> Option<Self> {
                match action { $( $action => Some(Self::$variant), )+ _ => None }
            }

            pub const fn spec(self) -> MobileServerMemberOperationSpec {
                match self { $( Self::$variant => MobileServerMemberOperationSpec {
                    action: $action,
                    content_id: $content,
                    kind: MobileOperationKind::$kind,
                    effect: RemoteRequestEffect::$effect,
                    required_capability: $capability,
                    recovery: match RemoteRequestEffect::$effect {
                        RemoteRequestEffect::ReadOnly => MobileOperationRecovery::ReadOnlyOnce,
                        RemoteRequestEffect::Mutation => MobileOperationRecovery::NeverReplay,
                    },
                }, )+ }
            }
        }
    };
}

operations! {
    Directory => ("conversation.directory", "server.conversation", Capability, ReadOnly, "conversation.read"),
    Roster => ("conversation.roster", "server.conversation", Capability, ReadOnly, "conversation.read"),
    GuestAiDirectory => ("conversation.guest_ai_directory", "server.conversation", Capability, ReadOnly, "conversation.read"),
    Threads => ("conversation.threads_list", "server.conversation", Capability, ReadOnly, "conversation.read"),
    SessionList => ("conversation.session_list", "server.conversation", Capability, ReadOnly, "conversation.read"),
    SessionCreate => ("conversation.session_create", "server.conversation", Capability, Mutation, "conversation.write"),
    SessionRename => ("conversation.session_rename", "server.conversation", Capability, Mutation, "conversation.write"),
    SessionClose => ("conversation.session_close", "server.conversation", Capability, Mutation, "conversation.write"),
    Messages => ("conversation.messages_list", "server.conversation", Capability, ReadOnly, "conversation.read"),
    Members => ("conversation.thread_members", "server.conversation", Capability, ReadOnly, "conversation.read"),
    Live => ("conversation.live_poll", "server.conversation", Capability, ReadOnly, "conversation.read"),
    Send => ("conversation.message_send", "server.conversation", Capability, Mutation, "conversation.write"),
    Receipt => ("conversation.message_receipt", "server.conversation", Capability, ReadOnly, "conversation.read"),
    Read => ("conversation.read_update", "server.conversation", Capability, Mutation, "conversation.write"),
    Presence => ("conversation.presence_update", "server.conversation", Capability, Mutation, "conversation.presence"),
    FrameworkProfile => ("conversation.framework_profile", "server.conversation", Capability, ReadOnly, "conversation.read"),
    FrameworkRespond => ("conversation.framework_respond", "server.conversation", Capability, Mutation, "conversation.write"),
    FrameworkCancel => ("conversation.framework_cancel", "server.conversation", Capability, Mutation, "conversation.write"),
    Keepalive => ("workspace.connection.keepalive", "", Session, ReadOnly, "workspace.read"),
    AppearanceDescribe => ("pixel_room.appearance.describe", "server.pixel_room", Resource, ReadOnly, "pixel_room.read"),
    AppearanceManifest => ("pixel_room.appearance.manifest.read", "server.pixel_room", Resource, ReadOnly, "pixel_room.read"),
    AppearanceAsset => ("pixel_room.appearance.asset.read", "server.pixel_room", Resource, ReadOnly, "pixel_room.read"),
    AppearanceOwnProbe => ("pixel_room.appearance.own_probe", "server.pixel_room", Resource, ReadOnly, "pixel_room.read"),
    AppearancePart => ("pixel_room.appearance.publish.part", "server.pixel_room", Resource, Mutation, "pixel_room.appearance.write"),
    AppearanceCommit => ("pixel_room.appearance.publish.commit", "server.pixel_room", Resource, Mutation, "pixel_room.appearance.write"),
}

#[must_use]
pub fn mobile_server_member_operation(action: &str) -> Option<MobileServerMemberOperationSpec> {
    MobileServerMemberOperation::from_action(action).map(MobileServerMemberOperation::spec)
}

pub const CONVERSATION_GUEST_AI_REGISTER_ACTION: &str = "conversation.guest_ai_register";
pub const CONVERSATION_GUEST_AI_PULL_ACTION: &str = "conversation.guest_ai_pull";
pub const CONVERSATION_GUEST_AI_ACK_ACTION: &str = "conversation.guest_ai_ack";

/// Optional Server guest relay, discovered with the guest-media.v1 probe.
/// Keeping this separate leaves the Human baseline and its grants unchanged.
#[must_use]
pub fn mobile_server_guest_operation(action: &str) -> Option<MobileServerMemberOperationSpec> {
    let (action, effect) = match action {
        CONVERSATION_GUEST_AI_REGISTER_ACTION => (CONVERSATION_GUEST_AI_REGISTER_ACTION, RemoteRequestEffect::Mutation),
        CONVERSATION_GUEST_AI_PULL_ACTION => (CONVERSATION_GUEST_AI_PULL_ACTION, RemoteRequestEffect::ReadOnly),
        CONVERSATION_GUEST_AI_ACK_ACTION => (CONVERSATION_GUEST_AI_ACK_ACTION, RemoteRequestEffect::Mutation),
        _ => return crate::server_conversation_guest_media_operation(action),
    };
    let (required_capability, recovery) = match effect {
        RemoteRequestEffect::ReadOnly => ("conversation.read", MobileOperationRecovery::ReadOnlyOnce),
        RemoteRequestEffect::Mutation => ("conversation.write", MobileOperationRecovery::NeverReplay),
    };
    Some(MobileServerMemberOperationSpec {
        action,
        content_id: "server.conversation",
        kind: MobileOperationKind::Capability,
        effect,
        required_capability,
        recovery,
    })
}

/// Only the native Human projection, normal keepalive and current appearance
/// publication request capabilities. Host support does not add optional callers.
#[must_use]
pub fn mobile_server_member_capabilities() -> Vec<String> {
    use MobileServerMemberOperation as Operation;
    let mut capabilities: Vec<_> = [
        Operation::Directory, Operation::Roster, Operation::GuestAiDirectory,
        Operation::Threads, Operation::Messages, Operation::Members, Operation::Live,
        Operation::Send, Operation::Receipt, Operation::Read, Operation::Presence,
        Operation::Keepalive, Operation::AppearanceOwnProbe, Operation::AppearancePart,
        Operation::AppearanceCommit,
    ].into_iter().map(|operation| operation.spec().required_capability.to_owned()).collect();
    capabilities.sort();
    capabilities.dedup();
    capabilities
}

/// Diagnostic bits are a finite public vocabulary, not raw capability strings.
#[must_use]
pub fn mobile_server_member_capability_bits(capabilities: &[String]) -> u16 {
    const CAPABILITIES: &[&str] = &[
        "workspace.read", "workspace.page.read", "conversation.read", "conversation.write",
        "conversation.presence", "pixel_room.read", "pixel_room.asset.read",
        "pixel_room.appearance.write",
    ];
    CAPABILITIES.iter().enumerate().fold(0, |bits, (index, capability)| {
        bits | if capabilities.iter().any(|value| value == capability) { 1 << index } else { 0 }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobileDiagnosticDigestKind {
    Source,
    Session,
}

/// Domain-separated correlation only. Neither input is written to diagnostics.
#[must_use]
pub fn mobile_server_member_diagnostic_digest(kind: MobileDiagnosticDigestKind, value: &str) -> String {
    use sha2::{Digest, Sha256};
    let domain: &[u8] = match kind {
        MobileDiagnosticDigestKind::Source => b"yichen.mobile.source.v1\0",
        MobileDiagnosticDigestKind::Session => b"yichen.mobile.session.v1\0",
    };
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update(value.as_bytes());
    digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round2_mobile_operation_manifest_is_unique_minimal_and_does_not_grant_capabilities() {
        let mut actions = std::collections::BTreeSet::new();
        for &operation in MobileServerMemberOperation::ALL {
            let spec = operation.spec();
            assert!(actions.insert(spec.action));
            assert_eq!(mobile_server_member_operation(spec.action), Some(spec));
            assert_eq!(spec.recovery == MobileOperationRecovery::ReadOnlyOnce,
                spec.effect == RemoteRequestEffect::ReadOnly);
        }
        assert_eq!(actions.len(), 25);
        assert_eq!(mobile_server_member_capabilities(), [
            "conversation.presence", "conversation.read", "conversation.write",
            "pixel_room.appearance.write", "pixel_room.read", "workspace.read",
        ]);
        assert_eq!(mobile_server_member_operation("conversation.message_receipt").unwrap().required_capability, "conversation.read");
        assert_eq!(mobile_server_member_operation("conversation.presence_update").unwrap().required_capability, "conversation.presence");
        for action in ["conversation.group_create", "conversation.group_dissolve",
            "conversation.group_manage_dissolve", "conversation.guest_ai_pull", "workspace.raw",
            "pixel_room.asset.read_range", "pixel_room.appearance.publish.chunk"] {
            assert!(mobile_server_member_operation(action).is_none(), "{action}");
        }
        assert_eq!(mobile_server_member_capability_bits(&["private.credential.value".into()]), 0);
        assert_eq!(mobile_server_member_capability_bits(&["conversation.presence".into()]), 1 << 4);
        let source = mobile_server_member_diagnostic_digest(MobileDiagnosticDigestKind::Source, "never-export-raw-source");
        let session = mobile_server_member_diagnostic_digest(MobileDiagnosticDigestKind::Session, "never-export-raw-source");
        assert_eq!(source.len(), 64);
        assert_ne!(source, session);
        assert!(source.bytes().all(|value| value.is_ascii_hexdigit()));
    }

    #[test]
    fn mobile_server_guest_extension_uses_only_existing_chat_grants() {
        let actions = [
            (CONVERSATION_GUEST_AI_REGISTER_ACTION, RemoteRequestEffect::Mutation),
            (CONVERSATION_GUEST_AI_PULL_ACTION, RemoteRequestEffect::ReadOnly),
            (CONVERSATION_GUEST_AI_ACK_ACTION, RemoteRequestEffect::Mutation),
            (crate::CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION, RemoteRequestEffect::ReadOnly),
            (crate::CONVERSATION_GUEST_MEDIA_SOURCE_ACTION, RemoteRequestEffect::ReadOnly),
            (crate::CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION, RemoteRequestEffect::Mutation),
            (crate::CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION, RemoteRequestEffect::ReadOnly),
        ];
        for (action, effect) in actions {
            assert!(mobile_server_member_operation(action).is_none(), "{action}");
            let spec = mobile_server_guest_operation(action).unwrap();
            assert_eq!(spec.action, action);
            assert_eq!(spec.kind, MobileOperationKind::Capability);
            assert_eq!(spec.content_id, "server.conversation");
            assert_eq!(spec.effect, effect);
            let (capability, recovery) = match effect {
                RemoteRequestEffect::ReadOnly => ("conversation.read", MobileOperationRecovery::ReadOnlyOnce),
                RemoteRequestEffect::Mutation => ("conversation.write", MobileOperationRecovery::NeverReplay),
            };
            assert_eq!(spec.required_capability, capability);
            assert_eq!(spec.recovery, recovery);
        }
        for action in [
            "conversation.guest_ai_publish",
            "conversation.guest_ai_status",
            "conversation.group_create",
            "conversation.group_dissolve",
            "conversation.group_manage_list",
            "conversation.group_manage_dissolve",
            "pdi.ai_publish",
        ] {
            assert!(mobile_server_guest_operation(action).is_none(), "{action}");
        }
    }
}
