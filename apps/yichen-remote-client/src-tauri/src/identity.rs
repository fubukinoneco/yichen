use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use yichen_identity::{DeviceRegistrationService, DeviceType, FormalIdentityPackageService,
    IdentityProfileService, LocalIdentityRecord, LocalIdentityRegistryService, SecretInput};
use yichen_interconnect::client::random_hex;

use crate::{FeedbackStage, metadata::Sources, state::{BeforeScopeChange, IdentityMaterial, RemoteClient}};

fn elapsed(started: Instant) -> u64 { started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64 }

impl RemoteClient {
    /// The path is supplied only by the trusted native picker, never a renderer path.
    pub fn import_identity(&self, expected_epoch: &str, selected: &Path, account: &str, passphrase: SecretInput,
        device_name: &str) -> Result<(), &'static str> {
        self.import_identity_before(expected_epoch, selected, account, passphrase, device_name, &|_, _| {})
    }

    pub(crate) fn import_identity_before(&self, expected_epoch: &str, selected: &Path, account: &str, passphrase: SecretInput,
        device_name: &str, before: BeforeScopeChange<'_>) -> Result<(), &'static str> {
        let _work = self.admit()?;
        let _admission = self.core.identity_admission.lock().map_err(|_| "client.state_unavailable")?;
        let epoch = self.core.inner.lock().map_err(|_| "client.state_unavailable")?.epoch.clone();
        if epoch != expected_epoch { return Err("remote.request_context_changed"); }
        let packages = FormalIdentityPackageService::new();
        let started = Instant::now();
        let unlocked = packages.unlock_path(selected, account, &passphrase)
            .map_err(|error| { self.core.diagnostics.package_error(FeedbackStage::IdentityPackageRead, error.kind(), elapsed(started)); "client.identity_unlock_failed" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityPackageRead, Ok(()), elapsed(started));
        let started = Instant::now();
        let profile = IdentityProfileService::new().open_or_create_provisioned(
            &self.core.root.join("identities"), &self.core.root.join("workspaces"),
            unlocked.identity().person_id()).map_err(|error| { self.core.diagnostics.profile_error(error.kind(), elapsed(started)); "client.identity_profile_invalid" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityProfileOpen, Ok(()), elapsed(started));
        let directory = profile.profile().paths().identity_directory().to_path_buf();
        let started = Instant::now();
        let installed = packages.install_imported_path(selected, &directory.join("formal.yid"),
            account, &passphrase, unlocked.identity()).map_err(|error| { self.core.diagnostics.package_error(FeedbackStage::IdentityPackageInstall, error.kind(), elapsed(started)); "client.identity_install_failed" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityPackageInstall, Ok(()), elapsed(started));
        let service = DeviceRegistrationService::new(self.core.device_store.as_ref());
        let path = directory.join("current.ydevice");
        let started = Instant::now();
        let writing = !path.exists();
        let device = if !writing {
            service.load_provisioned_device(&path, unlocked.identity())
        } else {
            // Hardware binding is optional in the original identity contract; no fabricated platform fingerprint.
            service.provision_current_device_with_hardware(&path, &unlocked, device_name,
                DeviceType::Desktop, None, yichen_interconnect::client::unix_time_ms()?)
        }.map_err(|error| { self.core.diagnostics.device_error(writing, error.kind(), elapsed(started)); "client.device_unavailable" })?;
        self.core.diagnostics.record(if writing { FeedbackStage::DeviceRegistrationWrite } else { FeedbackStage::DeviceRegistrationRead }, Ok(()), elapsed(started));
        let started = Instant::now();
        let registry = LocalIdentityRegistryService::new(&self.core.root.join("identities"))
            .map_err(|error| { self.core.diagnostics.registry_error(false, error.kind(), elapsed(started)); "client.identity_registry_invalid" })?;
        let record = LocalIdentityRecord::new(unlocked.identity().person_id().as_str().into(),
            account.into(), unlocked.identity().display_name().into(), directory.join("formal.yid"),
            device_name.into(), true).map_err(|error| { self.core.diagnostics.registry_error(true, error.kind(), elapsed(started)); "client.identity_registry_invalid" })?;
        let mut prepared = registry.prepare_register(record)
            .map_err(|error| { self.core.diagnostics.registry_error(true, error.kind(), elapsed(started)); "client.identity_registry_invalid" })?;
        let sources = Sources::load(&directory)?;
        let next_epoch = random_hex::<16>()?;
        before(&epoch, None);
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped || inner.epoch != epoch { return Err("remote.request_context_changed"); }
        registry.commit_prepared(&mut prepared)
            .map_err(|error| { self.core.diagnostics.registry_error(true, error.kind(), elapsed(started)); "client.identity_registry_invalid" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityRegistryWrite, Ok(()), elapsed(started));
        let _ = installed.commit();
        let _ = profile.commit();
        let material = Arc::new(IdentityMaterial { identity: unlocked, device: device.commit(), directory });
        inner.epoch = next_epoch;
        inner.identity = Some(material);
        inner.sources = sources;
        self.core.sessions.clear()?;
        self.core.pool.clear();
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.clear_unused();
        Ok(())
    }

    pub fn unlock_identity(&self, expected_epoch: &str, person_id: &str, passphrase: SecretInput) -> Result<(), &'static str> {
        self.unlock_identity_before(expected_epoch, person_id, passphrase, &|_, _| {})
    }

    pub(crate) fn unlock_identity_before(&self, expected_epoch: &str, person_id: &str, passphrase: SecretInput,
        before: BeforeScopeChange<'_>) -> Result<(), &'static str> {
        let _work = self.admit()?;
        let _admission = self.core.identity_admission.lock().map_err(|_| "client.state_unavailable")?;
        let epoch = self.core.inner.lock().map_err(|_| "client.state_unavailable")?.epoch.clone();
        if epoch != expected_epoch { return Err("remote.request_context_changed"); }
        let started = Instant::now();
        let registry = LocalIdentityRegistryService::new(&self.core.root.join("identities")).and_then(|registry| registry.load())
            .map_err(|error| { self.core.diagnostics.registry_error(false, error.kind(), elapsed(started)); "client.identity_registry_invalid" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityRegistryRead, Ok(()), elapsed(started));
        let record = registry.identity(person_id).ok_or("client.identity_required")?;
        let directory = self.core.root.join("identities").join(record.person_id());
        let started = Instant::now();
        let unlocked = FormalIdentityPackageService::new().unlock_path(&directory.join("formal.yid"),
            record.account_name(), &passphrase).map_err(|error| { self.core.diagnostics.package_error(FeedbackStage::IdentityPackageRead, error.kind(), elapsed(started)); "client.identity_unlock_failed" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityPackageRead, Ok(()), elapsed(started));
        if unlocked.identity().person_id().as_str() != record.person_id() { return Err("client.identity_registry_invalid"); }
        let started = Instant::now();
        let profile = IdentityProfileService::new().open_or_create(&self.core.root.join("identities"),
            &self.core.root.join("workspaces"), unlocked.identity().person_id())
            .map_err(|error| { self.core.diagnostics.profile_error(error.kind(), elapsed(started)); "client.identity_profile_invalid" })?;
        self.core.diagnostics.record(FeedbackStage::IdentityProfileOpen, Ok(()), elapsed(started));
        if profile.paths().identity_directory() != directory { return Err("client.identity_profile_invalid"); }
        let started = Instant::now();
        let device = DeviceRegistrationService::new(self.core.device_store.as_ref())
            .load_registered_device(&directory.join("current.ydevice"), unlocked.identity())
            .map_err(|error| { self.core.diagnostics.device_error(false, error.kind(), elapsed(started)); "client.device_unavailable" })?;
        self.core.diagnostics.record(FeedbackStage::DeviceRegistrationRead, Ok(()), elapsed(started));
        let sources = Sources::load(&directory)?;
        let next_epoch = random_hex::<16>()?;
        before(&epoch, None);
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped || inner.epoch != epoch { return Err("remote.request_context_changed"); }
        inner.epoch = next_epoch;
        inner.identity = Some(Arc::new(IdentityMaterial { identity: unlocked, device, directory }));
        inner.sources = sources;
        self.core.sessions.clear()?;
        self.core.pool.clear();
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.clear_unused();
        Ok(())
    }

    pub fn lock_identity(&self, expected_epoch: &str) -> Result<(), &'static str> {
        self.lock_identity_before(expected_epoch, &|_, _| {})
    }

    pub(crate) fn lock_identity_before(&self, expected_epoch: &str, before: BeforeScopeChange<'_>) -> Result<(), &'static str> {
        {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            if inner.epoch != expected_epoch || inner.stopped { return Err("remote.request_context_changed"); }
        }
        let next_epoch = random_hex::<16>()?;
        before(expected_epoch, None);
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.epoch != expected_epoch || inner.stopped { return Err("remote.request_context_changed"); }
        inner.epoch = next_epoch;
        inner.identity = None;
        inner.sources = Sources::default();
        self.core.sessions.clear()?;
        self.core.pool.clear();
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.clear_unused();
        Ok(())
    }
}
