use super::*;

pub const SERVER_CONVERSATION_MAX_GROUP_MEMBERS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationGroupCreateRequest {
    pub session: ServerConversationSessionRequest,
    pub mutation_id: String,
    pub display_name: String,
    pub member_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerConversationGroupCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.member_ids.is_empty()
            || self.member_ids.len() >= SERVER_CONVERSATION_MAX_GROUP_MEMBERS
        {
            return Err(ContractValidationError::new(
                "member_ids",
                "must include between 1 and 99 other participants",
            ));
        }
        let mut seen = BTreeSet::new();
        for member_id in &self.member_ids {
            validate_lower_hex("member_ids", member_id, 32)?;
            if member_id == &self.session.member_id || !seen.insert(member_id) {
                return Err(ContractValidationError::new(
                    "member_ids",
                    "cannot repeat participants or claim the authenticated creator",
                ));
            }
        }
        validate_now(self.created_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationGroupSummary {
    pub thread_id: String,
    pub display_name: String,
    pub creator_member_id: String,
    pub member_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerConversationGroupSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_lower_hex("creator_member_id", &self.creator_member_id, 32)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.member_count as usize > SERVER_CONVERSATION_MAX_GROUP_MEMBERS {
            return Err(ContractValidationError::new(
                "member_count",
                "exceeds the bounded group size",
            ));
        }
        validate_now(self.created_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationGroupsListRequest {
    pub session: ServerConversationSessionRequest,
    pub after_thread_id: Option<String>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationGroupsListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_optional_lower_hex("after_thread_id", self.after_thread_id.as_deref(), 32)?;
        validate_page_limit(
            "limit",
            self.limit,
            SERVER_CONVERSATION_MAX_THREAD_PAGE_SIZE,
        )?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationGroupsPage {
    pub groups: Vec<ServerConversationGroupSummary>,
    pub next_after_thread_id: Option<String>,
}

impl ServerConversationGroupsPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.groups.len() > SERVER_CONVERSATION_MAX_THREAD_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "groups",
                "exceeds the group page bound",
            ));
        }
        let mut previous: Option<&str> = None;
        for group in &self.groups {
            group.validate()?;
            if previous.is_some_and(|id| id >= group.thread_id.as_str()) {
                return Err(ContractValidationError::new(
                    "groups",
                    "must be sorted by unique thread identifiers",
                ));
            }
            previous = Some(&group.thread_id);
        }
        validate_optional_lower_hex(
            "next_after_thread_id",
            self.next_after_thread_id.as_deref(),
            32,
        )?;
        if self
            .next_after_thread_id
            .as_deref()
            .is_some_and(|id| Some(id) != previous)
        {
            return Err(ContractValidationError::new(
                "next_after_thread_id",
                "must identify the last returned group",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationGroupDissolveRequest {
    pub session: ServerConversationSessionRequest,
    pub mutation_id: String,
    pub thread_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub dissolved_at_unix_ms: u64,
}

impl ServerConversationGroupDissolveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_now(self.dissolved_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationGroupDissolveResult {
    pub thread_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub dissolved_at_unix_ms: u64,
}

impl ServerConversationGroupDissolveResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_now(self.dissolved_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationThreadMembersRequest {
    pub session: ServerConversationSessionRequest,
    pub thread_id: String,
    pub after_member_id: Option<String>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationThreadMembersRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_optional_lower_hex("after_member_id", self.after_member_id.as_deref(), 32)?;
        validate_page_limit(
            "limit",
            self.limit,
            SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE,
        )?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationThreadMembersPage {
    pub thread_id: String,
    pub kind: ServerConversationThreadKind,
    pub creator_member_id: Option<String>,
    pub members: Vec<ServerConversationMember>,
    pub next_after_member_id: Option<String>,
}

impl ServerConversationThreadMembersPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        if self.kind == ServerConversationThreadKind::Group {
            validate_lower_hex(
                "creator_member_id",
                self.creator_member_id.as_deref().unwrap_or_default(),
                32,
            )?;
        } else if self.creator_member_id.is_some() {
            return Err(ContractValidationError::new(
                "creator_member_id",
                "only groups have a creator",
            ));
        }
        let page = ServerConversationDirectoryPage {
            members: self.members.clone(),
            next_after_member_id: self.next_after_member_id.clone(),
            public_history_visibility: ServerConversationPublicHistoryVisibility::AllActiveMembers,
        };
        page.validate()?;
        if self
            .next_after_member_id
            .as_deref()
            .is_some_and(|id| self.members.last().map(|m| m.member_id.as_str()) != Some(id))
        {
            return Err(ContractValidationError::new(
                "next_after_member_id",
                "must identify the last returned participant",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_creation_derives_creator_and_rejects_duplicates() {
        let mut request = ServerConversationGroupCreateRequest {
            session: ServerConversationSessionRequest {
                workspace_id: "1".repeat(32),
                session_id: "2".repeat(32),
                member_id: "3".repeat(32),
                session_policy_generation: 1,
            },
            mutation_id: "4".repeat(32),
            display_name: "Testing".into(),
            member_ids: vec!["5".repeat(32)],
            created_at_unix_ms: 1,
        };
        request.validate().expect("bounded group");
        request.member_ids.push("5".repeat(32));
        assert!(request.validate().is_err());
        request.member_ids = vec![request.session.member_id.clone()];
        assert!(request.validate().is_err());
        request.member_ids.clear();
        assert!(request.validate().is_err());
        assert!(serde_json::from_value::<ServerConversationGroupCreateRequest>(serde_json::json!({"session":request.session,"mutation_id":request.mutation_id,"display_name":"Testing","member_ids":["5".repeat(32)],"created_at_unix_ms":1,"creator_member_id":"6".repeat(32)})).is_err());
    }
}
