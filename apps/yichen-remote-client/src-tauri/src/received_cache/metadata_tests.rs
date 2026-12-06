use serde_json::json;
use yichen_contracts::ServerPixelRoomAssetPurpose;

use super::*;

fn fixture() -> (AppearanceDescribe, String) {
    let member = "1".repeat(32);
    let person = "2".repeat(64);
    let asset = ServerPixelRoomAssetMetadata {
        asset_id: "3".repeat(32),
        owner_member_id: member.clone(),
        purpose: ServerPixelRoomAssetPurpose::Material,
        asset_kind: ServerPixelRoomAssetKind::Image,
        mime_type: "image/png".into(),
        display_name: "appearance.png".into(),
        byte_length: 100,
        sha256: "4".repeat(64),
        state: ServerPixelRoomAssetState::Ready,
        created_at_unix_ms: 1,
        updated_at_unix_ms: 1,
    };
    let bytes = serde_json::to_string(&json!({"character": {"id":"fixture", "ownerId":person,
        "name":"Fixture", "image":{"kind":"asset", "assetRef":asset.asset_id,"width":128,"height":128}},
        "assets":[asset]})).unwrap();
    (
        AppearanceDescribe {
            member_id: member,
            person_id: person,
            content_version: Some("5".repeat(64)),
            total_byte_length: bytes.len(),
            unique_uploaded_asset_bytes: Some(100),
        },
        bytes,
    )
}

fn fragment(describe: &AppearanceDescribe, bytes: &str, offset: usize) -> ManifestFragment {
    let mut end = (offset + PART_BYTES).min(bytes.len());
    while !bytes.is_char_boundary(end) {
        end -= 1;
    }
    ManifestFragment {
        member_id: describe.member_id.clone(),
        person_id: describe.person_id.clone(),
        content_version: describe.content_version.clone().unwrap(),
        total_byte_length: bytes.len(),
        byte_offset: offset,
        next_byte_offset: end,
        eof: end == bytes.len(),
        cached: false,
        fragment: bytes[offset..end].into(),
    }
}

fn assemble(describe: &AppearanceDescribe, bytes: &str) -> VerifiedAssets {
    let mut assembler = ManifestAssembler::new(describe).unwrap();
    while !assembler.complete() {
        assembler
            .push(fragment(describe, bytes, assembler.offset()))
            .unwrap();
    }
    assembler.finish().unwrap()
}

fn key(describe: &AppearanceDescribe) -> CatalogueKey {
    CatalogueKey {
        source: CacheSourceIdentity {
            server_id: "6".repeat(32),
            workspace_id: "7".repeat(32),
            server_public_key: "8".repeat(64),
        },
        requesting_member: "9".repeat(32),
        target_member: describe.member_id.clone(),
        current_person: describe.person_id.clone(),
        publication_version: describe.content_version.clone().unwrap(),
    }
}

#[test]
fn same_version_catalogue_hit_uses_new_describe_but_zero_scripted_manifest_bytes() {
    let (describe, bytes) = fixture();
    let catalogue = AppearanceCatalogue::new(&"a".repeat(64)).unwrap();
    let mut scripted_describes = 0;
    let mut scripted_manifest_fetches = 0;
    let mut scripted_fragment_bytes = 0;
    for _ in 0..2 {
        scripted_describes += 1;
        describe.validate(&describe.member_id).unwrap();
        let current = key(&describe);
        let assets = match catalogue.get(&current).unwrap() {
            Some(assets) => assets,
            None => {
                scripted_manifest_fetches += 1;
                scripted_fragment_bytes += bytes.len();
                catalogue
                    .insert(current, assemble(&describe, &bytes))
                    .unwrap()
            }
        };
        assert_eq!(
            assets.asset(&"3".repeat(32)).unwrap().sha256,
            "4".repeat(64)
        );
    }
    assert_eq!(scripted_describes, 2);
    assert_eq!(scripted_manifest_fetches, 1);
    assert_eq!(scripted_fragment_bytes, bytes.len());
    let mut changed = describe;
    changed.content_version = Some("b".repeat(64));
    assert!(catalogue.get(&key(&changed)).unwrap().is_none());
    scripted_manifest_fetches += 1;
    catalogue
        .insert(key(&changed), assemble(&changed, &bytes))
        .unwrap();
    assert_eq!(scripted_manifest_fetches, 2);
    // These are scripted codec/catalogue IO counts, not native network traffic.
}

#[test]
fn fragments_bind_member_person_version_offset_total_and_strict_forward_progress() {
    let (describe, bytes) = fixture();
    for change in 0..9 {
        let mut bad = fragment(&describe, &bytes, 0);
        match change {
            0 => bad.member_id = "c".repeat(32),
            1 => bad.person_id = "d".repeat(64),
            2 => bad.content_version = "e".repeat(64),
            3 => bad.byte_offset = 1,
            4 => bad.next_byte_offset -= 1,
            5 => bad.total_byte_length += 1,
            6 => bad.fragment.clear(),
            7 => bad.cached = true,
            _ => bad.eof = false,
        }
        let mut assembler = ManifestAssembler::new(&describe).unwrap();
        assert_eq!(assembler.push(bad), Err(CacheError::Integrity));
        assert_eq!(assembler.offset(), 0);
    }
    let mut assembler = ManifestAssembler::new(&describe).unwrap();
    assembler.push(fragment(&describe, &bytes, 0)).unwrap();
    assert_eq!(
        assembler.push(fragment(&describe, &bytes, 0)),
        Err(CacheError::Integrity)
    );
}

#[test]
fn original_utf8_fragment_and_manifest_limits_are_preserved_without_short_chunks() {
    let (mut describe, bytes) = fixture();
    let mut manifest: Value = serde_json::from_str(&bytes).unwrap();
    manifest["character"]["padding"] = json!("\u{754c}".repeat(10_000));
    let bytes = serde_json::to_string(&manifest).unwrap();
    describe.total_byte_length = bytes.len();
    let assets = assemble(&describe, &bytes);
    assert_eq!(assets.asset(&"3".repeat(32)).unwrap().byte_length, 100);
    let mut assembler = ManifestAssembler::new(&describe).unwrap();
    let mut too_short = fragment(&describe, &bytes, 0);
    too_short.fragment = bytes[..1].into();
    too_short.next_byte_offset = 1;
    assert_eq!(assembler.push(too_short), Err(CacheError::Integrity));
    describe.total_byte_length = MANIFEST_MAX_BYTES + 1;
    assert_eq!(
        describe.validate(&describe.member_id),
        Err(CacheError::Integrity)
    );
}

#[test]
fn catalogue_never_reuses_uncovered_owner_member_or_person_as_authority() {
    let (describe, bytes) = fixture();
    let assets = assemble(&describe, &bytes);
    let fields = serde_json::to_value(assets.asset(&"3".repeat(32)).unwrap()).unwrap();
    let names: BTreeSet<_> = fields
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["asset_id", "byte_length", "mime_type", "sha256"])
    );
    let catalogue = AppearanceCatalogue::new(&"a".repeat(64)).unwrap();
    let current = key(&describe);
    catalogue.insert(current.clone(), assets).unwrap();
    for change in 0..5 {
        let mut other = current.clone();
        match change {
            0 => other.source.server_public_key = "b".repeat(64),
            1 => other.requesting_member = "c".repeat(32),
            2 => other.target_member = "d".repeat(32),
            3 => other.current_person = "e".repeat(64),
            _ => other.publication_version = "f".repeat(64),
        }
        assert!(catalogue.get(&other).unwrap().is_none());
    }
    for change in 0..2 {
        let mut changed: AppearanceManifest = serde_json::from_str(&bytes).unwrap();
        if change == 0 {
            changed.character["ownerId"] = json!("f".repeat(64));
        } else {
            changed.assets[0].owner_member_id = "f".repeat(32);
        }
        assert!(matches!(
            VerifiedAssets::from_manifest(changed, &describe),
            Err(CacheError::Integrity)
        ));
    }
}

#[test]
fn catalogue_lru_is_bounded_and_conflicting_fields_cannot_replace_same_version() {
    let (describe, bytes) = fixture();
    let catalogue = AppearanceCatalogue::new(&"a".repeat(64)).unwrap();
    let first = key(&describe);
    catalogue
        .insert(first.clone(), assemble(&describe, &bytes))
        .unwrap();
    let mut changed: AppearanceManifest = serde_json::from_str(&bytes).unwrap();
    changed.assets[0].sha256 = "f".repeat(64);
    let changed = VerifiedAssets::from_manifest(changed, &describe).unwrap();
    assert!(matches!(
        catalogue.insert(first.clone(), changed),
        Err(CacheError::Integrity)
    ));
    for index in 1..=8 {
        let mut next = first.clone();
        next.publication_version = format!("{index:064x}");
        catalogue.insert(next, assemble(&describe, &bytes)).unwrap();
    }
    assert!(catalogue.get(&first).unwrap().is_none());
    let state = catalogue.state.lock().unwrap();
    assert_eq!(state.entries.len(), CATALOGUE_MAX_ENTRIES);
    assert!(state.encoded_bytes <= CATALOGUE_MAX_BYTES);
}
