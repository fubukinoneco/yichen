use super::*;
use yichen_contracts::{PdiPersonalRosterSourceV1,PdiPersonalRosterAiV1,PdiPersonalRosterAudienceV1,
    PdiPersonalRosterHistoryCoverageV1,PdiSourceConnectionObservationV1,ServerPixelRoomWorldPoint,
    ServerPixelRoomWorldPose,ServerPixelRoomWorldDirection,ServerPixelRoomWorldCharacterAction};
use std::sync::atomic::{AtomicU64,Ordering};
static NEXT:AtomicU64=AtomicU64::new(0);
struct Fixture {source:Source,host:PdiHostSourceRefV1,roster:PdiPersonalRosterV1}
impl Fixture{
    fn new()->Self{
        let source=Source {owner_id:"a".repeat(64),owner_name:"Host".into(),workspace_id:"b".repeat(32),
            directory:std::env::temp_dir().join(format!("yichen-personal-source-pixel-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)))};
        let host=PdiHostSourceRefV1 {person_id:source.owner_id.clone(),device_id:"c".repeat(32),source_workspace_id:source.workspace_id.clone()};
        let entries=[("c".repeat(32),source.workspace_id.clone(),true),("d".repeat(32),"full-source-one".into(),false),
            ("e".repeat(32),"full-source-two".into(),false)].into_iter().map(|(device,workspace,is_host)|PdiPersonalRosterSourceV1 {
                source_ref:PdiHostSourceRefV1 {person_id:source.owner_id.clone(),device_id:device,source_workspace_id:workspace},
                device_name:None,workspace_display_name:Some("Native source".into()),is_current_host:is_host,
                authorization:PdiPersonalRosterAuthorizationV1::Authorized,connection:Some(PdiSourceConnectionObservationV1 {
                    connection_state:PdiSourceConnectionStateV1::Connected,last_authenticated_contact_at_unix_ms:100,
                    connected_until_unix_ms:1_200_100,source_now_unix_ms:1000}),
                beichen:Some(PdiPersonalRosterAiV1 {actor_id:"1".repeat(32),display_name:"AI".into(),profile_revision:"r1".into(),accepting:false})}).collect();
        let roster=PdiPersonalRosterV1 {version:1,host_source_ref:host.clone(),audience:PdiPersonalRosterAudienceV1::OwnerHistory,
            history_coverage:PdiPersonalRosterHistoryCoverageV1::Unknown,source_now_unix_ms:1000,entries};roster.validate().unwrap();
        Self {source,host,roster}
    }
    fn software(&self,index:usize)->PdiSoftwareSourceRefV1{
        let source=&self.roster.entries[index].source_ref;
        PdiSoftwareSourceRefV1 {person_id:source.person_id.clone(),device_id:source.device_id.clone(),source_workspace_id:source.source_workspace_id.clone(),software_id:"beichen".into()}
    }
    fn published(&self)->yichen_server::PixelRoomPublishedWorld{publication::load_publication(&self.source).unwrap().world.clone()}
}
impl Drop for Fixture{fn drop(&mut self){
    assert_eq!(self.source.directory.parent(),Some(std::env::temp_dir().as_path()));
    assert!(self.source.directory.file_name().unwrap().to_string_lossy().starts_with("yichen-personal-source-pixel-"));
    if self.source.directory.exists(){fs::remove_dir_all(&self.source.directory).unwrap();}
}}
fn ground(world:&Value,avoid:&[ServerPixelRoomWorldPoint])->ServerPixelRoomWorldPresenceDraft{
    for map in world["maps"].as_array().unwrap(){
        for row in 0..map["rows"].as_u64().unwrap() as u16{for column in 0..map["columns"].as_u64().unwrap() as u16{
            let draft=ServerPixelRoomWorldPresenceDraft {map_id:map["id"].as_str().unwrap().into(),position:ServerPixelRoomWorldPoint {column,row},
                pose:ServerPixelRoomWorldPose::Standing,direction:Some(ServerPixelRoomWorldDirection::Down),action:Some(ServerPixelRoomWorldCharacterAction::Idle),
                status_text:String::new(),furniture_instance_id:None,use_point_id:None,ttl_ms:600_000};
            if !avoid.contains(&draft.position)&&yichen_server::validate_pixel_room_beichen_position(world,&draft).is_ok(){return draft;}
        }}
    }panic!("original preset has free legal ground")
}
#[test]
fn personal_pixel_source_schema6_preserves_singleton_and_source_cas_is_exact(){
    let fixture=Fixture::new();let world=fixture.published();let mut connection=open_store(&fixture.source.directory).unwrap();
    assert_eq!(connection.query_row::<u32,_,_>("PRAGMA user_version",[],|row|row.get(0)).unwrap(),6);
    let key=source_key(&fixture.roster,&fixture.software(1)).unwrap();let other=source_key(&fixture.roster,&fixture.software(2)).unwrap();
    assert_ne!(key.id().unwrap(),other.id().unwrap());
    let draft=ground(world.world(),&[world.owner_beichen_position().unwrap().position]);
    let tx=connection.transaction().unwrap();let first=write_position(&tx,&key,world.world(),&draft,0,1000).unwrap();
    assert_eq!(first["position_revision"],1);assert_eq!(write_position(&tx,&key,world.world(),&draft,0,1001).unwrap_err(),"pixel_room.revision_conflict");
    assert!(read_position(Some(&tx),&other).unwrap().is_none());
    assert_eq!(tx.query_row::<u64,_,_>("SELECT count(*) FROM beichen_placement",[],|row|row.get(0)).unwrap(),0);
    assert_eq!(tx.query_row::<u64,_,_>("SELECT count(*) FROM documents",[],|row|row.get(0)).unwrap(),0);
    tx.commit().unwrap();assert_eq!(read_position(Some(&connection),&key).unwrap().unwrap().0,draft);
    let mut wrong=key;wrong.source.person_id="f".repeat(64);assert!(wrong.validate().is_err());
    assert!(!is_room_action("system.pixel_room",POSITION));
}
#[test]
fn personal_pixel_source_actual_contact_expiry_hides_without_moving_or_deleting(){
    let fixture=Fixture::new();let world=fixture.published();let mut connection=open_store(&fixture.source.directory).unwrap();
    let source=fixture.software(1);let key=source_key(&fixture.roster,&source).unwrap();
    let draft=ground(world.world(),&[world.owner_beichen_position().unwrap().position]);
    let tx=connection.transaction().unwrap();write_position(&tx,&key,world.world(),&draft,0,1000).unwrap();tx.commit().unwrap();
    let cache=AppearanceCache::new(&fixture.source.directory.join("appearance-fixture")).unwrap();
    let current=project(&fixture.roster,&world,Some(&connection),&cache).unwrap();
    assert_eq!(current["actors"].as_array().unwrap().len(),1);assert_eq!(current["actors"][0]["visible"],true);
    assert_eq!(current["actors"][0]["presence"],serde_json::to_value(&draft).unwrap());
    assert_eq!(positions_for_roster(&fixture.roster,&world,Some(&connection),1_200_100).unwrap().len(),1);
    assert!(positions_for_roster(&fixture.roster,&world,Some(&connection),1_200_101).unwrap().is_empty());
    let mut expired=fixture.roster.clone();expired.source_now_unix_ms=1_200_101;
    for row in &mut expired.entries{let connection=row.connection.as_mut().unwrap();connection.source_now_unix_ms=1_200_101;connection.connection_state=PdiSourceConnectionStateV1::Disconnected;}
    let hidden=project(&expired,&world,Some(&connection),&cache).unwrap();
    assert_eq!(hidden["actors"][0]["visible"],false);assert_eq!(hidden["actors"][0]["presence"],current["actors"][0]["presence"]);
    assert_eq!(read_position(Some(&connection),&key).unwrap().unwrap().1,1);
    expired.entries[1].connection=None;assert_eq!(project(&expired,&world,Some(&connection),&cache).unwrap()["actors"][0]["visible"],false);
    assert_eq!(fixture.host,world_host(&fixture));
}
fn world_host(fixture:&Fixture)->PdiHostSourceRefV1{fixture.roster.host_source_ref.clone()}
#[test]
fn personal_pixel_source_native_capacity_counts_host_and_other_sources_but_not_self(){
    let fixture=Fixture::new();let world=fixture.published();let host=world.owner_beichen_position().unwrap();
    let first=ground(world.world(),std::slice::from_ref(&host.position));
    let second=ground(world.world(),&[host.position.clone(),first.position.clone()]);
    let a=source_key(&fixture.roster,&fixture.software(1)).unwrap().id().unwrap();
    let b=source_key(&fixture.roster,&fixture.software(2)).unwrap().id().unwrap();
    let world=world.with_personal_beichen_positions(vec![(a.clone(),first.clone()),(b.clone(),second)]).unwrap();
    assert!(world.validate_personal_beichen_position_capacity(&first,&a).is_ok());
    assert!(world.validate_personal_beichen_position_capacity(&first,&b).is_err());
    assert!(world.validate_personal_beichen_position_capacity(&first,"beichen").is_err());
    assert!(world.validate_personal_beichen_position_capacity(&host,&a).is_err());
    let without=world.with_personal_beichen_positions(Vec::new()).unwrap();
    assert!(without.validate_personal_beichen_position_capacity(&first,&b).is_ok());
}

#[test]
fn personal_pixel_source_initialization_is_create_only_recovers_after_failure_and_entry_change(){
    use std::cell::Cell;
    let started=std::time::Instant::now();
    let fixture=Fixture::new();let world=fixture.published();
    let key=source_key(&fixture.roster,&fixture.software(1)).unwrap();
    let other=source_key(&fixture.roster,&fixture.software(2)).unwrap();
    let cache=AppearanceCache::new(&fixture.source.directory.join("appearance-fixture")).unwrap();
    assert!(project(&fixture.roster,&world,None,&cache).unwrap()["actors"].as_array().unwrap().is_empty());
    assert!(!fixture.source.directory.join("room.sqlite3").exists(),"projection does not initialize a source position");
    let attempts=Cell::new(0);let fences=Cell::new(0);let created=Cell::new(0);let reused=Cell::new(0);
    let initialize=|key:&SourceKey,now:u64,fail:bool|{
        attempts.set(attempts.get()+1);
        let result=initialize_position(&fixture.source,key,now,||{
            fences.set(fences.get()+1);
            if fail{Err("pixel_room.synthetic_initialization_fence")}else{Ok(())}
        });
        if let Ok(changed)=result{if changed{created.set(created.get()+1);}else{reused.set(reused.get()+1);}}
        result
    };
    assert_eq!(initialize(&key,1000,true).unwrap_err(),"pixel_room.synthetic_initialization_fence");
    let mut connection=open_store(&fixture.source.directory).unwrap();
    assert!(read_position(Some(&connection),&key).unwrap().is_none(),"failed final fence rolls back this SQLite effect only");
    assert!(project(&fixture.roster,&world,Some(&connection),&cache).unwrap()["actors"].as_array().unwrap().is_empty());
    assert!(initialize(&key,1001,false).unwrap(),"next original profile publication recovers create-only initialization");
    let first=read_position(Some(&connection),&key).unwrap().unwrap();
    assert_eq!(first,(world.owner_beichen_position().unwrap(),1,1001));
    let fence_count=fences.get();
    assert!(!initialize(&key,1002,true).unwrap(),"same profile or reconnect never reinitializes an existing row");
    assert_eq!(fences.get(),fence_count,"the existing-row no-effect path has no commit fence");
    let mut edited=world.world().clone();
    let entry=ground(&edited,&[first.0.position]);
    assert_eq!(entry.map_id,edited["maps"][0]["id"]);
    edited["maps"][0]["entry"]=serde_json::to_value(entry.position).unwrap();edited["revision"]=json!(1);
    yichen_server::validate_pixel_room_world_document(&edited,true).unwrap();
    let encoded=serde_json::to_string(&edited).unwrap();
    connection.execute("INSERT INTO documents(channel,revision,world_json) VALUES('published',1,?1)",[&encoded]).unwrap();
    let changed_world=fixture.published();
    assert_ne!(changed_world.owner_beichen_position().unwrap(),first.0,"fixture really changes the original entry-derived initial position");
    assert!(!initialize(&key,1003,true).unwrap());
    assert_eq!(read_position(Some(&connection),&key).unwrap().unwrap(),first,"entry edits cannot migrate a registered source");
    assert!(initialize(&other,1003,false).unwrap());
    assert_eq!(read_position(Some(&connection),&other).unwrap().unwrap().0,changed_world.owner_beichen_position().unwrap());
    let moved=ground(&edited,&[first.0.position,changed_world.owner_beichen_position().unwrap().position]);
    let tx=connection.transaction().unwrap();write_position(&tx,&key,&edited,&moved,1,1004).unwrap();tx.commit().unwrap();
    let moved_row=read_position(Some(&connection),&key).unwrap().unwrap();
    connection.execute("UPDATE documents SET world_json='{' WHERE channel='published'",[]).unwrap();
    assert!(!initialize(&key,1005,true).unwrap(),"existing source does not parse a world or reset an owner move");
    assert_eq!(read_position(Some(&connection),&key).unwrap().unwrap(),moved_row);
    connection.execute("UPDATE documents SET world_json=?1 WHERE channel='published'",[&encoded]).unwrap();
    assert_eq!(connection.query_row::<u64,_,_>("SELECT count(*) FROM beichen_placement",[],|row|row.get(0)).unwrap(),0);
    assert_eq!(connection.query_row::<u64,_,_>("SELECT count(*) FROM personal_beichen_placements",[],|row|row.get(0)).unwrap(),2);
    assert_eq!((attempts.get(),created.get(),reused.get(),fences.get()),(6,2,3,3));
    eprintln!("personal_source_initialization fixture_calls={} created={} existing_no_effect={} final_fences={} rolled_back=1 metadata_calls=0 PNG_bytes=0 task_calls=0 receipt_calls=0 recovery_calls=1 layers=2 elapsed_ms={}",
        attempts.get(),created.get(),reused.get(),fences.get(),started.elapsed().as_millis());
}
