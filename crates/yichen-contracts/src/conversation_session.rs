use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ConversationSessionAuthorityV1 {
    Native,
    Workbench,
    Framework,
    Personal,
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionRefV1 {
    pub authority: ConversationSessionAuthorityV1,
    pub source_workspace_id: String,
    pub conversation_id: String,
}

impl ConversationSessionRefV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("source_workspace_id", &self.source_workspace_id)?;
        validate_identifier("conversation_id", &self.conversation_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationSessionTargetV1 {
    Beichen,
    Workbench,
    Actor { actor_id: String },
    Member { member_id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ConversationSessionStateV1 {
    Open,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionCapabilitiesV1 {
    pub send: bool,
    pub rename: bool,
    pub close: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionSummaryV1 {
    pub session: ConversationSessionRefV1,
    pub target: ConversationSessionTargetV1,
    pub title: String,
    pub state: ConversationSessionStateV1,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    pub capabilities: ConversationSessionCapabilitiesV1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionListRequestV1 {
    pub state: ConversationSessionStateV1,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionPageV1 {
    pub sessions: Vec<ConversationSessionSummaryV1>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionCreateRequestV1 {
    pub mutation_id: String,
    pub target: ConversationSessionTargetV1,
    pub title: String,
}

impl ConversationSessionCreateRequestV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_hex("mutation_id", &self.mutation_id)?;
        match &self.target {
            ConversationSessionTargetV1::Actor { actor_id } => validate_hex("actor_id", actor_id)?,
            ConversationSessionTargetV1::Member { member_id } => {
                validate_hex("member_id", member_id)?;
            }
            _ => {}
        }
        validate_conversation_session_title(&self.title).map(|_| ())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionRenameRequestV1 {
    pub mutation_id: String,
    pub session: ConversationSessionRefV1,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub title: String,
}

impl ConversationSessionRenameRequestV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.mutation_id, &self.session, self.expected_revision)?;
        validate_conversation_session_title(&self.title).map(|_| ())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionCloseRequestV1 {
    pub mutation_id: String,
    pub session: ConversationSessionRefV1,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

impl ConversationSessionCloseRequestV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.mutation_id, &self.session, self.expected_revision)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationSessionMutationReceiptV1 {
    pub mutation_id: String,
    pub session: ConversationSessionSummaryV1,
}

/// Canonical text for persistence and mutation fingerprinting.
pub fn validate_conversation_session_title(value: &str) -> Result<&str, ContractValidationError> {
    let title = value.trim();
    if title.is_empty() || title.contains('\0') || title.chars().count() > 128 {
        return Err(ContractValidationError::new(
            "title",
            "must contain 1 to 128 characters and no NUL",
        ));
    }
    Ok(title)
}

fn validate_mutation(
    mutation_id: &str,
    session: &ConversationSessionRefV1,
    revision: u64,
) -> Result<(), ContractValidationError> {
    validate_hex("mutation_id", mutation_id)?;
    session.validate()?;
    if revision == 0 || revision > i64::MAX as u64 {
        return Err(ContractValidationError::new(
            "expected_revision",
            "is out of range",
        ));
    }
    Ok(())
}

fn validate_identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "is not a valid identifier",
        ));
    }
    Ok(())
}

fn validate_hex(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 32
        || !value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(ContractValidationError::new(
            field,
            "must contain 32 lowercase hexadecimal digits",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServerConversationMessageTarget;

    #[test]
    fn generic_references_preserve_native_ids_but_direct_thread_routes_require_remote_ids() {
        let mut session = ConversationSessionRefV1 {
            authority: ConversationSessionAuthorityV1::Native,
            source_workspace_id: "workspace".into(),
            conversation_id: "desktop-conversation".into(),
        };
        assert!(session.validate().is_ok());
        session.conversation_id = "261108-123012".into();
        assert!(session.validate().is_ok());
        let invalid_target = ServerConversationMessageTarget::DirectThread {
            thread_id: session.conversation_id,
        };
        assert!(invalid_target.validate().is_err());
        let target = ServerConversationMessageTarget::DirectThread {
            thread_id: "a".repeat(32),
        };
        assert!(target.validate().is_ok());
        assert_eq!(
            serde_json::to_value(target).unwrap()["kind"],
            "direct_thread"
        );
    }

    #[test]
    fn title_length_counts_scalars_and_canonicalizes_surrounding_space() {
        let title = "\u{1f680}".repeat(128);
        assert_eq!(
            validate_conversation_session_title(&format!(" {title} ")).unwrap(),
            title
        );
        assert!(validate_conversation_session_title(&format!("{title}x")).is_err());
        assert!(validate_conversation_session_title(" \t\n").is_err());
    }
}
