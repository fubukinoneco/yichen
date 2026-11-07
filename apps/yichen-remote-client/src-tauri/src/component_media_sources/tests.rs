use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use yichen_contracts::MediaSourceKind;
use super::{detected_mime, protocol::{MAX_RESPONSE_BYTES, ReadPermit, ResponsePlan, managed_source_id, plan}};

#[test]
fn local_media_plan_preserves_head_range_eof_and_bounded_discovery() {
    assert_eq!(plan(true, Some("bytes=999-"), 20), Ok(ResponsePlan {
        status: 200, start: 0, length: 20, ranged: false, head: true }));
    assert_eq!(plan(false, None, 20), Ok(ResponsePlan {
        status: 200, start: 0, length: 20, ranged: false, head: false }));
    assert_eq!(plan(false, None, MAX_RESPONSE_BYTES + 99), Ok(ResponsePlan {
        status: 206, start: 0, length: MAX_RESPONSE_BYTES, ranged: true, head: false }));
    assert_eq!(plan(false, Some("bytes=3-"), MAX_RESPONSE_BYTES + 99), Ok(ResponsePlan {
        status: 206, start: 3, length: MAX_RESPONSE_BYTES, ranged: true, head: false }));
    assert_eq!(plan(false, Some("bytes=-4"), 20), Ok(ResponsePlan {
        status: 206, start: 16, length: 4, ranged: true, head: false }));
    assert_eq!(plan(false, Some("bytes=19-99"), 20), Ok(ResponsePlan {
        status: 206, start: 19, length: 1, ranged: true, head: false }));
    for range in ["bytes=20-", "bytes=8-2", "bytes=1-2,4-5", "bytes=-0"] {
        assert!(plan(false, Some(range), 20).is_err(), "{range}");
    }
}

#[test]
fn native_media_admission_keeps_source4_global16_and_releases_tail() {
    static GLOBAL: AtomicUsize = AtomicUsize::new(0);
    let counters: Vec<_> = (0..4).map(|_| Arc::new(AtomicUsize::new(0))).collect();
    let mut permits = vec![];
    for source in &counters {
        for _ in 0..4 { permits.push(ReadPermit::acquire(source, &GLOBAL).expect("budget")); }
        assert!(ReadPermit::acquire(source, &GLOBAL).is_none());
    }
    assert_eq!(GLOBAL.load(Ordering::Acquire), 16);
    let extra = Arc::new(AtomicUsize::new(0));
    assert!(ReadPermit::acquire(&extra, &GLOBAL).is_none());
    permits.pop();
    assert!(ReadPermit::acquire(&extra, &GLOBAL).is_some());
    drop(permits);
    assert_eq!(GLOBAL.load(Ordering::Acquire), 0);
    assert!(counters.iter().all(|counter| counter.load(Ordering::Acquire) == 0));
}

#[test]
fn local_media_kind_and_mime_derive_only_from_selected_name() {
    assert_eq!(detected_mime("fixture.WAV", MediaSourceKind::Audio), Some("audio/wav"));
    assert_eq!(detected_mime("fixture.mp4", MediaSourceKind::Video), Some("video/mp4"));
    assert_eq!(detected_mime("fixture.mp4", MediaSourceKind::Audio), Some("audio/mp4"));
    assert_eq!(detected_mime("fixture.wav", MediaSourceKind::Video), None);
    assert_eq!(detected_mime("fixture.html", MediaSourceKind::Video), None);
}

#[test]
fn media_protocol_has_only_two_native_managed_url_shapes_and_no_path_or_query_bypass() {
    assert_eq!(managed_source_id(Some("http"), Some("yichen-media.localhost"), "/local-1", false), Some("local-1"));
    assert_eq!(managed_source_id(Some("yichen-media"), Some("localhost"), "/local-1", false), Some("local-1"));
    for (scheme, authority, path, query) in [
        ("https", "host.invalid", "/local-1", false),
        ("http", "localhost", "/local-1", false),
        ("http", "yichen-media.localhost:80", "/local-1", false),
        ("http", "secret@yichen-media.localhost", "/local-1", false),
        ("http", "yichen-media.localhost", "/local-1", true),
        ("http", "yichen-media.localhost", "/local-1/other", false),
        ("http", "yichen-media.localhost", "/%2e%2e/private", false),
        ("file", "localhost", "/C:/private.mp4", false),
    ] {
        assert_eq!(managed_source_id(Some(scheme), Some(authority), path, query), None);
    }
}
