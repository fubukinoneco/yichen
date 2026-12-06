use std::sync::Arc;

use yichen_contracts::{ServerConversationGuestAiStatusPhase, ServerPixelRoomPublishedSource};

use super::*;

#[derive(Clone)]
struct NativePositionReader(Arc<dyn Fn()->Result<PixelRoomPublishedWorld,&'static str>+Send+Sync>);
impl std::fmt::Debug for NativePositionReader{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("NativePositionReader")}
}

/// An owner-local published document, never a caller-selected or PostgreSQL world archive.
#[derive(Clone, Debug)]
pub struct PixelRoomPublishedWorld {
    owner_person_id: String,
    personal_workspace_id: String,
    world: Arc<Value>,
    encoded: Arc<str>,
    revision: u64,
    asset_refs: BTreeSet<String>,
    owner_beichen_position: Option<ServerPixelRoomWorldPresenceDraft>,
    personal_beichen_positions: Vec<(String,ServerPixelRoomWorldPresenceDraft)>,
    excluded_personal_beichen: Option<String>,
    native_position_reader: Option<NativePositionReader>,
}

impl PixelRoomPublishedWorld {
    pub fn new(
        owner_person_id: &str,
        personal_workspace_id: &str,
        revision: u64,
        encoded: String,
    ) -> Result<Self, ServerPixelRoomError> {
        if !lower_hex(owner_person_id, 64)
            || !lower_hex(personal_workspace_id, 32)
            || encoded.is_empty()
            || encoded.len() > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES
        {
            return Err(ServerPixelRoomError::invalid());
        }
        let world: Value =
            serde_json::from_str(&encoded).map_err(|_| ServerPixelRoomError::corrupt())?;
        validate_world(&world, true)?;
        if world["ownerId"] != owner_person_id || world["revision"].as_u64() != Some(revision) {
            return Err(ServerPixelRoomError::corrupt());
        }
        let asset_refs = collect_world_asset_refs(&world)?;
        Ok(Self {
            owner_person_id: owner_person_id.to_owned(),
            personal_workspace_id: personal_workspace_id.to_owned(),
            world: Arc::new(world),
            encoded: Arc::from(encoded),
            revision,
            asset_refs,
            owner_beichen_position: None,
            personal_beichen_positions: Vec::new(),
            excluded_personal_beichen: None,
            native_position_reader: None,
        })
    }

    pub fn world(&self) -> &Value {
        &self.world
    }
    pub fn with_owner_beichen_position(mut self, position: Option<ServerPixelRoomWorldPresenceDraft>) -> Self {
        self.owner_beichen_position = position;
        self
    }
    pub fn owner_beichen_position(&self) -> Result<ServerPixelRoomWorldPresenceDraft, ServerPixelRoomError> {
        resolve_pixel_room_beichen_position(self.world(), self.owner_beichen_position.as_ref())
    }
    pub fn stored_owner_beichen_position(&self) -> Option<&ServerPixelRoomWorldPresenceDraft> {
        self.owner_beichen_position.as_ref()
    }
    /// Native Host projection only. These are not Server member presences or
    /// remote write selectors, and are never serialized into the world file.
    pub fn with_personal_beichen_positions(mut self,positions:Vec<(String,ServerPixelRoomWorldPresenceDraft)>)->Result<Self,ServerPixelRoomError>{
        if positions.len()>yichen_contracts::PDI_PERSONAL_ROSTER_MAX_ENTRIES{return Err(ServerPixelRoomError::invalid());}
        let mut ids=BTreeSet::new();
        for (id,position) in &positions{
            if id.is_empty()||id.len()>128||!id.is_ascii()||!ids.insert(id){return Err(ServerPixelRoomError::invalid());}
            validate_pixel_room_beichen_position(self.world(),position)?;
        }
        self.personal_beichen_positions=positions;Ok(self)
    }
    pub fn personal_beichen_positions(&self)->impl Iterator<Item=&(String,ServerPixelRoomWorldPresenceDraft)>{
        self.personal_beichen_positions.iter().filter(|(id,_)|self.excluded_personal_beichen.as_ref()!=Some(id))
    }
    pub fn validate_personal_beichen_position_capacity(&self,draft:&ServerPixelRoomWorldPresenceDraft,actor:&str)->Result<(),ServerPixelRoomError>{
        validate_pixel_room_beichen_position(self.world(),draft)?;
        let host=(actor!="beichen").then(||self.owner_beichen_position()).transpose()?;
        let positions=host.iter().chain(self.personal_beichen_positions().filter(|(id,_)|id!=actor).map(|(_,position)|position));
        if let Some((furniture,point))=draft.furniture_instance_id.as_ref().zip(draft.use_point_id.as_ref()){
            let map=array(self.world(),"maps",1,32)?.iter().find(|map|map["id"]==draft.map_id).ok_or_else(ServerPixelRoomError::invalid)?;
            let (_,capacity)=furniture_use_point(self.world(),map,furniture,point)?;
            let instance=array(map,"furniture",0,256)?.iter().find(|instance|instance["id"]==furniture.as_str()).ok_or_else(ServerPixelRoomError::invalid)?;
            let total=definition_for(self.world(),instance)?["capacity"].as_u64();
            let mut seats=0_u64;let mut points=0_u64;
            for position in positions{if position.map_id==draft.map_id&&position.furniture_instance_id.as_ref()==Some(furniture){
                seats+=1;if position.use_point_id.as_ref()==Some(point){points+=1;}
            }}
            if points>=capacity as u64||total.is_some_and(|limit|seats>=limit){return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::FurnitureOccupied));}
        }else if positions.into_iter().any(|position|position.map_id==draft.map_id&&position.position==draft.position){
            return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::FurnitureOccupied));
        }Ok(())
    }
    pub fn with_native_position_reader(mut self,reader:Arc<dyn Fn()->Result<Self,&'static str>+Send+Sync>)->Self{
        self.native_position_reader=Some(NativePositionReader(reader));self
    }
    pub(crate) fn refresh_native_positions(&self)->Result<Option<Self>,ServerPixelRoomError>{
        self.native_position_reader.as_ref().map(|reader|(reader.0)().map_err(|_|ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied))).transpose()
    }
    pub(crate) fn excluding_personal_beichen(mut self,id:&str)->Self{self.excluded_personal_beichen=Some(id.to_owned());self}
    pub(crate) fn preserve_personal_exclusion(mut self,source:&Self)->Self{
        self.excluded_personal_beichen=source.excluded_personal_beichen.clone();
        if source.native_position_reader.is_some(){self.native_position_reader=source.native_position_reader.clone();}self
    }
    pub fn owner_person_id(&self) -> &str {
        &self.owner_person_id
    }
    pub fn personal_workspace_id(&self) -> &str {
        &self.personal_workspace_id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn contains_asset(&self, asset_id: &str) -> bool {
        self.asset_refs.contains(asset_id)
    }

    pub fn read_range(
        &self,
        request: &ServerPixelRoomWorldReadRequest,
        binding: &ServerPixelRoomPublicationBinding,
    ) -> Result<ServerPixelRoomWorldReadRange, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        if request.channel != ServerPixelRoomWorldChannel::Published
            || request.session.workspace_id != binding.context.workspace_id
            || request.session.member_id != binding.context.member_id
            || binding.owner_person_id != self.owner_person_id
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AccessDenied,
            ));
        }
        if request
            .expected_revision
            .is_some_and(|value| value != self.revision)
            || request
                .expected_source_revision
                .is_some_and(|value| value != self.revision)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::RevisionConflict,
            ));
        }
        let start = request.byte_offset as usize;
        if start > self.encoded.len() || !self.encoded.is_char_boundary(start) {
            return Err(ServerPixelRoomError::invalid());
        }
        // Escaping a fragment doubles its wire size; reserve room for authenticated metadata/envelopes.
        let max_bytes = (request.max_bytes as usize).min(24 * 1024);
        let mut end = start.saturating_add(max_bytes).min(self.encoded.len());
        while end > start && !self.encoded.is_char_boundary(end) {
            end -= 1;
        }
        if start < self.encoded.len() && end == start {
            return Err(ServerPixelRoomError::invalid());
        }
        Ok(ServerPixelRoomWorldReadRange {
            revision: self.revision,
            source_revision: self.revision,
            source_channel: ServerPixelRoomWorldChannel::Published,
            fragment: self.encoded[start..end].to_owned(),
            next_byte_offset: (end < self.encoded.len()).then_some(end as u32),
            total_byte_length: self.encoded.len() as u32,
            current_member_id: binding.context.member_id.clone(),
            current_member_display_name: binding.context.display_name.clone(),
            role_kind: binding.context.role_kind,
            published_source: Some(ServerPixelRoomPublishedSource {
                owner_person_id: self.owner_person_id.clone(),
                personal_workspace_id: self.personal_workspace_id.clone(),
                owner_member_id: binding.owner_member_id.clone(),
                framework_actor_id: binding.framework_actor_id.clone(),
            }),
            map_write_binding: None,
        })
    }
}

/// Created only after the original authenticated membership/export checks.
#[derive(Clone, Debug)]
pub struct ServerPixelRoomPublicationBinding {
    context: PixelRoomMemberContext,
    owner_person_id: String,
    owner_member_id: String,
    framework_actor_id: Option<String>,
}

impl ServerPixelRoomPublicationBinding {
    pub fn workspace_id(&self) -> &str {
        &self.context.workspace_id
    }
    pub fn member_id(&self) -> &str {
        &self.context.member_id
    }
    pub fn member_display_name(&self) -> &str {
        &self.context.display_name
    }
    pub fn owner_person_id(&self) -> &str {
        &self.owner_person_id
    }
    pub fn owner_member_id(&self) -> &str {
        &self.owner_member_id
    }
    pub fn framework_actor_id(&self) -> Option<&str> { self.framework_actor_id.as_deref() }
}

impl PostgresPixelRoomStore {
    pub fn published_appearance_publishers(
        &self,
        session: &ServerPixelRoomSessionRequest,
        now_unix_ms: u64,
    ) -> Result<BTreeSet<(String, String)>, ServerPixelRoomError> {
        session
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut *client, session, now_unix_ms, false)?;
        load_publication_binding(&mut *client, context.clone())?;
        let connected: Vec<String> = self
            .connected_workspace_members(&mut *client, &context.workspace_id, now_unix_ms)?
            .into_iter()
            .collect();
        let rows=client.query("SELECT member_id,device_id FROM yichen_server.member_devices WHERE workspace_id=$1 AND member_id=ANY($2) AND status='allowed' AND revoked_at_unix_ms IS NULL", &[&context.workspace_id,&connected]).map_err(|_|ServerPixelRoomError::database())?;
        Ok(rows
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect())
    }
    /// Shared appearance is readable only for an authenticated, connected qualification.
    pub fn published_appearance_person(
        &self,
        session: &ServerPixelRoomSessionRequest,
        target_member_id: &str,
        publisher_device_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<String, ServerPixelRoomError> {
        if !lower_hex(target_member_id, 32)
            || publisher_device_id.is_some_and(|id| !lower_hex(id, 32))
        {
            return Err(ServerPixelRoomError::invalid());
        }
        session
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut *client, session, now_unix_ms, false)?;
        load_publication_binding(&mut *client, context.clone())?;
        let connected =
            self.connected_workspace_members(&mut *client, &context.workspace_id, now_unix_ms)?;
        if !connected.contains(target_member_id) {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AccessDenied,
            ));
        }
        client
            .query_opt(
                "SELECT m.person_id FROM yichen_server.members m
             WHERE m.workspace_id=$1 AND m.member_id=$2 AND m.status='active'
               AND EXISTS (SELECT 1 FROM yichen_server.member_devices d
                   WHERE d.workspace_id=m.workspace_id AND d.member_id=m.member_id
                     AND d.status='allowed' AND d.revoked_at_unix_ms IS NULL
                     AND ($3::text IS NULL OR d.device_id=$3))",
                &[
                    &context.workspace_id,
                    &target_member_id,
                    &publisher_device_id,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .map(|row| row.get(0))
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied))
    }

    /// Host publication completion only: create an absent companion position,
    /// never move an existing actor or create an AI execution instance.
    pub fn initialize_published_appearance_position(&self, session: &ServerPixelRoomSessionRequest,
        member: &str, device: &str, source: &PixelRoomPublishedWorld, now: u64)
        -> Result<bool, ServerPixelRoomError> {
        session.validate().map_err(|_| ServerPixelRoomError::invalid())?;
        if !lower_hex(member, 32) || !lower_hex(device, 32) || now == 0 {
            return Err(ServerPixelRoomError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| ServerPixelRoomError::database())?;
        let context = load_member_context(&mut tx, session, now, true)?;
        let binding = load_publication_binding(&mut tx, context.clone())?;
        if binding.owner_person_id() != source.owner_person_id()
            || member == binding.owner_member_id()
            || (context.member_id != member && !context.is_local_owner) {
            return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied));
        }
        let allowed: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_server.members m
            JOIN yichen_server.member_devices d ON d.workspace_id=m.workspace_id AND d.member_id=m.member_id
            WHERE m.workspace_id=$1 AND m.member_id=$2 AND m.status='active'
              AND d.device_id=$3 AND d.status='allowed' AND d.revoked_at_unix_ms IS NULL)",
            &[&session.workspace_id,&member,&device]).map_err(|_| ServerPixelRoomError::database())?.get(0);
        if !allowed { return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied)); }
        lock_world_scope(&mut tx, &context.workspace_id, "presence")?;
        if tx.query_opt("SELECT 1 FROM yichen_server.pixel_room_world_presence
            WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",
            &[&context.workspace_id,&member]).map_err(|_| ServerPixelRoomError::database())?.is_some() {
            tx.commit().map_err(|_| ServerPixelRoomError::database())?;
            return Ok(false);
        }
        let home = &array(source.world(), "maps", 1, 32)?[0];
        let origin = world_point(point(&home["entry"])?);
        let draft = initial_pixel_room_beichen_position(source.world(), identifier(home, "id")?, origin, &[])?;
        validate_pixel_room_beichen_position(source.world(), &draft)?;
        let expires = to_i64(now.checked_add(draft.ttl_ms).ok_or_else(ServerPixelRoomError::invalid)?)?;
        let now = to_i64(now)?;
        let direction = draft.direction.map(direction_name);
        let action = draft.action.map(character_action_name);
        let inserted = tx.execute("INSERT INTO yichen_server.pixel_room_world_presence
            (workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,
             furniture_instance_id,use_point_id,updated_at_unix_ms,expires_at_unix_ms,direction,character_action,
             beichen_position_initialized,beichen_position_updated_at_unix_ms)
            VALUES($1,$2,'beichen',$2,$3,$4,$5,$6,'',$7,$8,$9,$10,$11,$12,true,$9)
            ON CONFLICT(workspace_id,member_id,actor_kind) DO NOTHING",
            &[&context.workspace_id,&member,&draft.map_id,&(draft.position.column as i16),
              &(draft.position.row as i16),&pose_name(draft.pose),&draft.furniture_instance_id,
              &draft.use_point_id,&now,&expires,&direction,&action]).map_err(|_| ServerPixelRoomError::database())?;
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok(inserted > 0)
    }

    pub fn published_world_binding(
        &self,
        session: &ServerPixelRoomSessionRequest,
        now_unix_ms: u64,
    ) -> Result<ServerPixelRoomPublicationBinding, ServerPixelRoomError> {
        session
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut *client, session, now_unix_ms, false)?;
        load_publication_binding(&mut *client, context)
    }

    pub fn published_world_presences(
        &self,
        request: &ServerPixelRoomPresenceListRequest,
        source: &PixelRoomPublishedWorld,
    ) -> Result<ServerPixelRoomWorldPresencePage, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        let context = load_member_context(&mut tx, &request.session, request.now_unix_ms, false)?;
        let binding = load_publication_binding(&mut tx, context.clone())?;
        if binding.owner_person_id != source.owner_person_id {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AccessDenied,
            ));
        }
        let connected = self.connected_workspace_members(
            &mut tx,
            &context.workspace_id,
            request.now_unix_ms,
        )?;
        let connected_ids: Vec<String> = connected.into_iter().collect();
        let members = tx
            .query(
                "SELECT member_id, display_name FROM yichen_server.members
             WHERE workspace_id=$1 AND status='active' AND member_id=ANY($2)
             ORDER BY member_id LIMIT 31",
                &[&context.workspace_id, &connected_ids],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        if members.len() > 30 {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetQuotaExceeded,
            ));
        }
        let rows = tx.query(
            "SELECT member_id,actor_kind,map_id,column_index,row_index,pose,status_text,
                    furniture_instance_id,use_point_id,updated_at_unix_ms,expires_at_unix_ms,direction,character_action,beichen_position_initialized
             FROM yichen_server.pixel_room_world_presence
             WHERE workspace_id=$1 AND member_id=ANY($2) ORDER BY member_id,actor_kind",
            &[&context.workspace_id, &connected_ids],
        ).map_err(|_| ServerPixelRoomError::database())?;
        let guest_statuses = tx.query(
            "SELECT g.owner_member_id,s.phase FROM yichen_server.conversation_guest_ai_status s
             JOIN yichen_server.conversation_guest_ai g ON g.workspace_id=s.workspace_id AND g.actor_id=s.actor_id AND g.enabled
             JOIN yichen_server.workspace_content_exports p ON p.workspace_id=g.workspace_id AND p.content_id='server.pixel_room' AND p.enabled
             WHERE g.workspace_id=$1 AND g.owner_member_id=ANY($2) AND s.updated_at_unix_ms<=$3",
            &[&context.workspace_id, &connected_ids, &to_i64(request.now_unix_ms)?],
        ).map_err(|_| ServerPixelRoomError::database())?;
        let world = source.world();
        let home = &array(world, "maps", 1, 32)?[0];
        let mut actors = Vec::new();
        for member in members {
            let member_id: String = member.get(0);
            let name: String = member.get(1);
            let is_owner = member_id == binding.owner_member_id;
            for kind in [
                ServerPixelRoomWorldActorKind::Member,
                ServerPixelRoomWorldActorKind::Beichen,
            ] {
                // The host's original Beichen is projected separately, at its original anchor.
                if is_owner && kind == ServerPixelRoomWorldActorKind::Beichen {
                    continue;
                }
                let stored = rows.iter().find(|row| {
                    row.get::<_, String>(0) == member_id
                        && row.get::<_, String>(1) == actor_kind_name(kind)
                });
                // A companion is explicit existing projection data, not an automatic guest AI instance.
                if kind == ServerPixelRoomWorldActorKind::Beichen && stored.is_none() {
                    continue;
                }
                let mut map = home;
                let mut position = nearest_source_point(world, home, point(&home["entry"])?)?;
                let mut pose = ServerPixelRoomWorldPose::Standing;
                let mut direction = Some(ServerPixelRoomWorldDirection::Down);
                let mut action = Some(ServerPixelRoomWorldCharacterAction::Idle);
                let mut status_text = String::new();
                let mut furniture_instance_id = None;
                let mut use_point_id = None;
                let mut updated_at_unix_ms = 0;
                if let Some(stored) = stored {
                    updated_at_unix_ms = from_i64(stored.get(9))?;
                    if updated_at_unix_ms <= request.now_unix_ms {
                        let map_id: String = stored.get(2);
                        if let Some(stored_map) = array(world, "maps", 1, 32)?
                            .iter()
                            .find(|map| map["id"] == map_id)
                        {
                            map = stored_map;
                            let stored_point = (
                                usize::from(from_i16(stored.get(3))?),
                                usize::from(from_i16(stored.get(4))?),
                            );
                            let lease_active = from_i64(stored.get(10))? > request.now_unix_ms;
                            let fixed_beichen = kind == ServerPixelRoomWorldActorKind::Beichen && stored.get::<_, bool>(13);
                            let seat: Option<String> = stored.get(7);
                            let use_point: Option<String> = stored.get(8);
                            if (lease_active || fixed_beichen)
                                && seat.as_ref().zip(use_point.as_ref()).is_some_and(
                                    |(seat, use_point)| {
                                        furniture_use_point(world, map, seat, use_point)
                                            .ok()
                                            .is_some_and(|value| value.0 == stored_point)
                                    },
                                )
                            {
                                position = stored_point;
                                furniture_instance_id = seat;
                                use_point_id = use_point;
                            } else {
                                position = nearest_source_point(world, map, stored_point)?;
                            }
                            if lease_active || fixed_beichen {
                                pose = parse_pose(stored.get::<_, String>(5).as_str())?;
                                direction = stored
                                    .get::<_, Option<String>>(11)
                                    .as_deref()
                                    .map(parse_direction)
                                    .transpose()?;
                                action = stored
                                    .get::<_, Option<String>>(12)
                                    .as_deref()
                                    .map(parse_character_action)
                                    .transpose()?;
                                if lease_active { status_text = stored.get(6); }
                                else if fixed_beichen {
                                    action = Some(if pose == ServerPixelRoomWorldPose::Sitting {
                                        ServerPixelRoomWorldCharacterAction::Sit
                                    } else { ServerPixelRoomWorldCharacterAction::Idle });
                                }
                            }
                            if fixed_beichen {
                                let resolved = resolve_pixel_room_beichen_position(world, Some(&ServerPixelRoomWorldPresenceDraft {
                                    map_id: map_id.clone(), position: world_point(stored_point), pose,
                                    direction, action, status_text: status_text.clone(), furniture_instance_id,
                                    use_point_id, ttl_ms: 600_000,
                                }))?;
                                position = (usize::from(resolved.position.column), usize::from(resolved.position.row));
                                pose = resolved.pose;
                                direction = resolved.direction;
                                action = resolved.action;
                                furniture_instance_id = resolved.furniture_instance_id;
                                use_point_id = resolved.use_point_id;
                            }
                        }
                    }
                }
                if kind == ServerPixelRoomWorldActorKind::Beichen {
                    if let Some(row) = guest_statuses.iter().find(|row| row.get::<_, String>(0) == member_id) {
                        let phase = serde_json::from_value::<ServerConversationGuestAiStatusPhase>(json!(row.get::<_, String>(1)))
                            .map_err(|_| ServerPixelRoomError::corrupt())?;
                        let projection = guest_status_projection(phase, pose, action);
                        status_text = projection.0.to_owned();
                        action = projection.1;
                    }
                }
                actors.push(ServerPixelRoomWorldPresence {
                    actor_id: if is_owner {
                        "owner".to_owned()
                    } else {
                        actor_id(kind, &member_id)
                    },
                    member_id: Some(member_id.clone()),
                    display_name: if kind == ServerPixelRoomWorldActorKind::Member {
                        name.clone()
                    } else {
                        format!("北辰 · {}", name.chars().take(120).collect::<String>())
                    },
                    owner_label: name.clone(),
                    map_id: identifier(map, "id")?.to_owned(),
                    position: world_point(position),
                    pose,
                    direction,
                    action,
                    status_text,
                    furniture_instance_id,
                    use_point_id,
                    updated_at_unix_ms,
                    // Visual/seat leases never decide workspace connectivity.
                    expires_at_unix_ms: None,
                    appearance_version: None,
                });
            }
        }
        let mut activity = None;
        let mut status = None;
        let mut updated = None;
        if connected_ids.contains(&binding.owner_member_id) {
            let row = tx.query_opt(
                "SELECT activity,status_text,updated_at_unix_ms FROM yichen_server.pixel_room_system_presence
                 WHERE workspace_id=$1 AND actor_id='beichen'", &[&context.workspace_id],
            ).map_err(|_| ServerPixelRoomError::database())?;
            let (projection, text, timestamp) = match row {
                Some(row) => (
                    parse_presence_activity(row.get::<_, String>(0).as_str())?,
                    row.get::<_, String>(1),
                    from_i64(row.get(2))?,
                ),
                None => (ServerPixelRoomPresenceActivity::Idle, String::new(), 0),
            };
            let placement = source.owner_beichen_position()?;
            let owner_name = world["avatars"]
                .as_array()
                .and_then(|avatars| avatars.iter().find(|avatar| avatar["id"] == "owner"))
                .and_then(|avatar| avatar["name"].as_str())
                .unwrap_or("主人");
            actors.push(ServerPixelRoomWorldPresence {
                actor_id: "beichen".to_owned(),
                member_id: None,
                display_name: "北辰".to_owned(),
                owner_label: owner_name.to_owned(),
                map_id: placement.map_id,
                position: placement.position,
                pose: placement.pose,
                direction: placement.direction,
                action: Some(if placement.pose == ServerPixelRoomWorldPose::Sitting {
                    if system_character_action(projection) == ServerPixelRoomWorldCharacterAction::Work {
                        ServerPixelRoomWorldCharacterAction::WorkSeated
                    } else { ServerPixelRoomWorldCharacterAction::Sit }
                } else { system_character_action(projection) }),
                status_text: text.clone(),
                furniture_instance_id: placement.furniture_instance_id,
                use_point_id: placement.use_point_id,
                updated_at_unix_ms: timestamp,
                expires_at_unix_ms: None,
                appearance_version: None,
            });
            activity = Some(projection);
            status = Some(text);
            updated = Some(timestamp);
        }
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok(ServerPixelRoomWorldPresencePage {
            actors,
            current_member_id: context.member_id,
            world_revision: source.revision,
            server_now_unix_ms: Some(request.now_unix_ms),
            server_utc_offset_minutes: None,
            server_beichen_activity: activity,
            server_beichen_status_text: status,
            server_beichen_updated_at_unix_ms: updated,
        })
    }
}

pub(super) fn require_source_binding(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    source: &PixelRoomPublishedWorld,
) -> Result<(), ServerPixelRoomError> {
    let binding = load_publication_binding(client, context.clone())?;
    if binding.owner_person_id == source.owner_person_id {
        Ok(())
    } else {
        Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::AccessDenied,
        ))
    }
}

pub(super) fn load_publication_binding(
    client: &mut impl GenericClient,
    context: PixelRoomMemberContext,
) -> Result<ServerPixelRoomPublicationBinding, ServerPixelRoomError> {
    let owner = client.query_opt(
        "SELECT o.person_id,m.member_id,f.actor_id
         FROM yichen_server.owners o
         JOIN yichen_server.members m ON m.workspace_id=o.workspace_id AND m.person_id=o.person_id
           AND m.status='active' AND m.role='owner' AND NOT m.account_managed
         LEFT JOIN yichen_server.framework_connector f ON f.workspace_id=o.workspace_id
           AND EXISTS (SELECT 1 FROM yichen_server.workspace_content_exports e
                       WHERE e.workspace_id=o.workspace_id AND e.content_id='server.beichen_chat' AND e.enabled)
         WHERE o.workspace_id=$1", &[&context.workspace_id],
    ).map_err(|_| ServerPixelRoomError::database())?
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied))?;
    Ok(ServerPixelRoomPublicationBinding {
        context,
        owner_person_id: owner.get(0),
        owner_member_id: owner.get(1),
        framework_actor_id: owner.get(2),
    })
}

// Identical neighbor order and portal exclusion to the normal personal scene anchor.
pub(super) fn nearest_source_point(
    world: &Value,
    map: &Value,
    start: (usize, usize),
) -> Result<(usize, usize), ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    let mask = walkability_mask(world, map)?;
    let start = (start.0.min(columns - 1), start.1.min(rows - 1));
    let mut queue = VecDeque::from([start]);
    let mut seen = BTreeSet::from([start]);
    while let Some(candidate) = queue.pop_front() {
        if mask[candidate.1 * columns + candidate.0]
            && !array(map, "portals", 0, 64)?
                .iter()
                .any(|portal| point(&portal["position"]).ok() == Some(candidate))
        {
            return Ok(candidate);
        }
        let (column, row) = candidate;
        let neighbors = [
            row.checked_sub(1).map(|row| (column, row)),
            column.checked_sub(1).map(|column| (column, row)),
            (column + 1 < columns).then_some((column + 1, row)),
            (row + 1 < rows).then_some((column, row + 1)),
        ];
        for next in neighbors.into_iter().flatten() {
            if seen.insert(next) {
                queue.push_back(next);
            }
        }
    }
    Err(ServerPixelRoomError::corrupt())
}

fn guest_status_projection(
    phase: ServerConversationGuestAiStatusPhase,
    pose: ServerPixelRoomWorldPose,
    action: Option<ServerPixelRoomWorldCharacterAction>,
) -> (&'static str, Option<ServerPixelRoomWorldCharacterAction>) {
    let text = match phase {
        ServerConversationGuestAiStatusPhase::Idle => "休息中",
        ServerConversationGuestAiStatusPhase::Queued => "等待处理",
        ServerConversationGuestAiStatusPhase::Thinking => "思考中",
        ServerConversationGuestAiStatusPhase::Tool => "使用工具中",
        ServerConversationGuestAiStatusPhase::Responding => "回复中",
        ServerConversationGuestAiStatusPhase::Waiting => "等待输入",
        ServerConversationGuestAiStatusPhase::Qq => "正在聊QQ",
    };
    // Coarse activity never changes an explicit seated or lying animation.
    let action = if matches!(pose, ServerPixelRoomWorldPose::Sitting | ServerPixelRoomWorldPose::Lying) {
        action
    } else {
        Some(match phase {
            ServerConversationGuestAiStatusPhase::Idle | ServerConversationGuestAiStatusPhase::Queued
            | ServerConversationGuestAiStatusPhase::Waiting => ServerPixelRoomWorldCharacterAction::Idle,
            _ => ServerPixelRoomWorldCharacterAction::Work,
        })
    };
    (text, action)
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_coarse_status_keeps_seated_and_lying_actions() {
        for (phase, text) in [
            (ServerConversationGuestAiStatusPhase::Idle, "休息中"),
            (ServerConversationGuestAiStatusPhase::Queued, "等待处理"),
            (ServerConversationGuestAiStatusPhase::Thinking, "思考中"),
            (ServerConversationGuestAiStatusPhase::Tool, "使用工具中"),
            (ServerConversationGuestAiStatusPhase::Responding, "回复中"),
            (ServerConversationGuestAiStatusPhase::Waiting, "等待输入"),
            (ServerConversationGuestAiStatusPhase::Qq, "正在聊QQ"),
        ] {
            assert_eq!(guest_status_projection(phase, ServerPixelRoomWorldPose::Sitting,
                Some(ServerPixelRoomWorldCharacterAction::WorkSeated)),
                (text, Some(ServerPixelRoomWorldCharacterAction::WorkSeated)));
            assert_eq!(guest_status_projection(phase, ServerPixelRoomWorldPose::Lying,
                Some(ServerPixelRoomWorldCharacterAction::Lie)),
                (text, Some(ServerPixelRoomWorldCharacterAction::Lie)));
        }
        assert_eq!(guest_status_projection(ServerConversationGuestAiStatusPhase::Qq,
            ServerPixelRoomWorldPose::Standing, None).1, Some(ServerPixelRoomWorldCharacterAction::Work));
        assert_eq!(guest_status_projection(ServerConversationGuestAiStatusPhase::Waiting,
            ServerPixelRoomWorldPose::Standing, None).1, Some(ServerPixelRoomWorldCharacterAction::Idle));
    }

    fn source() -> PixelRoomPublishedWorld {
        let mut world: Value =
            serde_json::from_str(WORLD_TEMPLATE).expect("native shared template");
        world["ownerId"] = json!("a".repeat(64));
        PixelRoomPublishedWorld::new(&"a".repeat(64), &"b".repeat(32), 0, world.to_string())
            .expect("owner source")
    }
    fn binding() -> ServerPixelRoomPublicationBinding {
        ServerPixelRoomPublicationBinding {
            context: PixelRoomMemberContext {
                workspace_id: "c".repeat(32),
                member_id: "d".repeat(32),
                display_name: "Guest B".to_owned(),
                role_id: "member".to_owned(),
                role_kind: ServerRoleKind::Member,
                is_local_owner: false,
            },
            owner_person_id: "a".repeat(64),
            owner_member_id: "e".repeat(32),
            framework_actor_id: Some("f".repeat(32)),
        }
    }
    fn request(binding: &ServerPixelRoomPublicationBinding) -> ServerPixelRoomWorldReadRequest {
        ServerPixelRoomWorldReadRequest {
            session: ServerPixelRoomSessionRequest {
                workspace_id: binding.context.workspace_id.clone(),
                session_id: "1".repeat(32),
                member_id: binding.context.member_id.clone(),
                session_policy_generation: 1,
            },
            channel: ServerPixelRoomWorldChannel::Published,
            byte_offset: 0,
            max_bytes: 1000,
            expected_revision: Some(0),
            expected_source_revision: Some(0),
            now_unix_ms: 1_900_000_000_000,
        }
    }

    #[test]
    fn owner_publication_fragments_preserve_source_namespace_and_revision_zero() {
        let source = source();
        let binding = binding();
        let mut request = request(&binding);
        let mut fragments = Vec::new();
        loop {
            let range = source
                .read_range(&request, &binding)
                .expect("authenticated fragment");
            assert_eq!(range.revision, 0);
            assert_eq!(range.source_revision, 0);
            let identity = range.published_source.expect("explicit owner source");
            assert_eq!(identity.owner_person_id, "a".repeat(64));
            assert_eq!(identity.personal_workspace_id, "b".repeat(32));
            assert_eq!(identity.owner_member_id, "e".repeat(32));
            assert_eq!(range.current_member_id, "d".repeat(32));
            fragments.push(range.fragment);
            match range.next_byte_offset {
                Some(offset) => request.byte_offset = offset,
                None => break,
            }
        }
        assert_eq!(
            serde_json::from_str::<Value>(&fragments.join("")).expect("world"),
            *source.world()
        );
    }

    #[test]
    fn owner_publication_rejects_draft_wrong_principal_and_revision_changes() {
        let source = source();
        let binding = binding();
        let mut request = request(&binding);
        request.channel = ServerPixelRoomWorldChannel::Draft;
        assert_eq!(
            source
                .read_range(&request, &binding)
                .expect_err("draft unavailable")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        request.channel = ServerPixelRoomWorldChannel::Published;
        request.session.member_id = "2".repeat(32);
        assert_eq!(
            source
                .read_range(&request, &binding)
                .expect_err("guest identity cannot change")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        request.session.member_id = binding.context.member_id.clone();
        request.expected_source_revision = Some(1);
        assert_eq!(
            source
                .read_range(&request, &binding)
                .expect_err("consistent source revision")
                .kind(),
            ServerPixelRoomErrorKind::RevisionConflict
        );
        let mut encoded = source.world().clone();
        encoded["ownerId"] = json!("3".repeat(64));
        assert!(
            PixelRoomPublishedWorld::new(
                source.owner_person_id(),
                source.personal_workspace_id(),
                0,
                encoded.to_string()
            )
            .is_err()
        );
    }

    #[test]
    fn original_beichen_anchor_matches_normal_scene_bfs_and_excludes_portals() {
        let source = source();
        let world = source.world();
        let home = &array(world, "maps", 1, 32).expect("maps")[0];
        let entry = point(&home["entry"]).expect("entry");
        let anchor = nearest_source_point(world, home, (entry.0 + 3, entry.1.saturating_sub(2)))
            .expect("original anchor");
        assert!(walkable(world, home, anchor).expect("walkability"));
        assert!(
            !array(home, "portals", 0, 64)
                .expect("portals")
                .iter()
                .any(|portal| point(&portal["position"]).ok() == Some(anchor))
        );
        let safe_entry = nearest_source_point(world, home, entry).expect("owner entry");
        assert_ne!(
            anchor, safe_entry,
            "the original Beichen is not moved to the owner's entry"
        );
    }

    #[test]
    fn escaped_publication_fragments_fit_the_existing_capability_envelope() {
        let mut source = source();
        // A transport-only worst-case probe; document validation is covered separately.
        source.encoded = Arc::from(json!({"wire_probe": "\\\"".repeat(32 * 1024)}).to_string());
        let binding = binding();
        let mut request = request(&binding);
        request.max_bytes = 32 * 1024;
        let range = source
            .read_range(&request, &binding)
            .expect("bounded escaped fragment");
        assert!(range.fragment.len() <= 24 * 1024);
        let envelope = json!({"content_id":"server.pixel_room","action":"pixel_room.world_read","data":{"range":range}});
        assert!(serde_json::to_vec(&envelope).expect("wire envelope").len() < 60 * 1024);
    }
}
