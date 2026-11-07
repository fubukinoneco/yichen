use super::*;

#[test]
fn map_owner_domains_are_disjoint_and_no_role_or_person_alias_grants_member_access() {
    let fixture = Fixture::new();
    let native = default_world(&fixture.source).unwrap()["maps"][0].clone();
    assert!(matches!(identity::RoomMapOwner::parse(&native).unwrap(), identity::RoomMapOwner::NativePerson(_)));
    assert_eq!(identity::require_member_map(&native, &fixture.member.owner), Err("pixel_room.map_edit_denied"));
    for key in ["owner".into(), "admin".into(), "member:broken:pair".into(), format!("member:{}:{}:extra", "c".repeat(32), "d".repeat(32))] {
        let mut invalid = native.clone();
        invalid["ownership"]["ownerId"] = json!(key);
        assert_eq!(identity::RoomMapOwner::parse(&invalid).err(), Some("pixel_room.owner_mismatch"));
    }
    let mut owned = native.clone();
    owned["ownership"]["ownerId"] = json!(fixture.member.owner.map_owner_key());
    assert!(matches!(identity::RoomMapOwner::parse(&owned).unwrap(), identity::RoomMapOwner::ServerMember(_)));
    assert_eq!(identity::require_member_map(&owned, &fixture.member.owner), Ok(()));
    assert_eq!(identity::require_member_map(&owned, &member('e', 'd', "Same member id, other workspace").owner), Err("pixel_room.map_edit_denied"));
    owned["ownership"] = json!({"kind":"public"});
    assert_eq!(identity::require_member_map(&owned, &member('e', 'f', "Other").owner), Ok(()));
}

#[test]
fn missing_spaces_preserve_native_layout_draft_and_one_member_across_devices() {
    let mut fixture = Fixture::new();
    let mut draft = default_world(&fixture.source).unwrap();
    draft["name"] = json!("Unpublished owner design");
    draft["revision"] = json!(7);
    fixture.save("draft", &draft);
    let initial = default_world(&fixture.source).unwrap();
    let first = fixture.initialize();
    assert_eq!(first["changed"], true);
    assert_eq!(fixture.world()["maps"].as_array().unwrap().len(), 6);
    assert_eq!(&fixture.world()["maps"].as_array().unwrap()[..4], initial["maps"].as_array().unwrap());
    assert_eq!(load_world(&fixture.connection, &fixture.source, "draft").unwrap().0, draft);
    assert_eq!(fixture.initialize()["changed"], false);
    assert_eq!(fixture.world()["revision"], 1);
    let same_account = member('c', 'd', "New device display");
    let next = store::initialize(&mut fixture.connection, &fixture.source, &same_account, || Ok(())).unwrap();
    assert_eq!(next["member_map_id"], first["member_map_id"]);
    assert_eq!(next["changed"], false);
    let another_workspace = member('e', 'd', "Other workspace");
    let next = store::initialize(&mut fixture.connection, &fixture.source, &another_workspace, || Ok(())).unwrap();
    assert_ne!(next["member_map_id"], first["member_map_id"]);
    assert_eq!(fixture.world()["maps"].as_array().unwrap().len(), 7);
    identity::require_published_source(&fixture.source, &fixture.world()).unwrap();
}

#[test]
fn capacity_and_native_guard_failure_do_not_write_rooms_drafts_or_claim_login_failure() {
    let mut fixture = Fixture::new();
    let mut full = default_world(&fixture.source).unwrap();
    while full["maps"].as_array().unwrap().len() < 32 {
        let mut extra = full["maps"][0].clone();
        extra["id"] = json!(format!("owner-extra-{}", full["maps"].as_array().unwrap().len()));
        full["maps"].as_array_mut().unwrap().push(extra);
    }
    fixture.save("published", &full);
    assert_eq!(store::initialize(&mut fixture.connection, &fixture.source, &fixture.member, || Ok(())).err(), Some("pixel_room.space_capacity_reached"));
    assert_eq!(fixture.world(), full);
    let mut empty = Fixture::new();
    assert_eq!(store::initialize(&mut empty.connection, &empty.source, &empty.member, || Err::<(), _>("identity.scope_changed")).err(), Some("identity.scope_changed"));
    assert_eq!(empty.connection.query_row::<i64,_,_>("SELECT count(*) FROM documents", [], |row| row.get(0)).unwrap(), 0);
}
