use std::error::Error;
use std::fmt;
use std::sync::{Mutex, RwLock};

use postgres::{Client, GenericClient};
use yichen_contracts::{
    ComponentServiceMode, ServerContentKind, ServerVisibilityTargetKind,
    WORKSPACE_PAGE_SCHEMA_VERSION, WorkspaceChannelDeclaration, WorkspaceComponentSlot,
    WorkspaceEntryKind, WorkspaceFixedModuleDeclaration, WorkspaceFixedModuleKind,
    WorkspaceMissingComponent, WorkspaceModuleServiceMode, WorkspacePageAvailability,
    WorkspacePageDeclaration,
};

use crate::access_policy::{advance_policy_generation, current_policy_generation, role_is_allowed};

pub struct ServerWorkspacePageRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    pub session_policy_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerWorkspaceContentExport {
    pub content_id: String,
    pub display_name: String,
    pub kind: ServerContentKind,
    pub module_kind: Option<WorkspaceFixedModuleKind>,
    pub source_availability: WorkspacePageAvailability,
    pub enabled: bool,
    pub allowed_role_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerWorkspaceContentCatalog {
    pub fixed_modules: Vec<WorkspaceFixedModuleDeclaration>,
    pub components: Vec<WorkspaceComponentSlot>,
    pub channels: Vec<WorkspaceChannelDeclaration>,
    pub missing_components: Vec<WorkspaceMissingComponent>,
}

pub struct PostgresServerWorkspacePageStore {
    client: Mutex<Client>,
    catalog: RwLock<ServerWorkspaceContentCatalog>,
}

impl PostgresServerWorkspacePageStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            catalog: RwLock::new(ServerWorkspaceContentCatalog {
                fixed_modules: Vec::new(),
                components: Vec::new(),
                channels: Vec::new(),
                missing_components: Vec::new(),
            }),
        }
    }

    #[must_use]
    pub fn with_catalog(client: Client, catalog: ServerWorkspaceContentCatalog) -> Self {
        Self {
            client: Mutex::new(client),
            catalog: RwLock::new(catalog),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerWorkspacePageError> {
        self.client
            .into_inner()
            .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::Unavailable))
    }

    pub fn replace_catalog(
        &self,
        catalog: ServerWorkspaceContentCatalog,
    ) -> Result<(), ServerWorkspacePageError> {
        *self.catalog.write().map_err(|_| {
            ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::Unavailable)
        })? = catalog;
        Ok(())
    }

    pub fn page_for_session(
        &self,
        request: &ServerWorkspacePageRequest,
    ) -> Result<WorkspacePageDeclaration, ServerWorkspacePageError> {
        validate_request(request)?;
        let catalog = self.catalog_snapshot()?;
        let mut client = self.lock_client()?;
        let context = load_context(&mut client, request)?;
        let mut fixed_modules = builtin_exports(&mut client, &request.workspace_id)?
            .into_iter()
            .filter_map(|export| {
                if !builtin_export_is_projectable(&export)
                    || !(if context.authorization_active && !context.is_owner {
                        matches!(
                            export.content_id.as_str(),
                            "server.forum" | "server.conversation" | "server.pixel_room"
                        )
                    } else {
                        content_access_allowed(
                            context.is_owner,
                            &context.primary_role_id,
                            &export.allowed_role_ids,
                        )
                    })
                {
                    return None;
                }
                Some(fixed_module(
                    &export.content_id,
                    &export.display_name,
                    export.module_kind?,
                    effective_availability(export.source_availability, export.enabled),
                ))
            })
            .collect::<Vec<_>>();
        for module in &catalog.fixed_modules {
            if !fixed_module_is_projectable(module) {
                continue;
            }
            if !(if context.authorization_active && !context.is_owner {
                context
                    .permissions
                    .contains(&format!("module:{}:manage", module.module_id))
            } else {
                content_visible_to_role(
                    &mut client,
                    &request.workspace_id,
                    ServerVisibilityTargetKind::FixedModule,
                    &module.module_id,
                    context.is_owner,
                    &context.primary_role_id,
                )?
            }) || !export_enabled(&mut client, &request.workspace_id, &module.module_id)?
            {
                continue;
            }
            let mut projected = module.clone();
            projected.availability = module.availability;
            fixed_modules.push(projected);
        }
        fixed_modules.sort_by(|left, right| left.module_id.cmp(&right.module_id));
        fixed_modules.dedup_by(|left, right| left.module_id == right.module_id);
        let mut components = Vec::new();
        for component in &catalog.components {
            if !component_is_projectable(component) {
                continue;
            }
            if !(if context.authorization_active && !context.is_owner {
                context
                    .permissions
                    .contains(&format!("component:{}:use", component.component_id))
            } else {
                content_visible_to_role(
                    &mut client,
                    &request.workspace_id,
                    ServerVisibilityTargetKind::Component,
                    &component.component_id,
                    context.is_owner,
                    &context.primary_role_id,
                )?
            }) || !export_enabled(&mut client, &request.workspace_id, &component.component_id)?
            {
                continue;
            }
            let mut projected = component.clone();
            projected.availability = component.availability;
            components.push(projected);
        }
        components.sort_by(|left, right| left.component_id.cmp(&right.component_id));
        components.dedup_by(|left, right| left.component_id == right.component_id);
        let mut channels = Vec::new();
        for channel in &catalog.channels {
            if context.authorization_active && !context.is_owner {
                continue;
            }
            if !channel_is_projectable(channel)
                || !export_enabled(&mut client, &request.workspace_id, &channel.channel_id)?
                || !content_visible_to_role(
                    &mut client,
                    &request.workspace_id,
                    ServerVisibilityTargetKind::ServiceShortcut,
                    &channel.channel_id,
                    context.is_owner,
                    &context.primary_role_id,
                )?
            {
                continue;
            }
            channels.push(channel.clone());
        }
        channels.sort_by(|left, right| left.channel_id.cmp(&right.channel_id));
        channels.dedup_by(|left, right| left.channel_id == right.channel_id);
        let page = WorkspacePageDeclaration {
            public_description: context.public_description,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: context.workspace_id,
            display_name: context.display_name,
            kind: WorkspaceEntryKind::Server,
            fixed_modules,
            components,
            channels,
            missing_components: Vec::new(),
        };
        page.validate().map_err(|_| {
            ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord)
        })?;
        Ok(page)
    }

    pub fn content_exports(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<ServerWorkspaceContentExport>, ServerWorkspacePageError> {
        validate_hex(workspace_id, 32)?;
        let catalog = self.catalog_snapshot()?;
        let mut client = self.lock_client()?;
        content_exports(&mut client, workspace_id, &catalog)
    }

    pub fn set_content_enabled(
        &self,
        workspace_id: &str,
        content_id: &str,
        enabled: bool,
        updated_at_unix_ms: u64,
    ) -> Result<(), ServerWorkspacePageError> {
        let catalog = self.catalog_snapshot()?;
        let (generation, roles) = {
            let mut client = self.lock_client()?;
            let generation = client
                .query_opt(
                    "SELECT policy_generation FROM yichen_server.policy_state
                     WHERE workspace_id = $1",
                    &[&workspace_id],
                )
                .map_err(|_| ServerWorkspacePageError::database())?
                .ok_or_else(|| {
                    ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::NotFound)
                })?;
            let roles = allowed_roles_for_configurable_content(
                &mut client,
                workspace_id,
                configurable_content_target_kind(&catalog, content_id).ok_or_else(|| {
                    ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::InvalidInput)
                })?,
                content_id,
            )?;
            (from_i64(generation.get(0))?, roles)
        };
        self.set_content_access(
            workspace_id,
            content_id,
            enabled,
            &roles,
            generation,
            updated_at_unix_ms,
        )
    }

    pub fn set_content_access(
        &self,
        workspace_id: &str,
        content_id: &str,
        enabled: bool,
        allowed_role_ids: &[String],
        expected_policy_generation: u64,
        updated_at_unix_ms: u64,
    ) -> Result<(), ServerWorkspacePageError> {
        validate_hex(workspace_id, 32)?;
        if !valid_content_id(content_id)
            || allowed_role_ids.is_empty()
            || expected_policy_generation == 0
            || updated_at_unix_ms == 0
            || allowed_role_ids.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(ServerWorkspacePageError::new(
                ServerWorkspacePageErrorKind::InvalidInput,
            ));
        }
        let catalog = self.catalog_snapshot()?;
        let target_kind =
            configurable_content_target_kind(&catalog, content_id).ok_or_else(|| {
                ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::InvalidInput)
            })?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerWorkspacePageError::database())?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421101)", &[])
            .map_err(|_| ServerWorkspacePageError::database())?;
        let current = current_policy_generation(&mut transaction, workspace_id)
            .map_err(|_| ServerWorkspacePageError::database())?
            .ok_or_else(|| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::NotFound))?;
        if current != expected_policy_generation {
            return Err(ServerWorkspacePageError::new(
                ServerWorkspacePageErrorKind::StalePolicy,
            ));
        }
        for role_id in allowed_role_ids {
            if transaction
                .query_opt(
                    "SELECT 1 FROM yichen_server.server_roles
                     WHERE workspace_id = $1 AND role_id = $2",
                    &[&workspace_id, role_id],
                )
                .map_err(|_| ServerWorkspacePageError::database())?
                .is_none()
            {
                return Err(ServerWorkspacePageError::new(
                    ServerWorkspacePageErrorKind::InvalidInput,
                ));
            }
        }
        let next_generation = current.checked_add(1).ok_or_else(|| {
            ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::StalePolicy)
        })?;
        let updated_at = i64::try_from(updated_at_unix_ms).map_err(|_| {
            ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::InvalidInput)
        })?;
        if content_id == "server.beichen_chat"
            && enabled
            && !required_export_enabled(&mut transaction, workspace_id, content_id)?
        {
            crate::conversation::begin_framework_capture(&mut transaction, workspace_id)
                .map_err(|_| ServerWorkspacePageError::database())?;
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.workspace_content_exports (
                    workspace_id, content_id, enabled, updated_at_unix_ms,
                    allowed_role_ids_json
                 ) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (workspace_id, content_id) DO UPDATE
                 SET enabled = EXCLUDED.enabled,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
                     allowed_role_ids_json = EXCLUDED.allowed_role_ids_json",
                &[
                    &workspace_id,
                    &content_id,
                    &enabled,
                    &updated_at,
                    &serde_json::to_string(allowed_role_ids).map_err(|_| {
                        ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::InvalidInput)
                    })?,
                ],
            )
            .map_err(|_| ServerWorkspacePageError::database())?;
        transaction
            .execute(
                "INSERT INTO yichen_server.visibility_rules (
                    workspace_id, target_kind, target_id, allowed_role_ids_json,
                    policy_generation, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (workspace_id, target_kind, target_id) DO UPDATE
                 SET allowed_role_ids_json = EXCLUDED.allowed_role_ids_json,
                     policy_generation = EXCLUDED.policy_generation,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &workspace_id,
                    &target_kind_as_str(target_kind),
                    &content_id,
                    &serde_json::to_string(allowed_role_ids).map_err(|_| {
                        ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::InvalidInput)
                    })?,
                    &i64::try_from(next_generation).map_err(|_| {
                        ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::InvalidInput)
                    })?,
                    &updated_at,
                ],
            )
            .map_err(|_| ServerWorkspacePageError::database())?;
        if advance_policy_generation(&mut transaction, workspace_id, current, updated_at_unix_ms)
            .map_err(|_| ServerWorkspacePageError::database())?
            != Some(next_generation)
        {
            return Err(ServerWorkspacePageError::new(
                ServerWorkspacePageErrorKind::StalePolicy,
            ));
        }
        transaction
            .commit()
            .map_err(|_| ServerWorkspacePageError::database())?;
        Ok(())
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerWorkspacePageError> {
        self.client
            .lock()
            .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::Unavailable))
    }

    fn catalog_snapshot(&self) -> Result<ServerWorkspaceContentCatalog, ServerWorkspacePageError> {
        self.catalog
            .read()
            .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::Unavailable))
            .map(|catalog| catalog.clone())
    }
}

struct ServerPageContext {
    workspace_id: String,
    display_name: String,
    public_description: Option<String>,
    is_owner: bool,
    primary_role_id: String,
    authorization_active: bool,
    permissions: std::collections::BTreeSet<String>,
}

fn load_context(
    client: &mut Client,
    request: &ServerWorkspacePageRequest,
) -> Result<ServerPageContext, ServerWorkspacePageError> {
    let mut tx = client
        .transaction()
        .map_err(|_| ServerWorkspacePageError::database())?;
    let active = crate::authorization::authorization_active(&mut tx, &request.workspace_id)
        .map_err(|_| ServerWorkspacePageError::database())?;
    let row = tx
        .query_opt(
            "SELECT w.display_name, s.state, s.policy_generation,
                    m.status, p.policy_generation, m.role, m.primary_role_id, w.public_description
             FROM yichen_server.short_sessions s
             JOIN yichen_server.workspaces w
               ON w.workspace_id = s.workspace_id
             JOIN yichen_server.members m
               ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
             JOIN yichen_server.policy_state p
               ON p.workspace_id = s.workspace_id
             WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3",
            &[
                &request.workspace_id,
                &request.session_id,
                &request.member_id,
            ],
        )
        .map_err(|_| ServerWorkspacePageError::database())?
        .ok_or_else(|| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::NotFound))?;
    let display_name: String = row.get(0);
    let session_state: String = row.get(1);
    let session_generation = from_i64(row.get(2))?;
    let member_status: String = row.get(3);
    let current_generation = from_i64(row.get(4))?;
    let member_role: String = row.get(5);
    let primary_role_id: String = row.get(6);
    if session_state != "active" || member_status != "active" {
        return Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::AccessDenied,
        ));
    }
    if session_generation != request.session_policy_generation
        || current_generation != request.session_policy_generation
    {
        return Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::StalePolicy,
        ));
    }
    let is_owner = match member_role.as_str() {
        "owner" => true,
        "core_administrator" | "administrator" | "member" | "custom" => false,
        _ => {
            return Err(ServerWorkspacePageError::new(
                ServerWorkspacePageErrorKind::CorruptRecord,
            ));
        }
    };
    let mut permissions = std::collections::BTreeSet::new();
    if active && !is_owner {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| ServerWorkspacePageError::database())?
            .as_millis();
        let authorization = crate::authorization::shared_authorization_if_active(
            &mut tx,
            &request.workspace_id,
            &request.session_id,
            crate::authorization::SharedAuthorizationRequirement::Baseline(
                crate::authorization::ServerSharedBaseline::MemberConversation,
            ),
            u64::try_from(now).map_err(|_| ServerWorkspacePageError::database())?,
        )
        .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::AccessDenied))?
        .ok_or_else(|| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::AccessDenied))?;
        if authorization.member_id != request.member_id {
            return Err(ServerWorkspacePageError::new(
                ServerWorkspacePageErrorKind::AccessDenied,
            ));
        }
        let catalog = crate::authorization::current_catalog(&mut tx, &request.workspace_id)
            .map_err(|_| ServerWorkspacePageError::database())?;
        permissions = authorization
            .snapshot
            .grants
            .iter()
            .filter(|grant| catalog.permits(&authorization.snapshot, &grant.permission_id))
            .map(|grant| grant.permission_id.clone())
            .collect();
    }
    tx.commit()
        .map_err(|_| ServerWorkspacePageError::database())?;
    Ok(ServerPageContext {
        public_description: row.get(7),
        workspace_id: request.workspace_id.clone(),
        display_name,
        is_owner,
        primary_role_id,
        authorization_active: active,
        permissions,
    })
}

fn forum_enabled(
    client: &mut Client,
    workspace_id: &str,
) -> Result<bool, ServerWorkspacePageError> {
    let row = client
        .query_opt(
            "SELECT enabled FROM yichen_server.forum_settings WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerWorkspacePageError::database())?;
    row.ok_or_else(|| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord))?
        .try_get(0)
        .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord))
}

fn builtin_exports(
    client: &mut Client,
    workspace_id: &str,
) -> Result<Vec<ServerWorkspaceContentExport>, ServerWorkspacePageError> {
    let forum_service_enabled = forum_enabled(client, workspace_id)?;
    // Forum predates explicit export rows and remains enabled for existing
    // servers unless an owner has stored a policy override.
    let forum_policy_enabled =
        export_enabled_with_default(client, workspace_id, "server.forum", true)?;
    let beichen_chat_enabled =
        required_export_enabled(client, workspace_id, "server.beichen_chat")?;
    let pixel_room_enabled = required_export_enabled(client, workspace_id, "server.pixel_room")?;
    let (forum_source_availability, forum_enabled) =
        forum_export_state(forum_service_enabled, forum_policy_enabled);
    let mut exports = vec![
        ServerWorkspaceContentExport {
            content_id: "server.conversation".to_owned(),
            display_name: "成员对话".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::Conversation),
            source_availability: WorkspacePageAvailability::Available,
            enabled: true,
            // Member conversation is a fixed workspace service. It is not
            // governed by the owner's optional content visibility switches.
            allowed_role_ids: builtin_content_allowed_roles(
                client,
                workspace_id,
                "server.conversation",
            )?,
        },
        ServerWorkspaceContentExport {
            content_id: "server.beichen_chat".to_owned(),
            display_name: "北辰对话".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::BeichenChat),
            source_availability: WorkspacePageAvailability::Available,
            enabled: beichen_chat_enabled,
            allowed_role_ids: builtin_content_allowed_roles(
                client,
                workspace_id,
                "server.beichen_chat",
            )?,
        },
        ServerWorkspaceContentExport {
            content_id: "server.pixel_room".to_owned(),
            display_name: "像素房间".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::PixelRoom),
            source_availability: WorkspacePageAvailability::Available,
            enabled: pixel_room_enabled,
            // Entry visibility follows the owner's saved role policy. Once a
            // member enters, structure changes still require core administrator.
            allowed_role_ids: builtin_content_allowed_roles(
                client,
                workspace_id,
                "server.pixel_room",
            )?,
        },
        ServerWorkspaceContentExport {
            content_id: "server.repository".to_owned(),
            display_name: "仓库".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::Repository),
            source_availability: WorkspacePageAvailability::Missing,
            enabled: false,
            allowed_role_ids: builtin_content_allowed_roles(
                client,
                workspace_id,
                "server.repository",
            )?,
        },
        ServerWorkspaceContentExport {
            content_id: "server.forum".to_owned(),
            display_name: "论坛".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::Forum),
            // The forum adapter is part of the server runtime even while its
            // owner switch is off. Keeping the source available is what makes
            // a disabled forum configurable and therefore re-enableable.
            source_availability: forum_source_availability,
            enabled: forum_enabled,
            allowed_role_ids: builtin_content_allowed_roles(client, workspace_id, "server.forum")?,
        },
    ];
    exports.sort_by(|left, right| left.content_id.cmp(&right.content_id));
    Ok(exports)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuiltinContentRolePolicy {
    FixedAllWorkspaceRoles,
    SavedRuleWithAllRolesFallback,
}

fn builtin_content_role_policy(
    content_id: &str,
) -> Result<BuiltinContentRolePolicy, ServerWorkspacePageError> {
    match content_id {
        "server.conversation" => Ok(BuiltinContentRolePolicy::FixedAllWorkspaceRoles),
        "server.beichen_chat" | "server.pixel_room" | "server.repository" | "server.forum" => {
            Ok(BuiltinContentRolePolicy::SavedRuleWithAllRolesFallback)
        }
        _ => Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::InvalidInput,
        )),
    }
}

fn builtin_content_allowed_roles(
    client: &mut Client,
    workspace_id: &str,
    content_id: &str,
) -> Result<Vec<String>, ServerWorkspacePageError> {
    match builtin_content_role_policy(content_id)? {
        BuiltinContentRolePolicy::FixedAllWorkspaceRoles => {
            all_workspace_roles(client, workspace_id)
        }
        BuiltinContentRolePolicy::SavedRuleWithAllRolesFallback => allowed_roles_for_content(
            client,
            workspace_id,
            ServerVisibilityTargetKind::FixedModule,
            content_id,
        ),
    }
}

const fn forum_export_state(
    service_enabled: bool,
    policy_enabled: bool,
) -> (WorkspacePageAvailability, bool) {
    (
        WorkspacePageAvailability::Available,
        service_enabled && policy_enabled,
    )
}

fn builtin_export_is_projectable(export: &ServerWorkspaceContentExport) -> bool {
    export.source_availability == WorkspacePageAvailability::Available
        && export.enabled
        && export.content_id != "server.beichen_chat"
}

fn fixed_module_is_projectable(module: &WorkspaceFixedModuleDeclaration) -> bool {
    module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
        && module.availability == WorkspacePageAvailability::Available
}

fn component_is_projectable(component: &WorkspaceComponentSlot) -> bool {
    component.service_mode == Some(ComponentServiceMode::WorkspaceService)
        && component.availability == WorkspacePageAvailability::Available
}

fn channel_is_projectable(channel: &WorkspaceChannelDeclaration) -> bool {
    channel.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
        && channel.availability == WorkspacePageAvailability::Available
}

fn content_exports(
    client: &mut Client,
    workspace_id: &str,
    catalog: &ServerWorkspaceContentCatalog,
) -> Result<Vec<ServerWorkspaceContentExport>, ServerWorkspacePageError> {
    let mut exports = builtin_exports(client, workspace_id)?;
    for module in &catalog.fixed_modules {
        exports.push(ServerWorkspaceContentExport {
            content_id: module.module_id.clone(),
            display_name: module.display_name.clone(),
            kind: ServerContentKind::Module,
            module_kind: Some(module.kind),
            source_availability: if module.service_mode
                == Some(WorkspaceModuleServiceMode::WorkspaceService)
            {
                module.availability
            } else {
                WorkspacePageAvailability::Incompatible
            },
            enabled: export_enabled(client, workspace_id, &module.module_id)?,
            allowed_role_ids: allowed_roles_for_dynamic_content(
                client,
                workspace_id,
                ServerVisibilityTargetKind::FixedModule,
                &module.module_id,
            )?,
        });
    }
    for component in &catalog.components {
        exports.push(ServerWorkspaceContentExport {
            content_id: component.component_id.clone(),
            display_name: component.display_name.clone(),
            kind: ServerContentKind::Component,
            module_kind: None,
            source_availability: if component.service_mode
                == Some(ComponentServiceMode::WorkspaceService)
            {
                component.availability
            } else {
                WorkspacePageAvailability::Incompatible
            },
            enabled: export_enabled(client, workspace_id, &component.component_id)?,
            allowed_role_ids: allowed_roles_for_dynamic_content(
                client,
                workspace_id,
                ServerVisibilityTargetKind::Component,
                &component.component_id,
            )?,
        });
    }
    for missing in &catalog.missing_components {
        if exports
            .iter()
            .any(|export| export.content_id == missing.component_id)
        {
            continue;
        }
        exports.push(ServerWorkspaceContentExport {
            content_id: missing.component_id.clone(),
            display_name: missing.component_id.clone(),
            kind: ServerContentKind::Component,
            module_kind: None,
            source_availability: WorkspacePageAvailability::Missing,
            enabled: export_enabled(client, workspace_id, &missing.component_id)?,
            allowed_role_ids: allowed_roles_for_dynamic_content(
                client,
                workspace_id,
                ServerVisibilityTargetKind::Component,
                &missing.component_id,
            )?,
        });
    }
    for channel in &catalog.channels {
        exports.push(ServerWorkspaceContentExport {
            content_id: channel.channel_id.clone(),
            display_name: channel.display_name.clone(),
            kind: ServerContentKind::Channel,
            module_kind: None,
            source_availability: if channel.service_mode
                == Some(WorkspaceModuleServiceMode::WorkspaceService)
            {
                channel.availability
            } else {
                WorkspacePageAvailability::Incompatible
            },
            enabled: export_enabled(client, workspace_id, &channel.channel_id)?,
            allowed_role_ids: allowed_roles_for_dynamic_content(
                client,
                workspace_id,
                ServerVisibilityTargetKind::ServiceShortcut,
                &channel.channel_id,
            )?,
        });
    }
    exports.sort_by(|left, right| left.content_id.cmp(&right.content_id));
    exports.dedup_by(|left, right| left.content_id == right.content_id);
    Ok(exports)
}

const fn effective_availability(
    source: WorkspacePageAvailability,
    enabled: bool,
) -> WorkspacePageAvailability {
    if enabled {
        source
    } else {
        WorkspacePageAvailability::Blocked
    }
}

fn content_visible_to_role(
    client: &mut Client,
    workspace_id: &str,
    target_kind: ServerVisibilityTargetKind,
    content_id: &str,
    is_owner: bool,
    role_id: &str,
) -> Result<bool, ServerWorkspacePageError> {
    allowed_roles_for_dynamic_content(client, workspace_id, target_kind, content_id)
        .map(|roles| content_access_allowed(is_owner, role_id, &roles))
}

fn content_access_allowed(
    is_owner: bool,
    primary_role_id: &str,
    allowed_role_ids: &[String],
) -> bool {
    is_owner || role_is_allowed(primary_role_id, allowed_role_ids)
}

fn allowed_roles_for_content(
    client: &mut Client,
    workspace_id: &str,
    target_kind: ServerVisibilityTargetKind,
    content_id: &str,
) -> Result<Vec<String>, ServerWorkspacePageError> {
    allowed_roles_for_content_with_fallback(
        client,
        workspace_id,
        target_kind,
        content_id,
        MissingVisibilityRule::AllWorkspaceRoles,
    )
}

fn allowed_roles_for_dynamic_content(
    client: &mut Client,
    workspace_id: &str,
    target_kind: ServerVisibilityTargetKind,
    content_id: &str,
) -> Result<Vec<String>, ServerWorkspacePageError> {
    allowed_roles_for_content_with_fallback(
        client,
        workspace_id,
        target_kind,
        content_id,
        MissingVisibilityRule::CoreAdministratorOnly,
    )
}

fn allowed_roles_for_configurable_content(
    client: &mut Client,
    workspace_id: &str,
    target_kind: ServerVisibilityTargetKind,
    content_id: &str,
) -> Result<Vec<String>, ServerWorkspacePageError> {
    if matches!(
        content_id,
        "server.forum" | "server.beichen_chat" | "server.pixel_room"
    ) {
        allowed_roles_for_content(client, workspace_id, target_kind, content_id)
    } else {
        allowed_roles_for_dynamic_content(client, workspace_id, target_kind, content_id)
    }
}

#[derive(Clone, Copy)]
enum MissingVisibilityRule {
    AllWorkspaceRoles,
    CoreAdministratorOnly,
}

impl MissingVisibilityRule {
    const fn role_id(self) -> Option<&'static str> {
        match self {
            Self::AllWorkspaceRoles => None,
            Self::CoreAdministratorOnly => Some("core_administrator"),
        }
    }
}

fn allowed_roles_for_content_with_fallback(
    client: &mut Client,
    workspace_id: &str,
    target_kind: ServerVisibilityTargetKind,
    content_id: &str,
    fallback: MissingVisibilityRule,
) -> Result<Vec<String>, ServerWorkspacePageError> {
    let rule = client
        .query_opt(
            "SELECT allowed_role_ids_json FROM yichen_server.visibility_rules
             WHERE workspace_id = $1 AND target_kind = $2 AND target_id = $3",
            &[&workspace_id, &target_kind_as_str(target_kind), &content_id],
        )
        .map_err(|_| ServerWorkspacePageError::database())?;
    let mut roles = if let Some(rule) = rule {
        serde_json::from_str::<Vec<String>>(rule.get(0)).map_err(|_| {
            ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord)
        })?
    } else {
        let rows = match fallback.role_id() {
            None => client.query(
                "SELECT role_id FROM yichen_server.server_roles
                 WHERE workspace_id = $1 ORDER BY role_id ASC",
                &[&workspace_id],
            ),
            Some(role_id) => client.query(
                "SELECT role_id FROM yichen_server.server_roles
                 WHERE workspace_id = $1 AND role_id = $2",
                &[&workspace_id, &role_id],
            ),
        }
        .map_err(|_| ServerWorkspacePageError::database())?;
        rows.into_iter()
            .map(|row| row.get(0))
            .collect::<Vec<String>>()
    };
    roles.sort();
    roles.dedup();
    if roles.is_empty() {
        return Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::CorruptRecord,
        ));
    }
    Ok(roles)
}

fn all_workspace_roles(
    client: &mut Client,
    workspace_id: &str,
) -> Result<Vec<String>, ServerWorkspacePageError> {
    let roles = client
        .query(
            "SELECT role_id FROM yichen_server.server_roles
             WHERE workspace_id = $1 ORDER BY role_id ASC",
            &[&workspace_id],
        )
        .map_err(|_| ServerWorkspacePageError::database())?
        .into_iter()
        .map(|row| row.get(0))
        .collect::<Vec<String>>();
    if roles.is_empty() {
        return Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::CorruptRecord,
        ));
    }
    Ok(roles)
}

const fn target_kind_as_str(value: ServerVisibilityTargetKind) -> &'static str {
    match value {
        ServerVisibilityTargetKind::FixedModule => "fixed_module",
        ServerVisibilityTargetKind::Component => "component",
        ServerVisibilityTargetKind::ResourceFolder => "resource_folder",
        ServerVisibilityTargetKind::ForumBoard => "forum_board",
        ServerVisibilityTargetKind::Repository => "repository",
        ServerVisibilityTargetKind::ServiceShortcut => "service_shortcut",
    }
}

fn export_enabled(
    client: &mut Client,
    workspace_id: &str,
    content_id: &str,
) -> Result<bool, ServerWorkspacePageError> {
    export_enabled_with_default(client, workspace_id, content_id, false)
}

fn export_enabled_with_default(
    client: &mut Client,
    workspace_id: &str,
    content_id: &str,
    default_enabled: bool,
) -> Result<bool, ServerWorkspacePageError> {
    client
        .query_opt(
            "SELECT enabled FROM yichen_server.workspace_content_exports
             WHERE workspace_id = $1 AND content_id = $2",
            &[&workspace_id, &content_id],
        )
        .map(|row| resolved_export_enabled(row.map(|row| row.get(0)), default_enabled))
        .map_err(|_| ServerWorkspacePageError::database())
}

const fn resolved_export_enabled(stored: Option<bool>, default_enabled: bool) -> bool {
    match stored {
        Some(enabled) => enabled,
        None => default_enabled,
    }
}

fn required_export_enabled(
    client: &mut impl GenericClient,
    workspace_id: &str,
    content_id: &str,
) -> Result<bool, ServerWorkspacePageError> {
    client
        .query_opt(
            "SELECT enabled FROM yichen_server.workspace_content_exports
             WHERE workspace_id = $1 AND content_id = $2",
            &[&workspace_id, &content_id],
        )
        .map_err(|_| ServerWorkspacePageError::database())?
        .ok_or_else(|| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord))?
        .try_get(0)
        .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord))
}

fn fixed_module(
    module_id: &str,
    display_name: &str,
    kind: WorkspaceFixedModuleKind,
    availability: WorkspacePageAvailability,
) -> WorkspaceFixedModuleDeclaration {
    WorkspaceFixedModuleDeclaration {
        module_id: module_id.to_owned(),
        display_name: display_name.to_owned(),
        kind,
        availability,
        service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
    }
}

fn validate_request(request: &ServerWorkspacePageRequest) -> Result<(), ServerWorkspacePageError> {
    validate_hex(&request.workspace_id, 32)?;
    validate_hex(&request.session_id, 32)?;
    validate_hex(&request.member_id, 32)?;
    if request.session_policy_generation == 0 {
        return Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerWorkspacePageError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerWorkspacePageError::new(
            ServerWorkspacePageErrorKind::InvalidInput,
        ));
    }
    Ok(())
}

fn valid_content_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

fn configurable_content_target_kind(
    catalog: &ServerWorkspaceContentCatalog,
    content_id: &str,
) -> Option<ServerVisibilityTargetKind> {
    if content_id == "server.forum"
        || content_id == "server.beichen_chat"
        || content_id == "server.pixel_room"
        || catalog.fixed_modules.iter().any(|module| {
            module.module_id == content_id
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
                && module.availability == WorkspacePageAvailability::Available
        })
    {
        Some(ServerVisibilityTargetKind::FixedModule)
    } else if catalog.components.iter().any(|component| {
        component.component_id == content_id
            && component.service_mode == Some(ComponentServiceMode::WorkspaceService)
            && component.availability == WorkspacePageAvailability::Available
    }) {
        Some(ServerVisibilityTargetKind::Component)
    } else if catalog.channels.iter().any(|channel| {
        channel.channel_id == content_id
            && channel.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
            && channel.availability == WorkspacePageAvailability::Available
    }) {
        Some(ServerVisibilityTargetKind::ServiceShortcut)
    } else {
        None
    }
}

fn from_i64(value: i64) -> Result<u64, ServerWorkspacePageError> {
    u64::try_from(value)
        .map_err(|_| ServerWorkspacePageError::new(ServerWorkspacePageErrorKind::CorruptRecord))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerWorkspacePageErrorKind {
    InvalidInput,
    Unavailable,
    DatabaseFailure,
    NotFound,
    AccessDenied,
    StalePolicy,
    CorruptRecord,
}

#[derive(Debug)]
pub struct ServerWorkspacePageError {
    kind: ServerWorkspacePageErrorKind,
}

impl ServerWorkspacePageError {
    const fn new(kind: ServerWorkspacePageErrorKind) -> Self {
        Self { kind }
    }

    const fn database() -> Self {
        Self::new(ServerWorkspacePageErrorKind::DatabaseFailure)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerWorkspacePageErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerWorkspacePageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen server workspace page error: {:?}",
            self.kind
        )
    }
}

impl Error for ServerWorkspacePageError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_page_module_ids_are_declarative_only() {
        let module = fixed_module(
            "server.forum",
            "论坛",
            WorkspaceFixedModuleKind::Forum,
            WorkspacePageAvailability::Available,
        );
        assert_eq!(module.module_id, "server.forum");
        assert!(!module.module_id.contains("script"));
    }

    #[test]
    fn owner_bypasses_content_role_filter_but_other_members_do_not() {
        let allowed = vec!["member".to_owned()];
        assert!(content_access_allowed(true, "core_administrator", &allowed));
        assert!(content_access_allowed(true, "core_administrator", &[]));
        assert!(content_access_allowed(false, "member", &allowed));
        assert!(!content_access_allowed(
            false,
            "core_administrator",
            &allowed
        ));
    }

    #[test]
    fn disabled_forum_remains_a_configurable_available_source() {
        let (availability, enabled) = forum_export_state(false, false);
        assert_eq!(availability, WorkspacePageAvailability::Available);
        assert!(!enabled);
    }

    #[test]
    fn dynamic_exports_and_roles_are_fail_closed_without_saved_policy() {
        assert!(!resolved_export_enabled(None, false));
        assert!(resolved_export_enabled(None, true));
        assert!(resolved_export_enabled(Some(true), false));
        assert!(!resolved_export_enabled(Some(false), true));
        assert_eq!(
            MissingVisibilityRule::CoreAdministratorOnly.role_id(),
            Some("core_administrator")
        );
        assert_eq!(MissingVisibilityRule::AllWorkspaceRoles.role_id(), None);
    }

    #[test]
    fn pixel_room_uses_saved_role_visibility_while_conversation_stays_fixed() {
        assert_eq!(
            builtin_content_role_policy("server.pixel_room").expect("pixel-room policy"),
            BuiltinContentRolePolicy::SavedRuleWithAllRolesFallback
        );
        assert_eq!(
            builtin_content_role_policy("server.conversation").expect("conversation policy"),
            BuiltinContentRolePolicy::FixedAllWorkspaceRoles
        );
    }

    #[test]
    fn only_available_workspace_services_are_configurable_catalog_content() {
        let mut catalog = ServerWorkspaceContentCatalog {
            fixed_modules: vec![fixed_module(
                "module.available",
                "Available",
                WorkspaceFixedModuleKind::Repository,
                WorkspacePageAvailability::Available,
            )],
            components: vec![WorkspaceComponentSlot {
                component_id: "component.incompatible".to_owned(),
                required_version: "1.0.0".to_owned(),
                display_name: "Incompatible".to_owned(),
                default_view_id: "component.incompatible.view".to_owned(),
                availability: WorkspacePageAvailability::Incompatible,
                service_mode: Some(ComponentServiceMode::WorkspaceService),
            }],
            channels: vec![WorkspaceChannelDeclaration {
                channel_id: "channel.local_only".to_owned(),
                display_name: "Local only".to_owned(),
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(WorkspaceModuleServiceMode::LocalOnly),
            }],
            missing_components: vec![WorkspaceMissingComponent {
                component_id: "component.missing".to_owned(),
                required_version: "1.0.0".to_owned(),
                reason: "missing".to_owned(),
            }],
        };
        assert_eq!(
            configurable_content_target_kind(&catalog, "module.available"),
            Some(ServerVisibilityTargetKind::FixedModule)
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "component.incompatible"),
            None
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "channel.local_only"),
            None
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "component.missing"),
            None
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "server.repository"),
            None
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "server.forum"),
            Some(ServerVisibilityTargetKind::FixedModule)
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "server.beichen_chat"),
            Some(ServerVisibilityTargetKind::FixedModule)
        );
        assert_eq!(
            configurable_content_target_kind(&catalog, "server.conversation"),
            None
        );

        catalog.fixed_modules[0].availability = WorkspacePageAvailability::Blocked;
        assert_eq!(
            configurable_content_target_kind(&catalog, "module.available"),
            None
        );
    }

    #[test]
    fn missing_and_incompatible_content_stays_out_of_member_projection() {
        let missing = ServerWorkspaceContentExport {
            content_id: "server.repository".to_owned(),
            display_name: "Repository".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::Repository),
            source_availability: WorkspacePageAvailability::Missing,
            enabled: true,
            allowed_role_ids: vec!["member".to_owned()],
        };
        assert!(!builtin_export_is_projectable(&missing));

        let incompatible_component = WorkspaceComponentSlot {
            component_id: "component.incompatible".to_owned(),
            required_version: "1.0.0".to_owned(),
            display_name: "Incompatible".to_owned(),
            default_view_id: "component.incompatible.view".to_owned(),
            availability: WorkspacePageAvailability::Incompatible,
            service_mode: Some(ComponentServiceMode::WorkspaceService),
        };
        assert!(!component_is_projectable(&incompatible_component));

        let local_channel = WorkspaceChannelDeclaration {
            channel_id: "channel.local".to_owned(),
            display_name: "Local".to_owned(),
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::LocalOnly),
        };
        assert!(!channel_is_projectable(&local_channel));

        let forum = ServerWorkspaceContentExport {
            content_id: "server.forum".to_owned(),
            display_name: "Forum".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::Forum),
            source_availability: WorkspacePageAvailability::Available,
            enabled: true,
            allowed_role_ids: vec!["member".to_owned()],
        };
        assert!(builtin_export_is_projectable(&forum));

        let unconnected_beichen = ServerWorkspaceContentExport {
            content_id: "server.beichen_chat".to_owned(),
            display_name: "Beichen".to_owned(),
            kind: ServerContentKind::Module,
            module_kind: Some(WorkspaceFixedModuleKind::BeichenChat),
            source_availability: WorkspacePageAvailability::Incompatible,
            enabled: true,
            allowed_role_ids: vec!["member".to_owned()],
        };
        assert!(!builtin_export_is_projectable(&unconnected_beichen));
        assert_eq!(
            effective_availability(
                unconnected_beichen.source_availability,
                unconnected_beichen.enabled,
            ),
            WorkspacePageAvailability::Incompatible
        );
    }
}
