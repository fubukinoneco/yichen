#![forbid(unsafe_code)]

use crate::component_member_data_scope::MemberAnnotationObject;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_standard_tools::{
    ANNOTATION_STORE_DELETE_TOOL_ID, ANNOTATION_STORE_LIST_TOOL_ID, ANNOTATION_STORE_PACKAGE_ID,
    ANNOTATION_STORE_UPSERT_TOOL_ID, COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID,
    COMPONENT_USER_DATA_DELETE_TOOL_ID, COMPONENT_USER_DATA_LIST_TOOL_ID,
    COMPONENT_USER_DATA_PACKAGE_ID, COMPONENT_USER_DATA_READ_TOOL_ID,
};

pub(crate) const USER_DATA_LIST_ACTION: &str = "component.user_data_list";
pub(crate) const USER_DATA_READ_ACTION: &str = "component.user_data_read";
pub(crate) const USER_DATA_REPLACE_ACTION: &str = "component.user_data_atomic_replace";
pub(crate) const USER_DATA_DELETE_ACTION: &str = "component.user_data_delete";
pub(crate) const ANNOTATION_LIST_ACTION: &str = "component.annotation_list";
pub(crate) const ANNOTATION_UPSERT_ACTION: &str = "component.annotation_upsert";
pub(crate) const ANNOTATION_DELETE_ACTION: &str = "component.annotation_delete";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberUserDataPathRequest {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    pub(crate) relative_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberUserDataWriteRequest {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    pub(crate) relative_path: String,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberAnnotationListInput {
    pub(crate) cursor: Option<String>,
    pub(crate) limit: u16,
    pub(crate) include_deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberAnnotationUpsertInput {
    pub(crate) mutation_id: String,
    pub(crate) expected_revision: u64,
    pub(crate) record_id: String,
    pub(crate) record_type: String,
    pub(crate) anchor: Value,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberAnnotationDeleteInput {
    pub(crate) mutation_id: String,
    pub(crate) expected_revision: u64,
    pub(crate) record_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberAnnotationRequest<T> {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    pub(crate) object: MemberAnnotationObject,
    pub(crate) input: T,
}

#[derive(Debug)]
pub(crate) enum MemberComponentDataOperation {
    UserDataList(MemberUserDataPathRequest),
    UserDataRead(MemberUserDataPathRequest),
    UserDataReplace(MemberUserDataWriteRequest),
    UserDataDelete(MemberUserDataPathRequest),
    AnnotationList(MemberAnnotationRequest<MemberAnnotationListInput>),
    AnnotationUpsert(MemberAnnotationRequest<MemberAnnotationUpsertInput>),
    AnnotationDelete(MemberAnnotationRequest<MemberAnnotationDeleteInput>),
}

impl MemberComponentDataOperation {
    pub(crate) fn parse(action: &str, request: Value) -> Result<Self, &'static str> {
        fn decode<T: serde::de::DeserializeOwned>(request: Value) -> Result<T, &'static str> {
            serde_json::from_value(request).map_err(|_| "remote.capability_arguments_invalid")
        }
        let operation = match action {
            USER_DATA_LIST_ACTION => Self::UserDataList(decode(request)?),
            USER_DATA_READ_ACTION => Self::UserDataRead(decode(request)?),
            USER_DATA_REPLACE_ACTION => Self::UserDataReplace(decode(request)?),
            USER_DATA_DELETE_ACTION => Self::UserDataDelete(decode(request)?),
            ANNOTATION_LIST_ACTION => Self::AnnotationList(decode(request)?),
            ANNOTATION_UPSERT_ACTION => Self::AnnotationUpsert(decode(request)?),
            ANNOTATION_DELETE_ACTION => Self::AnnotationDelete(decode(request)?),
            _ => return Err("remote.capability_action_unavailable"),
        };
        if operation.binding().0 != 1 {
            return Err("component.member_data_contract_unsupported");
        }
        match &operation {
            Self::AnnotationList(request) => request
                .object
                .validate_for_component(&request.component_id)
                .map_err(|_| "component.member_annotation_object_invalid")?,
            Self::AnnotationUpsert(request) => request
                .object
                .validate_for_component(&request.component_id)
                .map_err(|_| "component.member_annotation_object_invalid")?,
            Self::AnnotationDelete(request) => request
                .object
                .validate_for_component(&request.component_id)
                .map_err(|_| "component.member_annotation_object_invalid")?,
            _ => {}
        }
        Ok(operation)
    }

    pub(crate) fn is_action(action: &str) -> bool {
        matches!(
            action,
            USER_DATA_LIST_ACTION
                | USER_DATA_READ_ACTION
                | USER_DATA_REPLACE_ACTION
                | USER_DATA_DELETE_ACTION
                | ANNOTATION_LIST_ACTION
                | ANNOTATION_UPSERT_ACTION
                | ANNOTATION_DELETE_ACTION
        )
    }

    pub(crate) fn is_mutation(&self) -> bool {
        !matches!(
            self,
            Self::UserDataList(_) | Self::UserDataRead(_) | Self::AnnotationList(_)
        )
    }

    pub(crate) fn instance_id(&self) -> &str {
        self.binding().2
    }

    pub(crate) fn component_id(&self) -> &str {
        self.binding().1
    }

    pub(crate) fn required_tool(&self) -> (&'static str, &'static [&'static str]) {
        let package = match self {
            Self::AnnotationList(_) | Self::AnnotationUpsert(_) | Self::AnnotationDelete(_) => {
                ANNOTATION_STORE_PACKAGE_ID
            }
            _ => COMPONENT_USER_DATA_PACKAGE_ID,
        };
        let features = Self::required_features_for_registered_tool_id(self.registered_tool_id())
            .expect("closed member-data operation has a registered tool contract");
        (package, features)
    }

    pub(crate) fn registered_tool_id(&self) -> &'static str {
        match self {
            Self::UserDataList(_) => COMPONENT_USER_DATA_LIST_TOOL_ID,
            Self::UserDataRead(_) => COMPONENT_USER_DATA_READ_TOOL_ID,
            Self::UserDataReplace(_) => COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID,
            Self::UserDataDelete(_) => COMPONENT_USER_DATA_DELETE_TOOL_ID,
            Self::AnnotationList(_) => ANNOTATION_STORE_LIST_TOOL_ID,
            Self::AnnotationUpsert(_) => ANNOTATION_STORE_UPSERT_TOOL_ID,
            Self::AnnotationDelete(_) => ANNOTATION_STORE_DELETE_TOOL_ID,
        }
    }

    pub(crate) fn required_features_for_registered_tool_id(
        tool_id: &str,
    ) -> Option<&'static [&'static str]> {
        match tool_id {
            COMPONENT_USER_DATA_LIST_TOOL_ID => Some(&["user_data.list"]),
            COMPONENT_USER_DATA_READ_TOOL_ID => Some(&["user_data.read"]),
            COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID => Some(&["user_data.atomic_replace"]),
            COMPONENT_USER_DATA_DELETE_TOOL_ID => Some(&["user_data.delete"]),
            ANNOTATION_STORE_LIST_TOOL_ID => Some(&["annotation.records"]),
            ANNOTATION_STORE_UPSERT_TOOL_ID | ANNOTATION_STORE_DELETE_TOOL_ID => {
                Some(&["annotation.records", "annotation.cas"])
            }
            _ => None,
        }
    }

    fn binding(&self) -> (u16, &str, &str) {
        match self {
            Self::UserDataList(request)
            | Self::UserDataRead(request)
            | Self::UserDataDelete(request) => (
                request.contract_version,
                &request.component_id,
                &request.instance_id,
            ),
            Self::UserDataReplace(request) => (
                request.contract_version,
                &request.component_id,
                &request.instance_id,
            ),
            Self::AnnotationList(request) => (
                request.contract_version,
                &request.component_id,
                &request.instance_id,
            ),
            Self::AnnotationUpsert(request) => (
                request.contract_version,
                &request.component_id,
                &request.instance_id,
            ),
            Self::AnnotationDelete(request) => (
                request.contract_version,
                &request.component_id,
                &request.instance_id,
            ),
        }
    }
}

#[cfg(test)]
#[path = "component_member_data_tests.rs"]
mod tests;
