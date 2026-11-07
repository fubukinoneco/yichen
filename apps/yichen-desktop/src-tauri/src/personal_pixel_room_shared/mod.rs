use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::IdempotencyResultOrigin;
pub(crate) use yichen_contracts::{ServerPixelRoomMapUploadAbort as SharedMapAbort,
    ServerPixelRoomMapWritePart as SharedMapPart};
use yichen_server::ServerPixelRoomPublicationBinding;

use super::{Source, open_store};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};

mod identity;
mod initialize;
mod merge;
mod patch;
mod store;

pub(super) use identity::{require_native_candidate, require_published_source};
pub(super) use store::{capture_draft_base, load_base, save_base, upgrade};
pub(super) use merge::publish as merge_publication;

#[derive(Clone)]
pub(crate) struct SharedRoomMember {
    owner: identity::ServerMemberRoomOwner,
    display_name: String,
}

impl SharedRoomMember {
    fn from_binding(binding: &ServerPixelRoomPublicationBinding) -> Result<Self, &'static str> {
        Ok(Self { owner: identity::ServerMemberRoomOwner::parse(binding.workspace_id(), binding.member_id())?,
            display_name: binding.member_display_name().into() })
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SharedRoomCall {
    Initialize,
    MapPart(SharedMapPart),
    Abort(SharedMapAbort),
}

impl SharedRoomCall {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Initialize => Ok(()),
            Self::MapPart(part) => store::validate_part(part),
            Self::Abort(abort) => abort.validate().map_err(|_| "pixel_room.invalid_payload"),
        }
    }

    pub(crate) fn mutation_id(&self) -> Option<&str> {
        match self { Self::Initialize => None, Self::MapPart(part) => Some(&part.mutation_id), Self::Abort(abort) => Some(&abort.mutation_id) }
    }

    fn fingerprint(&self) -> Result<String, &'static str> {
        let encoded = serde_json::to_vec(self).map_err(|_| "pixel_room.invalid_payload")?;
        Ok(format!("{:x}", Sha256::digest(encoded)))
    }
}

pub(crate) type SharedRoomProvider = Arc<dyn Fn(&ServerPixelRoomPublicationBinding, SharedRoomCall)
    -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> + Send + Sync>;

pub(crate) fn provider(app: AppHandle, scope: AuthenticatedInterconnectScope) -> SharedRoomProvider {
    Arc::new(move |binding, call| {
        let identity = app.state::<DesktopIdentityState>();
        // A retired listener must not select a newly active profile for the same person.
        identity.check_interconnect_scope(&scope)?;
        if scope.native.owner_person_id != binding.owner_person_id()
            || scope.profile.person_id().as_str() != binding.owner_person_id() {
            return Err("pixel_room.published_source_unavailable");
        }
        let source = Source { owner_id: scope.native.owner_person_id.clone(), owner_name: scope.native.display_name.clone(),
            workspace_id: scope.profile.personal_workspace_id().into(),
            directory: scope.profile.paths().personal_workspace_directory().join("pixel-room") };
        let member = SharedRoomMember::from_binding(binding)?;
        call.validate()?;
        let expected = match &call { SharedRoomCall::MapPart(part) => part.expected_binding.as_ref(), _ => None }.cloned();
        let check_expected = || -> Result<(), &'static str> {
            if let Some(expected) = &expected {
                require_map_write_binding(expected, &map_write_binding(&scope, binding))?;
            }
            Ok(())
        };
        check_expected()?;
        identity.check_interconnect_scope(&scope)?;
        let mut connection = open_store(&source.directory)?;
        let result = store::invoke(&mut connection, &source, &member, call, crate::ipc::unix_time_ms()?,
            || {
                let guard = identity.enter_interconnect_commit(&scope)?;
                check_expected()?;
                Ok(guard)
            })?;
        // A scope change after commit makes the reply uncertain, not a rollback or a new intent.
        identity.check_interconnect_scope(&scope)?;
        Ok(result)
    })
}

fn require_map_write_binding(expected: &yichen_contracts::ServerPixelRoomMapWriteBinding,
    actual: &yichen_contracts::ServerPixelRoomMapWriteBinding) -> Result<(), &'static str> {
    if expected != actual { return Err("remote.request_context_changed"); }
    Ok(())
}

pub(crate) fn map_write_binding(scope: &AuthenticatedInterconnectScope, binding: &ServerPixelRoomPublicationBinding)
    -> yichen_contracts::ServerPixelRoomMapWriteBinding {
    yichen_contracts::ServerPixelRoomMapWriteBinding { schema_version: 1, source_epoch: scope.epoch.clone(),
        published_workspace_id: binding.workspace_id().into(), member_id: binding.member_id().into(),
        published_source: yichen_contracts::ServerPixelRoomPublishedSource {
            owner_person_id: binding.owner_person_id().into(), personal_workspace_id: scope.profile.personal_workspace_id().into(),
            owner_member_id: binding.owner_member_id().into(), framework_actor_id: binding.framework_actor_id().map(str::to_owned) } }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) fn restore_schema4_fixture(connection: &rusqlite::Connection) {
    connection.execute_batch("DROP TABLE personal_beichen_placements;
        DROP TABLE draft_publish_base;
        ALTER TABLE world_uploads DROP COLUMN actor_kind;
        ALTER TABLE world_uploads DROP COLUMN published_workspace_id;
        ALTER TABLE world_uploads DROP COLUMN member_id;
        ALTER TABLE world_uploads DROP COLUMN map_id;
        ALTER TABLE world_uploads DROP COLUMN expected_source_revision;
        PRAGMA user_version=4;").expect("original schema4 fixture");
}
