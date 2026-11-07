use yichen_xingshi_runtime::MigrationMemoryCandidate;

use crate::auth::AuthenticatedInterconnectScope;

pub(crate) fn check_candidate_workspace(candidate: &MigrationMemoryCandidate,
    scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
    let Some(database_workspace_id) = candidate.database_workspace_id.as_deref() else {
        return Err("xingshi.migration.legacy_scope_requires_review");
    };
    if candidate.owner_person_id != scope.native.owner_person_id
        || candidate.workspace_id != scope.native.personal_workspace_id
        || database_workspace_id != scope.profile.workspace_database_key() {
        return Err("xingshi.migration.scope_changed");
    }
    Ok(())
}
