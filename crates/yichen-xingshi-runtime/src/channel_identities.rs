use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub type ChannelIdentities = BTreeMap<String, ChannelIdentityDetails>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelIdentityDetails {
    pub account_ids: Vec<ChannelAccountIdentity>,
    #[serde(default)]
    pub nicknames: Vec<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelAccountIdentity {
    pub account_id: String,
    pub account_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_endpoint: Option<String>,
}

pub fn channel_identity_group_key(ingress_domain: &str, stable_endpoint: &str) -> String {
    if ingress_domain == "yichen_native" || stable_endpoint.starts_with("yichen_framework:") {
        "yichen".to_owned()
    } else if stable_endpoint == "qq"
        || stable_endpoint.starts_with("qq:")
        || stable_endpoint.starts_with("onebot:")
    {
        "qq".to_owned()
    } else if stable_endpoint.starts_with("wechat:") || stable_endpoint.starts_with("weixin:") {
        "wechat".to_owned()
    } else {
        format!("{ingress_domain}:{stable_endpoint}")
    }
}

pub(crate) fn static_qq_account_id(
    ingress_domain: &str,
    stable_endpoint: &str,
    account_id: &str,
) -> Option<String> {
    if ingress_domain != "external_channel"
        || !(stable_endpoint == "qq"
            || stable_endpoint.starts_with("qq:")
            || stable_endpoint.starts_with("onebot:"))
    {
        return None;
    }
    let account_id = account_id.trim();
    if account_id.is_empty() || !account_id.bytes().all(|value| value.is_ascii_digit()) {
        return None;
    }
    let account_id = account_id.trim_start_matches('0');
    (!account_id.is_empty()).then(|| account_id.to_owned())
}

pub(crate) fn hydrate_channel_identities(
    mut identities: ChannelIdentities,
    index: &BTreeMap<String, String>,
) -> ChannelIdentities {
    let mut retained = BTreeSet::new();
    for details in identities.values_mut() {
        details.account_ids.retain(|account| {
            index.get(&account.account_key) == Some(&account.account_id)
                && retained.insert(account.account_key.clone())
        });
    }
    identities.retain(|_, details| !details.account_ids.is_empty());
    for (account_key, account_id) in index {
        if !retained.contains(account_key) {
            identities
                .entry("unclassified".to_owned())
                .or_default()
                .account_ids
                .push(ChannelAccountIdentity {
                    account_id: account_id.clone(),
                    account_key: account_key.clone(),
                    ingress_domain: None,
                    stable_endpoint: None,
                });
        }
    }
    identities
}

pub(crate) fn upsert_channel_identity(
    identities: &mut ChannelIdentities,
    ingress_domain: &str,
    stable_endpoint: &str,
    account_id: &str,
    nicknames: &[String],
    attributes: &BTreeMap<String, Vec<String>>,
) -> Result<(), XingshiFormalError> {
    validate_reference_values(nicknames, attributes)?;
    let account_key =
        crate::runtime_identity_account_key(ingress_domain, stable_endpoint, account_id)?;
    let group_key = channel_identity_group_key(ingress_domain, stable_endpoint);
    let legacy_reference = identities.get("external_channel:qq")
        .filter(|details| ingress_domain == "external_channel" && stable_endpoint == "qq"
            && details.account_ids.iter().any(|account| account.account_key == account_key))
        .cloned();
    for (key, details) in identities.iter_mut() {
        if key != &group_key {
            details
                .account_ids
                .retain(|account| account.account_key != account_key);
        }
    }
    identities.retain(|_, details| !details.account_ids.is_empty());
    let details = identities.entry(group_key).or_default();
    let account = ChannelAccountIdentity {
        account_id: account_id.to_owned(),
        account_key: account_key.clone(),
        ingress_domain: Some(ingress_domain.to_owned()),
        stable_endpoint: Some(stable_endpoint.to_owned()),
    };
    if let Some(existing) = details
        .account_ids
        .iter_mut()
        .find(|value| value.account_key == account_key)
    {
        *existing = account;
    } else {
        details.account_ids.push(account);
    }
    merge_reference_values(&mut details.nicknames, nicknames);
    for (name, values) in attributes {
        merge_reference_values(details.attributes.entry(name.clone()).or_default(), values);
    }
    if let Some(legacy) = legacy_reference {
        merge_reference_values(&mut details.nicknames, &legacy.nicknames);
        for (name, values) in legacy.attributes {
            merge_reference_values(details.attributes.entry(name).or_default(), &values);
        }
    }
    Ok(())
}

pub(crate) fn validate_channel_identities(
    identities: &ChannelIdentities,
    index: &BTreeMap<String, String>,
) -> Result<(), XingshiFormalError> {
    if identities.len() > 128 {
        return Err(invalid());
    }
    let mut projected = BTreeMap::new();
    for (key, details) in identities {
        validate_text(key, 1024)?;
        if details.account_ids.is_empty() || details.account_ids.len() > 256 {
            return Err(invalid());
        }
        validate_reference_values(&details.nicknames, &details.attributes)?;
        for account in &details.account_ids {
            validate_text(&account.account_id, 2048)?;
            validate_text(&account.account_key, 160)?;
            match (&account.ingress_domain, &account.stable_endpoint) {
                (Some(domain), Some(endpoint)) => {
                    let legacy_static_qq_group = key == "external_channel:qq"
                        && domain == "external_channel" && endpoint == "qq";
                    if (channel_identity_group_key(domain, endpoint) != *key && !legacy_static_qq_group)
                        || crate::runtime_identity_account_key(
                            domain,
                            endpoint,
                            &account.account_id,
                        )? != account.account_key
                    {
                        return Err(invalid());
                    }
                }
                (None, None) if key == "unclassified" => {}
                _ => return Err(invalid()),
            }
            if projected
                .insert(account.account_key.clone(), account.account_id.clone())
                .is_some()
            {
                return Err(invalid());
            }
        }
    }
    if &projected != index {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn validate_reference_values(
    nicknames: &[String],
    attributes: &BTreeMap<String, Vec<String>>,
) -> Result<(), XingshiFormalError> {
    if nicknames.len() > 128 || attributes.len() > 64 {
        return Err(invalid());
    }
    for value in nicknames {
        validate_text(value, 2048)?;
    }
    for (key, values) in attributes {
        validate_text(key, 160)?;
        if values.is_empty()
            || values.len() > 128
            || matches!(key.as_str(), "account_ids" | "account_id" | "account_key")
        {
            return Err(invalid());
        }
        for value in values {
            validate_text(value, 8192)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_objective_identity_attributes(
    attributes: &BTreeMap<String, String>,
) -> Result<(), XingshiFormalError> {
    validate_objective_identity_attribute_keys(attributes.keys().map(String::as_str))
}

pub(crate) fn validate_objective_identity_attribute_keys<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<(), XingshiFormalError> {
    for key in keys {
        if matches!(
            key,
            "person_id"
                | "account_ids"
                | "account_id"
                | "account_key"
                | "ingress_domain"
                | "stable_endpoint"
                | "qq_id"
                | "channel_account_id"
                | "yichen_native_principal_id"
        ) {
            return Err(invalid());
        }
    }
    Ok(())
}

fn merge_reference_values(target: &mut Vec<String>, values: &[String]) {
    for value in values {
        if !target.contains(value) {
            target.push(value.clone());
        }
    }
}

fn validate_text(value: &str, max: usize) -> Result<(), XingshiFormalError> {
    if value.trim().is_empty() || value.len() > max || value.contains('\0') {
        Err(invalid())
    } else {
        Ok(())
    }
}

fn invalid() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_qq_scope_is_independent_of_bot_and_does_not_guess_custom_identity() {
        for endpoint in ["qq", "qq:30003", "onebot:30003"] {
            assert_eq!(static_qq_account_id("external_channel", endpoint, " 00020002 "),
                Some("20002".to_owned()));
            assert_eq!(channel_identity_group_key("external_channel", endpoint), "qq");
        }
        for account in ["0", "000", "qq:20002", "nickname", "-20002", "\u{ff12}\u{ff10}\u{ff10}\u{ff10}\u{ff12}"] {
            assert_eq!(static_qq_account_id("external_channel", "qq", account), None);
        }
        for (domain, endpoint) in [("yichen_native", "qq"),
            ("external_channel", "matrix:qq"), ("external_channel", "yichen_framework:qq")] {
            assert_eq!(static_qq_account_id(domain, endpoint, "20002"), None);
        }
    }

    #[test]
    fn static_qq_legacy_group_upsert_preserves_custom_reference_values() {
        let mut details = ChannelIdentities::new();
        upsert_channel_identity(&mut details, "external_channel", "qq", "20002",
            &["Prior nickname".to_owned()], &BTreeMap::from([("avatar".to_owned(), vec!["asset://prior".to_owned()])])).unwrap();
        let legacy = details.remove("qq").unwrap();
        details.insert("external_channel:qq".to_owned(), legacy);
        let index = BTreeMap::from([(crate::runtime_identity_account_key("external_channel", "qq", "20002").unwrap(), "20002".to_owned())]);
        validate_channel_identities(&details, &index).unwrap();
        upsert_channel_identity(&mut details, "external_channel", "qq", "20002",
            &["New nickname".to_owned()], &BTreeMap::new()).unwrap();
        validate_channel_identities(&details, &index).unwrap();
        assert_eq!(details["qq"].nicknames, vec!["New nickname", "Prior nickname"]);
        assert_eq!(details["qq"].attributes["avatar"], vec!["asset://prior"]);
    }

    #[test]
    fn multiple_account_ids_and_reference_names_preserve_exact_authority() {
        let mut details = ChannelIdentities::new();
        let mut index = BTreeMap::new();
        for id in ["device-a", "device-b"] {
            upsert_channel_identity(
                &mut details,
                "external_channel",
                "yichen_framework:ws",
                id,
                &["shared nickname".to_owned()],
                &BTreeMap::from([("avatar".to_owned(), vec!["asset://one".to_owned()])]),
            )
            .unwrap();
            index.insert(
                crate::runtime_identity_account_key("external_channel", "yichen_framework:ws", id)
                    .unwrap(),
                id.to_owned(),
            );
        }
        validate_channel_identities(&details, &index).unwrap();
        assert_eq!(details["yichen"].account_ids.len(), 2);
        assert_eq!(details["yichen"].nicknames, vec!["shared nickname"]);
        assert!(!index.values().any(|value| value == "shared nickname"));
        index.remove(&details["yichen"].account_ids[0].account_key);
        let details = hydrate_channel_identities(details, &index);
        assert_eq!(details["yichen"].account_ids.len(), 1);
        validate_channel_identities(&details, &index).unwrap();
    }

    #[test]
    fn metadata_cannot_introduce_an_unindexed_identity_or_invent_a_scope() {
        let index = BTreeMap::from([("legacy-key".to_owned(), "12345".to_owned())]);
        let mut details = hydrate_channel_identities(ChannelIdentities::new(), &index);
        validate_channel_identities(&details, &index).unwrap();
        details.get_mut("unclassified").unwrap().account_ids[0].stable_endpoint =
            Some("qq:99999".to_owned());
        assert!(validate_channel_identities(&details, &index).is_err());
    }

    #[test]
    fn server_owner_profile_cannot_replace_the_native_account_scope() {
        let mut details = ChannelIdentities::new();
        upsert_channel_identity(
            &mut details,
            "external_channel",
            "yichen_framework:server-workspace",
            "same-id",
            &["Same display name".to_owned()],
            &BTreeMap::from([
                ("role".to_owned(), vec!["owner".to_owned()]),
                ("person_id".to_owned(), vec!["PID_NATIVE_OWNER".to_owned()]),
                (
                    "\u{7fa4}\u{540d}\u{7247}".to_owned(),
                    vec!["Custom reference".to_owned()],
                ),
            ]),
        )
        .unwrap();
        let server_key = crate::runtime_identity_account_key(
            "external_channel",
            "yichen_framework:server-workspace",
            "same-id",
        )
        .unwrap();
        let native_key = crate::runtime_identity_account_key(
            "external_channel",
            "yichen_framework:personal-workspace",
            "same-id",
        )
        .unwrap();
        assert_ne!(server_key, native_key);
        validate_channel_identities(
            &details,
            &BTreeMap::from([(server_key, "same-id".to_owned())]),
        )
        .unwrap();
        assert!(
            validate_channel_identities(
                &details,
                &BTreeMap::from([(native_key, "same-id".to_owned())]),
            )
            .is_err()
        );
    }
}
