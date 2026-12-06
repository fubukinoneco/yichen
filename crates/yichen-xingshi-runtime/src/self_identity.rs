use std::collections::BTreeMap;

use postgres::error::SqlState;
use serde_json::{Value, json};

use crate::canonical::sha256_parts;
use crate::channel_identities::{ChannelIdentities, upsert_channel_identity, validate_channel_identities};
use crate::governance::STRANGER_GROUP_ID;
use crate::model::validate_identifier;
use crate::store::{PostgresXingshiFormalStore, next_content_revision_token, runtime_identity_account_key};
use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub const BEICHEN_SELF_PERSON_ID: &str = "PID_00000000000000000000000000";
const SELF_INGRESS: &str = "system_internal";
const SELF_ENDPOINT: &str = "module:beichen";
const SELF_ACCOUNT_ID: &str = "beichen:self";
const SELF_NOTE: &str = "我自己";
const SELF_SUMMARY: &str = "这是我自己的通信身份，仅用于在通讯时辨别自己。记录别人称呼我的昵称；个人资料放在认知、知识或笔记中。我与他人的关系记在对方条目，不在自己的条目写出向关系。";

pub(crate) fn is_self_person(person_id: &str) -> bool {
    person_id == BEICHEN_SELF_PERSON_ID
}

pub(crate) fn is_self_account(ingress_domain: &str, endpoint: &str, account_id: &str) -> bool {
    (ingress_domain, endpoint, account_id) == (SELF_INGRESS, SELF_ENDPOINT, SELF_ACCOUNT_ID)
}

fn self_account_key() -> Result<String, XingshiFormalError> {
    runtime_identity_account_key(SELF_INGRESS, SELF_ENDPOINT, SELF_ACCOUNT_ID)
}

fn provenance(workspace_id: &str) -> String {
    sha256_parts(&["beichen.relationship-self.v1", workspace_id])
}

fn conflict() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
        .at_diagnostic_stage("beichen_self_identity.row")
}

fn protected() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition)
        .at_diagnostic_stage("payload.beichen_self_identity")
}

fn database(error: postgres::Error) -> XingshiFormalError {
    if error.code() == Some(&SqlState::UNIQUE_VIOLATION) {
        return conflict();
    }
    XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
        .at_diagnostic_stage("beichen_self_identity.database")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && name.chars().count() <= 32
        && !name.chars().any(char::is_control)
}

pub(crate) fn require_ordinary_person(person_id: &str) -> Result<(), XingshiFormalError> {
    if is_self_person(person_id) { Err(protected()) } else { Ok(()) }
}

pub(crate) fn validate_update_patch(person_id: &str, patch: &Value) -> Result<(), XingshiFormalError> {
    if !is_self_person(person_id) {
        return Ok(());
    }
    let fields = patch.as_object().ok_or_else(protected)?;
    if fields.len() != 1 {
        return Err(protected());
    }
    let accounts = fields.get("channel_identities").and_then(Value::as_array).ok_or_else(protected)?;
    for account in accounts {
        let ingress = account.get("ingress_domain").and_then(Value::as_str).ok_or_else(protected)?;
        let endpoint = account.get("stable_endpoint").and_then(Value::as_str).ok_or_else(protected)?;
        let account_id = account.get("channel_account_id").and_then(Value::as_str).ok_or_else(protected)?;
        if is_self_account(ingress, endpoint, account_id) {
            if account.get("action").and_then(Value::as_str) != Some("upsert")
                || account.get("attributes").is_some_and(|attributes| {
                    !attributes.as_object().is_some_and(serde_json::Map::is_empty)
                })
            {
                return Err(protected());
            }
        } else if ingress != "external_channel" || account_id == SELF_ACCOUNT_ID {
            return Err(protected());
        }
    }
    Ok(())
}

pub(crate) fn validate_account_ownership(
    person_id: &str,
    index: &BTreeMap<String, String>,
) -> Result<(), XingshiFormalError> {
    let key = self_account_key()?;
    if is_self_person(person_id) != index.get(&key).is_some_and(|value| value == SELF_ACCOUNT_ID)
        || index.iter().any(|(other, value)| {
            (other == &key || value == SELF_ACCOUNT_ID)
                && !(is_self_person(person_id) && other == &key && value == SELF_ACCOUNT_ID)
        })
    {
        return Err(protected());
    }
    Ok(())
}

pub(crate) fn validate_current_row(
    workspace_id: &str,
    person_id: &str,
    row: &Value,
) -> Result<(), XingshiFormalError> {
    if !is_self_person(person_id)
        && !row.get("record_id").and_then(Value::as_str).is_some_and(is_self_person)
    {
        return Ok(());
    }
    let reference = provenance(workspace_id);
    let expected_source = json!([format!("system_bootstrap:{reference}")]);
    let valid = is_self_person(person_id)
        && row.get("workspace_id").and_then(Value::as_str) == Some(workspace_id)
        && row.get("person_id").and_then(Value::as_str) == Some(BEICHEN_SELF_PERSON_ID)
        && row.get("record_id").and_then(Value::as_str) == Some(BEICHEN_SELF_PERSON_ID)
        && row.get("creation_provenance_kind").and_then(Value::as_str) == Some("system_bootstrap")
        && row.get("creation_bootstrap_ref").and_then(Value::as_str) == Some(reference.as_str())
        && row.get("source_refs_json") == Some(&expected_source)
        && row.get("permission_group_id").and_then(Value::as_str) == Some(STRANGER_GROUP_ID)
        && row.get("occurred_week").and_then(Value::as_str) == Some("system_bootstrap")
        && ["origin_run_id", "origin_step_id", "origin_item_index"]
            .into_iter().all(|field| row.get(field) == Some(&Value::Null))
        && ["objective_relationships_json", "subjective_relationships_json",
            "knowledge_and_experiences_json", "person_relationships_json"]
            .into_iter().all(|field| row.get(field).and_then(Value::as_array).is_some_and(Vec::is_empty))
        && row.get("subjective_affinity").and_then(Value::as_i64) == Some(0)
        && row.get("long_term_summary").and_then(Value::as_str) == Some(SELF_SUMMARY)
        && row.get("temporary_notes").and_then(Value::as_str) == Some(SELF_NOTE)
        && row.get("objective_identity_attributes_json").and_then(Value::as_object).is_some_and(|attributes| {
            attributes.len() == 1 && attributes.get("display_name").and_then(Value::as_str).is_some_and(valid_name)
        });
    if !valid {
        return Err(conflict());
    }
    let index: BTreeMap<String, String> = serde_json::from_value(
        row.get("channel_identity_index_json").cloned().ok_or_else(conflict)?
    ).map_err(|_| conflict())?;
    let details: ChannelIdentities = serde_json::from_value(
        row.get("channel_identities_json").cloned().ok_or_else(conflict)?
    ).map_err(|_| conflict())?;
    validate_account_ownership(person_id, &index).map_err(|_| conflict())?;
    validate_channel_identities(&details, &index).map_err(|_| conflict())?;
    let mut found_default = false;
    for (group_key, group) in &details {
        for account in &group.account_ids {
            let (Some(ingress), Some(endpoint)) = (&account.ingress_domain, &account.stable_endpoint) else {
                return Err(conflict());
            };
            if is_self_account(ingress, endpoint, &account.account_id) {
                if group_key != &crate::channel_identities::channel_identity_group_key(SELF_INGRESS, SELF_ENDPOINT)
                    || !group.attributes.is_empty()
                {
                    return Err(conflict());
                }
                found_default = true;
            } else if ingress != "external_channel" || account.account_id == SELF_ACCOUNT_ID {
                return Err(conflict());
            }
        }
    }
    if !found_default {
        return Err(conflict());
    }
    Ok(())
}

impl PostgresXingshiFormalStore {
    /// The authenticated workspace supervisor supplies the current persona name.
    /// This is an owner write, not a model capability or an identity lookup.
    pub fn sync_beichen_self_identity(
        &self,
        workspace_id: &str,
        display_name: &str,
        now_unix_ms: u64,
    ) -> Result<bool, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if !valid_name(display_name) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
                .at_diagnostic_stage("beichen_self_identity.display_name"));
        }
        let now = i64::try_from(now_unix_ms).ok().filter(|value| *value > 0).ok_or_else(conflict)?;
        let mut client = self.try_client()?;
        let mut tx = client.transaction().map_err(database)?;
        tx.batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
            .map_err(database)?;
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&format!("beichen-self-identity:{workspace_id}")],
        ).map_err(database)?;
        let key = self_account_key()?;
        let pid = BEICHEN_SELF_PERSON_ID;
        let registry = tx.query_opt(
            "SELECT identity_kind, lifecycle_status FROM yichen_xingshi.relationship_person_identity_registry
             WHERE workspace_id=$1 AND person_id=$2 FOR UPDATE",
            &[&workspace_id, &pid],
        ).map_err(database)?;
        let rows = tx.query(
            "SELECT to_jsonb(relationship) FROM yichen_xingshi.relationship_records AS relationship
             WHERE workspace_id=$1 AND (record_id=$2 OR person_id=$2) FOR UPDATE",
            &[&workspace_id, &pid],
        ).map_err(database)?;
        let binding = tx.query_opt(
            "SELECT record_id, person_id, account_value FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id=$1 AND account_key=$2 FOR UPDATE",
            &[&workspace_id, &key],
        ).map_err(database)?;
        let changed = if let Some(row) = rows.first() {
            let row: Value = row.get(0);
            if rows.len() != 1 || !registry.as_ref().is_some_and(|row| {
                row.get::<_, String>(0) == "current" && row.get::<_, String>(1) == "active"
            }) || !binding.as_ref().is_some_and(|row| {
                row.get::<_, String>(0) == pid && row.get::<_, String>(1) == pid
                    && row.get::<_, String>(2) == SELF_ACCOUNT_ID
            }) {
                return Err(conflict());
            }
            validate_current_row(workspace_id, pid, &row)?;
            if row.pointer("/objective_identity_attributes_json/display_name").and_then(Value::as_str) != Some(display_name) {
                let updated_at = row.get("updated_at_unix_ms").and_then(Value::as_i64).ok_or_else(conflict)?;
                let revision = row.get("revision").and_then(Value::as_i64).ok_or_else(conflict)?;
                let next = next_content_revision_token(now, updated_at, revision)?;
                tx.execute(
                    "UPDATE yichen_xingshi.relationship_records
                     SET objective_identity_attributes_json=jsonb_build_object('display_name', $3::text),
                         revision=$4, updated_at_unix_ms=$4
                     WHERE workspace_id=$1 AND record_id=$2 AND person_id=$2",
                    &[&workspace_id, &pid, &display_name, &next],
                ).map_err(database)?;
                true
            } else {
                false
            }
        } else {
            if registry.is_some() || binding.is_some() || tx.query_one(
                "SELECT EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id=$1 AND jsonb_exists(channel_identity_index_json, $2))",
                &[&workspace_id, &key],
            ).map_err(database)?.get::<_, bool>(0) {
                return Err(conflict());
            }
            let reference = provenance(workspace_id);
            let source = json!([format!("system_bootstrap:{reference}")]).to_string();
            let mut channels = ChannelIdentities::new();
            upsert_channel_identity(&mut channels, SELF_INGRESS, SELF_ENDPOINT, SELF_ACCOUNT_ID, &[], &BTreeMap::new())?;
            let channels = serde_json::to_string(&channels).map_err(|_| conflict())?;
            tx.execute(
                "INSERT INTO yichen_xingshi.relationship_person_identity_registry
                 (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
                 VALUES ($1,$2,'current','active',$3)",
                &[&workspace_id, &pid, &now],
            ).map_err(database)?;
            tx.execute(
                "INSERT INTO yichen_xingshi.relationship_records (
                    workspace_id, record_id, person_id, occurred_week, source_refs_json,
                    revision, created_at_unix_ms, updated_at_unix_ms,
                    objective_identity_attributes_json, channel_identity_index_json, channel_identities_json,
                    objective_relationships_json, subjective_relationships_json, subjective_affinity,
                    knowledge_and_experiences_json, long_term_summary, temporary_notes,
                    permission_group_id, creation_provenance_kind, creation_bootstrap_ref)
                 VALUES ($1,$2,$2,'system_bootstrap',($4::text)::jsonb,$3,$3,$3,
                         jsonb_build_object('display_name',$5::text),jsonb_build_object($6::text,$7::text),($8::text)::jsonb,
                         '[]'::jsonb,'[]'::jsonb,0,'[]'::jsonb,$9,$10,$11,'system_bootstrap',$12)",
                &[&workspace_id, &pid, &now, &source, &display_name, &key, &SELF_ACCOUNT_ID,
                    &channels, &SELF_SUMMARY, &SELF_NOTE, &STRANGER_GROUP_ID, &reference],
            ).map_err(database)?;
            tx.execute(
                "INSERT INTO yichen_xingshi.relationship_account_bindings
                 (workspace_id, account_key, account_value, record_id, person_id, created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1,$2,$3,$4,$4,$5,$5)",
                &[&workspace_id, &key, &SELF_ACCOUNT_ID, &pid, &now],
            ).map_err(database)?;
            true
        };
        tx.commit().map_err(database)?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_channel_updates_never_grant_other_fields_or_remove_default() {
        let patch = json!({"channel_identities": [{"action": "upsert",
            "ingress_domain": SELF_INGRESS, "stable_endpoint": SELF_ENDPOINT,
            "channel_account_id": SELF_ACCOUNT_ID, "nicknames": ["小北"]}]});
        assert!(validate_update_patch(BEICHEN_SELF_PERSON_ID, &patch).is_ok());
        let mut remove = patch.clone();
        remove["channel_identities"][0]["action"] = json!("remove");
        assert!(validate_update_patch(BEICHEN_SELF_PERSON_ID, &remove).is_err());
        let mut non_channel = patch.clone();
        non_channel["person_relationships"] = json!([]);
        assert!(validate_update_patch(BEICHEN_SELF_PERSON_ID, &non_channel).is_err());
        assert!(validate_update_patch("ordinary", &non_channel).is_ok());
        assert!(validate_update_patch(BEICHEN_SELF_PERSON_ID, &json!({"channel_identities": [
            {"action": "upsert", "ingress_domain": "external_channel",
                "stable_endpoint": "qq", "channel_account_id": "123456"}
        ]})).is_ok());
        assert!(validate_update_patch(BEICHEN_SELF_PERSON_ID, &json!({"channel_identities": [
            {"action": "upsert", "ingress_domain": "yichen_native",
                "stable_endpoint": "beichen-global", "channel_account_id": "not-a-person"}
        ]})).is_err());
    }

    #[test]
    fn fixed_account_is_exclusive_to_self() {
        let index = BTreeMap::from([(self_account_key().unwrap(), SELF_ACCOUNT_ID.to_owned())]);
        assert!(validate_account_ownership(BEICHEN_SELF_PERSON_ID, &index).is_ok());
        assert!(validate_account_ownership("ordinary", &index).is_err());
        assert!(validate_account_ownership(BEICHEN_SELF_PERSON_ID, &BTreeMap::new()).is_err());
        assert!(validate_current_row("workspace", BEICHEN_SELF_PERSON_ID, &json!({})).is_err());
    }
}
