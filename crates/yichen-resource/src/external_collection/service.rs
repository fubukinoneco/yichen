use serde_json::json;

use super::{
    BILIBILI_MODULE_ID, EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS,
    EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS, EXTERNAL_COLLECTION_MAX_REMOTE_ID_CHARS,
    EXTERNAL_COLLECTION_MAX_URL_CHARS, ExternalCollectEntryRequest, ExternalCollectionError,
    ExternalCollectionErrorKind, ExternalEntryRole, ExternalHttpRequest, ExternalLaunchIntent,
    ExternalLaunchPreparation, ExternalLaunchUnavailable, ExternalLinkCandidate,
    ExternalPendingIntegration, ExternalRemoteStatus, ExternalResourceEntry, ExternalUsagePipeline,
    GENERIC_WEB_MODULE_ID, NETEASE_MUSIC_MODULE_ID, build_external_network_request,
    builtin_external_module_registry, invalid_input, validate_optional_text, validate_text,
};

pub fn resolve_external_link(
    raw_url: &str,
) -> Result<ExternalLinkCandidate, ExternalCollectionError> {
    let canonical_url = normalize_http_url(raw_url)?;
    let parsed = ParsedHttpUrl::parse(&canonical_url)?;

    if let Some(candidate) = resolve_bilibili_link(&canonical_url, &parsed) {
        return Ok(candidate);
    }
    if let Some(candidate) = resolve_netease_music_link(&canonical_url, &parsed) {
        return Ok(candidate);
    }

    Ok(ExternalLinkCandidate {
        module_id: GENERIC_WEB_MODULE_ID.to_owned(),
        module_resource_kind: "web_page".to_owned(),
        entry_role: ExternalEntryRole::Item,
        remote_id: canonical_url.clone(),
        canonical_url,
    })
}

pub fn build_generic_web_draft(
    owner_id: impl Into<String>,
    raw_url: &str,
    display_name: impl Into<String>,
    now_unix_ms: u64,
) -> Result<ExternalCollectEntryRequest, ExternalCollectionError> {
    let canonical_url = normalize_http_url(raw_url)?;
    let display_name = display_name.into();
    validate_text(&display_name, EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS)?;
    let request = ExternalCollectEntryRequest {
        owner_id: owner_id.into(),
        module_id: GENERIC_WEB_MODULE_ID.to_owned(),
        module_resource_kind: "web_page".to_owned(),
        remote_id: canonical_url.clone(),
        canonical_url: Some(canonical_url),
        initial_display_name: display_name,
        account_ref: None,
        remote_status: ExternalRemoteStatus::Unknown,
        source_fields_version: 1,
        source_fields: json!({}),
        mark_refreshed: false,
        now_unix_ms,
    };
    validate_collect_entry_request(&request)?;
    Ok(request)
}

pub fn prepare_external_launch(
    entry: &ExternalResourceEntry,
    module_enabled: bool,
) -> Result<ExternalLaunchPreparation, ExternalCollectionError> {
    validate_entry_for_launch(entry)?;
    let registry = builtin_external_module_registry();
    let descriptor = registry
        .resource_kind(&entry.module_id, &entry.module_resource_kind)
        .ok_or_else(|| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::ResourceKindUnsupported)
        })?;
    if descriptor.role != entry.entry_role || descriptor.usage_pipeline != entry.usage_pipeline {
        return Err(ExternalCollectionError::new(
            ExternalCollectionErrorKind::StorageIntegrity,
        ));
    }
    if entry.entry_role == ExternalEntryRole::Collection {
        return Ok(unavailable(
            "external_collection.collection_has_no_usage_pipeline",
        ));
    }
    if !module_enabled {
        return Ok(unavailable("external_collection.module_disabled"));
    }
    match entry.remote_status {
        ExternalRemoteStatus::Removed => {
            return Ok(unavailable("external_collection.remote_removed"));
        }
        ExternalRemoteStatus::Private => {
            return Ok(unavailable("external_collection.remote_private"));
        }
        ExternalRemoteStatus::AuthRequired => {
            return Ok(unavailable("external_collection.authentication_required"));
        }
        ExternalRemoteStatus::Unavailable => {
            return Ok(unavailable("external_collection.remote_unavailable"));
        }
        ExternalRemoteStatus::Active | ExternalRemoteStatus::Unknown => {}
    }
    let pipeline = descriptor.usage_pipeline.ok_or_else(|| {
        ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity)
    })?;
    let (launch_intent, integration_target, documentation_ref) = match pipeline {
        ExternalUsagePipeline::Video => (
            ExternalLaunchIntent::Video {
                external_resource_id: entry.external_resource_id,
                danmaku_uses_video_timeline: true,
            },
            "external_video_session",
            "external_collection/pipelines/video",
        ),
        ExternalUsagePipeline::Audio => (
            ExternalLaunchIntent::Audio {
                external_resource_id: entry.external_resource_id,
            },
            "external_audio_session",
            "external_collection/pipelines/audio",
        ),
        ExternalUsagePipeline::Web => {
            let canonical_url = entry.canonical_url.clone().ok_or_else(|| {
                ExternalCollectionError::new(ExternalCollectionErrorKind::StorageIntegrity)
            })?;
            (
                ExternalLaunchIntent::Web {
                    external_resource_id: entry.external_resource_id,
                    canonical_url,
                    create_new_instance: true,
                },
                "external_browser_instance",
                "external_collection/pipelines/web",
            )
        }
    };
    Ok(ExternalLaunchPreparation::PendingIntegration(
        ExternalPendingIntegration {
            pipeline_id: pipeline.id().to_owned(),
            module_id: entry.module_id.clone(),
            reason_code: "external_collection.pipeline_pending_integration".to_owned(),
            launch_intent,
            integration_target: integration_target.to_owned(),
            documentation_ref: documentation_ref.to_owned(),
        },
    ))
}

/// Builds the unified network request for an entry using the connection plan
/// declared by its module. Modules do not construct HTTP requests themselves;
/// the Desktop side implements `ExternalNetworkAdapter` once and executes
/// these requests with the shared retry, timeout and response policy.
pub fn external_network_request_for_entry(
    entry: &ExternalResourceEntry,
) -> Result<ExternalHttpRequest, ExternalCollectionError> {
    validate_entry_for_launch(entry)?;
    let registry = builtin_external_module_registry();
    let kind = registry
        .resource_kind(&entry.module_id, &entry.module_resource_kind)
        .ok_or_else(|| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::ResourceKindUnsupported)
        })?;
    if kind.role != entry.entry_role || kind.usage_pipeline != entry.usage_pipeline {
        return Err(ExternalCollectionError::new(
            ExternalCollectionErrorKind::StorageIntegrity,
        ));
    }
    build_external_network_request(entry, kind.connection_plan)
}

fn validate_entry_for_launch(entry: &ExternalResourceEntry) -> Result<(), ExternalCollectionError> {
    super::validate_id(entry.external_resource_id)?;
    validate_collect_entry_request(&ExternalCollectEntryRequest {
        owner_id: entry.owner_id.clone(),
        module_id: entry.module_id.clone(),
        module_resource_kind: entry.module_resource_kind.clone(),
        remote_id: entry.remote_id.clone(),
        canonical_url: entry.canonical_url.clone(),
        initial_display_name: entry.user_display_name.clone(),
        account_ref: entry.account_ref.clone(),
        remote_status: entry.remote_status,
        source_fields_version: entry.source_fields_version,
        source_fields: entry.source_fields.clone(),
        mark_refreshed: entry.last_successful_refresh_at_unix_ms.is_some(),
        now_unix_ms: entry.updated_at_unix_ms,
    })
}

pub(crate) fn validate_collect_entry_request(
    request: &ExternalCollectEntryRequest,
) -> Result<(), ExternalCollectionError> {
    super::validate_owner_id(&request.owner_id)?;
    validate_text(&request.module_id, 64)?;
    validate_text(&request.module_resource_kind, 64)?;
    validate_text(&request.remote_id, EXTERNAL_COLLECTION_MAX_REMOTE_ID_CHARS)?;
    if !request.remote_id.is_ascii()
        || request.remote_id.len() > EXTERNAL_COLLECTION_MAX_REMOTE_ID_CHARS
    {
        return Err(invalid_input());
    }
    validate_text(
        &request.initial_display_name,
        EXTERNAL_COLLECTION_MAX_DISPLAY_NAME_CHARS,
    )?;
    validate_optional_text(
        request.account_ref.as_deref(),
        EXTERNAL_COLLECTION_MAX_ACCOUNT_REF_CHARS,
    )?;
    super::validate_time(request.now_unix_ms)?;
    super::validate_source_fields(&request.source_fields)?;

    if request.source_fields_version == 0 {
        return Err(invalid_input());
    }
    if let Some(canonical_url) = request.canonical_url.as_deref() {
        if normalize_http_url(canonical_url)? != canonical_url {
            return Err(invalid_input());
        }
    }
    let registry = builtin_external_module_registry();
    let module = registry.module(&request.module_id).ok_or_else(|| {
        ExternalCollectionError::new(ExternalCollectionErrorKind::ModuleUnavailable)
    })?;
    let kind = registry
        .resource_kind(&request.module_id, &request.module_resource_kind)
        .ok_or_else(|| {
            ExternalCollectionError::new(ExternalCollectionErrorKind::ResourceKindUnsupported)
        })?;
    if request.source_fields_version != module.source_fields_version {
        return Err(invalid_input());
    }
    validate_registered_source_fields(module, &request.source_fields)?;
    validate_external_identity(request, kind)?;
    Ok(())
}

fn validate_external_identity(
    request: &ExternalCollectEntryRequest,
    kind: &super::ExternalResourceKindDescriptor,
) -> Result<(), ExternalCollectionError> {
    let canonical_url = request.canonical_url.as_deref().ok_or_else(invalid_input)?;
    if request.module_id == GENERIC_WEB_MODULE_ID {
        if request.module_resource_kind != "web_page"
            || kind.role != ExternalEntryRole::Item
            || request.remote_id != canonical_url
        {
            return Err(invalid_input());
        }
        return Ok(());
    }

    let resolved = resolve_external_link(canonical_url)?;
    if resolved.module_id != request.module_id
        || resolved.module_resource_kind != request.module_resource_kind
        || resolved.entry_role != kind.role
        || resolved.remote_id != request.remote_id
    {
        return Err(invalid_input());
    }
    Ok(())
}

fn validate_registered_source_fields(
    module: &super::ExternalModuleDescriptor,
    value: &serde_json::Value,
) -> Result<(), ExternalCollectionError> {
    let object = value.as_object().ok_or_else(invalid_input)?;
    for (key, value) in object {
        let definition = module
            .source_fields
            .iter()
            .find(|definition| definition.key == key)
            .ok_or_else(invalid_input)?;
        let valid = match definition.value_kind {
            super::ExternalSourceFieldKind::Text => value.is_string(),
            super::ExternalSourceFieldKind::Url => value.as_str().is_some_and(|url| {
                normalize_http_url(url).is_ok_and(|normalized| normalized == url)
            }),
            super::ExternalSourceFieldKind::Integer => {
                value.as_i64().is_some() || value.as_u64().is_some()
            }
            super::ExternalSourceFieldKind::Boolean => value.is_boolean(),
            super::ExternalSourceFieldKind::TextList => value
                .as_array()
                .is_some_and(|values| values.iter().all(serde_json::Value::is_string)),
        };
        if !valid {
            return Err(invalid_input());
        }
    }
    Ok(())
}

fn unavailable(reason_code: &str) -> ExternalLaunchPreparation {
    ExternalLaunchPreparation::Unavailable(ExternalLaunchUnavailable {
        reason_code: reason_code.to_owned(),
    })
}

fn resolve_bilibili_link(
    canonical_url: &str,
    parsed: &ParsedHttpUrl<'_>,
) -> Option<ExternalLinkCandidate> {
    if !matches!(
        parsed.host,
        "bilibili.com" | "www.bilibili.com" | "m.bilibili.com" | "space.bilibili.com"
    ) {
        return None;
    }
    let segments = parsed
        .path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    if segments.first().copied() == Some("video") {
        let remote_id = segments.get(1).copied()?;
        if valid_bilibili_video_id(remote_id) {
            return Some(candidate(
                BILIBILI_MODULE_ID,
                "video",
                ExternalEntryRole::Item,
                remote_id,
                canonical_url,
            ));
        }
    }
    if segments.first().copied() == Some("read") {
        let remote_id = segments.get(1).copied()?;
        if remote_id.strip_prefix("cv").is_some_and(all_ascii_digits) {
            return Some(candidate(
                BILIBILI_MODULE_ID,
                "article",
                ExternalEntryRole::Item,
                remote_id,
                canonical_url,
            ));
        }
    }
    if parsed.host == "space.bilibili.com"
        && segments.get(1).copied() == Some("favlist")
        && let Some(remote_id) = parsed.query_value("fid")
        && all_ascii_digits(remote_id)
    {
        return Some(candidate(
            BILIBILI_MODULE_ID,
            "favorite",
            ExternalEntryRole::Collection,
            remote_id,
            canonical_url,
        ));
    }
    None
}

fn resolve_netease_music_link(
    canonical_url: &str,
    parsed: &ParsedHttpUrl<'_>,
) -> Option<ExternalLinkCandidate> {
    if !matches!(parsed.host, "music.163.com" | "y.music.163.com") {
        return None;
    }
    let mut path = parsed.path;
    let mut query = parsed.query;
    if let Some(fragment) = parsed.fragment {
        let routed = fragment.trim_start_matches('/');
        if let Some((fragment_path, fragment_query)) = routed.split_once('?') {
            path = fragment_path;
            query = Some(fragment_query);
        }
    }
    let resource_kind = match path.trim_matches('/') {
        "song" => "song",
        "playlist" => "playlist",
        _ => return None,
    };
    let remote_id = query.and_then(|value| query_value(value, "id"))?;
    if !all_ascii_digits(remote_id) {
        return None;
    }
    Some(candidate(
        NETEASE_MUSIC_MODULE_ID,
        resource_kind,
        if resource_kind == "playlist" {
            ExternalEntryRole::Collection
        } else {
            ExternalEntryRole::Item
        },
        remote_id,
        canonical_url,
    ))
}

fn candidate(
    module_id: &str,
    module_resource_kind: &str,
    entry_role: ExternalEntryRole,
    remote_id: &str,
    canonical_url: &str,
) -> ExternalLinkCandidate {
    ExternalLinkCandidate {
        module_id: module_id.to_owned(),
        module_resource_kind: module_resource_kind.to_owned(),
        entry_role,
        remote_id: remote_id.to_owned(),
        canonical_url: canonical_url.to_owned(),
    }
}

fn valid_bilibili_video_id(value: &str) -> bool {
    if value.len() > 32 {
        return false;
    }
    value.strip_prefix("BV").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }) || value.strip_prefix("av").is_some_and(all_ascii_digits)
}

fn all_ascii_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn normalize_http_url(raw_url: &str) -> Result<String, ExternalCollectionError> {
    let trimmed = raw_url.trim();
    yichen_contracts::validate_browser_url("external_url", trimmed).map_err(|_| invalid_input())?;
    if trimmed.len() > EXTERNAL_COLLECTION_MAX_URL_CHARS {
        return Err(invalid_input());
    }
    let scheme_end = trimmed.find("://").ok_or_else(invalid_input)?;
    let scheme = trimmed[..scheme_end].to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(invalid_input());
    }
    let remainder = &trimmed[scheme_end + 3..];
    let authority_end = remainder.find(['/', '?', '#']).unwrap_or(remainder.len());
    let authority = &remainder[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return Err(invalid_input());
    }
    let authority = normalize_authority(&scheme, authority)?;
    let mut suffix = remainder[authority_end..].to_owned();
    if suffix.is_empty() {
        suffix.push('/');
    } else if suffix.starts_with('?') || suffix.starts_with('#') {
        suffix.insert(0, '/');
    }
    let normalized = format!("{scheme}://{authority}{suffix}");
    if !normalized.is_ascii() || normalized.len() > EXTERNAL_COLLECTION_MAX_URL_CHARS {
        return Err(invalid_input());
    }
    let parsed = ParsedHttpUrl::parse(&normalized)?;
    if parsed.query.is_some_and(has_sensitive_url_parameters)
        || parsed.fragment.is_some_and(has_sensitive_url_parameters)
    {
        return Err(invalid_input());
    }
    Ok(normalized)
}

fn has_sensitive_url_parameters(value: &str) -> bool {
    let parameters = value
        .rsplit_once('?')
        .map_or(value.trim_start_matches(['#', '/']), |(_, parameters)| {
            parameters
        });
    parameters.split('&').any(|pair| {
        let key = pair.split_once('=').map_or(pair, |(key, _)| key);
        let decoded = decode_url_parameter_key(key);
        let normalized = decoded.to_ascii_lowercase().replace(['-', '.'], "_");
        super::forbidden_dynamic_key(&normalized)
            || matches!(
                normalized.as_str(),
                "session" | "session_id" | "sessionid" | "code" | "sig" | "key_pair_id"
            )
    })
}

fn decode_url_parameter_key(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            decoded.push(char::from((high << 4) | low));
            index += 3;
        } else {
            decoded.push(char::from(bytes[index]));
            index += 1;
        }
    }
    decoded
}

fn hex_value(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn normalize_authority(scheme: &str, authority: &str) -> Result<String, ExternalCollectionError> {
    if authority.starts_with('[') {
        let closing = authority.find(']').ok_or_else(invalid_input)?;
        let host = authority[..=closing].to_ascii_lowercase();
        let port = &authority[closing + 1..];
        if port.is_empty() {
            return Ok(host);
        }
        let port = port.strip_prefix(':').ok_or_else(invalid_input)?;
        if !all_ascii_digits(port) {
            return Err(invalid_input());
        }
        return normalized_host_and_port(scheme, &host, Some(port));
    }

    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if host.is_empty() || !all_ascii_digits(port) {
                return Err(invalid_input());
            }
            (host, Some(port))
        }
        None => (authority, None),
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host
            .bytes()
            .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')))
    {
        return Err(invalid_input());
    }
    normalized_host_and_port(scheme, &host.to_ascii_lowercase(), port)
}

fn normalized_host_and_port(
    scheme: &str,
    host: &str,
    port: Option<&str>,
) -> Result<String, ExternalCollectionError> {
    if let Some(port) = port {
        let port_number = port.parse::<u16>().map_err(|_| invalid_input())?;
        if (scheme == "http" && port_number == 80) || (scheme == "https" && port_number == 443) {
            return Ok(host.to_owned());
        }
        return Ok(format!("{host}:{port_number}"));
    }
    Ok(host.to_owned())
}

#[derive(Clone, Copy, Debug)]
struct ParsedHttpUrl<'a> {
    host: &'a str,
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

impl<'a> ParsedHttpUrl<'a> {
    fn parse(value: &'a str) -> Result<Self, ExternalCollectionError> {
        let scheme_end = value.find("://").ok_or_else(invalid_input)?;
        let remainder = &value[scheme_end + 3..];
        let authority_end = remainder.find(['/', '?', '#']).unwrap_or(remainder.len());
        let authority = &remainder[..authority_end];
        let host = if authority.starts_with('[') {
            let closing = authority.find(']').ok_or_else(invalid_input)?;
            &authority[..=closing]
        } else {
            authority.split(':').next().ok_or_else(invalid_input)?
        };
        let tail = &remainder[authority_end..];
        let fragment_split = tail.split_once('#');
        let before_fragment = fragment_split.map_or(tail, |(before, _)| before);
        let fragment = fragment_split.map(|(_, fragment)| fragment);
        let query_split = before_fragment.split_once('?');
        let path = query_split.map_or(before_fragment, |(path, _)| path);
        let query = query_split.map(|(_, query)| query);
        Ok(Self {
            host,
            path,
            query,
            fragment,
        })
    }

    fn query_value(self, key: &str) -> Option<&'a str> {
        self.query.and_then(|query| query_value(query, key))
    }
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (candidate_key, value) = pair.split_once('=')?;
        (candidate_key == key).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn normalizer_uses_plain_canonical_urls_without_hash_identity() {
        assert_eq!(
            normalize_http_url(" HTTPS://Example.COM:443/path?q=1#part "),
            Ok("https://example.com/path?q=1#part".to_owned())
        );
        assert_eq!(
            normalize_http_url("http://example.com"),
            Ok("http://example.com/".to_owned())
        );
        assert!(normalize_http_url("file:///tmp/data").is_err());
        assert!(normalize_http_url("https://user:secret@example.com/").is_err());
        assert!(normalize_http_url("https:///missing-host").is_err());
        assert!(normalize_http_url("https://example.com/callback?access_token=secret").is_err());
        assert!(normalize_http_url("https://example.com/#id_token=secret").is_err());
        assert!(normalize_http_url("https://example.com/?%61pi_key=secret").is_err());
        assert!(normalize_http_url("https://example.com/?cookie=secret").is_err());
        assert!(normalize_http_url("https://example.com/?access_key=secret").is_err());
        assert!(normalize_http_url("https://example.com/中文").is_err());
    }

    #[test]
    fn resolver_recognizes_supported_platform_links_and_falls_back_to_web() {
        let video = resolve_external_link("https://www.bilibili.com/video/BV1xx411c7mD")
            .expect("bilibili video");
        assert_eq!(video.module_id, BILIBILI_MODULE_ID);
        assert_eq!(video.module_resource_kind, "video");
        assert_eq!(video.remote_id, "BV1xx411c7mD");

        let playlist = resolve_external_link("https://music.163.com/#/playlist?id=12345")
            .expect("netease playlist");
        assert_eq!(playlist.module_id, NETEASE_MUSIC_MODULE_ID);
        assert_eq!(playlist.module_resource_kind, "playlist");
        assert_eq!(playlist.remote_id, "12345");

        let github = resolve_external_link("https://github.com/Fenglin-Maple/star-owner")
            .expect("generic web");
        assert_eq!(github.module_id, GENERIC_WEB_MODULE_ID);
        assert_eq!(github.remote_id, github.canonical_url);

        for invalid_video_id in ["BV", "av", "avABC"] {
            let resolved = resolve_external_link(&format!(
                "https://www.bilibili.com/video/{invalid_video_id}"
            ))
            .expect("invalid video id falls back to generic web");
            assert_eq!(resolved.module_id, GENERIC_WEB_MODULE_ID);
        }
        let av_video =
            resolve_external_link("https://www.bilibili.com/video/av123").expect("numeric av id");
        assert_eq!(av_video.module_id, BILIBILI_MODULE_ID);
    }

    #[test]
    fn generic_web_builds_a_real_offline_collection_draft() {
        let request = build_generic_web_draft("owner-a", "https://example.com/notes", "Notes", 100)
            .expect("draft");
        assert_eq!(request.module_id, GENERIC_WEB_MODULE_ID);
        assert_eq!(request.remote_id, "https://example.com/notes");
        assert!(!request.mark_refreshed);
        assert!(validate_collect_entry_request(&request).is_ok());
        assert!(build_generic_web_draft("", "https://example.com/", "Example", 100).is_err());
        assert!(build_generic_web_draft("owner-a", "https://example.com/", "Example", 0).is_err());
    }

    #[test]
    fn registered_dynamic_fields_are_bounded_by_the_source_module() {
        let valid = ExternalCollectEntryRequest {
            owner_id: "owner-a".to_owned(),
            module_id: BILIBILI_MODULE_ID.to_owned(),
            module_resource_kind: "video".to_owned(),
            remote_id: "BV1xx411c7mD".to_owned(),
            canonical_url: Some("https://www.bilibili.com/video/BV1xx411c7mD".to_owned()),
            initial_display_name: "Video".to_owned(),
            account_ref: Some("credential-ref-a".to_owned()),
            remote_status: ExternalRemoteStatus::Active,
            source_fields_version: 1,
            source_fields: json!({"title": "Video", "duration_seconds": 120}),
            mark_refreshed: true,
            now_unix_ms: 100,
        };
        assert!(validate_collect_entry_request(&valid).is_ok());

        let unknown = ExternalCollectEntryRequest {
            source_fields: json!({"unregistered": "value"}),
            ..valid.clone()
        };
        assert!(validate_collect_entry_request(&unknown).is_err());

        let wrong_type = ExternalCollectEntryRequest {
            source_fields: json!({"duration_seconds": "120"}),
            ..valid
        };
        assert!(validate_collect_entry_request(&wrong_type).is_err());
    }

    #[test]
    fn durable_identity_must_match_the_canonical_link() {
        let valid = ExternalCollectEntryRequest {
            owner_id: "owner-a".to_owned(),
            module_id: BILIBILI_MODULE_ID.to_owned(),
            module_resource_kind: "video".to_owned(),
            remote_id: "BV1xx411c7mD".to_owned(),
            canonical_url: Some("https://www.bilibili.com/video/BV1xx411c7mD".to_owned()),
            initial_display_name: "Video".to_owned(),
            account_ref: None,
            remote_status: ExternalRemoteStatus::Active,
            source_fields_version: 1,
            source_fields: json!({}),
            mark_refreshed: false,
            now_unix_ms: 100,
        };
        assert!(validate_collect_entry_request(&valid).is_ok());

        let forged_remote_id = ExternalCollectEntryRequest {
            remote_id: "BV1another".to_owned(),
            ..valid.clone()
        };
        assert!(validate_collect_entry_request(&forged_remote_id).is_err());

        let forged_url = ExternalCollectEntryRequest {
            canonical_url: Some("https://example.com/video/BV1xx411c7mD".to_owned()),
            ..valid
        };
        assert!(validate_collect_entry_request(&forged_url).is_err());

        let mut generic =
            build_generic_web_draft("owner-a", "https://example.com/notes", "Notes", 100)
                .expect("generic draft");
        generic.remote_id = "unrelated-id".to_owned();
        assert!(validate_collect_entry_request(&generic).is_err());
    }

    #[test]
    fn launch_preparation_keeps_one_pipeline_and_no_secret_context() {
        let entry = ExternalResourceEntry {
            external_resource_id: 4,
            owner_id: "owner-a".to_owned(),
            module_id: BILIBILI_MODULE_ID.to_owned(),
            entry_role: ExternalEntryRole::Item,
            module_resource_kind: "video".to_owned(),
            remote_id: "BV1xx411c7mD".to_owned(),
            canonical_url: Some("https://www.bilibili.com/video/BV1xx411c7mD".to_owned()),
            user_display_name: "Video".to_owned(),
            usage_pipeline: Some(ExternalUsagePipeline::Video),
            account_ref: Some("credential-ref-must-not-leak".to_owned()),
            remote_status: ExternalRemoteStatus::Active,
            source_fields_version: 1,
            source_fields: json!({}),
            row_revision: 1,
            created_at_unix_ms: 100,
            updated_at_unix_ms: 100,
            last_successful_refresh_at_unix_ms: None,
            last_confirmed_at_unix_ms: Some(100),
        };
        let preparation = prepare_external_launch(&entry, true).expect("launch preparation");
        let serialized = serde_json::to_string(&preparation).expect("serialize preparation");
        assert!(serialized.contains(ExternalUsagePipeline::Video.id()));
        assert!(serialized.contains("danmaku_uses_video_timeline"));
        assert!(!serialized.contains("credential-ref-must-not-leak"));
        assert!(!serialized.contains("cookie"));

        let collection = ExternalResourceEntry {
            external_resource_id: 5,
            entry_role: ExternalEntryRole::Collection,
            module_resource_kind: "favorite".to_owned(),
            remote_id: "42".to_owned(),
            canonical_url: Some("https://space.bilibili.com/1/favlist?fid=42".to_owned()),
            usage_pipeline: None,
            ..entry.clone()
        };
        assert!(matches!(
            prepare_external_launch(&collection, true),
            Ok(ExternalLaunchPreparation::Unavailable(_))
        ));

        let malicious_web = ExternalResourceEntry {
            external_resource_id: 6,
            module_id: GENERIC_WEB_MODULE_ID.to_owned(),
            module_resource_kind: "web_page".to_owned(),
            remote_id: "javascript:alert(1)".to_owned(),
            canonical_url: Some("javascript:alert(1)".to_owned()),
            usage_pipeline: Some(ExternalUsagePipeline::Web),
            ..entry
        };
        assert!(prepare_external_launch(&malicious_web, true).is_err());
    }
}
