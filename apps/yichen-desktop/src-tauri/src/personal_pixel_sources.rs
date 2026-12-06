//! Host-owned placement and read projection of its authenticated Personal AI
//! sources. This extends the original room, not member identity or a new world.
use super::*;
use std::sync::Arc;
use crate::auth::AuthenticatedInterconnectScope;
use crate::pixel_ai_appearance_cache::AppearanceCache;
use yichen_contracts::{PdiHostSourceRefV1,PdiSoftwareSourceRefV1,PdiPersonalRosterV1,
    PdiPersonalRosterAuthorizationV1,PdiSourceConnectionStateV1,ServerPixelRoomWorldPresenceDraft};
#[path = "personal_pixel_appearance_projection.rs"]
mod appearance_projection;
pub(crate) use appearance_projection::{PersonalAppearanceProjectionSource,PersonalAppearanceProjectionProvider,
    personal_appearance_projection_provider,is_personal_appearance_read,PersonalAppearanceAssetRead,PersonalAppearanceSourceRead,
    PERSONAL_DESCRIBE,PERSONAL_MANIFEST_READ,PERSONAL_ASSET_READ};

const PROJECTION:&str="pixel_room.personal_sources";
const POSITION:&str="pixel_room.personal_beichen_position_command";
pub(crate) const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=6;
const SCHEMA:&str="CREATE TABLE personal_beichen_placements(
    host_person TEXT NOT NULL CHECK(length(host_person)=64),host_device TEXT NOT NULL CHECK(length(host_device)=32),
    host_workspace TEXT NOT NULL CHECK(length(CAST(host_workspace AS BLOB)) BETWEEN 1 AND 512),
    source_person TEXT NOT NULL CHECK(length(source_person)=64),source_device TEXT NOT NULL CHECK(length(source_device)=32),
    source_workspace TEXT NOT NULL CHECK(length(CAST(source_workspace AS BLOB)) BETWEEN 1 AND 512),
    software TEXT NOT NULL CHECK(software='beichen'),actor TEXT NOT NULL CHECK(length(actor)=32),
    presence_json TEXT NOT NULL CHECK(length(CAST(presence_json AS BLOB))<=4096),
    revision INTEGER NOT NULL CHECK(revision>0),updated_ms INTEGER NOT NULL CHECK(updated_ms>0),
    PRIMARY KEY(host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor));
    PRAGMA user_version=6;";

pub(super) fn upgrade(connection:&Connection)->Result<(),&'static str>{
    match connection.query_row("PRAGMA user_version",[],|row|row.get::<_,u32>(0)).map_err(db_error)?{
        5=>connection.execute_batch(&format!("BEGIN IMMEDIATE;{SCHEMA}COMMIT;")).map_err(db_error),
        6=>Ok(()),_=>Err("pixel_room.future_version"),
    }
}
pub(super) fn is_native_action(action:&str)->bool{matches!(action,PROJECTION|POSITION)||is_personal_appearance_read(action)}

#[derive(Clone,Debug,PartialEq,Eq)]
struct SourceKey {host:PdiHostSourceRefV1,source:PdiSoftwareSourceRefV1,actor:String}
impl SourceKey{
    fn validate(&self)->Result<(),&'static str>{
        self.host.validate().map_err(|_|"pixel_room.source_owner_mismatch")?;
        self.source.validate().map_err(|_|"pixel_room.source_owner_mismatch")?;lower_hex(&self.actor,32)?;
        if self.host.person_id!=self.source.person_id||self.host.device_id==self.source.device_id
            &&self.host.source_workspace_id==self.source.source_workspace_id{return Err("pixel_room.source_owner_mismatch");}Ok(())
    }
    fn id(&self)->Result<String,&'static str>{
        self.validate()?;let bytes=serde_json::to_vec(&("personal-pixel-source.v1",&self.host,&self.source,&self.actor)).map_err(|_|"pixel_room.invalid_payload")?;
        Ok(format!("beichen:pdi-{:x}",Sha256::digest(bytes)))
    }
}
fn source_key(roster:&PdiPersonalRosterV1,source:&PdiSoftwareSourceRefV1)->Result<SourceKey,&'static str>{
    roster.validate().map_err(|_|"pixel_room.source_owner_mismatch")?;source.validate().map_err(|_|"pixel_room.source_owner_mismatch")?;
    let entry=roster.entries.iter().find(|entry|entry.source_ref.person_id==source.person_id&&entry.source_ref.device_id==source.device_id
        &&entry.source_ref.source_workspace_id==source.source_workspace_id&&!entry.is_current_host
        &&entry.authorization==PdiPersonalRosterAuthorizationV1::Authorized).ok_or("pixel_room.source_owner_mismatch")?;
    let key=SourceKey {host:roster.host_source_ref.clone(),source:source.clone(),actor:entry.beichen.as_ref().ok_or("pixel_room.source_unavailable")?.actor_id.clone()};
    key.validate()?;Ok(key)
}
fn source_for_scope(scope:&AuthenticatedInterconnectScope)->Source {Source {owner_id:scope.native.owner_person_id.clone(),owner_name:scope.native.display_name.clone(),
    workspace_id:scope.native.personal_workspace_id.clone(),directory:scope.profile.paths().personal_workspace_directory().join("pixel-room")}}
fn roster(app:&AppHandle,scope:&AuthenticatedInterconnectScope)->Result<PdiPersonalRosterV1,&'static str>{
    crate::interconnect_runtime::pdi::native_personal_roster(app,scope).map_err(|(code,_)|code)
}

/// Called only after the original authenticated profile transaction commits.
/// Its registered actor is a store result, never a wire-selected actor grant.
pub(crate) fn initialize_personal_source_position(
    app:&AppHandle,scope:&AuthenticatedInterconnectScope,
    authority:&crate::personal_device_trust_runtime::AuthenticatedPersonalAuthority,
    registered:&yichen_server::PersonalConversationProfileRegistered,now:u64,
)->Result<(),&'static str>{
    if !registered.registered||now==0||authority.person_id()!=scope.native.owner_person_id
        ||registered.source_device_id!=authority.device_id()||registered.source_workspace_id!=authority.source_workspace_id(){
        return Err("pixel_room.source_owner_mismatch");
    }
    lower_hex(&registered.actor_id,32)?;
    let host=PdiHostSourceRefV1 {person_id:scope.native.owner_person_id.clone(),device_id:scope.native.device_id.clone(),
        source_workspace_id:scope.native.personal_workspace_id.clone()};
    let source_ref=PdiSoftwareSourceRefV1 {person_id:authority.person_id().into(),device_id:authority.device_id().into(),
        source_workspace_id:authority.source_workspace_id().into(),software_id:"beichen".into()};
    if host.device_id==source_ref.device_id&&host.source_workspace_id==source_ref.source_workspace_id{return Ok(());}
    let key=SourceKey {host,source:source_ref,actor:registered.actor_id.clone()};key.validate()?;
    let source=source_for_scope(scope);
    {
        let connection=publication::existing_published_store(&source.directory)?;
        if read_position(connection.as_ref(),&key)?.is_some(){return Ok(());}
    }
    let identity=app.state::<DesktopIdentityState>();identity.check_interconnect_scope(scope)?;
    let runtime=app.state::<crate::interconnect_runtime::DesktopInterconnectState>();
    let trust=runtime.source_projection_trust();
    let prepared=trust.prepare_source_projection_read(&scope.profile,&key.host,&key.source)?;
    initialize_position(&source,&key,now,||{
        let native=identity.enter_interconnect_commit(scope)?;
        let source=trust.enter_source_projection_read(&prepared)?;
        Ok((native,source))
    }).map(|_|())
}

fn initialize_position<G>(source:&Source,key:&SourceKey,now:u64,commit_fence:impl FnOnce()->Result<G,&'static str>)
    ->Result<bool,&'static str>{
    key.validate()?;if now==0{return Err("pixel_room.invalid_payload");}
    if key.host.person_id!=source.owner_id||key.host.source_workspace_id!=source.workspace_id{return Err("pixel_room.source_owner_mismatch");}
    let mut connection=open_store(&source.directory)?;
    let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|"pixel_room.storage_busy")?;
    // The preceding read is only a fast path; this transaction owns creation.
    if read_position(Some(&tx),key)?.is_some(){return Ok(false);}
    let (world,revision)=load_world(&tx,source,"published")?;
    let published=yichen_server::PixelRoomPublishedWorld::new(&source.owner_id,&source.workspace_id,revision,
        serde_json::to_string(&world).map_err(|_|"pixel_room.storage_corrupt")?).map_err(|_|"pixel_room.storage_corrupt")?;
    let presence=published.owner_beichen_position().map_err(|_|"pixel_room.beichen_target_invalid")?;
    yichen_server::validate_pixel_room_beichen_position(&world,&presence).map_err(|_|"pixel_room.beichen_target_invalid")?;
    let count:usize=tx.query_row("SELECT count(*) FROM personal_beichen_placements",[],|row|row.get(0)).map_err(db_error)?;
    if count>=yichen_contracts::PDI_PERSONAL_ROSTER_MAX_ENTRIES{return Err("pixel_room.source_limit");}
    let changed=tx.execute("INSERT INTO personal_beichen_placements(host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor,presence_json,revision,updated_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10) ON CONFLICT(host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor) DO NOTHING",
        params![key.host.person_id,key.host.device_id,key.host.source_workspace_id,key.source.person_id,key.source.device_id,key.source.source_workspace_id,key.source.software_id,
            key.actor,serde_json::to_string(&presence).map_err(|_|"pixel_room.invalid_payload")?,sql_number(now)?]).map_err(db_error)?;
    if changed==0{return Ok(false);}
    let _guard=commit_fence()?;
    tx.commit().map_err(|_|"pixel_room.beichen_command_outcome_unknown")?;
    Ok(true)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {mutation_id:String,source_ref:PdiSoftwareSourceRefV1,expected_position_revision:u64,expected_world_revision:u64,
    presence:ServerPixelRoomWorldPresenceDraft}

pub(super) fn invoke_native(app:&AppHandle,scope:&AuthenticatedInterconnectScope,request:&WorkspaceRemoteCapabilityInvokeRequest,now:u64)
    ->Result<(WorkspaceRemoteCapabilityInvokeResult,Option<IdempotencyResultOrigin>),&'static str>{
    request.validate().map_err(|_|"remote.capability_request_invalid")?;
    if request.content_id!="system.pixel_room"||now==0{return Err("pixel_room.owner_mismatch");}
    let identity=app.state::<DesktopIdentityState>();identity.check_interconnect_scope(scope)?;
    if request.workspace_id!=scope.native.personal_workspace_id{
        if !is_personal_appearance_read(&request.action)||request.effect!=RemoteRequestEffect::ReadOnly||request.idempotency_key.is_some(){return Err("pixel_room.local_owner_required");}
        let data=appearance_projection::read_native_peer(app,scope,&request.workspace_id,&request.action,&request.arguments)?;
        return Ok((WorkspaceRemoteCapabilityInvokeResult {content_id:request.content_id.clone(),action:request.action.clone(),data},None));
    }
    let (data,origin)=match request.action.as_str(){
        operation if is_personal_appearance_read(operation)&&request.effect==RemoteRequestEffect::ReadOnly&&request.idempotency_key.is_none()=>{
            (appearance_projection::read_native_owner(app,scope,operation,&request.arguments)?,None)
        }
        PROJECTION if request.effect==RemoteRequestEffect::ReadOnly&&request.idempotency_key.is_none()
            &&request.arguments.as_object().is_some_and(|value|value.is_empty())=>(read_projection(app,scope)?,None),
        POSITION if request.effect==RemoteRequestEffect::Mutation=>{
            let input:Position=decode(&request.arguments)?;lower_hex(&input.mutation_id,32)?;
            let roster=roster(app,scope)?;
            let key=source_key(&roster,&input.source_ref)?;
            let runtime=app.state::<crate::interconnect_runtime::DesktopInterconnectState>();
            let trust=runtime.source_projection_trust();
            let prepared=trust.prepare_source_projection_read(&scope.profile,&key.host,&key.source)?;
            let source=source_for_scope(scope);
            let published=publication::load_publication(&source)?;
            let reservation=reservation_world(app,scope,&published.world)?;
            let actor=key.id()?;
            let replay=||{
                let connection=publication::existing_published_store(&source.directory)?;
                let (mutation,fingerprint)=mutation_identity(request)?;
                let result=connection.as_ref().map(|connection|mutation_replay(connection,mutation,&fingerprint,Some(now)))
                    .transpose()?.flatten();
                if result.is_some(){
                    let _native=identity.enter_interconnect_commit(scope)?;
                    let _source=trust.enter_source_projection_read(&prepared)?;
                    return Ok(result.map(|data|(data,Some(IdempotencyResultOrigin::Reused))));
                }
                Ok(None)
            };
            crate::local_server_capability::with_personal_beichen_position_reservation(app,&reservation,&input.mutation_id,input.presence.clone(),&actor,replay,||{
                let mut connection=open_store(&source.directory)?;
                let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|"pixel_room.storage_busy")?;
                let (mutation,fingerprint)=mutation_identity(request)?;
                if let Some(result)=mutation_replay(&tx,mutation,&fingerprint,Some(now))?{
                    let _native=identity.enter_interconnect_commit(scope)?;
                    let _source=trust.enter_source_projection_read(&prepared)?;
                    return Ok((result,Some(IdempotencyResultOrigin::Reused)));
                }
                let (world,revision)=load_world(&tx,&source,"published")?;
                if revision!=input.expected_world_revision{return Err("pixel_room.revision_conflict");}
                let capacity=yichen_server::PixelRoomPublishedWorld::new(&source.owner_id,&source.workspace_id,revision,
                    serde_json::to_string(&world).map_err(|_|"pixel_room.storage_corrupt")?).map_err(|_|"pixel_room.storage_corrupt")?
                    .with_owner_beichen_position(beichen_position::stored_position(Some(&tx))?.map(|(position,_)|position));
                let positions=positions_for_roster(&roster,&capacity,Some(&tx),ipc::unix_time_ms()?)?;
                capacity.with_personal_beichen_positions(positions).map_err(|_|"pixel_room.storage_corrupt")?
                    .validate_personal_beichen_position_capacity(&input.presence,&actor).map_err(crate::remote_capability_adapter::map_pixel_room_error)?;
                let result=write_position(&tx,&key,&world,&input.presence,input.expected_position_revision,now)?;
                let count:i64=tx.query_row("SELECT count(*) FROM replays",[],|row|row.get(0)).map_err(db_error)?;
                if count>=REPLAY_LIMIT{return Err("remote.idempotency_capacity_reached");}
                tx.execute("INSERT INTO replays(mutation_id,fingerprint,result_json,expires_ms) VALUES(?1,?2,?3,?4)",
                    params![mutation,fingerprint,serde_json::to_string(&result).map_err(|_|"pixel_room.invalid_payload")?,sql_number(now.saturating_add(REPLAY_TTL_MS))?]).map_err(db_error)?;
                let _native=identity.enter_interconnect_commit(scope)?;
                let _source=trust.enter_source_projection_read(&prepared)?;
                tx.commit().map_err(|_|"pixel_room.beichen_command_outcome_unknown")?;
                Ok((result,Some(IdempotencyResultOrigin::Executed)))
            })?
        }
        _=>return Err("pixel_room.local_owner_required"),
    };
    identity.check_interconnect_scope(scope).map_err(|code|if origin.is_some(){"pixel_room.beichen_command_outcome_unknown"}else{code})?;
    Ok((WorkspaceRemoteCapabilityInvokeResult {content_id:request.content_id.clone(),action:request.action.clone(),data},origin))
}

fn read_position(connection:Option<&Connection>,key:&SourceKey)->Result<Option<(ServerPixelRoomWorldPresenceDraft,u64,u64)>,&'static str>{
    key.validate()?;let Some(connection)=connection else{return Ok(None);};
    let version:u32=connection.query_row("PRAGMA user_version",[],|row|row.get(0)).map_err(db_error)?;
    if version<6{return Ok(None);}if version!=6{return Err("pixel_room.future_version");}
    let row:Option<(String,u64,u64)>=connection.query_row("SELECT presence_json,revision,updated_ms FROM personal_beichen_placements
        WHERE host_person=?1 AND host_device=?2 AND host_workspace=?3 AND source_person=?4 AND source_device=?5 AND source_workspace=?6 AND software=?7 AND actor=?8",
        params![key.host.person_id,key.host.device_id,key.host.source_workspace_id,key.source.person_id,key.source.device_id,key.source.source_workspace_id,key.source.software_id,key.actor],
        |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional().map_err(db_error)?;
    row.map(|(encoded,revision,updated)|{
        let presence:ServerPixelRoomWorldPresenceDraft=serde_json::from_str(&encoded).map_err(|_|"pixel_room.storage_corrupt")?;
        presence.validate().map_err(|_|"pixel_room.storage_corrupt")?;
        if revision==0||updated==0||!presence.status_text.is_empty(){return Err("pixel_room.storage_corrupt");}Ok((presence,revision,updated))
    }).transpose()
}
fn write_position(tx:&Transaction<'_>,key:&SourceKey,world:&Value,presence:&ServerPixelRoomWorldPresenceDraft,expected:u64,now:u64)->Result<Value,&'static str>{
    key.validate()?;
    yichen_server::validate_pixel_room_beichen_position(world,presence).map_err(|_|"pixel_room.beichen_target_invalid")?;
    let old=read_position(Some(tx),key)?;
    if old.as_ref().map_or(0,|(_,revision,_)|*revision)!=expected{return Err("pixel_room.revision_conflict");}
    let revision=expected.checked_add(1).filter(|value|*value<=i64::MAX as u64).ok_or("pixel_room.storage_corrupt")?;
    if old.is_none(){let count:usize=tx.query_row("SELECT count(*) FROM personal_beichen_placements",[],|row|row.get(0)).map_err(db_error)?;
        if count>=yichen_contracts::PDI_PERSONAL_ROSTER_MAX_ENTRIES{return Err("pixel_room.source_limit");}}
    let mut presence=presence.clone();presence.status_text.clear();
    tx.execute("INSERT INTO personal_beichen_placements(host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor,presence_json,revision,updated_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT(host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor)
        DO UPDATE SET presence_json=excluded.presence_json,revision=excluded.revision,updated_ms=excluded.updated_ms",
        params![key.host.person_id,key.host.device_id,key.host.source_workspace_id,key.source.person_id,key.source.device_id,key.source.source_workspace_id,key.source.software_id,
            key.actor,serde_json::to_string(&presence).map_err(|_|"pixel_room.invalid_payload")?,revision,sql_number(now)?]).map_err(db_error)?;
    Ok(json!({"source_ref":key.source,"actor_id":key.actor,"position_revision":revision,"presence":presence,"updated_at_unix_ms":now}))
}

pub(crate) fn read_projection(app:&AppHandle,scope:&AuthenticatedInterconnectScope)->Result<Value,&'static str>{
    let roster=roster(app,scope)?;
    let source=source_for_scope(scope);let published=publication::load_publication(&source)?;
    let connection=publication::existing_published_store(&source.directory)?;
    let cache=crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?;
    project(&roster,&published.world,connection.as_ref(),&cache)
}
pub(super) fn reservation_world(app:&AppHandle,scope:&AuthenticatedInterconnectScope,world:&yichen_server::PixelRoomPublishedWorld)
    ->Result<yichen_server::PixelRoomPublishedWorld,&'static str>{
    // No peer request or metadata fetch: original bounded native roster proof,
    // then one read-only connection to this same Host's placement table.
    let roster=roster(app,scope)?;
    let source=source_for_scope(scope);
    let connection=publication::existing_published_store(&source.directory)?;
    let positions=positions_for_roster(&roster,world,connection.as_ref(),ipc::unix_time_ms()?)?;
    let app=app.clone();let scope=scope.clone();
    Ok(world.clone().with_personal_beichen_positions(positions).map_err(|_|"pixel_room.storage_corrupt")?
        .with_native_position_reader(Arc::new(move ||{
            // The captured roster is only a bounded liveness/selector input.
            // Under the original furniture lock refresh only native RAM and
            // this original Host's store; never peer/trust/manifest I/O.
            {let identity=app.state::<DesktopIdentityState>();let _scope=identity.enter_interconnect_commit(&scope)?;}
            let current=publication::load_publication(&source)?;
            let connection=publication::existing_published_store(&source.directory)?;
            let positions=positions_for_roster(&roster,&current.world,connection.as_ref(),ipc::unix_time_ms()?)?;
            current.world.clone().with_personal_beichen_positions(positions).map_err(|_|"pixel_room.storage_corrupt")
        })))
}
pub(super) fn positions_for_roster(roster:&PdiPersonalRosterV1,world:&yichen_server::PixelRoomPublishedWorld,connection:Option<&Connection>,now:u64)
    ->Result<Vec<(String,ServerPixelRoomWorldPresenceDraft)>,&'static str>{
    roster.validate().map_err(|_|"pixel_room.source_owner_mismatch")?;
    if roster.host_source_ref.person_id!=world.owner_person_id()||roster.host_source_ref.source_workspace_id!=world.personal_workspace_id(){return Err("pixel_room.source_owner_mismatch");}
    let mut positions=Vec::new();
    for row in &roster.entries{
        if row.is_current_host||row.authorization!=PdiPersonalRosterAuthorizationV1::Authorized||row.beichen.is_none()
            ||!row.connection.as_ref().is_some_and(|connection|connection.connection_state==PdiSourceConnectionStateV1::Connected&&now<=connection.connected_until_unix_ms){continue;}
        let source=PdiSoftwareSourceRefV1 {person_id:row.source_ref.person_id.clone(),device_id:row.source_ref.device_id.clone(),
            source_workspace_id:row.source_ref.source_workspace_id.clone(),software_id:"beichen".into()};
        let key=source_key(roster,&source)?;
        let Some((presence,_,_))=read_position(connection,&key)? else{continue;};
        if yichen_server::validate_pixel_room_beichen_position(world.world(),&presence).is_ok(){positions.push((key.id()?,presence));}
    }Ok(positions)
}
fn project(roster:&PdiPersonalRosterV1,world:&yichen_server::PixelRoomPublishedWorld,connection:Option<&Connection>,cache:&AppearanceCache)->Result<Value,&'static str>{
    roster.validate().map_err(|_|"pixel_room.source_owner_mismatch")?;
    if roster.host_source_ref.person_id!=world.owner_person_id()||roster.host_source_ref.source_workspace_id!=world.personal_workspace_id(){return Err("pixel_room.source_owner_mismatch");}
    let mut actors=Vec::new();
    for entry in &roster.entries{
        if entry.is_current_host||entry.authorization!=PdiPersonalRosterAuthorizationV1::Authorized||entry.beichen.is_none(){continue;}
        let source=PdiSoftwareSourceRefV1 {person_id:entry.source_ref.person_id.clone(),device_id:entry.source_ref.device_id.clone(),
            source_workspace_id:entry.source_ref.source_workspace_id.clone(),software_id:"beichen".into()};
        let key=source_key(roster,&source)?;
        // A failed post-profile initialization is recovered by the original
        // profile publisher, not fabricated or repaired by this read path.
        let Some((presence,revision,updated))=read_position(connection,&key)? else{continue;};
        // Stored invalid geometry is not silently moved into another room.
        let valid_position=yichen_server::validate_pixel_room_beichen_position(world.world(),&presence).is_ok();
        let connected=entry.connection.as_ref().is_some_and(|connection|connection.connection_state==PdiSourceConnectionStateV1::Connected);
        let manifest=cache.active_personal_manifest(&roster.host_source_ref,&source)?;
        actors.push(json!({"id":key.id()?,"actor_id":key.actor,"source_ref":source,"display_name":entry.beichen.as_ref().unwrap().display_name,
            "workspace_display_name":entry.workspace_display_name,"connection":entry.connection,"visible":connected&&valid_position,
            "presence":presence,"position_revision":revision,"updated_at_unix_ms":updated,
            "appearance_version":manifest.as_ref().map(|manifest|manifest.content_version.as_str())}));
    }
    let value=json!({"version":1,"host_source_ref":roster.host_source_ref,"world_revision":world.revision(),
        "source_now_unix_ms":roster.source_now_unix_ms,"actors":actors});
    if serde_json::to_vec(&value).map_err(|_|"pixel_room.invalid_payload")?.len()>yichen_contracts::REMOTE_CONTROL_MAX_FRAME_BYTES-4096{return Err("remote.response_too_large");}
    Ok(value)
}

pub(crate) type PersonalPixelProjectionProvider=Arc<dyn Fn(&str)->Result<Value,&'static str>+Send+Sync>;
pub(crate) fn personal_pixel_projection_provider(app:AppHandle)->PersonalPixelProjectionProvider{
    Arc::new(move |owner|{
        let identity=app.state::<DesktopIdentityState>();let scope=identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        if scope.native.owner_person_id!=owner{return Err("pixel_room.source_owner_mismatch");}
        let runtime=app.state::<crate::interconnect_runtime::DesktopInterconnectState>();
        let publication=crate::interconnect_runtime::pdi::enter_server_pdi_projection(&runtime)?;
        if !crate::interconnect_runtime::pdi::server_pdi_projection_exposed_unfenced(&app,&scope,&publication)?{
            return Ok(json!({"actors":[]}));
        }
        let result=read_projection(&app,&scope)?;identity.check_interconnect_scope(&scope)?;Ok(result)
    })
}

#[cfg(test)]
#[path="personal_pixel_sources_tests.rs"]
mod tests;
