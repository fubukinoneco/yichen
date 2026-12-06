use super::*;
use serde_json::Value;
use crate::server_pixel_room_appearance as appearance;

impl RemoteCapabilityAdapterRegistry {
    pub(crate) fn check_personal_pixel_read(&self,session:&RemoteCapabilitySession<'_>,now:u64)->Result<yichen_server::ServerPixelRoomPublicationBinding,&'static str>{
        self.pixel_room.published_world_binding(&pixel_room_session(session),now).map_err(map_pixel_room_error)
    }
    pub(crate) fn transfer_personal_appearance_host(&self,session:&RemoteCapabilitySession<'_>,
        source:&yichen_contracts::PdiSoftwareSourceRefV1,version:&str,asset:&str,now:u64)
        ->Result<(crate::personal_pixel_room::PersonalAppearanceProjectionSource,yichen_contracts::PersonalAppearanceTransferBinding),&'static str>{
        let published=self.check_personal_pixel_read(session,now)?;
        let host=self.appearance.as_ref().ok_or("pixel_room.appearance_unavailable")?(published.owner_person_id())?;
        let captured=(host.personal_sources)(published.owner_person_id(),source)?;
        let binding=captured.binding(version,asset)?;
        captured.current(&binding).map_err(|_|"pixel_room.source_owner_mismatch")?;Ok((captured,binding))
    }
    pub(super) fn personal_pixel_projection(&self,session:&RemoteCapabilitySession<'_>,now:u64)->Result<Option<Value>,&'static str>{
        let Some(provider)=&self.appearance else{return Ok(None);};
        let published=self.check_personal_pixel_read(session,now)?;
        let host=provider(published.owner_person_id())?;
        let projection=(host.personal_projection)(published.owner_person_id())?;
        if projection["actors"].as_array().is_some_and(|actors|actors.is_empty()){Ok(None)}else{Ok(Some(projection))}
    }
    pub(crate) fn transfer_appearance_host(
        &self,
        session: &RemoteCapabilitySession<'_>,
        member: &str,
        version: &str,
        upload: bool,
        now: u64,
    ) -> Result<(appearance::AppearanceHost, crate::pixel_ai_appearance_cache::AppearanceManifest, String, String), &'static str> {
        let binding = self.pixel_room.published_world_binding(&pixel_room_session(session), now);
        #[cfg(all(test, windows))]
        crate::interconnect_runtime::appearance_test_diagnostics::stage("transfer", "world_binding", &binding);
        let binding = binding.map_err(map_pixel_room_error)?;
        let person = self.pixel_room.published_appearance_person(&pixel_room_session(session), member, None, now);
        #[cfg(all(test, windows))]
        crate::interconnect_runtime::appearance_test_diagnostics::stage("transfer", "qualified_person", &person);
        let person = person.map_err(map_pixel_room_error)?;
        if upload && (member != session.member_id() || member == binding.owner_member_id()) {
            return Err("pixel_room.appearance_owner_selection_read_only");
        }
        let host = self.appearance.as_ref().ok_or("pixel_room.appearance_unavailable")?(binding.owner_person_id())?;
        let manifest = if upload {
            host.cache.manifest(session.workspace_id(), member, version)?
        } else {
            if let Some((_, Some(device))) = host.version(session.workspace_id(), member, binding.owner_member_id())? {
                self.pixel_room.published_appearance_person(&pixel_room_session(session), member, Some(&device), now)
                    .map_err(map_pixel_room_error)?;
            }
            host.manifest(session.workspace_id(), member, &person, binding.owner_member_id(), version)?
        };
        manifest.validate(version, &person)?;
        Ok((host, manifest, person, binding.owner_member_id().into()))
    }
    pub(crate) fn with_pixel_room_appearance(
        mut self,
        provider: appearance::AppearanceProvider,
    ) -> Self {
        self.appearance = Some(provider);
        self
    }
    pub(super) fn invoke_appearance_resource(
        &self,
        operation: &str,
        arguments: &serde_json::Value,
        idempotency: Option<&IdempotencyContext>,
        session: &RemoteCapabilitySession<'_>,
        now: u64,
    ) -> Result<(serde_json::Value, Option<IdempotencyResultOrigin>), &'static str> {
        if crate::personal_pixel_room::is_personal_appearance_read(operation){
            if idempotency.is_some(){return Err("remote.idempotency_unexpected");}
            let source:yichen_contracts::PdiSoftwareSourceRefV1=serde_json::from_value(arguments.get("source_ref").cloned()
                .ok_or("remote.capability_arguments_invalid")?).map_err(|_|"remote.capability_arguments_invalid")?;
            let published=self.check_personal_pixel_read(session,now)?;
            let host=self.appearance.as_ref().ok_or("pixel_room.appearance_unavailable")?(published.owner_person_id())?;
            let captured=(host.personal_sources)(published.owner_person_id(),&source)?;
            let mut value=captured.read(operation,arguments)?;
            if operation==crate::personal_pixel_room::PERSONAL_DESCRIBE{
                value["host_source_ref"]=serde_json::to_value(captured.host_ref()).map_err(|_|"remote.capability_response_invalid")?;
                value["original_server_transfer_context"]=serde_json::to_value(captured.server_context(session.established)?)
                    .map_err(|_|"remote.capability_response_invalid")?;
            }
            return Ok((value,None));
        }
        let binding = self
            .pixel_room
            .published_world_binding(&pixel_room_session(session), now);
        #[cfg(all(test, windows))]
        crate::interconnect_runtime::appearance_test_diagnostics::stage(operation, "world_binding", &binding);
        let binding = binding.map_err(map_pixel_room_error)?;
        let target = if appearance::is_write(operation) || operation == appearance::OWN_PROBE {
            session.member_id()
        } else {
            arguments
                .get("member_id")
                .and_then(serde_json::Value::as_str)
                .ok_or("remote.capability_arguments_invalid")?
        };
        let person = self
            .pixel_room
            .published_appearance_person(&pixel_room_session(session), target, None, now);
        #[cfg(all(test, windows))]
        crate::interconnect_runtime::appearance_test_diagnostics::stage(operation, "qualified_person", &person);
        let person = person.map_err(map_pixel_room_error)?;
        let host =
            self.appearance
                .as_ref()
                .ok_or("pixel_room.appearance_unavailable")?(binding.owner_person_id())?;
        if !appearance::is_write(operation) && operation != appearance::OWN_PROBE {
            if let Some((_, Some(device))) =
                host.version(session.workspace_id(), target, binding.owner_member_id())?
            {
                self.pixel_room
                    .published_appearance_person(
                        &pixel_room_session(session),
                        target,
                        Some(&device),
                        now,
                    )
                    .map_err(map_pixel_room_error)?;
            }
        }
        if operation == appearance::OWN_PROBE {
            if idempotency.is_some() {
                return Err("remote.idempotency_unexpected");
            }
            let version = arguments
                .get("content_version")
                .and_then(serde_json::Value::as_str)
                .ok_or("remote.capability_arguments_invalid")?;
            if arguments.as_object().is_none_or(|args| args.len() != 1) {
                return Err("remote.capability_arguments_invalid");
            }
            crate::pixel_ai_appearance_cache::hex_id(version, 64)?;
            let previous =
                host.version(session.workspace_id(), target, binding.owner_member_id())?;
            let unchanged = previous.as_ref().is_some_and(|(current, device)| {
                current == version && device.as_deref() == Some(session.actor_device_id())
            });
            let current = previous.map(|item| item.0);
            return Ok((
                json!({"member_id":target,"person_id":person,"content_version":current,"unchanged":unchanged}),
                None,
            ));
        }
        if appearance::is_write(operation) {
            if target == binding.owner_member_id() {
                return Err("pixel_room.appearance_owner_selection_read_only");
            }
            let idempotency = idempotency.ok_or("remote.idempotency_required")?;
            let (mut data, origin) = host.cache.apply_mutation(
                session.workspace_id(),
                target,
                &person,
                session.actor_device_id(),
                operation,
                arguments,
                idempotency,
                now,
            )?;
            if operation == appearance::PUBLISH_COMMIT {
                let placement = self.published_room(session, now).and_then(|(_, source)| {
                    crate::server_appearance_placement::reconcile(&host.cache, &self.pixel_room,
                        &pixel_room_session(session), &source.world, Some(target), now)
                });
                if let Err(code) = placement {
                    // The appearance is already committed. Keep its original success
                    // receipt and the durable repair marker, never claim no effect.
                    crate::interconnect_debug::record("server.appearance_placement", Some(code), 0, None, None);
                }
            }
            if operation == appearance::PUBLISH_PART && data["complete"] == true {
                let version = arguments["content_version"]
                    .as_str()
                    .ok_or("remote.capability_arguments_invalid")?;
                let manifest = host
                    .cache
                    .manifest(session.workspace_id(), target, version)?;
                host.warm_matching_assets(&manifest)?;
                let mut missing = Vec::new();
                for asset in &manifest.assets {
                    if !host.cache.has_blob(asset)? {
                        missing.push(asset.asset_id.clone());
                    }
                }
                data["missing_asset_ids"] = json!(missing);
            }
            return Ok((data, Some(origin)));
        }
        if idempotency.is_some() {
            return Err("remote.idempotency_unexpected");
        }
        Ok((
            host.read(
                operation,
                arguments,
                session.workspace_id(),
                &person,
                binding.owner_member_id(),
            )?,
            None,
        ))
    }
    pub(super) fn enrich_appearance_versions(
        &self,
        page: &mut yichen_contracts::ServerPixelRoomWorldPresencePage,
        session: &RemoteCapabilitySession<'_>,
        binding: &yichen_server::ServerPixelRoomPublicationBinding,
        now: u64,
    ) {
        let Some(provider) = &self.appearance else {
            return;
        };
        let Ok(host) = provider(binding.owner_person_id()) else {
            return;
        };
        let members: Vec<String> = page
            .actors
            .iter()
            .filter_map(|actor| actor.member_id.clone())
            .collect();
        let Ok(versions) = host.cache.versions(session.workspace_id(), &members) else {
            return;
        };
        let Ok(publishers) = self
            .pixel_room
            .published_appearance_publishers(&pixel_room_session(session), now)
        else {
            return;
        };
        for actor in &mut page.actors {
            if actor.actor_id != "beichen" && !actor.actor_id.starts_with("beichen:") {
                continue;
            }
            let member = actor
                .member_id
                .as_deref()
                .unwrap_or(binding.owner_member_id());
            if member == binding.owner_member_id() {
                actor.appearance_version = Some(host.selected.content_version.clone());
            } else if let Some((version, device)) = versions.get(member) {
                if publishers.contains(&(member.to_owned(), device.clone())) {
                    actor.appearance_version = Some(version.clone());
                }
            }
        }
    }
}
