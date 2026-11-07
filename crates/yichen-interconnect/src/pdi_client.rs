use yichen_contracts::{
    PDI_CLIENT_CLOCK_SKEW_MS, PDI_CLIENT_CREDENTIAL_DOMAIN, PdiClientCredential,
    PdiClientOnlySource, PdiClientPresentation, RemoteHandshakeHello,
};
use yichen_identity::{DeviceLicense, PersonId, PublicSigningKey, SignatureBytes, SignatureDomain};

/// Public credential verification is not a session grant. Trust approval and the
/// original one-use challenge proof remain the native host's responsibility.
pub struct VerifiedPdiClient {
    license: DeviceLicense,
    source: PdiClientOnlySource,
}

impl VerifiedPdiClient {
    #[must_use]
    pub const fn license(&self) -> &DeviceLicense {
        &self.license
    }

    #[must_use]
    pub const fn source(&self) -> &PdiClientOnlySource {
        &self.source
    }
}

#[allow(clippy::too_many_arguments)]
pub fn verify_pdi_client_presentation(
    identity_public_key: &PublicSigningKey,
    host_device_id: &str,
    host_workspace_id: &str,
    hello: &RemoteHandshakeHello,
    presentation: &PdiClientPresentation,
    now_unix_ms: u64,
) -> Result<VerifiedPdiClient, &'static str> {
    hello
        .validate()
        .map_err(|_| "workspace.credential_binding_mismatch")?;
    presentation
        .validate()
        .map_err(|_| "workspace.credential_binding_mismatch")?;
    yichen_contracts::validate_pdi_client_capabilities_for_version(
        &presentation.client_credential.claims.client_version,
        &hello.requested_capabilities,
    )
    .map_err(|_| "workspace.incompatible")?;
    if hello.protocol_support != yichen_contracts::REMOTE_PROTOCOL_SUPPORT {
        return Err("workspace.incompatible");
    }
    let claims = &presentation.client_credential.claims;
    claims
        .validate_target_binding(hello)
        .map_err(|_| "workspace.credential_binding_mismatch")?;
    let person_id = PersonId::from_public_key(identity_public_key);
    if presentation.identity_public_key != lower_hex(identity_public_key.as_bytes())
        || presentation.person_id != person_id.as_str()
        || presentation.device_id == host_device_id
    {
        return Err("workspace.peer_root_mismatch");
    }
    if claims.target_device_id.as_deref() != Some(host_device_id)
        || claims.target_workspace_id.as_deref() != Some(host_workspace_id)
        || hello.target_workspace_id != host_workspace_id
        || hello.intent != yichen_contracts::RemoteHandshakeIntent::TrustedDeviceAuthentication
    {
        return Err("workspace.credential_binding_mismatch");
    }
    if now_unix_ms == 0
        || claims.issued_at_unix_ms > now_unix_ms.saturating_add(PDI_CLIENT_CLOCK_SKEW_MS)
        || now_unix_ms >= claims.expires_at_unix_ms
        || hello.client_time_unix_ms.abs_diff(now_unix_ms) > PDI_CLIENT_CLOCK_SKEW_MS
    {
        return Err("workspace.credential_expired");
    }
    let bytes = crate::invitation::decode_base64url(&presentation.device_license_base64)
        .ok_or("workspace.peer_license_invalid")?;
    let license =
        DeviceLicense::from_bytes(&bytes).map_err(|_| "workspace.peer_license_invalid")?;
    license
        .verify_public(&person_id, identity_public_key)
        .map_err(|_| "workspace.peer_root_mismatch")?;
    verify_pdi_client_credential_signature(&license, &presentation.client_credential)?;
    Ok(VerifiedPdiClient {
        license,
        source: PdiClientOnlySource {
            client_credential: presentation.client_credential.clone(),
        },
    })
}

/// Verifies retained source evidence without treating its old presentation TTL
/// as a permanent credential or as a fresh authentication.
pub fn verify_pdi_client_credential_signature(
    license: &DeviceLicense,
    credential: &PdiClientCredential,
) -> Result<(), &'static str> {
    credential
        .validate()
        .map_err(|_| "workspace.credential_binding_mismatch")?;
    let claims = &credential.claims;
    if claims.person_id != license.person_id().as_str()
        || claims.device_id != license.device_id().as_str()
        || claims.device_public_key != lower_hex(license.device_public_key().as_bytes())
    {
        return Err("workspace.credential_binding_mismatch");
    }
    let signature = SignatureBytes::from_bytes(
        decode_hex(&credential.device_signature).ok_or("workspace.peer_signature_invalid")?,
    );
    let domain = SignatureDomain::new(PDI_CLIENT_CREDENTIAL_DOMAIN)
        .map_err(|_| "workspace.proof_unavailable")?;
    let payload =
        serde_json::to_vec(claims).map_err(|_| "workspace.credential_binding_mismatch")?;
    license
        .device_public_key()
        .verify(&domain, &payload, &signature)
        .map_err(|_| "workspace.peer_signature_invalid")
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 {
        return None;
    }
    let mut result = [0; N];
    for (index, chunk) in value.as_bytes().chunks_exact(2).enumerate() {
        result[index] = digit(chunk[0])? * 16 + digit(chunk[1])?;
    }
    Some(result)
}

fn digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(result, "{byte:02x}");
    }
    result
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use yichen_contracts::{
        PDI_CLIENT_CAPABILITIES, PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION, PDI_CLIENT_V3_CAPABILITIES,
        PDI_CLIENT_V3_VERSION, PDI_CLIENT_VERSION, PdiClientCredentialClaims,
        PdiClientPresentationKind, REMOTE_PROTOCOL_SUPPORT, RemoteHandshakeIntent, TraceContext,
    };
    use yichen_identity::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService, IdentityCrypto,
        KdfParameters, ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
        ProtectedSecretStoreErrorKind, RegisteredDevice, SecretBytes, SecretInput,
        UnlockedFormalIdentity,
    };

    use super::*;

    #[derive(Default)]
    struct MemoryStore(Mutex<BTreeMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemoryStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().expect("secret store");
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.0.lock().expect("secret store");
            let bytes = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .expect("secret store")
                .remove(reference.as_str());
            Ok(())
        }
    }

    struct TestRoot(PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn device_fixture() -> (TestRoot, UnlockedFormalIdentity, RegisteredDevice) {
        let root = TestRoot(std::env::temp_dir().join(format!(
            "yichen-pdi-client-test-{}",
            lower_hex(&IdentityCrypto::new().random_identifier::<16>().expect("random")),
        )));
        std::fs::create_dir(&root.0).expect("test root");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package service");
        let password = SecretInput::from_utf8("pdi client version test".into()).expect("password");
        let mut creation = package
            .create_at_path(
                &root.0.join("identity.yid"),
                "pdi-client-test",
                "PDI Client Test",
                &password,
                1_000,
            )
            .expect("identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("confirmed backup");
        let store = MemoryStore::default();
        let device = DeviceRegistrationService::new(&store)
            .register_current_device(
                &root.0.join("phone.ydevice"),
                &identity,
                "Phone",
                DeviceType::Phone,
                2_000,
            )
            .expect("registered phone");
        (root, identity, device)
    }

    fn capabilities(version: &str) -> Vec<String> {
        match version {
            PDI_CLIENT_VERSION => PDI_CLIENT_CAPABILITIES,
            PDI_CLIENT_V3_VERSION => PDI_CLIENT_V3_CAPABILITIES,
            _ => panic!("test version must be supported"),
        }
        .iter()
        .map(|value| (*value).into())
        .collect()
    }

    fn material(
        identity: &UnlockedFormalIdentity,
        device: &RegisteredDevice,
        version: &str,
        issued_at_unix_ms: u64,
    ) -> (RemoteHandshakeHello, PdiClientPresentation) {
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            handshake_id: "pdi-client-test".into(),
            target_workspace_id: "host-workspace".into(),
            person_id: device.license().person_id().as_str().into(),
            device_id: device.license().device_id().as_str().into(),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: capabilities(version),
            client_nonce: "a".repeat(64),
            client_time_unix_ms: issued_at_unix_ms,
        };
        let claims = PdiClientCredentialClaims {
            schema_version: PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION,
            client_version: version.into(),
            person_id: hello.person_id.clone(),
            device_id: hello.device_id.clone(),
            device_public_key: lower_hex(device.license().device_public_key().as_bytes()),
            source_workspace_id: "phone-workspace".into(),
            target_device_id: Some("0".repeat(32)),
            target_workspace_id: Some(hello.target_workspace_id.clone()),
            handshake_id: Some(hello.handshake_id.clone()),
            client_nonce: Some(hello.client_nonce.clone()),
            issued_at_unix_ms,
            expires_at_unix_ms: issued_at_unix_ms
                .checked_add(yichen_contracts::PDI_CLIENT_CREDENTIAL_LIFETIME_MS)
                .expect("bounded test credential lifetime"),
        };
        let payload = serde_json::to_vec(&claims).expect("original claims serializer");
        let signature = device.sign_device(
            &SignatureDomain::new(PDI_CLIENT_CREDENTIAL_DOMAIN).expect("original signature domain"),
            &payload,
        );
        let license = crate::personal_device_license_record(device.license()).expect("license");
        let presentation = PdiClientPresentation {
            kind: PdiClientPresentationKind::ClientOnly,
            client_version: version.into(),
            person_id: hello.person_id.clone(),
            device_id: hello.device_id.clone(),
            source_workspace_id: claims.source_workspace_id.clone(),
            identity_public_key: lower_hex(identity.identity().identity_public_key().as_bytes()),
            device_public_key: claims.device_public_key.clone(),
            device_license_base64: license.device_license_base64,
            client_credential: PdiClientCredential {
                claims,
                device_signature: lower_hex(signature.as_bytes()),
            },
        };
        (hello, presentation)
    }

    #[test]
    fn pdi_client_public_verification_binds_signed_version_and_exact_capabilities() {
        let (_root, identity, device) = device_fixture();
        let verify = |hello: &RemoteHandshakeHello, presentation: &PdiClientPresentation| {
            verify_pdi_client_presentation(
                identity.identity().identity_public_key(),
                &"0".repeat(32),
                "host-workspace",
                hello,
                presentation,
                10_000,
            )
        };
        for version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
            let (hello, presentation) = material(&identity, &device, version, 10_000);
            let verified = verify(&hello, &presentation).expect("version/capability pair");
            assert_eq!(
                verified.license().device_id().as_str(),
                device.license().device_id().as_str(),
            );
            assert_eq!(
                verified.source().client_credential,
                presentation.client_credential
            );
            verify_pdi_client_credential_signature(
                device.license(),
                &presentation.client_credential,
            )
            .expect("original serializer and signature domain");
            for requested_version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
                let mut candidate = hello.clone();
                candidate.requested_capabilities = capabilities(requested_version);
                assert_eq!(
                    verify(&candidate, &presentation).is_ok(),
                    requested_version == version
                );
            }
            let mut reordered = hello.clone();
            reordered.requested_capabilities.swap(0, 1);
            assert!(verify(&reordered, &presentation).is_err());
            let mut duplicate = hello.clone();
            duplicate
                .requested_capabilities
                .insert(0, hello.requested_capabilities[0].clone());
            assert!(verify(&duplicate, &presentation).is_err());
            let mut missing = hello.clone();
            missing.requested_capabilities.pop();
            assert!(verify(&missing, &presentation).is_err());
            let mut extra = hello.clone();
            extra.requested_capabilities.push("workspace.admin".into());
            assert!(verify(&extra, &presentation).is_err());
            let mut unknown = hello.clone();
            unknown.requested_capabilities[0] = "pdi.future.v1".into();
            assert!(verify(&unknown, &presentation).is_err());

            let other_version = if version == PDI_CLIENT_VERSION {
                PDI_CLIENT_V3_VERSION
            } else {
                PDI_CLIENT_VERSION
            };
            let mut mismatched = presentation.clone();
            mismatched.client_version = other_version.into();
            assert!(matches!(
                verify(&hello, &mismatched),
                Err("workspace.credential_binding_mismatch")
            ));
            let mut changed_signed_version = mismatched;
            changed_signed_version
                .client_credential
                .claims
                .client_version = other_version.into();
            let mut other_hello = hello.clone();
            other_hello.requested_capabilities = capabilities(other_version);
            assert!(matches!(
                verify(&other_hello, &changed_signed_version),
                Err("workspace.peer_signature_invalid")
            ));
            assert!(matches!(
                verify_pdi_client_credential_signature(
                    device.license(),
                    &changed_signed_version.client_credential,
                ),
                Err("workspace.peer_signature_invalid")
            ));
        }
    }

    #[test]
    fn pdi_client_public_verification_tolerates_future_issue_without_relaxing_expiry_or_binding() {
        let (_root, identity, device) = device_fixture();
        let now = 1_000_000;
        let lifetime = yichen_contracts::PDI_CLIENT_CREDENTIAL_LIFETIME_MS;
        let skew = PDI_CLIENT_CLOCK_SKEW_MS;
        let verify = |hello: &RemoteHandshakeHello, presentation: &PdiClientPresentation, now| {
            verify_pdi_client_presentation(
                identity.identity().identity_public_key(),
                &"0".repeat(32),
                "host-workspace",
                hello,
                presentation,
                now,
            )
        };
        for version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
            // Keep hello fresh so each issue/expiry boundary is tested independently.
            for (issued, hello_time, host_now, accepted) in [
                (now, now, now, true),
                (now + 1, now, now, true),
                (now + 3_624, now, now, true),
                (now + skew, now, now, true),
                (now + skew + 1, now, now, false),
                (1, 1, 0, false),
                (now - lifetime, now - 1, now - 1, true),
                (now - lifetime, now, now, false),
                (now - lifetime, now + 1, now + 1, false),
                (now, now - skew, now, true),
                (now, now + skew, now, true),
                (now, now - skew - 1, now, false),
                (now, now + skew + 1, now, false),
                (u64::MAX - lifetime, u64::MAX - 1, u64::MAX - 1, true),
                (u64::MAX - lifetime, u64::MAX, u64::MAX, false),
            ] {
                let (mut hello, presentation) = material(&identity, &device, version, issued);
                hello.client_time_unix_ms = hello_time;
                let result = verify(&hello, &presentation, host_now);
                assert_eq!(
                    result.is_ok(),
                    accepted,
                    "{version}: issue={issued}, hello={hello_time}, now={host_now}",
                );
                if !accepted {
                    assert!(matches!(result, Err("workspace.credential_expired")));
                }
            }

            let (mut hello, presentation) = material(&identity, &device, version, now + 1);
            hello.client_time_unix_ms = now;
            let mut signature = presentation.clone();
            signature.client_credential.device_signature = "0".repeat(128);
            let mut root = presentation.clone();
            root.identity_public_key = "f".repeat(64);
            let mut target = presentation.clone();
            target.client_credential.claims.target_device_id = Some("f".repeat(32));
            let mut nonce = presentation.clone();
            nonce.client_credential.claims.client_nonce = Some("b".repeat(64));
            let mut source = presentation.clone();
            source.source_workspace_id = "another-source".into();
            let mut invalid_lifetime = presentation.clone();
            invalid_lifetime.client_credential.claims.expires_at_unix_ms += 1;
            for (candidate, code) in [
                (signature, "workspace.peer_signature_invalid"),
                (root, "workspace.peer_root_mismatch"),
                (target, "workspace.credential_binding_mismatch"),
                (nonce, "workspace.credential_binding_mismatch"),
                (source, "workspace.credential_binding_mismatch"),
                (invalid_lifetime, "workspace.credential_binding_mismatch"),
            ] {
                assert_eq!(verify(&hello, &candidate, now).err(), Some(code));
            }
            hello.requested_capabilities.push("workspace.admin".into());
            assert!(matches!(
                verify(&hello, &presentation, now),
                Err("workspace.incompatible")
            ));
        }
    }
}
