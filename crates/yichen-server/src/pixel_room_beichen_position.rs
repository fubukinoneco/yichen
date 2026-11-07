use super::*;

pub fn validate_pixel_room_beichen_position(
    world: &Value,
    draft: &ServerPixelRoomWorldPresenceDraft,
) -> Result<(), ServerPixelRoomError> {
    draft
        .validate()
        .map_err(|_| ServerPixelRoomError::invalid())?;
    let map = array(world, "maps", 1, 32)?
        .iter()
        .find(|map| map["id"] == draft.map_id)
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    let position = (
        usize::from(draft.position.column),
        usize::from(draft.position.row),
    );
    if let Some((furniture, point_id)) = draft
        .furniture_instance_id
        .as_ref()
        .zip(draft.use_point_id.as_ref())
    {
        let (point, _) = furniture_use_point(world, map, furniture, point_id)?;
        let instance = array(map, "furniture", 0, 256)?
            .iter()
            .find(|item| item["id"] == furniture.as_str())
            .ok_or_else(ServerPixelRoomError::invalid)?;
        let definition = definition_for(world, instance)?;
        let action_source = if instance["actions"].is_null() {
            definition
        } else {
            instance
        };
        let can_sit = array(action_source, "actions", 0, 128)?
            .iter()
            .any(|action| {
                matches!(
                    action["characterAction"].as_str(),
                    Some("sit" | "work-seated")
                ) && action["usePointIds"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().any(|id| id == point_id))
                    && action["usePointId"]
                        .as_str()
                        .is_none_or(|id| id == point_id)
            });
        if point != position
            || !can_sit
            || draft.pose != ServerPixelRoomWorldPose::Sitting
            || !matches!(
                draft.action,
                Some(
                    ServerPixelRoomWorldCharacterAction::Sit
                        | ServerPixelRoomWorldCharacterAction::WorkSeated
                )
            )
        {
            return Err(ServerPixelRoomError::invalid());
        }
    } else if draft.pose != ServerPixelRoomWorldPose::Standing
        || !matches!(
            draft.action,
            None | Some(
                ServerPixelRoomWorldCharacterAction::Idle
                    | ServerPixelRoomWorldCharacterAction::Work
            )
        )
        || !walkable(world, map, position)?
        || array(map, "portals", 0, 64)?
            .iter()
            .any(|portal| point(&portal["position"]).ok() == Some(position))
    {
        return Err(ServerPixelRoomError::invalid());
    }
    Ok(())
}

pub fn initial_pixel_room_beichen_position(
    world: &Value,
    map_id: &str,
    origin: ServerPixelRoomWorldPoint,
    occupied: &[(String, ServerPixelRoomWorldPoint)],
) -> Result<ServerPixelRoomWorldPresenceDraft, ServerPixelRoomError> {
    let map = array(world, "maps", 1, 32)?
        .iter()
        .find(|map| map["id"] == map_id)
        .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    let origin = (usize::from(origin.column), usize::from(origin.row));
    let width = integer(map, "columns", 4, 64)? as usize;
    let height = integer(map, "rows", 4, 64)? as usize;
    if origin.0 >= width || origin.1 >= height {
        return Err(ServerPixelRoomError::invalid());
    }
    let mut pending = VecDeque::from([origin]);
    let mut visited = BTreeSet::from([origin]);
    let mut overlap_position = None;
    let position = 'search: {
        while let Some(position) = pending.pop_front() {
            if position != origin
                && walkable(world, map, position)?
                && !array(map, "portals", 0, 64)?
                    .iter()
                    .any(|portal| point(&portal["position"]).ok() == Some(position))
            {
                overlap_position.get_or_insert(position);
                if !occupied.iter().any(|(id, point)| {
                    id == map_id
                        && usize::from(point.column) == position.0
                        && usize::from(point.row) == position.1
                }) {
                    break 'search position;
                }
            }
            for (column, row) in [
                (position.0.checked_sub(1), Some(position.1)),
                (position.0.checked_add(1), Some(position.1)),
                (Some(position.0), position.1.checked_sub(1)),
                (Some(position.0), position.1.checked_add(1)),
            ] {
                if let (Some(column), Some(row)) = (column, row) {
                    if column < width && row < height && visited.insert((column, row)) {
                        pending.push_back((column, row));
                    }
                }
            }
        }
        // Crowded initialization may overlap, but never chooses an illegal tile.
        if let Some(position) = overlap_position {
            break 'search position;
        }
        if walkable(world, map, origin)?
            && !array(map, "portals", 0, 64)?
                .iter()
                .any(|portal| point(&portal["position"]).ok() == Some(origin))
        {
            break 'search origin;
        }
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::FurnitureOccupied,
        ));
    };
    Ok(ServerPixelRoomWorldPresenceDraft {
        map_id: map_id.to_owned(),
        position: world_point(position),
        pose: ServerPixelRoomWorldPose::Standing,
        direction: Some(ServerPixelRoomWorldDirection::Down),
        action: Some(ServerPixelRoomWorldCharacterAction::Idle),
        status_text: String::new(),
        furniture_instance_id: None,
        use_point_id: None,
        ttl_ms: 600_000,
    })
}

pub fn resolve_pixel_room_beichen_position(
    world: &Value,
    stored: Option<&ServerPixelRoomWorldPresenceDraft>,
) -> Result<ServerPixelRoomWorldPresenceDraft, ServerPixelRoomError> {
    if let Some(stored) = stored {
        if validate_pixel_room_beichen_position(world, stored).is_ok() {
            return Ok(stored.clone());
        }
    }
    let maps = array(world, "maps", 1, 32)?;
    let home = &maps[0];
    let map = stored
        .and_then(|draft| maps.iter().find(|map| map["id"] == draft.map_id))
        .unwrap_or(home);
    let origin = stored
        .filter(|draft| map["id"] == draft.map_id)
        .map(|draft| draft.position)
        .filter(|point| {
            usize::from(point.column) < integer(map, "columns", 4, 64).unwrap_or(0) as usize
                && usize::from(point.row) < integer(map, "rows", 4, 64).unwrap_or(0) as usize
        })
        .unwrap_or(world_point(point(&map["entry"])?));
    if stored.is_some() {
        let position = publication::nearest_source_point(
            world,
            map,
            (usize::from(origin.column), usize::from(origin.row)),
        )?;
        return Ok(ServerPixelRoomWorldPresenceDraft {
            map_id: identifier(map, "id")?.to_owned(),
            position: world_point(position),
            pose: ServerPixelRoomWorldPose::Standing,
            direction: stored.and_then(|draft| draft.direction),
            action: Some(ServerPixelRoomWorldCharacterAction::Idle),
            status_text: String::new(),
            furniture_instance_id: None,
            use_point_id: None,
            ttl_ms: 600_000,
        });
    }
    initial_pixel_room_beichen_position(
        world,
        identifier(map, "id")?,
        origin,
        &[(
            identifier(home, "id")?.to_owned(),
            world_point(point(&home["entry"])?),
        )],
    )
}

pub(super) fn resolve_update(
    store: &PostgresPixelRoomStore,
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    world: &Value,
    source: Option<&PixelRoomPublishedWorld>,
    request: &ServerPixelRoomWorldPresenceUpdateRequest,
    input: &ServerPixelRoomWorldPresenceDraft,
    initialized: bool,
) -> Result<ServerPixelRoomWorldPresenceDraft, ServerPixelRoomError> {
    if request.actor_kind != ServerPixelRoomWorldActorKind::Beichen
        || (request.beichen_placement_intent.is_none() && !initialized)
    {
        return Ok(input.clone());
    }
    if request.beichen_placement_intent == Some(ServerPixelRoomBeichenPlacementIntent::Command) {
        validate_pixel_room_beichen_position(world, input)?;
        if input.furniture_instance_id.is_none()
            && occupied_positions(store, client, context, world, source, request)?
                .iter()
                .any(|(map, point)| map == &input.map_id && *point == input.position)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::FurnitureOccupied,
            ));
        }
        return Ok(input.clone());
    }
    let mut placement = if initialized {
        let row = client.query_one("SELECT map_id,column_index,row_index,pose,direction,character_action,furniture_instance_id,use_point_id FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",
            &[&context.workspace_id, &context.member_id]).map_err(|_| ServerPixelRoomError::database())?;
        let stored = ServerPixelRoomWorldPresenceDraft {
            map_id: row.get(0),
            position: ServerPixelRoomWorldPoint {
                column: from_i16(row.get(1))?,
                row: from_i16(row.get(2))?,
            },
            pose: parse_pose(row.get::<_, String>(3).as_str())?,
            direction: row
                .get::<_, Option<String>>(4)
                .as_deref()
                .map(parse_direction)
                .transpose()?,
            action: row
                .get::<_, Option<String>>(5)
                .as_deref()
                .map(parse_character_action)
                .transpose()?,
            furniture_instance_id: row.get(6),
            use_point_id: row.get(7),
            status_text: String::new(),
            ttl_ms: input.ttl_ms,
        };
        resolve_pixel_room_beichen_position(world, Some(&stored))?
    } else {
        let home = &array(world, "maps", 1, 32)?[0];
        let member = client.query_opt("SELECT map_id,column_index,row_index FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='member'",
            &[&context.workspace_id, &context.member_id]).map_err(|_| ServerPixelRoomError::database())?;
        let (map_id, origin) = match member {
            Some(row)
                if array(world, "maps", 1, 32)?
                    .iter()
                    .any(|map| map["id"] == row.get::<_, String>(0)) =>
            {
                (
                    row.get::<_, String>(0),
                    ServerPixelRoomWorldPoint {
                        column: from_i16(row.get(1))?,
                        row: from_i16(row.get(2))?,
                    },
                )
            }
            _ => (
                identifier(home, "id")?.to_owned(),
                world_point(point(&home["entry"])?),
            ),
        };
        initial_pixel_room_beichen_position(
            world,
            &map_id,
            origin,
            &occupied_positions(store, client, context, world, source, request)?,
        )?
    };
    placement.status_text = input.status_text.clone();
    placement.ttl_ms = input.ttl_ms;
    placement.action = Some(match (placement.pose, input.action) {
        (
            ServerPixelRoomWorldPose::Sitting,
            Some(
                ServerPixelRoomWorldCharacterAction::Work
                | ServerPixelRoomWorldCharacterAction::WorkSeated,
            ),
        ) => ServerPixelRoomWorldCharacterAction::WorkSeated,
        (ServerPixelRoomWorldPose::Sitting, _) => ServerPixelRoomWorldCharacterAction::Sit,
        (
            _,
            Some(
                ServerPixelRoomWorldCharacterAction::Work
                | ServerPixelRoomWorldCharacterAction::WorkSeated,
            ),
        ) => ServerPixelRoomWorldCharacterAction::Work,
        _ => ServerPixelRoomWorldCharacterAction::Idle,
    });
    Ok(placement)
}

fn occupied_positions(
    store: &PostgresPixelRoomStore,
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    world: &Value,
    source: Option<&PixelRoomPublishedWorld>,
    request: &ServerPixelRoomWorldPresenceUpdateRequest,
) -> Result<Vec<(String, ServerPixelRoomWorldPoint)>, ServerPixelRoomError> {
    let connected = store.connected_workspace_members(
        client,
        &context.workspace_id,
        request.updated_at_unix_ms,
    )?;
    let ids: Vec<String> = connected.into_iter().collect();
    let owner = source
        .map(|_| publication::load_publication_binding(client, context.clone()))
        .transpose()?;
    let owner_id = owner
        .as_ref()
        .map_or("", |binding| binding.owner_member_id());
    let rows = client.query("SELECT member_id,actor_kind,map_id,column_index,row_index FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=ANY($2) AND NOT(member_id=$3 AND actor_kind='beichen') AND NOT(member_id=$4 AND actor_kind='beichen' AND (beichen_position_initialized OR beichen_position_updated_at_unix_ms=0 OR expires_at_unix_ms<=$5))",
        &[&context.workspace_id, &ids, &context.member_id, &owner_id, &to_i64(request.updated_at_unix_ms)?]).map_err(|_| ServerPixelRoomError::database())?;
    let mut occupied = Vec::new();
    for row in &rows {
        occupied.push((
            row.get(2),
            ServerPixelRoomWorldPoint {
                column: from_i16(row.get(3))?,
                row: from_i16(row.get(4))?,
            },
        ));
    }
    let home = &array(world, "maps", 1, 32)?[0];
    for id in &ids {
        if !rows
            .iter()
            .any(|row| row.get::<_, String>(0) == *id && row.get::<_, String>(1) == "member")
        {
            occupied.push((
                identifier(home, "id")?.to_owned(),
                world_point(point(&home["entry"])?),
            ));
        }
    }
    if let Some(source) = source {
        let binding = owner.ok_or_else(ServerPixelRoomError::invalid)?;
        if context.member_id != binding.owner_member_id()
            && ids.iter().any(|id| id == binding.owner_member_id())
        {
            let placement = store.current_owner_beichen_position(source)?;
            occupied.push((placement.map_id, placement.position));
        }
        let current=store.current_native_published_world(source)?;
        occupied.extend(current.personal_beichen_positions().map(|(_,position)|(position.map_id.clone(),position.position.clone())));
    }
    Ok(occupied)
}

pub(super) fn seat_occupancy(
    store: &PostgresPixelRoomStore,
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    source: Option<&PixelRoomPublishedWorld>,
    request: &ServerPixelRoomWorldPresenceUpdateRequest,
    map_id: &str,
    furniture_id: &str,
    use_point_id: &str,
) -> Result<(i64, i64), ServerPixelRoomError> {
    let kind = actor_kind_name(request.actor_kind);
    if source.is_none() && request.beichen_placement_intent.is_none() {
        let row = client.query_one("SELECT count(*) FILTER (WHERE use_point_id=$4),count(*) FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND map_id=$2 AND furniture_instance_id=$3 AND expires_at_unix_ms>$5 AND NOT(member_id=$6 AND actor_kind=$7)",
            &[&context.workspace_id, &map_id, &furniture_id, &use_point_id, &to_i64(request.updated_at_unix_ms)?, &context.member_id, &kind]).map_err(|_| ServerPixelRoomError::database())?;
        return Ok((row.get(0), row.get(1)));
    }
    let connected: Vec<String> = store
        .connected_workspace_members(client, &context.workspace_id, request.updated_at_unix_ms)?
        .into_iter()
        .collect();
    let binding = source
        .map(|_| publication::load_publication_binding(client, context.clone()))
        .transpose()?;
    let owner = binding
        .as_ref()
        .map(|binding| binding.owner_member_id())
        .unwrap_or("");
    let placement = source
        .map(|source| store.current_owner_beichen_position(source))
        .transpose()?;
    let owner_same_seat = placement.as_ref().is_some_and(|placement| {
        placement.map_id == map_id
            && placement.furniture_instance_id.as_deref() == Some(furniture_id)
    });
    let owner_same_point = owner_same_seat
        && placement
            .as_ref()
            .is_some_and(|placement| placement.use_point_id.as_deref() == Some(use_point_id));
    let row = client.query_one("SELECT count(*) FILTER (WHERE use_point_id=$4 AND NOT(member_id=$9 AND actor_kind='beichen' AND $10)),count(*) FILTER (WHERE NOT(member_id=$9 AND actor_kind='beichen' AND $11)) FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND map_id=$2 AND furniture_instance_id=$3 AND member_id=ANY($8) AND (expires_at_unix_ms>$5 OR (actor_kind='beichen' AND beichen_position_initialized)) AND NOT(member_id=$6 AND actor_kind=$7) AND NOT(member_id=$9 AND actor_kind='beichen' AND (beichen_position_initialized OR beichen_position_updated_at_unix_ms=0))",
        &[&context.workspace_id, &map_id, &furniture_id, &use_point_id, &to_i64(request.updated_at_unix_ms)?, &context.member_id, &kind, &connected, &owner, &owner_same_point, &owner_same_seat]).map_err(|_| ServerPixelRoomError::database())?;
    let mut point_count: i64 = row.get(0);
    let mut furniture_count: i64 = row.get(1);
    if let Some(binding) = binding {
        if connected.iter().any(|id| id == binding.owner_member_id())
            && !(request.actor_kind == ServerPixelRoomWorldActorKind::Beichen
                && context.member_id == binding.owner_member_id())
        {
            let placement = placement
                .as_ref()
                .ok_or_else(ServerPixelRoomError::invalid)?;
            if placement.map_id == map_id
                && placement.furniture_instance_id.as_deref() == Some(furniture_id)
            {
                furniture_count += 1;
                if placement.use_point_id.as_deref() == Some(use_point_id) {
                    point_count += 1;
                }
            }
        }
    }
    if let Some(source)=source{
        let current=store.current_native_published_world(source)?;
        for (_,placement) in current.personal_beichen_positions(){
            if placement.map_id==map_id&&placement.furniture_instance_id.as_deref()==Some(furniture_id){
                furniture_count+=1;if placement.use_point_id.as_deref()==Some(use_point_id){point_count+=1;}
            }
        }
    }
    Ok((point_count, furniture_count))
}

#[derive(Debug)]
pub enum PixelRoomBeichenReservationError {
    Room(ServerPixelRoomError),
    Write(&'static str),
    CommitOutcomeUnknown,
}

impl From<ServerPixelRoomError> for PixelRoomBeichenReservationError {
    fn from(error: ServerPixelRoomError) -> Self {
        Self::Room(error)
    }
}

impl PostgresPixelRoomStore {
    /// The original Host furniture lock spans a native source's SQLite CAS.
    /// No member/presence is invented and the Host Beichen row is not written.
    pub fn with_personal_beichen_position_reservation<R>(&self,request:&ServerPixelRoomWorldPresenceUpdateRequest,
        source:&PixelRoomPublishedWorld,source_actor:&str,
        write:impl FnOnce()->Result<R,&'static str>)->Result<R,PixelRoomBeichenReservationError>{
        request.validate().map_err(|_|ServerPixelRoomError::invalid())?;
        if request.actor_kind!=ServerPixelRoomWorldActorKind::Beichen||request.beichen_placement_intent!=Some(ServerPixelRoomBeichenPlacementIntent::Command)
            ||source_actor.is_empty()||source_actor.len()>128{return Err(ServerPixelRoomError::invalid().into());}
        let draft=request.presence.as_ref().ok_or_else(ServerPixelRoomError::invalid)?;
        let mut client=self.lock_client()?;let mut tx=client.transaction().map_err(|_|ServerPixelRoomError::database())?;
        let context=load_member_context(&mut tx,&request.session,request.updated_at_unix_ms,true)?;
        let binding=publication::load_publication_binding(&mut tx,context.clone())?;
        if binding.owner_person_id()!=source.owner_person_id()||context.member_id!=binding.owner_member_id(){
            return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied).into());
        }
        lock_world_scope(&mut tx,&context.workspace_id,"presence")?;
        let source=self.current_native_published_world(source)?.excluding_personal_beichen(source_actor);
        validate_pixel_room_beichen_position(source.world(),draft)?;
        if let Some((furniture,point))=draft.furniture_instance_id.as_ref().zip(draft.use_point_id.as_ref()){
            let map=array(source.world(),"maps",1,32)?.iter().find(|map|map["id"]==draft.map_id).ok_or_else(ServerPixelRoomError::invalid)?;
            let (_,capacity)=furniture_use_point(source.world(),map,furniture,point)?;
            let instance=array(map,"furniture",0,256)?.iter().find(|instance|instance["id"]==furniture.as_str()).ok_or_else(ServerPixelRoomError::invalid)?;
            let total=definition_for(source.world(),instance)?["capacity"].as_u64();
            let (mut points,mut seats)=seat_occupancy(self,&mut tx,&context,Some(&source),request,&draft.map_id,furniture,point)?;
            let host=source.owner_beichen_position()?;
            if host.map_id==draft.map_id&&host.furniture_instance_id.as_ref()==Some(furniture){seats+=1;if host.use_point_id.as_ref()==Some(point){points+=1;}}
            if points>=capacity as i64||total.is_some_and(|limit|seats>=limit as i64){return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::FurnitureOccupied).into());}
        }else{
            let mut occupied=occupied_positions(self,&mut tx,&context,source.world(),Some(&source),request)?;
            let host=source.owner_beichen_position()?;occupied.push((host.map_id,host.position));
            if occupied.iter().any(|(map,point)|map==&draft.map_id&&point==&draft.position){
                return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::FurnitureOccupied).into());
            }
        }
        let result=write().map_err(PixelRoomBeichenReservationError::Write)?;
        // This transaction only held the existing publication/furniture lock.
        tx.commit().map_err(|_|PixelRoomBeichenReservationError::CommitOutcomeUnknown)?;Ok(result)
    }
    /// Native-only writer: the furniture lock spans the scoped SQLite commit.
    pub fn with_owner_beichen_position_reservation<R>(
        &self,
        request: &ServerPixelRoomWorldPresenceUpdateRequest,
        source: &PixelRoomPublishedWorld,
        write: impl FnOnce() -> Result<R, &'static str>,
    ) -> Result<R, PixelRoomBeichenReservationError> {
        self.with_owner_beichen_position_reservation_idempotent(
            request,
            source,
            || Ok(None),
            || write().map(|result| (result, None)),
        )
        .map(|(result, _)| result)
    }

    pub fn with_owner_beichen_position_reservation_idempotent<R>(
        &self,
        request: &ServerPixelRoomWorldPresenceUpdateRequest,
        source: &PixelRoomPublishedWorld,
        replay: impl FnOnce() -> Result<Option<(R, Option<IdempotencyResultOrigin>)>, &'static str>,
        write: impl FnOnce() -> Result<(R, Option<IdempotencyResultOrigin>), &'static str>,
    ) -> Result<(R, Option<IdempotencyResultOrigin>), PixelRoomBeichenReservationError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        if request.actor_kind != ServerPixelRoomWorldActorKind::Beichen
            || request.beichen_placement_intent
                != Some(ServerPixelRoomBeichenPlacementIntent::Command)
        {
            return Err(ServerPixelRoomError::invalid().into());
        }
        let draft = request
            .presence
            .as_ref()
            .ok_or_else(ServerPixelRoomError::invalid)?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        let context =
            load_member_context(&mut tx, &request.session, request.updated_at_unix_ms, true)?;
        let binding = publication::load_publication_binding(&mut tx, context.clone())?;
        if binding.owner_person_id() != source.owner_person_id()
            || context.member_id != binding.owner_member_id()
        {
            return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AccessDenied).into());
        }
        lock_world_scope(&mut tx, &context.workspace_id, "presence")?;
        if let Some(result) = replay().map_err(PixelRoomBeichenReservationError::Write)? {
            return Ok(result);
        }
        self.current_owner_beichen_position(source)?;
        validate_pixel_room_beichen_position(source.world(), draft)?;
        let resolved = resolve_update(
            self,
            &mut tx,
            &context,
            source.world(),
            Some(source),
            request,
            draft,
            true,
        )?;
        if let Some((furniture_id, point_id)) = resolved
            .furniture_instance_id
            .as_ref()
            .zip(resolved.use_point_id.as_ref())
        {
            let map = array(source.world(), "maps", 1, 32)?
                .iter()
                .find(|map| map["id"] == resolved.map_id)
                .ok_or_else(ServerPixelRoomError::invalid)?;
            let (_, capacity) = furniture_use_point(source.world(), map, furniture_id, point_id)?;
            let instance = array(map, "furniture", 0, 256)?
                .iter()
                .find(|instance| instance["id"] == furniture_id.as_str())
                .ok_or_else(ServerPixelRoomError::invalid)?;
            let total_capacity = definition_for(source.world(), instance)?["capacity"].as_u64();
            let (point_count, furniture_count) = seat_occupancy(
                self,
                &mut tx,
                &context,
                Some(source),
                request,
                &resolved.map_id,
                furniture_id,
                point_id,
            )?;
            if point_count >= capacity as i64
                || total_capacity.is_some_and(|capacity| furniture_count >= capacity as i64)
            {
                return Err(
                    ServerPixelRoomError::new(ServerPixelRoomErrorKind::FurnitureOccupied).into(),
                );
            }
        }
        let now = to_i64(request.updated_at_unix_ms)?;
        let expires = to_i64(
            request
                .updated_at_unix_ms
                .checked_add(30_000)
                .ok_or_else(ServerPixelRoomError::invalid)?,
        )?;
        let direction = resolved.direction.map(direction_name);
        let action = resolved.action.map(character_action_name);
        tx.execute("INSERT INTO yichen_server.pixel_room_world_presence(workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,furniture_instance_id,use_point_id,updated_at_unix_ms,expires_at_unix_ms,direction,character_action,beichen_position_initialized,beichen_position_updated_at_unix_ms) VALUES($1,$2,'beichen',$3,$4,$5,$6,$7,'',$8,$9,$10,$11,$12,$13,false,$10) ON CONFLICT(workspace_id,member_id,actor_kind) DO UPDATE SET view_id=EXCLUDED.view_id,map_id=EXCLUDED.map_id,column_index=EXCLUDED.column_index,row_index=EXCLUDED.row_index,pose=EXCLUDED.pose,status_text='',furniture_instance_id=EXCLUDED.furniture_instance_id,use_point_id=EXCLUDED.use_point_id,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms,expires_at_unix_ms=EXCLUDED.expires_at_unix_ms,direction=EXCLUDED.direction,character_action=EXCLUDED.character_action,beichen_position_initialized=false,beichen_position_updated_at_unix_ms=EXCLUDED.beichen_position_updated_at_unix_ms",
            &[&context.workspace_id, &context.member_id, &request.view_id, &resolved.map_id, &(resolved.position.column as i16), &(resolved.position.row as i16), &pose_name(resolved.pose), &resolved.furniture_instance_id, &resolved.use_point_id, &now, &expires, &direction, &action]).map_err(|_| ServerPixelRoomError::database())?;
        let result = write().map_err(PixelRoomBeichenReservationError::Write)?;
        if result.1 == Some(IdempotencyResultOrigin::Reused) {
            return Ok(result);
        }
        tx.commit()
            .map_err(|_| PixelRoomBeichenReservationError::CommitOutcomeUnknown)?;
        Ok(result)
    }
}
