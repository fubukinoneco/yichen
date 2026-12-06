use super::RemoteComponentService;
use crate::annotation_store::DesktopAnnotationStoreState;
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_member_data::MemberComponentDataOperation;
use crate::component_member_data_scope::{MemberAnnotationScope, MemberComponentDataScope};
use crate::component_user_data::DesktopComponentUserDataState;
use serde::Serialize;
use serde_json::Value;
use std::time::Instant;
use yichen_components::{
    ComponentInstanceManager, NetworkComponentInstanceOperation, NetworkComponentInstanceOwner,
};
use yichen_standard_tools::canonical_standard_tool_package_id;

/// Data ports only. Having the stores does not grant permission to invoke them remotely.
pub(crate) struct MemberComponentDataStores<'a> {
    pub(crate) user_data: &'a DesktopComponentUserDataState,
    pub(crate) annotations: &'a DesktopAnnotationStoreState,
}

struct MemberComponentDataAccess {
    scope: MemberComponentDataScope,
    lease: NetworkComponentInstanceOperation,
}

impl MemberComponentDataAccess {
    fn begin(
        instances: &ComponentInstanceManager,
        host_person_id: &str,
        owner: &NetworkComponentInstanceOwner,
        instance_id: &str,
        now: u64,
    ) -> Result<Self, &'static str> {
        let lease = instances
            .begin_network_operation(instance_id, owner, now)
            .map_err(|_| "remote.component_access_denied")?;
        let scope = MemberComponentDataScope::from_network_owner(host_person_id, owner)?;
        Ok(Self { scope, lease })
    }
}

impl RemoteComponentService {
    /// Called only from this service's trusted SessionKey dispatch after the current member/use fence.
    /// This is the only lease acquisition for a member-data operation; do not wrap it in with_instance.
    pub(super) fn invoke_member_data(
        &self,
        stores: &MemberComponentDataStores<'_>,
        identity: &DesktopIdentityState,
        captured_host: &AuthenticatedInterconnectScope,
        owner: &NetworkComponentInstanceOwner,
        operation: &MemberComponentDataOperation,
        now: u64,
    ) -> Result<Value, &'static str> {
        identity.check_interconnect_scope(captured_host)?;
        if operation.component_id() != owner.component_id {
            return Err("remote.component_access_denied");
        }
        let (package, features) = operation.required_tool();
        let manifest = self
            .authors
            .manifest(&owner.component_id)
            .ok_or("component.standard_tool_scope_denied")?;
        let canonical_package = canonical_standard_tool_package_id(package);
        if !manifest
            .content
            .tool_requirements
            .iter()
            .find(|requirement| {
                canonical_standard_tool_package_id(&requirement.package_id) == canonical_package
            })
            .is_some_and(|requirement| {
                features.iter().all(|required| {
                    requirement
                        .declared_feature_slices()
                        .any(|feature| feature == *required)
                })
            })
        {
            return Err("component.standard_tool_scope_denied");
        }
        // The trusted owner used to acquire this exact lease also supplies the persistent member key.
        // Neither a wire member claim nor a separately supplied lease can enter this private boundary.
        let access = MemberComponentDataAccess::begin(
            &self.instances,
            &captured_host.native.owner_person_id,
            owner,
            operation.instance_id(),
            now,
        )?;
        let started = Instant::now();
        let outcome = apply_member_data(stores, &access, operation);
        identity
            .check_interconnect_scope(captured_host)
            .map_err(|code| {
                if operation.is_mutation() && outcome.is_ok() {
                    "remote.mutation_effect_uncertain"
                } else {
                    code
                }
            })?;
        if outcome.is_ok() {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            access
                .lease
                .finish(now.saturating_add(elapsed))
                .map_err(|_| {
                    if operation.is_mutation() {
                        "remote.mutation_effect_uncertain"
                    } else {
                        "remote.component_state_unavailable"
                    }
                })?;
        }
        outcome
    }
}

fn apply_member_data(
    stores: &MemberComponentDataStores<'_>,
    access: &MemberComponentDataAccess,
    operation: &MemberComponentDataOperation,
) -> Result<Value, &'static str> {
    if operation.component_id() != access.scope.component_id()
        || operation.instance_id() != access.lease.record().instance_id
    {
        return Err("remote.component_access_denied");
    }
    fn value(result: &impl Serialize) -> Result<Value, &'static str> {
        serde_json::to_value(result).map_err(|_| "remote.component_result_invalid")
    }
    match operation {
        MemberComponentDataOperation::UserDataList(request) => value(
            &stores
                .user_data
                .list_member(&access.scope, &request.relative_path)?,
        ),
        MemberComponentDataOperation::UserDataRead(request) => value(
            &stores
                .user_data
                .read_member(&access.scope, &request.relative_path)?,
        ),
        MemberComponentDataOperation::UserDataReplace(request) => {
            stores.user_data.atomic_replace_member(
                &access.scope,
                &request.relative_path,
                &request.bytes,
            )?;
            Ok(serde_json::json!({"applied": true}))
        }
        MemberComponentDataOperation::UserDataDelete(request) => {
            stores
                .user_data
                .delete_member(&access.scope, &request.relative_path)?;
            Ok(serde_json::json!({"applied": true}))
        }
        MemberComponentDataOperation::AnnotationList(request) => {
            let scope = MemberAnnotationScope::new(access.scope.clone(), request.object.clone())?;
            value(&stores.annotations.member_list(&scope, &request.input)?)
        }
        MemberComponentDataOperation::AnnotationUpsert(request) => {
            let scope = MemberAnnotationScope::new(access.scope.clone(), request.object.clone())?;
            value(&stores.annotations.member_upsert(&scope, &request.input)?)
        }
        MemberComponentDataOperation::AnnotationDelete(request) => {
            let scope = MemberAnnotationScope::new(access.scope.clone(), request.object.clone())?;
            value(&stores.annotations.member_delete(&scope, &request.input)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_components::{
        ComponentDependencyInventory, ComponentRegistrationCandidate, ComponentRegistrationSource,
        ComponentRegistry, TrustedComponentInstanceContext, compile_author_manifest,
        embedded_author_manifests,
    };
    use yichen_contracts::{ComponentInstanceCreateRequest, ComponentServiceMode};

    #[test]
    fn persistent_access_cannot_pair_a_lease_with_another_member_or_device() {
        let mut author = embedded_author_manifests()
            .unwrap()
            .into_iter()
            .find(|author| author.component_id == "yichen.reader")
            .unwrap();
        author.instance_rules.service_mode = ComponentServiceMode::WorkspaceService;
        author.content.tool_requirements.clear();
        author.content.backend_capability_requirements.clear();
        for surface in &mut author.content.surfaces {
            surface.tool_feature_slices.clear();
            surface.submit_commands.clear();
        }
        let manifest = compile_author_manifest(&author).unwrap();
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![ComponentRegistrationCandidate {
                source: ComponentRegistrationSource::SystemRelease {
                    release_id: "member-data-guard-fixture".to_owned(),
                    provider_id: manifest.provider_id.clone(),
                },
                manifest,
                enabled: true,
            }])
            .unwrap();
        let instances = ComponentInstanceManager::default();
        let owner = NetworkComponentInstanceOwner {
            workspace_id: "member-data-workspace".to_owned(),
            person_id: "b".repeat(64),
            device_id: "device-1".to_owned(),
            member_id: Some("d".repeat(32)),
            client_session_id: "c".repeat(32),
            component_id: author.component_id.clone(),
        };
        let instance = instances
            .create_network_transient(
                &registry,
                &ComponentInstanceCreateRequest {
                    catalog: registry.snapshot().unwrap().catalog,
                    component_id: owner.component_id.clone(),
                },
                &TrustedComponentInstanceContext {
                    person_id: owner.person_id.clone(),
                    workspace_id: owner.workspace_id.clone(),
                    desktop_session_id: owner.client_session_id.clone(),
                    created_at_unix_ms: 1_000,
                },
                &ComponentDependencyInventory::default(),
                &owner,
                1_000,
            )
            .unwrap()
            .instance
            .unwrap();
        for wrong_owner in [
            NetworkComponentInstanceOwner {
                member_id: Some("e".repeat(32)),
                ..owner.clone()
            },
            NetworkComponentInstanceOwner {
                device_id: "device-2".to_owned(),
                ..owner.clone()
            },
        ] {
            assert!(matches!(
                MemberComponentDataAccess::begin(
                    &instances,
                    &"a".repeat(64),
                    &wrong_owner,
                    &instance.instance_id,
                    1_001,
                ),
                Err("remote.component_access_denied")
            ));
        }
        let access = MemberComponentDataAccess::begin(
            &instances,
            &"a".repeat(64),
            &owner,
            &instance.instance_id,
            1_002,
        )
        .unwrap();
        assert_eq!(access.scope.member_id(), "d".repeat(32));
        assert_eq!(access.lease.record().instance_id, instance.instance_id);
        access.lease.finish(1_003).unwrap();
    }
}
