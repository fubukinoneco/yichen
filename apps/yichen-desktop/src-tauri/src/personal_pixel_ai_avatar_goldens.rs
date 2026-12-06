use super::*;
use yichen_server::{ServerPixelRoomErrorKind, compute_pixel_ai_appearance_version};

fn metadata(appearance: &NativePixelAiAppearance) -> Vec<ServerPixelRoomAssetMetadata> {
    metadata_for_owner(appearance, &"e".repeat(32))
}

fn metadata_for_owner(
    appearance: &NativePixelAiAppearance,
    owner: &str,
) -> Vec<ServerPixelRoomAssetMetadata> {
    appearance
        .assets
        .keys()
        .map(|id| {
            appearance
                .describe_asset(id, owner)
                .expect("original native asset metadata")
        })
        .collect()
}

fn accepted(
    id: &str,
    appearance: &NativePixelAiAppearance,
    assets: &[ServerPixelRoomAssetMetadata],
) -> Value {
    let version = compute_pixel_ai_appearance_version(&appearance.character, assets)
        .expect("original appearance version algorithm");
    assert_eq!(version, appearance.content_version);
    let mut canonical = appearance.character.clone();
    canonical
        .as_object_mut()
        .expect("native character")
        .remove("ownerId");
    json!({
        "id": id,
        "character": appearance.character,
        "canonical_character_json": serde_json::to_string(&canonical).expect("native JSON encoding"),
        "assets": assets,
        "content_version": version,
    })
}

fn rejected_version(
    id: &str,
    character: Value,
    assets: Vec<ServerPixelRoomAssetMetadata>,
) -> Value {
    let error = compute_pixel_ai_appearance_version(&character, &assets)
        .expect_err("original algorithm must reject this input");
    assert_eq!(error.kind(), ServerPixelRoomErrorKind::InvalidInput);
    json!({"id":id, "validator":"compute_pixel_ai_appearance_version", "character":character,
        "assets":assets, "error_kind":format!("{:?}", error.kind())})
}

fn rejected_native(id: &str, source: &Source, character: Value) -> Value {
    let error = validate_character(source, &character)
        .expect_err("native character validation must reject");
    json!({"id":id, "validator":"validate_character", "character":character, "error_code":error})
}

fn png_delta(
    before: &[ServerPixelRoomAssetMetadata],
    after: &[ServerPixelRoomAssetMetadata],
) -> Value {
    let before: BTreeSet<_> = before.iter().map(|asset| asset.sha256.clone()).collect();
    let after_hashes: BTreeSet<_> = after.iter().map(|asset| asset.sha256.clone()).collect();
    let added: Vec<_> = after_hashes.difference(&before).cloned().collect();
    let removed: Vec<_> = before.difference(&after_hashes).cloned().collect();
    let bytes: u64 = after
        .iter()
        .filter(|asset| added.contains(&asset.sha256))
        .map(|asset| asset.byte_length)
        .sum();
    json!({"added_png_sha256":added, "removed_png_sha256":removed, "new_png_bytes":bytes})
}

#[test]
fn offline_native_appearance_golden_vectors() {
    let source = Source {
        owner_id: "a".repeat(64),
        owner_name: "Synthetic owner".into(),
        workspace_id: "b".repeat(32),
        directory: std::env::temp_dir().join(format!(
            "yichen-appearance-golden-unused-{}",
            ipc::random_hex(16).unwrap()
        )),
    };
    assert!(!source.directory.exists());
    let parsed = parse_default().expect("original portable package and full PNG decoding");
    let default = default_for_source(&source).expect("original native default");
    assert_eq!(
        parsed.assets.keys().collect::<Vec<_>>(),
        default.assets.keys().collect::<Vec<_>>()
    );
    let mut parsed_character = parsed.character;
    parsed_character["ownerId"] = json!(source.owner_id);
    assert_eq!(parsed_character, default.character);
    let assets = metadata(&default);
    assert!(
        assets.len() > 1,
        "asset ordering vector needs a nontrivial closure"
    );
    for asset in &assets {
        let bytes = default.assets[&asset.asset_id]
            .default_bytes
            .as_ref()
            .expect("original PNG bytes");
        assert_eq!(asset.byte_length, bytes.len() as u64);
        assert_eq!(asset.sha256, hex::encode(Sha256::digest(bytes)));
        assert_eq!(asset.asset_id.as_str(), &asset.sha256[..32]);
    }

    let mut owner = source.clone();
    owner.owner_id = "c".repeat(64);
    owner.workspace_id = "d".repeat(32);
    let other_owner = default_for_source(&owner).expect("same original default for another owner");
    let other_owner_assets = metadata_for_owner(&other_owner, &"f".repeat(32));
    assert_eq!(default.content_version, other_owner.content_version);
    assert_ne!(
        default.character["ownerId"],
        other_owner.character["ownerId"]
    );
    assert_ne!(
        assets[0].owner_member_id,
        other_owner_assets[0].owner_member_id
    );

    // All variants still resolve the real built-in closure through the native importer.
    // No profile directory, identity material, or synthetic PNG hash is involved.
    let connection = Connection::open_in_memory().expect("isolated in-memory importer");
    let mut renamed_character = default.character.clone();
    renamed_character["name"] = json!("Native golden renamed");
    let renamed =
        build_custom(&source, &connection, renamed_character).expect("native name-only selection");
    assert_ne!(default.content_version, renamed.content_version);
    let delta = png_delta(&assets, &metadata(&renamed));
    assert_eq!(
        delta,
        json!({"added_png_sha256":[], "removed_png_sha256":[], "new_png_bytes":0})
    );

    let mut unicode_character = default.character.clone();
    unicode_character["name"] = json!("\u{5c0f}\u{8fb0} \u{00e9}");
    let unicode_nfc =
        build_custom(&source, &connection, unicode_character.clone()).expect("native Unicode name");
    unicode_character["name"] = json!("\u{5c0f}\u{8fb0} e\u{0301}");
    let unicode_nfd = build_custom(&source, &connection, unicode_character)
        .expect("native decomposed Unicode name");
    assert_ne!(
        unicode_nfc.content_version, unicode_nfd.content_version,
        "original algorithm does not normalize Unicode"
    );
    assert_eq!(
        png_delta(&metadata(&unicode_nfc), &metadata(&unicode_nfd)),
        delta
    );

    let mut fractional_character = default.character.clone();
    fractional_character["contactPoints"]["idle"]["down"] = json!({"x":0.125, "y":1.0});
    let fractional = build_custom(&source, &connection, fractional_character)
        .expect("native fractional endpoints");
    assert_ne!(default.content_version, fractional.content_version);
    let mut signed_zero_character = fractional.character.clone();
    signed_zero_character["contactPoints"]["idle"]["down"]["x"] = json!(-0.0);
    let signed_zero = build_custom(&source, &connection, signed_zero_character.clone())
        .expect("native signed zero");
    signed_zero_character["contactPoints"]["idle"]["down"]["x"] = json!(0.0);
    let positive_zero =
        build_custom(&source, &connection, signed_zero_character).expect("native positive zero");
    assert_ne!(
        signed_zero.content_version, positive_zero.content_version,
        "retain original JSON float encoding"
    );
    let mut integer_character = positive_zero.character.clone();
    integer_character["contactPoints"]["idle"]["down"] = json!({"x":0, "y":1});
    let integer =
        build_custom(&source, &connection, integer_character).expect("native integer endpoints");
    assert_ne!(
        positive_zero.content_version, integer.content_version,
        "native JSON preserves integer versus float"
    );

    let mut reversed_assets = assets.clone();
    reversed_assets.reverse();
    assert_eq!(
        compute_pixel_ai_appearance_version(&default.character, &reversed_assets).unwrap(),
        default.content_version
    );

    let mut invalid_low = default.character.clone();
    invalid_low["contactPoints"]["idle"]["down"]["x"] = json!(-0.000_001);
    let mut invalid_high = default.character.clone();
    invalid_high["contactPoints"]["idle"]["down"]["y"] = json!(1.000_000_000_000_000_2);
    let mut invalid_type = default.character.clone();
    invalid_type["contactPoints"]["idle"]["down"]["x"] = json!("0.5");
    let mut invalid_name = default.character.clone();
    invalid_name["name"] = json!("\u{3000}\u{00a0}");
    let mut duplicate_assets = reversed_assets.clone();
    duplicate_assets.push(assets[0].clone());
    let mut missing_assets = reversed_assets.clone();
    missing_assets.pop();
    let mut surplus_assets = reversed_assets.clone();
    let mut extra = assets[0].clone();
    extra.asset_id = "0".repeat(32);
    assert!(!default.assets.contains_key(&extra.asset_id));
    surplus_assets.push(extra);
    let mut wrong_mime = reversed_assets.clone();
    wrong_mime[0].mime_type = "image/jpeg".into();
    let invalid = vec![
        rejected_version("contact_below_zero", invalid_low.clone(), assets.clone()),
        rejected_version("contact_above_one", invalid_high.clone(), assets.clone()),
        rejected_version("contact_string", invalid_type.clone(), assets.clone()),
        rejected_native("native_contact_below_zero", &source, invalid_low),
        rejected_native("native_contact_above_one", &source, invalid_high),
        rejected_native("native_contact_string", &source, invalid_type),
        rejected_native("native_blank_unicode_name", &source, invalid_name),
        rejected_version(
            "reversed_duplicate_asset",
            default.character.clone(),
            duplicate_assets,
        ),
        rejected_version(
            "reversed_missing_asset",
            default.character.clone(),
            missing_assets,
        ),
        rejected_version(
            "reversed_surplus_asset",
            default.character.clone(),
            surplus_assets,
        ),
        rejected_version("reversed_wrong_mime", default.character.clone(), wrong_mime),
    ];
    let vectors = vec![
        accepted("default_native", &default, &assets),
        accepted("owner_replaced", &other_owner, &other_owner_assets),
        accepted("name_only", &renamed, &metadata(&renamed)),
        accepted("unicode_composed", &unicode_nfc, &metadata(&unicode_nfc)),
        accepted("unicode_decomposed", &unicode_nfd, &metadata(&unicode_nfd)),
        accepted(
            "fractional_contact_points",
            &fractional,
            &metadata(&fractional),
        ),
        accepted(
            "negative_zero_contact_point",
            &signed_zero,
            &metadata(&signed_zero),
        ),
        accepted(
            "positive_zero_contact_point",
            &positive_zero,
            &metadata(&positive_zero),
        ),
        accepted("integer_contact_points", &integer, &metadata(&integer)),
        accepted("assets_reversed", &default, &reversed_assets),
    ];
    let golden = json!({
        "format":"yichen.pixel_ai_appearance.native_goldens", "version":1,
        "producer":{
            "default_package":"assets/ai-avatar/pixel-room/xiaochen/default-character.json",
            "native_parser":"personal_pixel_ai_avatar::parse_default/default_for_source/build_custom",
            "version_algorithm":"yichen_server::compute_pixel_ai_appearance_version",
            "canonical_character_json":"Original serde_json compact UTF-8 encoding after removing ownerId; no Unicode or numeric normalization.",
            "fixtures_are_synthetic":true, "profile_storage_created":false,
        },
        "accepted":vectors, "rejected":invalid,
        "relationships":{
            "equal_versions":[["default_native","owner_replaced"],["default_native","assets_reversed"]],
            "different_versions":[["default_native","name_only"],["unicode_composed","unicode_decomposed"],
                ["negative_zero_contact_point","positive_zero_contact_point"],["positive_zero_contact_point","integer_contact_points"]],
            "name_only_png_delta":delta,
        },
    });
    assert!(
        !source.directory.exists(),
        "goldens must never initialize a personal profile"
    );
    if std::env::var("YICHEN_EXPORT_NATIVE_APPEARANCE_GOLDENS").as_deref() == Ok("1") {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        let output = root.join(
            ".validation/pdi-20261017/pdi-origin-appearance-v3/appearance-native-goldens.json",
        );
        fs::create_dir_all(output.parent().unwrap())
            .expect("requested validation artifact directory");
        let mut encoded = serde_json::to_vec_pretty(&golden).expect("golden JSON");
        encoded.push(b'\n');
        fs::write(&output, encoded).expect("write requested generated goldens");
        println!("generated {}", output.display());
    }
}
