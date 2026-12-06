use super::*;

#[test]
fn current_map_ownership_is_authority_and_single_map_patch_cannot_replace_owner_or_other_map() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let current = fixture.world();
    let mut own = fixture.own_map();
    own["name"] = json!("My edited room");
    let changed = patch::apply(&current, own["id"].as_str().unwrap(), &fixture.member.owner, "Member A", simple_patch(own.clone())).unwrap();
    assert_eq!(map(&changed, own["id"].as_str().unwrap()), &own);
    assert_eq!(&changed["maps"].as_array().unwrap()[..4], &current["maps"].as_array().unwrap()[..4]);
    let other = member('c', 'e', "Other");
    assert_eq!(patch::apply(&current, own["id"].as_str().unwrap(), &other.owner, "Other", simple_patch(own.clone())).err(), Some("pixel_room.map_edit_denied"));
    let mut impersonating = own.clone();
    impersonating["ownership"]["ownerId"] = json!(fixture.source.owner_id);
    assert_eq!(patch::apply(&current, own["id"].as_str().unwrap(), &fixture.member.owner, "Member A", simple_patch(impersonating)).err(), Some("pixel_room.map_identity_changed"));
    let mut public = map(&current, "shared-public").clone();
    public["name"] = json!("All members edit public");
    patch::apply(&current, "shared-public", &other.owner, "Other", simple_patch(public)).unwrap();
}

#[test]
fn new_definition_versions_enable_design_without_mutating_definitions_shared_with_other_maps() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let current = fixture.world();
    let mut own = fixture.own_map();
    let mut tile = current["tileDefinitions"][0].clone();
    tile["id"] = json!("member-designed-ground");
    tile["name"] = json!("My ground design");
    own["tiles"][0]["definitionId"] = tile["id"].clone();
    let mut furniture = current["furnitureDefinitions"][0].clone();
    furniture["version"] = json!(2);
    furniture["name"] = json!("Revised bookshelf");
    let mut instance = original_furniture(&current);
    instance["definitionVersion"] = json!(2);
    own["furniture"] = json!([instance]);
    let changed = patch::apply(&current, own["id"].as_str().unwrap(), &fixture.member.owner, "Member A", patch::MapPatch {
        map: own.clone(), added_tile_definitions: vec![tile], added_furniture_definitions: vec![furniture],
    }).unwrap();
    assert_eq!(changed["furnitureDefinitions"][0], current["furnitureDefinitions"][0]);
    assert_eq!(changed["maps"][0], current["maps"][0]);
    let mut in_place = current["tileDefinitions"][0].clone();
    in_place["name"] = json!("Tampered shared ground");
    assert_eq!(patch::apply(&current, own["id"].as_str().unwrap(), &fixture.member.owner, "Member A", patch::MapPatch {
        map: fixture.own_map(), added_tile_definitions: vec![in_place], added_furniture_definitions: vec![],
    }).err(), Some("pixel_room.definition_conflict"));
    let mut unreferenced = current["tileDefinitions"][0].clone();
    unreferenced["id"] = json!("unreferenced");
    assert_eq!(patch::apply(&current, own["id"].as_str().unwrap(), &fixture.member.owner, "Member A", patch::MapPatch {
        map: fixture.own_map(), added_tile_definitions: vec![unreferenced], added_furniture_definitions: vec![],
    }).err(), Some("pixel_room.definition_unreferenced"));
}

#[test]
fn foreign_content_and_uncertified_new_asset_bytes_cannot_be_smuggled_through_map_design() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let mut current = fixture.world();
    let mut instance = original_furniture(&current);
    instance["content"] = json!([{"id":"foreign-note","authorId":"e".repeat(32),"authorName":"Other",
        "createdAt":"2026-10-08T00:00:00.000Z","content":{"kind":"text","text":"Keep this"}}]);
    let id = fixture.member.owner.room_id();
    current["maps"].as_array_mut().unwrap().iter_mut().find(|map| map["id"] == id).unwrap()["furniture"] = json!([instance]);
    let mut wanted = map(&current, &id).clone();
    wanted["furniture"] = json!([]);
    assert_eq!(patch::apply(&current, &id, &fixture.member.owner, "Member A", simple_patch(wanted)).err(), Some("pixel_room.content_forbidden"));
    let mut tile = current["tileDefinitions"][0].clone();
    tile["id"] = json!("raw-private-asset");
    tile["image"] = json!({"kind":"asset","assetRef":"f".repeat(32),"width":24,"height":24});
    let mut wanted = map(&current, &id).clone();
    wanted["tiles"][0]["definitionId"] = tile["id"].clone();
    assert_eq!(patch::apply(&current, &id, &fixture.member.owner, "Member A", patch::MapPatch {
        map: wanted, added_tile_definitions: vec![tile], added_furniture_definitions: vec![],
    }).err(), Some("pixel_room.asset_reference_forbidden"));
}
