use super::*;

#[test]
fn unavailable_errors_never_become_empty_or_volatile_credentials() {
    assert_eq!(map_keyring_error(keyring::Error::NoEntry).kind(), ProtectedSecretStoreErrorKind::NotFound);
    assert_eq!(map_keyring_error(keyring::Error::BadEncoding(vec![1, 2])).kind(), ProtectedSecretStoreErrorKind::InvalidSecret);
    assert_eq!(map_keyring_error(keyring::Error::NoStorageAccess(Box::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied)))).kind(), ProtectedSecretStoreErrorKind::Unavailable);
}

#[test]
fn credential_diagnostics_never_format_backend_payload_or_change_classification() {
    let store = SystemProtectedSecretStore { service: "private-service-sentinel" };
    let cases = [
        (keyring::Error::Invalid("private-target-sentinel".into(), "private-message-sentinel".into()),
            "invalid", ProtectedSecretStoreErrorKind::Unavailable),
        (keyring::Error::TooLong("private-reference-sentinel".into(), 1234567890),
            "too_long", ProtectedSecretStoreErrorKind::Unavailable),
        (keyring::Error::BadEncoding(b"private-secret-sentinel".to_vec()),
            "bad_encoding", ProtectedSecretStoreErrorKind::InvalidSecret),
        (keyring::Error::PlatformFailure(Box::new(std::io::Error::other("private-message-sentinel"))),
            "platform_failure", ProtectedSecretStoreErrorKind::Unavailable),
        (keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("private-message-sentinel"))),
            "no_storage_access", ProtectedSecretStoreErrorKind::Unavailable),
        (keyring::Error::Ambiguous(Vec::new()), "ambiguous", ProtectedSecretStoreErrorKind::Unavailable),
        (keyring::Error::NoEntry, "no_entry", ProtectedSecretStoreErrorKind::NotFound),
    ];
    for (error, kind, expected) in cases {
        let diagnostic = backend_failure_diagnostic(CredentialOperation::CreateWrite, &error);
        assert_eq!(diagnostic, format!(
            "YICHEN-PROTECTED-CREDENTIAL-FAILED stage=create_write kind={kind} windows_code=other"));
        assert!(!diagnostic.contains("private-"));
        assert!(!diagnostic.contains("1234567890"));
        assert_eq!(store.backend_error(CredentialOperation::CreateWrite, error).kind(), expected);
    }
}

#[test]
fn credential_operations_use_only_fixed_stage_labels() {
    for (operation, label) in [
        (CredentialOperation::EntryBuild, "entry_build"),
        (CredentialOperation::ReplaceWrite, "replace_write"),
        (CredentialOperation::CreateRead, "create_read"),
        (CredentialOperation::CreateWrite, "create_write"),
        (CredentialOperation::LoadRead, "load_read"),
        (CredentialOperation::Delete, "delete"),
    ] {
        assert_eq!(backend_failure_diagnostic(operation, &keyring::Error::NoEntry), format!(
            "YICHEN-PROTECTED-CREDENTIAL-FAILED stage={label} kind=no_entry windows_code=other"));
    }
}

#[cfg(windows)]
#[test]
fn credential_diagnostic_windows_numbers_are_whitelisted_without_changing_kinds() {
    let store = SystemProtectedSecretStore::new();
    for code in [5, 8, 87, 1004, 1168, 1312, 2202, 1234567890] {
        let error = keyring::Error::PlatformFailure(Box::new(keyring::windows::Error(code)));
        let diagnostic = backend_failure_diagnostic(CredentialOperation::CreateWrite, &error);
        let safe_code = if code == 1234567890 { "other".to_owned() } else { code.to_string() };
        assert_eq!(diagnostic, format!(
            "YICHEN-PROTECTED-CREDENTIAL-FAILED stage=create_write kind=platform_failure windows_code={safe_code}"));
        let expected = if code == 8 { ProtectedSecretStoreErrorKind::ResourceExhausted }
            else { ProtectedSecretStoreErrorKind::Unavailable };
        assert_eq!(store.backend_error(CredentialOperation::CreateWrite, error).kind(), expected);
    }
    let access = keyring::Error::NoStorageAccess(Box::new(keyring::windows::Error(8)));
    assert!(backend_failure_diagnostic(CredentialOperation::LoadRead, &access).ends_with("windows_code=8"));
    assert_eq!(store.backend_error(CredentialOperation::LoadRead, access).kind(), ProtectedSecretStoreErrorKind::Unavailable);
}

#[cfg(windows)]
#[test]
fn credential_resource_failure_retains_a_safe_distinct_kind() {
    for (code, expected) in [(8, ProtectedSecretStoreErrorKind::ResourceExhausted), (5, ProtectedSecretStoreErrorKind::Unavailable)] {
        assert_eq!(map_keyring_error(keyring::Error::PlatformFailure(Box::new(keyring::windows::Error(code)))).kind(), expected);
    }
}

#[cfg(windows)]
#[test]
fn owned_fixture_names_fit_original_windows_comment_budget() {
    let builder = keyring::windows::default_credential_builder();
    let oversized = "a".repeat(64);
    let error = builder.build(None, &format!("yichen.synthetic.credentials.{oversized}"),
        &format!("device.{oversized}")).err().expect("original fixture exceeds the OS comment budget");
    assert!(matches!(error, keyring::Error::TooLong(attribute, 256) if attribute == "comment"));
    let bounded = "a".repeat(32);
    builder.build(None, &format!("yichen.synthetic.credentials.{bounded}"),
        &format!("device.{bounded}")).expect("128-bit unique fixture fits original attributes");
    builder.build(None, SERVICE_NAME, &format!("serveraccount.{}", "a".repeat(64)))
        .expect("original production service/reference convention remains buildable");
}

#[cfg(windows)]
#[test]
fn windows_generic_metadata_normalization_preserves_original_lookup_identity() {
    for reference in [
        format!("device.{}", "a".repeat(32)),
        format!("serverruntime.{}", "b".repeat(32)),
        format!("serveraccount.{}", "c".repeat(64)),
    ] {
        let reference = ProtectedSecretRef::new(reference).expect("original reference");
        let legacy = keyring::windows::WinCredential::new_with_target(None, SERVICE_NAME, reference.as_str())
            .expect("original concrete builder");
        let entry = SystemProtectedSecretStore::new().entry(&reference).expect("concrete Windows entry");
        let normalized = entry.get_credential().downcast_ref::<keyring::windows::WinCredential>()
            .expect("concrete Windows backend is retained");
        assert_eq!(normalized.target_name, legacy.target_name);
        assert_eq!(normalized.target_alias, legacy.target_alias);
        assert_eq!(normalized.target_name, format!("{}.{}", reference.as_str(), SERVICE_NAME));
        assert!(normalized.username.is_empty());
        assert!(normalized.comment.is_empty());
        assert!(!legacy.username.is_empty());
        assert!(!legacy.comment.is_empty());
    }
}

#[test]
#[ignore = "explicit owned synthetic OS credential gate only"]
fn owned_os_credential_create_replace_delete_round_trip() {
    use std::time::{Duration, Instant};

    fn observed<T>(operation: &str, enforce_limit: bool,
        action: impl FnOnce() -> Result<T, ProtectedSecretStoreError>) -> Result<T, ProtectedSecretStoreError>
    {
        let _ = writeln!(std::io::stderr().lock(), "credential_gate operation={operation} phase=started");
        let started = Instant::now();
        let result = action();
        let elapsed = started.elapsed();
        let exceeded = elapsed > Duration::from_secs(5);
        let outcome = if result.is_ok() { "ok" } else { "error" };
        let kind = result.as_ref().err().map(ProtectedSecretStoreError::kind);
        let _ = writeln!(std::io::stderr().lock(), "credential_gate operation={operation} phase=returned outcome={outcome} kind={kind:?} elapsed_ms={} observation_limit_exceeded={exceeded}", elapsed.as_millis());
        assert!(!enforce_limit || !exceeded, "returned after the observation limit; no further sequence action");
        result
    }

    let started = Instant::now();
    let _ = writeln!(std::io::stderr().lock(), "credential_gate sequence=synthetic_normal_store payload_bytes=32 production_namespace=false");
    let id = yichen_identity::IdentityCrypto::new().random_identifier::<16>().expect("unique synthetic target suffix");
    let hex: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    // The production service/ref namespace is never touched by this gate.
    let service: &'static str = Box::leak(format!("yichen.synthetic.credentials.{hex}").into_boxed_str());
    let reference = ProtectedSecretRef::new(format!("device.{hex}")).expect("synthetic reference");
    let store = SystemProtectedSecretStore { service };
    let first = SecretBytes::from_bytes(vec![42; 32]).expect("synthetic secret");
    struct Cleanup<'a>(&'a SystemProtectedSecretStore, &'a ProtectedSecretRef, bool);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if self.2 {
                self.2 = false;
                let result = observed("failure_cleanup_delete", false, || self.0.delete(self.1));
                let complete = result.is_ok() || result.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::NotFound);
                let _ = writeln!(std::io::stderr().lock(), "credential_gate cleanup_complete={complete} cleanup_attempts=1");
            }
        }
    }
    let mut cleanup = Cleanup(&store, &reference, false);
    observed("create_new", true, || {
        let result = store.store_new(&reference, &first);
        // A collision is not ownership. Other create failures retain this gate's original exact-target cleanup contract.
        cleanup.2 = !result.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists);
        result
    }).expect("create owned value");
    assert!(observed("load_first", true, || store.load(&reference)).expect("read owned value").expose() == first.expose(), "owned value mismatch");
    assert_eq!(observed("duplicate_create", true, || store.store_new(&reference, &first)).expect_err("create remains create-only").kind(), ProtectedSecretStoreErrorKind::AlreadyExists);
    let next = SecretBytes::from_bytes(vec![7; 32]).expect("synthetic replacement");
    observed("replace_owned", true, || store.store_replace(&reference, &next)).expect("replace owned value");
    assert!(observed("load_replacement", true, || store.load(&reference)).expect("read replacement").expose() == next.expose(), "replacement mismatch");
    cleanup.2 = false;
    let deleted = observed("delete_owned", true, || store.delete(&reference));
    let _ = writeln!(std::io::stderr().lock(), "credential_gate cleanup_complete={} cleanup_attempts=1", deleted.is_ok());
    deleted.expect("delete owned value");
    assert_eq!(observed("verify_absent", true, || store.load(&reference)).err().expect("deleted value").kind(), ProtectedSecretStoreErrorKind::NotFound);
    let _ = writeln!(std::io::stderr().lock(), "credential_gate sequence=completed cleanup_complete=true elapsed_ms={}", started.elapsed().as_millis());
}

#[cfg(windows)]
#[test]
#[ignore = "explicit F14 owned synthetic Windows compatibility gate only"]
fn owned_windows_metadata_normalization_legacy_compatibility() {
    use std::time::{Duration, Instant};

    fn observed<T>(operation: &str, enforce_limit: bool,
        action: impl FnOnce() -> Result<T, ProtectedSecretStoreError>) -> Result<T, ProtectedSecretStoreError>
    {
        let started = Instant::now();
        let result = action();
        let elapsed = started.elapsed();
        let exceeded = elapsed > Duration::from_secs(5);
        let outcome = if result.is_ok() { "ok" } else { "error" };
        let kind = result.as_ref().err().map(ProtectedSecretStoreError::kind);
        eprintln!("credential_compat operation={operation} outcome={outcome} kind={kind:?} elapsed_ms={} observation_limit_exceeded={exceeded}", elapsed.as_millis());
        assert!(!enforce_limit || !exceeded, "returned after the observation limit; no further sequence action");
        result
    }

    struct Cleanup<'a>(&'a SystemProtectedSecretStore, &'a ProtectedSecretRef, bool);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if self.2 {
                self.2 = false;
                let result = observed("failure_cleanup_delete", false, || self.0.delete(self.1));
                let complete = result.is_ok() || result.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::NotFound);
                eprintln!("credential_compat cleanup_complete={complete} cleanup_attempts=1");
            }
        }
    }

    let first = SecretBytes::from_bytes(vec![42; 32]).expect("synthetic secret");
    let next = SecretBytes::from_bytes(vec![7; 32]).expect("synthetic replacement");
    let id = yichen_identity::IdentityCrypto::new().random_identifier::<16>().expect("unique synthetic id");
    let hex: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    // Same lengths as production serverruntime, but a separate synthetic service.
    let store = SystemProtectedSecretStore { service: "yichen.synthetic.secret.v1" };
    assert_eq!(store.service.len(), SERVICE_NAME.len());
    let reference = ProtectedSecretRef::new(format!("serverruntime.{hex}")).expect("synthetic serverruntime reference");
    let legacy = keyring::Entry::new_with_credential(Box::new(
        keyring::windows::WinCredential::new_with_target(None, store.service, reference.as_str())
            .map_err(|error| store.backend_error(CredentialOperation::EntryBuild, error))
            .expect("original concrete builder"),
    ));
    let legacy_shape = legacy.get_credential().downcast_ref::<keyring::windows::WinCredential>()
        .expect("original concrete Windows credential");
    assert_eq!((legacy_shape.username.len(), legacy_shape.target_name.len(), legacy_shape.comment.len()), (46, 73, 164));
    let normalized = store.entry(&reference).expect("normalized concrete entry");
    let normalized_shape = normalized.get_credential().downcast_ref::<keyring::windows::WinCredential>()
        .expect("normalized concrete Windows credential");
    assert!(normalized_shape.target_name == legacy_shape.target_name, "original synthetic target changed");
    eprintln!("credential_compat sequence=serverruntime_shape production_namespace=false payload_bytes=32 original_user_chars=46 target_chars=73 original_comment_chars=164 normalized_user_chars=0 normalized_comment_chars=0");
    let mut cleanup = Cleanup(&store, &reference, false);
    observed("normalized_serverruntime_create", true, || {
        let result = store.store_new(&reference, &first);
        cleanup.2 = !result.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists);
        result
    }).expect("create owned synthetic serverruntime shape");
    assert!(observed("normalized_serverruntime_read", true, || store.load(&reference))
        .expect("normalized read").expose() == first.expose(), "synthetic payload mismatch");
    assert_eq!(observed("normalized_duplicate_create", true, || store.store_new(&reference, &first))
        .expect_err("create-only contract").kind(), ProtectedSecretStoreErrorKind::AlreadyExists);
    observed("normalized_serverruntime_replace", true, || store.store_replace(&reference, &next))
        .expect("replace without delete");
    let old_read = observed("original_keyring_read_normalized_write", true, || legacy.get_secret()
        .map_err(|error| store.backend_error(CredentialOperation::LoadRead, error)))
        .expect("original keyring still reads the same target");
    assert!(SecretBytes::from_bytes(old_read).expect("nonempty owned payload").expose() == next.expose(), "legacy read mismatch");
    cleanup.2 = false;
    let deleted = observed("original_keyring_delete_normalized_write", true, || legacy.delete_credential()
        .map_err(|error| store.backend_error(CredentialOperation::Delete, error)));
    eprintln!("credential_compat cleanup_complete={} cleanup_attempts=1", deleted.is_ok());
    deleted.expect("original keyring deletes the same owned target");
    assert_eq!(observed("normalized_verify_original_delete", true, || store.load(&reference))
        .err().expect("owned target is absent").kind(), ProtectedSecretStoreErrorKind::NotFound);
    drop(cleanup);

    // A short reference lets unmodified keyring create a legacy value in a unique synthetic service.
    let service: &'static str = Box::leak(format!("yichen.synthetic.{hex}").into_boxed_str());
    let store = SystemProtectedSecretStore { service };
    let reference = ProtectedSecretRef::new("a.b").expect("short synthetic reference");
    let legacy = keyring::Entry::new_with_credential(Box::new(
        keyring::windows::WinCredential::new_with_target(None, store.service, reference.as_str())
            .map_err(|error| store.backend_error(CredentialOperation::EntryBuild, error))
            .expect("original legacy builder"),
    ));
    match legacy.get_secret() {
        Err(keyring::Error::NoEntry) => {}
        Ok(existing) => {
            let _existing = SecretBytes::from_bytes(existing);
            panic!("synthetic collision; no legacy write or delete performed");
        }
        Err(error) => panic!("synthetic preflight unavailable: {:?}", store.backend_error(CredentialOperation::CreateRead, error).kind()),
    }
    eprintln!("credential_compat sequence=original_keyring_created_value production_namespace=false payload_bytes=32");
    let mut cleanup = Cleanup(&store, &reference, true);
    observed("original_keyring_create_legacy_value", true, || legacy.set_secret(first.expose())
        .map_err(|error| store.backend_error(CredentialOperation::CreateWrite, error)))
        .expect("create owned value with unmodified keyring");
    assert!(observed("normalized_read_original_legacy_value", true, || store.load(&reference))
        .expect("normalized reader accepts legacy metadata").expose() == first.expose(), "legacy value mismatch");
    observed("normalized_replace_original_legacy_value", true, || store.store_replace(&reference, &next))
        .expect("replace original owned value without changing target");
    let old_read = observed("original_keyring_read_normalized_legacy_replace", true, || legacy.get_secret()
        .map_err(|error| store.backend_error(CredentialOperation::LoadRead, error)))
        .expect("original reader accepts replacement");
    assert!(SecretBytes::from_bytes(old_read).expect("nonempty owned replacement").expose() == next.expose(), "replacement mismatch");
    cleanup.2 = false;
    let deleted = observed("normalized_delete_original_legacy_value", true, || store.delete(&reference));
    eprintln!("credential_compat cleanup_complete={} cleanup_attempts=1", deleted.is_ok());
    deleted.expect("delete exact owned legacy target");
    assert!(matches!(legacy.get_secret(), Err(keyring::Error::NoEntry)), "original reader must see owned target absent");
    eprintln!("credential_compat sequence=completed cleanup_complete=true original_target_type_persistence_retained=true");
}

#[cfg(windows)]
#[test]
#[ignore = "explicit F14 owned service/payload comparison only"]
fn owned_windows_service_payload_comparison() {
    use std::time::{Duration, Instant};

    fn observed<T>(operation: &str,
        action: impl FnOnce() -> Result<T, ProtectedSecretStoreError>) -> Result<T, ProtectedSecretStoreError>
    {
        let started = Instant::now();
        let result = action();
        let elapsed = started.elapsed();
        let kind = result.as_ref().err().map(ProtectedSecretStoreError::kind);
        eprintln!("credential_matrix operation={operation} ok={} kind={kind:?} elapsed_ms={}", result.is_ok(), elapsed.as_millis());
        assert!(elapsed <= Duration::from_secs(5), "returned after observation limit; no new matrix case");
        result
    }

    struct Cleanup<'a>(&'a SystemProtectedSecretStore, &'a ProtectedSecretRef, bool);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if self.2 {
                self.2 = false;
                let result = self.0.delete(self.1);
                let complete = result.is_ok() || result.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::NotFound);
                eprintln!("credential_matrix failure_cleanup_complete={complete} cleanup_attempts=1");
            }
        }
    }

    for name in ["USERNAME", "USERDOMAIN", "USERDNSDOMAIN", "COMPUTERNAME", "LOGONSERVER",
        "SESSIONNAME", "APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOMEDRIVE", "HOMEPATH",
        "TEMP", "TMP", "SystemRoot", "WINDIR"] {
        eprintln!("credential_matrix environment_name={name} present={}", std::env::var_os(name).is_some());
    }
    let crypto = yichen_identity::IdentityCrypto::new();
    let fixed = SecretBytes::from_bytes(vec![42; 32]).expect("fixed synthetic bytes");
    let random = SecretBytes::from_bytes(crypto.random_identifier::<32>()
        .expect("same CSPRNG API as serverruntime").to_vec()).expect("random synthetic bytes");
    let mut passed = 0;
    for (service_label, production_service) in [("synthetic", false), ("production_with_owned_synthetic_ref", true)] {
        for (payload_label, secret) in [("fixed32", &fixed), ("csprng32", &random)] {
            let store = if production_service { SystemProtectedSecretStore::new() }
                else { SystemProtectedSecretStore { service: "yichen.synthetic.secret.v1" } };
            let id = crypto.random_identifier::<16>().expect("unique owned synthetic target");
            let hex: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
            // This private diagnostic prefix is never a production serverruntime or postgres ref.
            let reference = ProtectedSecretRef::new(format!("f14syntheticx.{hex}")).expect("owned synthetic reference");
            let entry = store.entry(&reference).expect("exact production adapter");
            let shape = entry.get_credential().downcast_ref::<keyring::windows::WinCredential>()
                .expect("pinned concrete Windows backend");
            assert_eq!((shape.target_name.len(), shape.username.len(), shape.comment.len(), secret.expose().len()), (73, 0, 0, 32));
            eprintln!("credential_matrix case_service={service_label} case_payload={payload_label} target_chars=73 metadata_empty=true production_reference=false payload_bytes=32");
            let mut cleanup = Cleanup(&store, &reference, false);
            let created = observed("create_owned", || {
                let result = store.store_new(&reference, secret);
                cleanup.2 = !result.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists);
                result
            });
            assert!(!created.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists),
                "synthetic collision; no write/delete or further cases");
            if created.is_ok() {
                let loaded = observed("read_owned", || store.load(&reference)).expect("read exact newly owned target");
                assert!(loaded.expose() == secret.expose(), "owned synthetic payload mismatch");
                passed += 1;
            }
            cleanup.2 = false;
            let deleted = observed("cleanup_owned", || store.delete(&reference));
            let absent = observed("verify_owned_absent", || store.load(&reference));
            let complete = (deleted.is_ok() || deleted.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::NotFound))
                && absent.as_ref().is_err_and(|error| error.kind() == ProtectedSecretStoreErrorKind::NotFound);
            eprintln!("credential_matrix case_service={service_label} case_payload={payload_label} write_ok={} cleanup_complete={complete} cleanup_attempts=1", created.is_ok());
            assert!(complete, "owned cleanup not proven; no new matrix case");
        }
    }
    eprintln!("credential_matrix completed=true writes_ok={passed} cases=4 cleanup_complete=true");
    assert_eq!(passed, 4, "retained known write failures; no automatic retry");
}
