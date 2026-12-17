use super::*;
use crate::browser_service::settings::BrowserSitePolicy;
use reqwest::header::HeaderValue;

#[test]
fn only_the_current_main_parent_can_propose_the_exact_public_read() {
    let mut request = SidecarHostRequest {
        protocol_version: 1,
        parent_request_id: "conversation-0123456789abcdef".to_owned(),
        gateway_request_id: "read-1".to_owned(),
        operation: OPERATION.to_owned(),
        payload: json!({"url": "https://example.com/article"}),
    };
    let parent = request.parent_request_id.clone();
    assert_eq!(admitted_target(&request, &parent, true).unwrap().1, None);
    assert_eq!(admitted_target(&request, &parent, false), Err(SCOPE_DENIED));
    assert_eq!(
        admitted_target(&request, "other-turn", true),
        Err(SCOPE_DENIED)
    );
    request.payload["cookies"] = json!("never take this");
    assert_eq!(admitted_target(&request, &parent, true), Err(URL_REJECTED));
    request.operation.push_str(".extra");
    assert_eq!(admitted_target(&request, &parent, true), Err(SCOPE_DENIED));
}

#[test]
fn policy_probe_is_bound_to_the_same_main_parent_and_is_url_only() {
    let parent = "conversation-0123456789abcdef";
    let mut request = SidecarHostRequest {
        protocol_version: 1,
        parent_request_id: parent.to_owned(),
        gateway_request_id: "probe-1".to_owned(),
        operation: POLICY_OPERATION.to_owned(),
        payload: json!({"url": "https://example.com/article"}),
    };
    assert!(admitted_policy_target(&request, parent, true).is_ok());
    assert_eq!(admitted_policy_target(&request, parent, false), Err(SCOPE_DENIED));
    assert_eq!(admitted_policy_target(&request, "other-turn", true), Err(SCOPE_DENIED));
    assert_eq!(admitted_target(&request, parent, true), Err(SCOPE_DENIED));
    request.payload["expected_site_policy_generation"] = json!(0);
    assert_eq!(admitted_policy_target(&request, parent, true), Err(URL_REJECTED));
    request.operation = OPERATION.to_owned();
    assert_eq!(admitted_target(&request, parent, true).unwrap().1, Some(0));
}

#[test]
fn stale_site_policy_generation_cannot_start_a_public_read() {
    let url = normalize_url("https://example.com/article").unwrap();
    let outcome = tauri::async_runtime::block_on(read(url, Some(2), |_| Ok(3)));
    assert!(matches!(outcome, Err(SITE_DENIED)));
}

#[test]
fn media_policy_distinguishes_find_from_download_without_exposing_browser_actions() {
    let url = "https://example.com/art.png";
    let origin = "https://example.com".to_owned();
    let mut policies = BrowserSitePolicySnapshot::default();
    policies.generation = 7;
    policies.policies.insert(origin.clone(), BrowserSitePolicy::ObserveOnly);
    assert_eq!(media_policy_generation(&policies, url, PublicMediaPurpose::Discover), Ok(7));
    assert_eq!(media_policy_generation(&policies, url, PublicMediaPurpose::Download), Err(SITE_DENIED));
    policies.policies.insert(origin, BrowserSitePolicy::Denied);
    assert_eq!(media_policy_generation(&policies, url, PublicMediaPurpose::Discover), Err(SITE_DENIED));
    assert_eq!(media_policy_generation(&policies, url, PublicMediaPurpose::Download), Err(SITE_DENIED));
    for malformed in [json!({"url":url,"purpose":"read"}),
                      json!({"url":url,"purpose":"download","cookies": []}),
                      json!({"url":url})] {
        assert!(serde_json::from_value::<PublicMediaPolicyRequest>(malformed).is_err());
    }
}

#[test]
fn public_url_and_every_pinned_address_must_pass_the_browser_boundary() {
    for (input, canonical) in [
        ("HTTPS://Example.com:443", "https://example.com/"),
        (
            "https://example.com/notes/%E6%96%87",
            "https://example.com/notes/%E6%96%87",
        ),
        (
            "https://example.com/u/@notes",
            "https://example.com/u/@notes",
        ),
    ] {
        assert_eq!(normalize_url(input).unwrap().as_str(), canonical);
    }
    for url in [
        "http://example.com/",
        "https://example.com:444/",
        "https://example.com:0443/",
        "https://example.com./",
        "https://localhost/",
        "https://preview.internal/",
        "https://preview.lan/",
        "https://preview.test/",
        "https://preview.onion/",
        "https://preview.home.arpa/",
        "https://127.0.0.1/",
        "https://[::1]/",
        "https://1.1.1.1/",
        "https://@example.com/",
        "https://user:pass@example.com/",
        "https://example.com/path?",
        "https://example.com/path#",
        "https://example.com/a/../path",
        "https://example.com/a/%2e%2e/path",
        "https:example.com",
        "https:///example.com/",
        "https://example.com\\other/a",
        "https://example.com/%gg",
        "https://example.com/%00",
        "https://example.com/checkout",
        "https://open.alipay.com/",
        "https://accounts.example.com/",
        "https://example.com/%6Cogin.aspx",
        "https://example.com/welcome%2fSSO",
        "https://example.com/name%23content",
        "https://example.com/name%3fquery",
        "https://example.com/%256Cogin",
        "https://example.com/secret/material",
        "https://example.com/page;api_key=value",
    ] {
        assert_eq!(normalize_url(url), Err(URL_REJECTED), "{url}");
    }
    assert_eq!(
        normalize_url(&format!(
            "https://example.com/{}",
            "x".repeat(MAX_URL_BYTES)
        )),
        Err(URL_REJECTED)
    );

    let url = normalize_url("https://example.com/article").unwrap();
    let public = "1.1.1.1:443".parse().unwrap();
    assert_eq!(validated_addresses(&url, vec![public]), Ok(vec![public]));
    assert_eq!(validated_addresses(&url, vec![]), Err(URL_REJECTED));
    for unsafe_address in [
        "127.0.0.1:443",
        "10.0.0.1:443",
        "169.254.169.254:443",
        "[::1]:443",
        "[::ffff:10.0.0.1]:443",
        "1.1.1.1:80",
    ] {
        assert_eq!(
            validated_addresses(&url, vec![public, unsafe_address.parse().unwrap()]),
            Err(URL_REJECTED),
            "{unsafe_address}"
        );
    }
}

#[test]
fn only_inline_document_status_and_media_can_yield_evidence() {
    let mut headers = HeaderMap::new();
    assert_eq!(
        public_body_type(StatusCode::OK, &headers),
        Err(CONTENT_REJECTED)
    );
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("Text/HTML; charset=utf-8"),
    );
    assert_eq!(
        public_body_type(StatusCode::OK, &headers),
        Ok(BodyType::Html)
    );
    for status in [
        StatusCode::FOUND,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NO_CONTENT,
        StatusCode::PARTIAL_CONTENT,
    ] {
        assert_eq!(public_body_type(status, &headers), Err(CONTENT_REJECTED));
    }
    for name in [
        "location",
        "refresh",
        "www-authenticate",
        "cf-mitigated",
        "content-disposition",
    ] {
        let mut denied = headers.clone();
        denied.insert(name, HeaderValue::from_static("attachment; token=example"));
        assert_eq!(
            public_body_type(StatusCode::OK, &denied),
            Err(CONTENT_REJECTED),
            "{name}"
        );
    }
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    assert_eq!(
        public_body_type(StatusCode::OK, &headers),
        Err(CONTENT_REJECTED)
    );
}

#[test]
fn excerpts_are_static_body_text_with_bounded_utf8_and_no_auth_shells() {
    let html = br#"<html><head><title>Field report</title></head><body>
        <nav><p>navigation-only</p></nav><main><h1>Field report</h1>
        <p>The route takes two hours &amp; crosses a bridge.</p>
        <p hidden>hidden-one</p><p style="visibility: hidden">hidden-two</p>
        <script>hidden-script</script><template><p>hidden-template</p></template>
        <p>The last bus leaves at six.</p></main></body></html>"#;
    let page = excerpt(BodyType::Html, html).unwrap();
    assert!(page.contains("two hours & crosses a bridge"));
    assert!(page.contains("last bus"));
    assert!(!page.contains("hidden") && !page.contains("navigation-only"));

    for payload in [
        "<main><form><p>Login here</p><input TYPE=PASSWORD></form></main>",
        "<head><title>Sign In to read this</title></head><main><p>A placeholder</p></main>",
        "<meta http-equiv=REFRESH content='0; URL=/somewhere'><main><p>A placeholder</p></main>",
        "<body><nav><p>Menu</p></nav><main><script>dynamic shell</script></main></body>",
        "<main><h1>Report title only</h1></main>",
    ] {
        assert_eq!(
            excerpt(BodyType::Html, payload.as_bytes()),
            Err(CONTENT_REJECTED),
            "{payload}"
        );
    }
    assert_eq!(
        excerpt(
            BodyType::Plain,
            b"Authentication Required\nAsk an administrator."
        ),
        Err(CONTENT_REJECTED)
    );
    assert_eq!(
        excerpt(BodyType::Plain, b"<html>mislabeled login page</html>"),
        Err(CONTENT_REJECTED)
    );
    assert_eq!(excerpt(BodyType::Plain, b"\xff"), Err(CONTENT_REJECTED));
    let unicode = "\u{6587}".repeat(3_000);
    let clipped = excerpt(BodyType::Plain, unicode.as_bytes()).unwrap();
    assert_eq!(clipped.len(), MAX_EXCERPT_BYTES / 3 * 3);
    assert!(unicode.starts_with(&clipped));
}

#[test]
fn citation_query_has_no_url_argument_and_checks_the_main_renderer() {
    let app = tauri::test::mock_app();
    let (main, child) = crate::ipc_caller::mock_main_with_child(&app);
    assert_eq!(require_main_renderer(main.as_ref()), Ok(()));
    assert_eq!(require_main_renderer(&child), Err(SCOPE_DENIED));

    let mut args = json!({"workspace_id":"workspace", "session_id":"202612131530",
        "request_id":"conversation-0123456789abcdef", "text_sha256":"f".repeat(64)});
    let request = serde_json::from_value::<ConversationCitationsRequest>(args.clone()).unwrap();
    assert!(request.valid("workspace"));
    assert!(!request.valid("another-workspace"));
    args["url"] = json!("https://example.com/forged");
    assert!(serde_json::from_value::<ConversationCitationsRequest>(args).is_err());
}

#[test]
fn publication_requires_canonical_identity_and_still_readable_sites() {
    let url = "https://example.com/article";
    let ref_ = "https://example.net/body";
    let record = |url| json!({"source_ref": source_ref(url), "url": url});
    let parsed = || checked_projection(json!({"citations": [record(url), record(ref_)]})).unwrap();
    assert_eq!(parsed().citations.len(), 2);
    assert!(checked_projection(json!({"citations": [record(url), record(url)]})).is_err());
    assert!(checked_projection(json!({"citations": [record("https://Example.com/")]})).is_err());
    assert!(
        checked_projection(json!({"citations": [{"source_ref":source_ref(ref_),"url":url}]}))
            .is_err()
    );
    assert!(checked_projection(json!({"citations": [record(url)], "excerpt": "private"})).is_err());
    assert!(
        checked_projection(json!({"citations": vec![record(url); MAX_CITATIONS + 1]})).is_err()
    );

    let mut policies = BrowserSitePolicySnapshot::default();
    policies.policies.insert(
        "https://example.com".to_owned(),
        BrowserSitePolicy::ObserveOnly,
    );
    assert!(site_can_read(&policies, url));
    policies
        .policies
        .insert("https://example.com".to_owned(), BrowserSitePolicy::Denied);
    let mut projection = parsed();
    projection
        .citations
        .retain(|citation| site_can_read(&policies, &citation.url));
    assert_eq!(
        serde_json::to_value(projection).unwrap(),
        json!({"citations": [record(ref_)]})
    );
    assert_eq!(require_same_policy(5, 5), Ok(()));
    assert_eq!(require_same_policy(5, 6), Err(SITE_DENIED));
}
