use std::io::Write;

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;

fn archive(entries: &[(&str, &[u8])], compression: CompressionMethod) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(compression)
        .unix_permissions(0o644);
    for (path, bytes) in entries {
        writer.start_file(*path, options).expect("fixture entry");
        writer.write_all(bytes).expect("fixture bytes");
    }
    writer.finish().expect("fixture archive").into_inner()
}

#[test]
fn runtime_zip_reads_bounded_regular_stored_leaves_without_extracting() {
    for compression in [CompressionMethod::Stored] {
        let bytes = archive(
            &[
                ("component-runtime.json", b"{}"),
                ("assets/code.js", b"function render(){}"),
            ],
            compression,
        );
        let members = read_runtime_zip_members(&bytes).expect("strict regular container");
        assert_eq!(members.len(), 2);
        assert_eq!(members[1].path, "assets/code.js");
        assert_eq!(members[1].bytes, b"function render(){}");
    }
}

#[test]
fn runtime_zip_rejects_path_aliases_and_case_collisions_before_package_validation() {
    for path in [
        "../outside",
        "/absolute",
        "C:stream",
        "a\\b",
        "CON.txt",
        "a//b",
        "a.",
    ] {
        assert!(
            read_runtime_zip_members(&archive(&[(path, b"x")], CompressionMethod::Stored)).is_err(),
            "{path}"
        );
    }
    assert!(
        read_runtime_zip_members(&archive(
            &[("Code.js", b"a"), ("code.js", b"b")],
            CompressionMethod::Stored
        ))
        .is_err()
    );
}

#[test]
fn runtime_zip_count_trailing_comment_and_expansion_bombs_are_rejected() {
    let mut bytes = archive(&[("code.js", b"x")], CompressionMethod::Stored);
    let footer = bytes.len() - 22;
    bytes[footer + 8..footer + 12].copy_from_slice(&[1, 1, 1, 1]);
    assert!(read_runtime_zip_members(&bytes).is_err());
    let mut commented = archive(&[("code.js", b"x")], CompressionMethod::Stored);
    let footer = commented.len() - 22;
    commented[footer + 20] = 1;
    commented.push(b'x');
    assert!(read_runtime_zip_members(&commented).is_err());
    let mut unsupported = archive(&[("code.js", b"x")], CompressionMethod::Stored);
    unsupported[8..10].copy_from_slice(&8_u16.to_le_bytes());
    let footer = unsupported.len() - 22;
    let central =
        u32::from_le_bytes(unsupported[footer + 16..footer + 20].try_into().unwrap()) as usize;
    unsupported[central + 10..central + 12].copy_from_slice(&8_u16.to_le_bytes());
    assert!(read_runtime_zip_members(&unsupported).is_err());
    let large = vec![b'x'; COMPONENT_RUNTIME_MAX_CODE_BYTES + 1];
    assert!(
        read_runtime_zip_members(&archive(&[("code.js", &large)], CompressionMethod::Stored))
            .is_err()
    );
}

#[test]
fn runtime_review_coverage_merges_overlap_but_never_invents_a_missing_read() {
    let mut coverage = ReviewCoverage::default();
    let code = || ReviewMaterial::Member("code.js");
    coverage.record(code(), 2, 5).unwrap();
    coverage.record(code(), 4, 8).unwrap();
    assert!(!coverage.complete(code(), 8));
    coverage.record(code(), 0, 2).unwrap();
    assert!(coverage.complete(code(), 8));
    assert!(!coverage.complete(ReviewMaterial::Member("other.js"), 8));
    assert!(!coverage.complete(code(), 9));
    assert!(coverage.record(code(), 8, 2).is_err());
    assert!(!coverage.complete(ReviewMaterial::Handbook, 8));
    coverage.record(ReviewMaterial::Handbook, 0, 8).unwrap();
    assert!(coverage.complete(ReviewMaterial::Handbook, 8));
}

#[test]
fn runtime_review_text_pages_keep_utf8_and_boundaries_without_file_authority() {
    let bytes = "a\u{4e2d}\u{6587}b".as_bytes();
    let page = review_text_page(bytes, 0, 5).unwrap();
    assert_eq!(page["text"], "a\u{4e2d}");
    assert_eq!(page["next_offset"], 4);
    assert!(review_text_page(bytes, 2, 8).is_err());
    assert!(review_text_page(bytes, 0, MAX_REVIEW_PAGE_BYTES + 1).is_err());
    assert!(review_text_page(&[0xff], 0, 1).is_err());
}

#[test]
fn runtime_installer_entry_signatures_require_the_captured_native_host() {
    let _: fn(
        &DesktopComponentPackageInstallState,
        &DesktopIdentityState,
        &AuthenticatedInterconnectScope,
        &DesktopDataRootWriterLease,
        &PostgresModStore,
        &str,
        &[u8],
    ) -> Result<RuntimeInstallPreview, &'static str> = DesktopComponentPackageInstallState::import_zip;
    let _: fn(
        &DesktopComponentPackageInstallState,
        &DesktopIdentityState,
        &AuthenticatedInterconnectScope,
        &DesktopDataRootWriterLease,
        &PostgresModStore,
        &str,
    ) -> Result<Arc<ModStoreRuntimeReviewSubject>, &'static str> =
        DesktopComponentPackageInstallState::capture_pending_review;
    let _: fn(
        &DesktopComponentPackageInstallState,
        &Webview,
        &DesktopIdentityState,
        &AuthenticatedInterconnectScope,
        &DesktopDataRootWriterLease,
        &PostgresModStore,
        &str,
        &str,
        &str,
        Vec<RuntimeFeature>,
    ) -> Result<RuntimeLocalConfirmation, &'static str> =
        DesktopComponentPackageInstallState::confirm_local;
    let _: fn(
        &DesktopComponentPackageInstallState,
        &DesktopIdentityState,
        &AuthenticatedInterconnectScope,
        &DesktopDataRootWriterLease,
        &PostgresModStore,
        &str,
        &str,
        &dyn ComponentRuntimeActivationPort,
    ) -> Result<RuntimeActivationReceipt, &'static str> =
        DesktopComponentPackageInstallState::activate_confirmed;
}

#[test]
fn runtime_installer_entry_source_contract_never_recaptures_an_operator_scope() {
    let source = include_str!("component_package_install.rs");
    for (entry, next) in [
        ("import_zip(", "pub(crate) fn capture_pending_review("),
        ("capture_pending_review(", "pub(crate) fn persist_completed_review("),
        ("confirm_local(", "pub(crate) fn activate_confirmed("),
        ("activate_confirmed(", "fn initialize_workspace("),
    ] {
        let signature = format!("pub(crate) fn {entry}");
        let body = source
            .split(signature.as_str())
            .nth(1)
            .unwrap()
            .split(next)
            .next()
            .unwrap();
        assert!(body.contains("captured_host: &AuthenticatedInterconnectScope"));
        assert!(
            body.find("require_current(identity, captured_host)?").unwrap()
                < body.find("self.initialize_workspace(").unwrap(),
            "{entry} must reject a changed native host before storage work"
        );
        assert!(!body.contains("current_scope(identity)"));
        assert!(!body.contains("authenticated_interconnect_scope()"));
        if entry == "confirm_local(" {
            assert!(body.contains("caller: &Webview"));
            assert!(
                body.find("if !is_main_renderer(caller)").unwrap()
                    < body.find("require_current(identity, captured_host)?").unwrap(),
                "confirmation must recheck the original renderer before owner storage work"
            );
        }
    }
    assert!(source.contains("scope: captured_host.clone()"));
    assert_eq!(source.matches("identity.enter_interconnect_commit(captured_host)").count(), 2);
}

#[cfg(windows)]
#[test]
fn runtime_installer_rejects_an_old_host_epoch_instead_of_using_a_new_login() {
    use crate::component_user_data::loan::tests::NativeFixture;
    use yichen_contracts::{CommandEnvelope, IdentityLoginRequest, IdentityLogoutRequest};

    let fixture = NativeFixture::new();
    let captured_host = fixture.scope.clone();
    let original_owner = owner_of(&captured_host);
    require_current(&fixture.identity, &captured_host).unwrap();
    fixture
        .identity
        .handle_logout(
            CommandEnvelope::new(
                ipc::fresh_trace().unwrap(),
                "runtime-scope-logout",
                crate::auth::IDENTITY_LOGOUT_COMMAND,
                IdentityLogoutRequest {},
            )
            .unwrap(),
        )
        .unwrap();
    fixture
        .identity
        .handle_login(
            CommandEnvelope::new(
                ipc::fresh_trace().unwrap(),
                "runtime-scope-login",
                crate::auth::IDENTITY_LOGIN_COMMAND,
                IdentityLoginRequest {
                    account_name: "loan_fixture".to_owned(),
                    passphrase: "Synthetic loan fixture passphrase".to_owned(),
                },
            )
            .unwrap(),
        )
        .unwrap();
    let renewed_host = fixture
        .identity
        .authenticated_interconnect_scope()
        .unwrap()
        .unwrap();
    assert_eq!(owner_of(&renewed_host), original_owner);
    assert_ne!(captured_host.epoch, renewed_host.epoch);
    assert_eq!(require_current(&fixture.identity, &captured_host), Err(SCOPE_CHANGED));
    assert!(require_current(&fixture.identity, &renewed_host).is_ok());
}

#[test]
#[ignore = "requires an explicitly supplied offline runtime-package ZIP fixture; not an App acceptance"]
fn runtime_prebuilt_package_fixture_passes_actual_native_container_and_byte_verifier() {
    let path =
        std::env::var_os("YICHEN_COMPONENT_RUNTIME_TEST_ZIP").expect("explicit offline fixture");
    let bytes = std::fs::read(path).expect("fixture ZIP");
    let verified = verify_runtime_zip(&bytes).expect("actual ZIP plus B-P byte verifier");
    assert_eq!(
        verified.material.component_id,
        verified.package.author_manifest().component_id
    );
    assert!(!verified.package.descriptor().renderers.is_empty());
    verified
        .material
        .verify_members(verified.package.members())
        .expect("stored bytes equal verifier bytes");
}
