use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Mutex;

use uuid::Uuid;
use yichen_contracts::{
    ComponentViewActivateRequest, ComponentViewBinding, ComponentViewBindingState,
    ComponentViewReleaseRequest, ComponentViewportStyleSummary,
};

use crate::instance::ResolvedComponentView;
use crate::{
    ComponentInstanceManager, ComponentInstanceManagerErrorKind, NetworkComponentInstanceOwner,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedComponentViewContext {
    pub person_id: String,
    pub workspace_id: String,
    pub desktop_session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ActiveViewKey {
    instance_id: String,
    logical_desktop_id: String,
}

#[derive(Default)]
pub struct ComponentViewBindingManager {
    active: Mutex<BTreeMap<ActiveViewKey, ComponentViewBinding>>,
}

impl ComponentViewBindingManager {
    pub const SECONDARY_DESKTOP_ID: &'static str = "desktop.workbench_component";

    /// A trusted composition may add one view of the same instance without
    /// replacing the existing desktop view. Normal caller-supplied desktops
    /// cannot address the host-owned projection slot.
    pub fn activate_secondary(
        &self,
        instances: &ComponentInstanceManager,
        request: &ComponentViewActivateRequest,
        context: &TrustedComponentViewContext,
        style: &ComponentViewportStyleSummary,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        let mut scoped_request = request.clone();
        scoped_request.logical_desktop_id = Self::SECONDARY_DESKTOP_ID.to_owned();
        self.activate_with_reservation(instances, &scoped_request, context, style, None, None)
    }

    pub fn activate(
        &self,
        instances: &ComponentInstanceManager,
        request: &ComponentViewActivateRequest,
        context: &TrustedComponentViewContext,
        style: &ComponentViewportStyleSummary,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        reject_reserved_desktop(request)?;
        self.activate_with_reservation(instances, request, context, style, None, None)
    }

    pub fn activate_reserved(
        &self,
        instances: &ComponentInstanceManager,
        request: &ComponentViewActivateRequest,
        context: &TrustedComponentViewContext,
        style: &ComponentViewportStyleSummary,
        reservation_owner: &str,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        reject_reserved_desktop(request)?;
        self.activate_with_reservation(
            instances,
            request,
            context,
            style,
            Some(reservation_owner),
            None,
        )
    }

    pub fn activate_network(
        &self,
        instances: &ComponentInstanceManager,
        request: &ComponentViewActivateRequest,
        context: &TrustedComponentViewContext,
        style: &ComponentViewportStyleSummary,
        owner: &NetworkComponentInstanceOwner,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        reject_reserved_desktop(request)?;
        if context.person_id != owner.person_id
            || context.workspace_id != owner.workspace_id
            || context.desktop_session_id != owner.client_session_id
        {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::ContextMismatch,
            ));
        }
        self.activate_with_reservation(instances, request, context, style, None, Some(owner))
    }

    fn activate_with_reservation(
        &self,
        instances: &ComponentInstanceManager,
        request: &ComponentViewActivateRequest,
        context: &TrustedComponentViewContext,
        style: &ComponentViewportStyleSummary,
        reservation_owner: Option<&str>,
        network_owner: Option<&NetworkComponentInstanceOwner>,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        request.validate().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidRequest)
        })?;
        validate_context(context)?;
        let resolved = if let Some(owner) = network_owner {
            instances.resolve_network_active_view(
                &request.instance_id,
                owner,
                request.expected_instance_revision,
                &request.view_id,
            )
        } else {
            instances.resolve_active_view(
                &request.instance_id,
                request.expected_instance_revision,
                &request.view_id,
                reservation_owner,
            )
        }
        .map_err(|error| match error.kind() {
            ComponentInstanceManagerErrorKind::RevisionConflict => ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::InstanceRevisionConflict,
            ),
            ComponentInstanceManagerErrorKind::InstanceNotActive => {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::InstanceNotActive)
            }
            ComponentInstanceManagerErrorKind::ViewUnknown => {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::ViewUnknown)
            }
            _ => ComponentViewBindingError::new(ComponentViewBindingErrorKind::InstanceUnavailable),
        })?;
        if resolved.record.person_id != context.person_id
            || resolved.record.workspace_id != context.workspace_id
        {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::ContextMismatch,
            ));
        }
        if request.viewport_style_id != style.viewport_style_id
            || !style.supported_view_ids.contains(&request.view_id)
        {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::StyleUnavailable,
            ));
        }

        let key = ActiveViewKey {
            instance_id: request.instance_id.clone(),
            logical_desktop_id: request.logical_desktop_id.clone(),
        };
        let mut active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        if let Some(binding) = active.get(&key) {
            if binding.view_id == request.view_id
                && binding.viewport_style_id == request.viewport_style_id
                && binding.desktop_session_id == context.desktop_session_id
                && binding.title == resolved.title
            {
                return Ok(binding.clone());
            }
            let mut updated = binding.clone();
            updated.revision = updated.revision.checked_add(1).ok_or_else(|| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::RevisionExhausted)
            })?;
            apply_resolved_view(&mut updated, &resolved, style);
            updated.desktop_session_id = context.desktop_session_id.clone();
            updated.logical_desktop_id = request.logical_desktop_id.clone();
            updated.validate().map_err(|_| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidBinding)
            })?;
            active.insert(key, updated.clone());
            return Ok(updated);
        }

        let prefix = if network_owner.is_some() {
            "network-view-binding"
        } else {
            "view-binding"
        };
        let binding_id = format!("{prefix}-{}", Uuid::new_v4().simple());
        if active
            .values()
            .any(|binding| binding.binding_id == binding_id)
        {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::BindingIdCollision,
            ));
        }
        let binding = ComponentViewBinding {
            binding_id,
            instance_id: resolved.record.instance_id.clone(),
            component_id: resolved.record.component_id.clone(),
            component_version: resolved.record.component_version.clone(),
            title: resolved.title,
            view_id: resolved.view.view_id,
            view_kind: resolved.view.kind,
            trust_level: resolved.trust_level,
            render_target: resolved.view.render_target,
            geometry: style.geometry.clone(),
            desktop_session_id: context.desktop_session_id.clone(),
            logical_desktop_id: request.logical_desktop_id.clone(),
            viewport_style_id: style.viewport_style_id.clone(),
            style_profile_ref: style.style_profile_ref.clone(),
            background_policy: style.background_policy,
            effect_ids: style.effect_ids.clone(),
            state: ComponentViewBindingState::Active,
            revision: 1,
        };
        binding.validate().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidBinding)
        })?;
        active.insert(key, binding.clone());
        Ok(binding)
    }

    pub fn release(
        &self,
        request: &ComponentViewReleaseRequest,
        context: &TrustedComponentViewContext,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        self.release_in_slot(request, context, false)
    }

    pub fn release_secondary(
        &self,
        request: &ComponentViewReleaseRequest,
        context: &TrustedComponentViewContext,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        self.release_in_slot(request, context, true)
    }

    fn release_in_slot(
        &self,
        request: &ComponentViewReleaseRequest,
        context: &TrustedComponentViewContext,
        secondary: bool,
    ) -> Result<ComponentViewBinding, ComponentViewBindingError> {
        request.validate().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidRequest)
        })?;
        validate_context(context)?;
        let mut active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        let key = active
            .iter()
            .find(|(_, binding)| binding.binding_id == request.binding_id)
            .map(|(key, _)| key.clone())
            .ok_or_else(|| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::BindingUnknown)
            })?;
        let binding = active.get(&key).ok_or_else(|| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::BindingUnknown)
        })?;
        if binding.desktop_session_id != context.desktop_session_id
            || (binding.logical_desktop_id == Self::SECONDARY_DESKTOP_ID) != secondary
        {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::ContextMismatch,
            ));
        }
        if binding.revision != request.expected_binding_revision {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::BindingRevisionConflict,
            ));
        }
        let mut released = binding.clone();
        released.revision = released.revision.checked_add(1).ok_or_else(|| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::RevisionExhausted)
        })?;
        released.state = ComponentViewBindingState::Released;
        released.validate().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidBinding)
        })?;
        active.remove(&key);
        Ok(released)
    }

    pub fn restore_released_for_rollback(
        &self,
        released: &[ComponentViewBinding],
    ) -> Result<(), ComponentViewBindingError> {
        let mut restored = Vec::with_capacity(released.len());
        for binding in released {
            if binding.state != ComponentViewBindingState::Released || binding.revision <= 1 {
                return Err(ComponentViewBindingError::new(
                    ComponentViewBindingErrorKind::InvalidBinding,
                ));
            }
            let mut binding = binding.clone();
            binding.revision -= 1;
            binding.state = ComponentViewBindingState::Active;
            binding.validate().map_err(|_| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidBinding)
            })?;
            restored.push((
                ActiveViewKey {
                    instance_id: binding.instance_id.clone(),
                    logical_desktop_id: binding.logical_desktop_id.clone(),
                },
                binding,
            ));
        }
        let mut active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        if restored.iter().any(|(key, _)| active.contains_key(key)) {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::InvalidBinding,
            ));
        }
        active.extend(restored);
        Ok(())
    }

    pub fn list_active(
        &self,
        desktop_session_id: &str,
    ) -> Result<Vec<ComponentViewBinding>, ComponentViewBindingError> {
        if !valid_identifier(desktop_session_id) {
            return Err(ComponentViewBindingError::new(
                ComponentViewBindingErrorKind::InvalidContext,
            ));
        }
        let active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        Ok(active
            .values()
            .filter(|binding| binding.desktop_session_id == desktop_session_id)
            .cloned()
            .collect())
    }

    /// Returns only the component/instance ownership needed to enrich a host
    /// diagnostic. It intentionally omits person, workspace, and desktop data.
    pub fn diagnostic_owner(
        &self,
        binding_id: &str,
    ) -> Result<Option<(String, String)>, ComponentViewBindingError> {
        if !valid_identifier(binding_id) {
            return Ok(None);
        }
        let active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        Ok(active
            .values()
            .find(|binding| binding.binding_id == binding_id)
            .map(|binding| (binding.component_id.clone(), binding.instance_id.clone())))
    }

    pub fn remove_instances(
        &self,
        instance_ids: &[String],
    ) -> Result<Vec<ComponentViewBinding>, ComponentViewBindingError> {
        let instance_ids = instance_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let mut active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        let mut prepared = Vec::new();
        for (key, binding) in active
            .iter()
            .filter(|(key, _)| instance_ids.contains(key.instance_id.as_str()))
        {
            let mut binding = binding.clone();
            binding.revision = binding.revision.checked_add(1).ok_or_else(|| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::RevisionExhausted)
            })?;
            binding.state = ComponentViewBindingState::Released;
            binding.validate().map_err(|_| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidBinding)
            })?;
            prepared.push((key.clone(), binding));
        }
        for (key, _) in &prepared {
            active.remove(key);
        }
        Ok(prepared.into_iter().map(|(_, binding)| binding).collect())
    }

    /// Logout is a fail-closed teardown, not a revisioned business release.
    /// Removing these bindings must therefore remain possible even when a
    /// binding revision is exhausted.
    pub fn purge_instances(
        &self,
        instance_ids: &[String],
    ) -> Result<usize, ComponentViewBindingError> {
        let instance_ids = instance_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let mut active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        let before = active.len();
        active.retain(|key, _| !instance_ids.contains(key.instance_id.as_str()));
        Ok(before.saturating_sub(active.len()))
    }

    pub fn reconcile_instances(
        &self,
        instances: &ComponentInstanceManager,
    ) -> Result<Vec<ComponentViewBinding>, ComponentViewBindingError> {
        let mut active = self.active.lock().map_err(|_| {
            ComponentViewBindingError::new(ComponentViewBindingErrorKind::LockPoisoned)
        })?;
        let invalid_bindings = active
            .iter()
            .filter_map(|(key, binding)| {
                let valid = instances.get(&binding.instance_id).is_ok_and(|record| {
                    record.state == yichen_contracts::ComponentInstanceState::Active
                });
                (!valid).then(|| (key.clone(), binding.clone()))
            })
            .collect::<Vec<_>>();
        let mut prepared = Vec::with_capacity(invalid_bindings.len());
        for (key, mut binding) in invalid_bindings {
            binding.revision = binding.revision.checked_add(1).ok_or_else(|| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::RevisionExhausted)
            })?;
            binding.state = ComponentViewBindingState::Released;
            binding.validate().map_err(|_| {
                ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidBinding)
            })?;
            prepared.push((key, binding));
        }
        for (key, _) in &prepared {
            active.remove(key);
        }
        Ok(prepared.into_iter().map(|(_, binding)| binding).collect())
    }
}

fn reject_reserved_desktop(request: &ComponentViewActivateRequest) -> Result<(), ComponentViewBindingError> {
    if request.logical_desktop_id == ComponentViewBindingManager::SECONDARY_DESKTOP_ID {
        return Err(ComponentViewBindingError::new(ComponentViewBindingErrorKind::InvalidRequest));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentViewBindingErrorKind {
    InvalidRequest,
    InvalidContext,
    ContextMismatch,
    InstanceUnavailable,
    InstanceNotActive,
    InstanceRevisionConflict,
    ViewUnknown,
    StyleUnavailable,
    BindingUnknown,
    BindingRevisionConflict,
    BindingIdCollision,
    RevisionExhausted,
    InvalidBinding,
    LockPoisoned,
}

pub struct ComponentViewBindingError {
    kind: ComponentViewBindingErrorKind,
}

impl ComponentViewBindingError {
    const fn new(kind: ComponentViewBindingErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ComponentViewBindingErrorKind {
        self.kind
    }
}

impl fmt::Debug for ComponentViewBindingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComponentViewBindingError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ComponentViewBindingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen component view error: {:?}", self.kind)
    }
}

impl std::error::Error for ComponentViewBindingError {}

fn apply_resolved_view(
    binding: &mut ComponentViewBinding,
    resolved: &ResolvedComponentView,
    style: &ComponentViewportStyleSummary,
) {
    binding.component_version = resolved.record.component_version.clone();
    binding.title = resolved.title.clone();
    binding.view_id = resolved.view.view_id.clone();
    binding.view_kind = resolved.view.kind;
    binding.trust_level = resolved.trust_level;
    binding.render_target = resolved.view.render_target.clone();
    binding.geometry = style.geometry.clone();
    binding.viewport_style_id = style.viewport_style_id.clone();
    binding.style_profile_ref = style.style_profile_ref.clone();
    binding.background_policy = style.background_policy;
    binding.effect_ids = style.effect_ids.clone();
    binding.state = ComponentViewBindingState::Active;
}

fn validate_context(
    context: &TrustedComponentViewContext,
) -> Result<(), ComponentViewBindingError> {
    if !valid_identifier(&context.person_id)
        || !valid_identifier(&context.workspace_id)
        || !valid_identifier(&context.desktop_session_id)
    {
        return Err(ComponentViewBindingError::new(
            ComponentViewBindingErrorKind::InvalidContext,
        ));
    }
    Ok(())
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        COMPONENT_MANIFEST_VERSION, ComponentBackgroundPolicy, ComponentInstanceCreateRequest,
        ComponentInstancePolicy, ComponentInstanceScope, ComponentManifest, ComponentRenderTarget,
        ComponentTrustLevel, ComponentViewDefinition, ComponentViewGeometry, ComponentViewKind,
        ComponentWorkspaceApplicability,
    };

    use super::*;
    use crate::{
        ComponentDependencyInventory, ComponentRegistrationCandidate, ComponentRegistrationSource,
        ComponentRegistry, TrustedComponentInstanceContext,
    };

    fn candidate() -> ComponentRegistrationCandidate {
        let geometry = ComponentViewGeometry {
            min_width: 320,
            min_height: 240,
            default_width: 720,
            default_height: 540,
            max_width: None,
            max_height: None,
            resizable: true,
        };
        let view = |view_id: &str, kind| ComponentViewDefinition {
            view_id: view_id.to_owned(),
            component_version_requirement: "^1.0".to_owned(),
            kind,
            geometry: geometry.clone(),
            render_target: ComponentRenderTarget::HostBuiltin {
                renderer_id: "renderer.reader".to_owned(),
            },
            tool_feature_slices: Vec::new(),
            visible_fields: Vec::new(),
            submit_commands: Vec::new(),
            style_profile_ref: "style.component_default".to_owned(),
            background_policy: ComponentBackgroundPolicy::None,
            effect_ids: Vec::new(),
            activity_projection: Vec::new(),
            extension_slot_ids: Vec::new(),
        };
        ComponentRegistrationCandidate {
            manifest: ComponentManifest {
                task_types: Vec::new(),
                manifest_version: COMPONENT_MANIFEST_VERSION,
                component_id: "yichen.reader".to_owned(),
                component_version: "1.0.0".to_owned(),
                display_name: "Reader".to_owned(),
                summary: "Reader view binding fixture.".to_owned(),
                icon_ref: "icon.reader".to_owned(),
                provider_id: "yichen.system".to_owned(),
                trust_level: ComponentTrustLevel::System,
                instance_policy: ComponentInstancePolicy::Multi,
                instance_scope: ComponentInstanceScope::Person,
                workspace_applicability: ComponentWorkspaceApplicability::PersonalOnly,
                service_mode: yichen_contracts::ComponentServiceMode::LocalOnly,
                temporary_identity_allowed: false,
                dependencies: Vec::new(),
                views: vec![
                    view("yichen.reader.view.full", ComponentViewKind::FullPage),
                    view("yichen.reader.view.summary", ComponentViewKind::Summary),
                ],
                migration_ref: None,
                resource_refs: Vec::new(),
            },
            source: ComponentRegistrationSource::SystemRelease {
                release_id: "release-01".to_owned(),
                provider_id: "yichen.system".to_owned(),
            },
            enabled: true,
        }
    }

    fn setup() -> (
        ComponentRegistry,
        ComponentInstanceManager,
        yichen_contracts::ComponentInstanceRecord,
    ) {
        let mut registry = ComponentRegistry::default();
        registry.replace_all(vec![candidate()]).expect("register");
        let instances = ComponentInstanceManager::default();
        let request = ComponentInstanceCreateRequest {
            catalog: registry.snapshot().expect("catalog").catalog,
            component_id: "yichen.reader".to_owned(),
        };
        let record = instances
            .create(
                &registry,
                &request,
                &TrustedComponentInstanceContext {
                    person_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                    desktop_session_id: "desktop-01".to_owned(),
                    created_at_unix_ms: 1_750_000_000_000,
                },
                &ComponentDependencyInventory::default(),
            )
            .expect("create")
            .instance
            .expect("record");
        (registry, instances, record)
    }

    fn context(desktop_session_id: &str) -> TrustedComponentViewContext {
        TrustedComponentViewContext {
            person_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            desktop_session_id: desktop_session_id.to_owned(),
        }
    }

    fn activate_request(
        record: &yichen_contracts::ComponentInstanceRecord,
        view_id: &str,
    ) -> ComponentViewActivateRequest {
        activate_request_on(record, view_id, "desktop.main")
    }

    fn activate_request_on(
        record: &yichen_contracts::ComponentInstanceRecord,
        view_id: &str,
        logical_desktop_id: &str,
    ) -> ComponentViewActivateRequest {
        ComponentViewActivateRequest {
            instance_id: record.instance_id.clone(),
            view_id: view_id.to_owned(),
            logical_desktop_id: logical_desktop_id.to_owned(),
            viewport_style_id: "yichen.reader.style.default".to_owned(),
            expected_instance_revision: record.revision,
        }
    }

    fn style(view_id: &str) -> ComponentViewportStyleSummary {
        ComponentViewportStyleSummary {
            viewport_style_id: "yichen.reader.style.default".to_owned(),
            display_name: "Default".to_owned(),
            purpose: "Test projection".to_owned(),
            supported_view_ids: vec![view_id.to_owned()],
            geometry: ComponentViewGeometry {
                min_width: 320,
                min_height: 240,
                default_width: 720,
                default_height: 480,
                max_width: None,
                max_height: None,
                resizable: true,
            },
            style_profile_ref: "style.component_default".to_owned(),
            background_policy: ComponentBackgroundPolicy::None,
            effect_ids: Vec::new(),
        }
    }

    #[test]
    fn switching_view_reuses_the_only_binding_in_a_desktop_session() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let summary = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("summary");
        let full = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.full"),
                &context("desktop-01"),
                &style("yichen.reader.view.full"),
            )
            .expect("full page");
        assert_eq!(summary.binding_id, full.binding_id);
        assert_eq!(full.revision, summary.revision + 1);
        assert_eq!(full.view_kind, ComponentViewKind::FullPage);
        assert_eq!(bindings.list_active("desktop-01").expect("active").len(), 1);
    }

    #[test]
    fn host_secondary_is_same_instance_and_closes_without_owning_primary() {
        let (_registry, instances, record) = setup();
        let owner = context("desktop-01");
        let bindings = ComponentViewBindingManager::default();
        let primary = bindings.activate(&instances, &activate_request(&record, "yichen.reader.view.summary"),
            &owner, &style("yichen.reader.view.summary")).unwrap();
        let request = activate_request_on(&record, "yichen.reader.view.full", ComponentViewBindingManager::SECONDARY_DESKTOP_ID);
        assert!(bindings.activate(&instances, &request, &owner, &style("yichen.reader.view.full")).is_err());
        let secondary = bindings.activate_secondary(&instances, &request, &owner, &style("yichen.reader.view.full")).unwrap();
        assert_eq!(secondary.instance_id, primary.instance_id);
        assert_ne!(secondary.binding_id, primary.binding_id);
        assert_eq!(bindings.list_active("desktop-01").unwrap().len(), 2);
        let release = ComponentViewReleaseRequest {binding_id: secondary.binding_id, expected_binding_revision: secondary.revision};
        assert!(bindings.release(&release, &owner).is_err());
        bindings.release_secondary(&release, &owner).unwrap();
        assert_eq!(bindings.list_active("desktop-01").unwrap(), vec![primary]);
        assert!(instances.get(&record.instance_id).is_ok());
    }

    #[test]
    fn instance_label_refreshes_the_existing_binding_title() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let original = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("initial binding");
        assert_eq!(original.title, "Reader");

        let labeled = instances
            .update_metadata(&record.instance_id, record.revision, Some("阅读清单"))
            .expect("rename instance");
        let rebound = bindings
            .activate(
                &instances,
                &activate_request(&labeled, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("refresh title");
        assert_eq!(rebound.binding_id, original.binding_id);
        assert_eq!(rebound.revision, original.revision + 1);
        assert_eq!(rebound.title, "阅读清单");
    }

    #[test]
    fn the_same_instance_has_an_independent_active_view_per_logical_desktop() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let first = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("first desktop");
        let second = bindings
            .activate(
                &instances,
                &activate_request_on(&record, "yichen.reader.view.full", "desktop.secondary"),
                &context("desktop-02"),
                &style("yichen.reader.view.full"),
            )
            .expect("second desktop");
        assert_ne!(first.binding_id, second.binding_id);
        assert_eq!(bindings.list_active("desktop-01").expect("first").len(), 1);
        assert_eq!(bindings.list_active("desktop-02").expect("second").len(), 1);
    }

    #[test]
    fn non_active_or_wrong_context_instances_cannot_open_views() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let mut wrong_context = context("desktop-01");
        wrong_context.person_id = "person-02".to_owned();
        assert_eq!(
            bindings
                .activate(
                    &instances,
                    &activate_request(&record, "yichen.reader.view.summary"),
                    &wrong_context,
                    &style("yichen.reader.view.summary"),
                )
                .expect_err("context mismatch")
                .kind(),
            ComponentViewBindingErrorKind::ContextMismatch
        );
        let suspended = instances
            .suspend(&record.instance_id, record.revision)
            .expect("suspend");
        assert_eq!(
            bindings
                .activate(
                    &instances,
                    &activate_request(&suspended, "yichen.reader.view.summary"),
                    &context("desktop-01"),
                    &style("yichen.reader.view.summary"),
                )
                .expect_err("inactive")
                .kind(),
            ComponentViewBindingErrorKind::InstanceNotActive
        );
    }

    #[test]
    fn reconciliation_releases_a_view_when_its_instance_stops() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("activate");
        instances
            .suspend(&record.instance_id, record.revision)
            .expect("suspend");
        let released = bindings.reconcile_instances(&instances).expect("reconcile");
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].state, ComponentViewBindingState::Released);
        assert!(
            bindings
                .list_active("desktop-01")
                .expect("active")
                .is_empty()
        );
    }

    #[test]
    fn release_requires_the_current_binding_revision() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let binding = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("activate");
        assert_eq!(
            bindings
                .release(
                    &ComponentViewReleaseRequest {
                        binding_id: binding.binding_id.clone(),
                        expected_binding_revision: binding.revision + 1,
                    },
                    &context("desktop-01"),
                )
                .expect_err("revision conflict")
                .kind(),
            ComponentViewBindingErrorKind::BindingRevisionConflict
        );
        let released = bindings
            .release(
                &ComponentViewReleaseRequest {
                    binding_id: binding.binding_id,
                    expected_binding_revision: binding.revision,
                },
                &context("desktop-01"),
            )
            .expect("release");
        assert_eq!(released.state, ComponentViewBindingState::Released);
        assert!(
            bindings
                .list_active("desktop-01")
                .expect("active")
                .is_empty()
        );
    }

    #[test]
    fn release_revision_exhaustion_keeps_the_active_binding_unchanged() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let binding = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("activate");
        let key = ActiveViewKey {
            instance_id: record.instance_id.clone(),
            logical_desktop_id: "desktop.main".to_owned(),
        };
        let before = {
            let mut active = bindings.active.lock().expect("bindings");
            let active_binding = active.get_mut(&key).expect("active binding");
            active_binding.revision = u64::MAX;
            active_binding.clone()
        };

        assert_eq!(
            bindings
                .release(
                    &ComponentViewReleaseRequest {
                        binding_id: binding.binding_id,
                        expected_binding_revision: u64::MAX,
                    },
                    &context("desktop-01"),
                )
                .expect_err("revision must not wrap")
                .kind(),
            ComponentViewBindingErrorKind::RevisionExhausted
        );
        assert_eq!(
            bindings.active.lock().expect("bindings").get(&key),
            Some(&before)
        );
    }

    #[test]
    fn activate_revision_or_validation_failure_is_atomic() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("activate");
        let key = ActiveViewKey {
            instance_id: record.instance_id.clone(),
            logical_desktop_id: "desktop.main".to_owned(),
        };
        let original = bindings
            .active
            .lock()
            .expect("bindings")
            .get(&key)
            .expect("active binding")
            .clone();
        let mut invalid_style = style("yichen.reader.view.full");
        invalid_style.geometry.default_width = invalid_style.geometry.min_width - 1;
        assert_eq!(
            bindings
                .activate(
                    &instances,
                    &activate_request(&record, "yichen.reader.view.full"),
                    &context("desktop-01"),
                    &invalid_style,
                )
                .expect_err("invalid candidate")
                .kind(),
            ComponentViewBindingErrorKind::InvalidBinding
        );
        assert_eq!(
            bindings.active.lock().expect("bindings").get(&key),
            Some(&original)
        );

        let exhausted = {
            let mut active = bindings.active.lock().expect("bindings");
            let active_binding = active.get_mut(&key).expect("active binding");
            active_binding.revision = u64::MAX;
            active_binding.clone()
        };
        assert_eq!(
            bindings
                .activate(
                    &instances,
                    &activate_request(&record, "yichen.reader.view.full"),
                    &context("desktop-01"),
                    &style("yichen.reader.view.full"),
                )
                .expect_err("revision must not wrap")
                .kind(),
            ComponentViewBindingErrorKind::RevisionExhausted
        );
        assert_eq!(
            bindings.active.lock().expect("bindings").get(&key),
            Some(&exhausted)
        );
    }

    #[test]
    fn reactivation_in_a_new_session_refreshes_the_existing_projection() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        let first = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("first session");
        let rebound = bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-02"),
                &style("yichen.reader.view.summary"),
            )
            .expect("new session");

        assert_eq!(rebound.binding_id, first.binding_id);
        assert_eq!(rebound.revision, first.revision + 1);
        assert_eq!(rebound.desktop_session_id, "desktop-02");
        assert_eq!(
            bindings
                .release(
                    &ComponentViewReleaseRequest {
                        binding_id: rebound.binding_id.clone(),
                        expected_binding_revision: rebound.revision,
                    },
                    &context("desktop-01"),
                )
                .expect_err("old session no longer owns the binding")
                .kind(),
            ComponentViewBindingErrorKind::ContextMismatch
        );
        bindings
            .release(
                &ComponentViewReleaseRequest {
                    binding_id: rebound.binding_id,
                    expected_binding_revision: rebound.revision,
                },
                &context("desktop-02"),
            )
            .expect("new session releases binding");
    }

    #[test]
    fn removing_an_instance_releases_all_of_its_logical_desktop_bindings() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("main desktop");
        bindings
            .activate(
                &instances,
                &activate_request_on(&record, "yichen.reader.view.full", "desktop.secondary"),
                &context("desktop-02"),
                &style("yichen.reader.view.full"),
            )
            .expect("secondary desktop");

        let released = bindings
            .remove_instances(std::slice::from_ref(&record.instance_id))
            .expect("remove instance bindings");
        assert_eq!(released.len(), 2);
        assert!(
            released
                .iter()
                .all(|binding| binding.state == ComponentViewBindingState::Released)
        );
        assert!(bindings.list_active("desktop-01").expect("main").is_empty());
        assert!(
            bindings
                .list_active("desktop-02")
                .expect("secondary")
                .is_empty()
        );
    }

    #[test]
    fn multi_binding_reconciliation_failure_is_atomic() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("main desktop");
        bindings
            .activate(
                &instances,
                &activate_request_on(&record, "yichen.reader.view.full", "desktop.secondary"),
                &context("desktop-02"),
                &style("yichen.reader.view.full"),
            )
            .expect("secondary desktop");
        {
            let mut active = bindings.active.lock().expect("bindings");
            active
                .get_mut(&ActiveViewKey {
                    instance_id: record.instance_id.clone(),
                    logical_desktop_id: "desktop.secondary".to_owned(),
                })
                .expect("secondary binding")
                .revision = u64::MAX;
        }
        let before = bindings.active.lock().expect("bindings").clone();
        instances
            .suspend(&record.instance_id, record.revision)
            .expect("suspend");

        assert_eq!(
            bindings
                .reconcile_instances(&instances)
                .expect_err("revision must not wrap")
                .kind(),
            ComponentViewBindingErrorKind::RevisionExhausted
        );
        assert_eq!(*bindings.active.lock().expect("bindings"), before);
    }

    #[test]
    fn multi_binding_instance_removal_failure_is_atomic() {
        let (_registry, instances, record) = setup();
        let bindings = ComponentViewBindingManager::default();
        bindings
            .activate(
                &instances,
                &activate_request(&record, "yichen.reader.view.summary"),
                &context("desktop-01"),
                &style("yichen.reader.view.summary"),
            )
            .expect("main desktop");
        bindings
            .activate(
                &instances,
                &activate_request_on(&record, "yichen.reader.view.full", "desktop.secondary"),
                &context("desktop-02"),
                &style("yichen.reader.view.full"),
            )
            .expect("secondary desktop");
        {
            let mut active = bindings.active.lock().expect("bindings");
            active
                .get_mut(&ActiveViewKey {
                    instance_id: record.instance_id.clone(),
                    logical_desktop_id: "desktop.secondary".to_owned(),
                })
                .expect("secondary binding")
                .revision = u64::MAX;
        }
        let before = bindings.active.lock().expect("bindings").clone();

        assert_eq!(
            bindings
                .remove_instances(std::slice::from_ref(&record.instance_id))
                .expect_err("revision must not wrap")
                .kind(),
            ComponentViewBindingErrorKind::RevisionExhausted
        );
        assert_eq!(*bindings.active.lock().expect("bindings"), before);
        assert_eq!(
            bindings
                .purge_instances(std::slice::from_ref(&record.instance_id))
                .expect("logout purge ignores exhausted revisions"),
            2
        );
        assert!(bindings.active.lock().expect("bindings").is_empty());
    }
}
