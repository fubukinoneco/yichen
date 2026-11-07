use super::*;

pub(super) fn prove_candidate_rejections(host: &NativeApp, operation_id: &str, candidate: &MigrationMemoryCandidate) {
    let state = host.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
    let sha = candidate.sha256().unwrap();
    assert_eq!(state.runtime.confirm_import(host.app.handle(), operation_id, &"0".repeat(64), host.password.clone()).unwrap_err(),
        "xingshi.migration.candidate_changed");
    assert_eq!(state.runtime.confirm_import(host.app.handle(), operation_id, &sha, "Incorrect synthetic core passphrase".into()).unwrap_err(),
        "governance_credential.authentication_failed", "actual original core KDF rejects an incorrect password");
    let wrong_database = MigrationMemoryCandidate { database_workspace_id:Some("wrong-synthetic-database".into()), ..candidate.clone() };
    assert_eq!(crate::governance_credentials::issue_migration_memory_replace_reauth(&host.app.state::<DesktopIdentityState>(),
        &host.app.state::<DesktopPostgresState>(), &wrong_database, &candidate.captured_scope_sha256,
        host.password.clone(), ipc::unix_time_ms().unwrap()).unwrap_err(), "xingshi.migration.scope_changed");
    let context = state.runtime.context(operation_id).unwrap();
    context.draft.lock().unwrap().as_mut().unwrap().imported.as_mut().unwrap().candidate = Some(wrong_database.clone());
    let refused = state.runtime.confirm_import(host.app.handle(), operation_id, &wrong_database.sha256().unwrap(), host.password.clone());
    context.draft.lock().unwrap().as_mut().unwrap().imported.as_mut().unwrap().candidate = Some(candidate.clone());
    assert_eq!(refused.unwrap_err(), "xingshi.migration.scope_changed");
    assert_eq!(host.probe("read")["target_high_watermark"], 1, "candidate, password and DB-scope denials have no M01 effect");
}
