use super::*;

#[test]
fn old_native_draft_preserves_new_member_maps_public_edits_and_the_retained_candidate_base() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let base = fixture.world();
    let mut draft = base.clone();
    draft["maps"][0]["name"] = json!("New owner design");
    let mut current = base.clone();
    current["maps"].as_array_mut().unwrap().iter_mut().find(|map| map["id"] == "shared-public").unwrap()["name"] = json!("Remote public edit");
    let additional = member('c', 'e', "New member");
    current = initialize::missing_spaces(&current, &fixture.source, &additional.owner, &additional.display_name).unwrap().world;
    let merged = merge::publish(&fixture.source, &current, &draft, Some(&base)).unwrap();
    assert_eq!(merged["maps"][0]["name"], "New owner design");
    assert_eq!(map(&merged, "shared-public")["name"], "Remote public edit");
    assert_eq!(map(&merged, &additional.owner.room_id()), map(&current, &additional.owner.room_id()));
    let tx = fixture.connection.transaction().unwrap();
    store::save_base(&tx, &draft).unwrap();
    tx.commit().unwrap();
    let tx = fixture.connection.transaction().unwrap();
    let retained = store::load_base(&tx).unwrap().unwrap();
    assert_eq!(retained, draft, "baseline follows retained draft, never merged live publication");
    let repeated = merge::publish(&fixture.source, &merged, &draft, Some(&retained)).unwrap();
    assert_eq!(map(&repeated, "shared-public")["name"], "Remote public edit");
}

#[test]
fn divergent_or_legacy_unbased_shared_edits_conflict_and_do_not_replace_any_map() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let base = fixture.world();
    let mut current = base.clone();
    let mut draft = base.clone();
    current["maps"].as_array_mut().unwrap().iter_mut().find(|map| map["id"] == "shared-public").unwrap()["name"] = json!("Remote edit");
    draft["maps"].as_array_mut().unwrap().iter_mut().find(|map| map["id"] == "shared-public").unwrap()["name"] = json!("Conflicting owner edit");
    assert_eq!(merge::publish(&fixture.source, &current, &draft, Some(&base)).err(), Some("pixel_room.shared_draft_conflict"));
    assert_eq!(merge::publish(&fixture.source, &current, &draft, None).err(), Some("pixel_room.shared_draft_requires_review"));
    assert_eq!(fixture.world(), base);
    let mut aliasing = base.clone();
    aliasing["maps"][0]["ownership"]["ownerId"] = json!(fixture.member.owner.map_owner_key());
    assert_eq!(merge::publish(&fixture.source, &current, &aliasing, Some(&base)).err(), Some("pixel_room.owner_mismatch"));
}

#[test]
fn first_draft_base_requires_actual_source_revision_and_never_guesses_for_legacy_draft() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    {
        let tx = fixture.connection.transaction().unwrap();
        assert_eq!(store::capture_draft_base(&tx, &fixture.source, Some(0)), Err("pixel_room.revision_conflict"));
        assert!(store::load_base(&tx).unwrap().is_none());
    }
    {
        let tx = fixture.connection.transaction().unwrap();
        store::capture_draft_base(&tx, &fixture.source, Some(1)).unwrap();
        tx.commit().unwrap();
    }
    let mut legacy = Fixture::new();
    legacy.initialize();
    let draft = default_world(&legacy.source).unwrap();
    legacy.save("draft", &draft);
    let tx = legacy.connection.transaction().unwrap();
    store::capture_draft_base(&tx, &legacy.source, Some(1)).unwrap();
    assert!(store::load_base(&tx).unwrap().is_none());
}
