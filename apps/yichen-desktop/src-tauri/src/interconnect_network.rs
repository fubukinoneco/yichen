use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use serde::{Deserialize, Serialize};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, DESKTOP_INTERCONNECT_SCHEMA_VERSION, ErrorCategory,
    ErrorEnvelope, ErrorSeverity, INTERCONNECT_DEFAULT_PERSONAL_PORT,
    INTERCONNECT_DEFAULT_SERVER_PORT, INTERCONNECT_MIN_CONFIGURABLE_PORT,
    InterconnectListenScope, InterconnectNetworkSettings, InterconnectNetworkSettingsRequest,
    InterconnectNetworkSettingsUpdateRequest, Retryability, SERVER_LICENSE_MAX_ADDRESSES,
    TraceContext,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::interconnect_network_timing::{
    NetworkTimingRecorder, NetworkTimingStage, NetworkTimingState,
};
use crate::interconnect_runtime::DesktopInterconnectState;
use crate::ipc;
use crate::network_addresses;
use crate::postgres::DesktopPostgresState;
use crate::server_init::DesktopServerInitializationState;
use crate::server_runtime_binding::VerifiedServerOwnerBinding;
use crate::server_runtime_material::{
    DesktopServerRuntimeMaterial, select_first_bound_repair_candidate,
};
use crate::windows_firewall::{
    DesktopFirewallPortMigration, DesktopFirewallPortMigrationSnapshot,
    DesktopInterconnectFirewallPorts, DesktopWindowsFirewallState,
};

pub const INTERCONNECT_NETWORK_SETTINGS_STATUS_COMMAND: &str =
    "interconnect.network_settings.status";
pub const INTERCONNECT_NETWORK_SETTINGS_UPDATE_COMMAND: &str =
    "interconnect.network_settings.update";

const SETTINGS_SLOT_A: &str = "interconnect-network-a.json";
const SETTINGS_SLOT_B: &str = "interconnect-network-b.json";
const SETTINGS_LOCK_FILE: &str = ".interconnect-network.lock";
const UPDATE_TRANSACTION_LOCK_FILE: &str = ".interconnect-network-update.lock";
const UPDATE_TRANSACTION_JOURNAL_FILE: &str = "interconnect-network-update-journal.json";
const UPDATE_TRANSACTION_JOURNAL_NEXT_FILE: &str = ".interconnect-network-update-journal.next";
const MAX_SETTINGS_BYTES: u64 = 16 * 1024;
const MAX_UPDATE_JOURNAL_BYTES: u64 = 32 * 1024;
const NETWORK_DEFAULT_FORMAT_VERSION: u16 = 1;
const NETWORK_SCOPED_FORMAT_VERSION: u16 = 2;
const OPERATION_LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const OPERATION_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);
const PROCESS_LOCK_TIMEOUT: Duration = Duration::from_secs(1);

#[cfg(windows)]
const DELETE_ACCESS: u32 = 0x0001_0000;
#[cfg(windows)]
const GENERIC_READ: u32 = 0x8000_0000;
#[cfg(windows)]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg(windows)]
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterconnectPorts {
    pub personal_device_port: u16,
    pub circle_server_port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InterconnectListenSettings {
    pub ports: InterconnectPorts,
    pub scope: InterconnectListenScope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InterconnectPortLocks {
    pub personal_device_port_locked: bool,
    pub circle_server_port_locked: bool,
}

struct ProcessFileLock {
    _file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(not(windows))]
impl Drop for ProcessFileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub struct InterconnectPortsLease {
    settings: InterconnectListenSettings,
    _process_lock: Arc<ProcessFileLock>,
    #[cfg(test)]
    fixture_loopback: Option<std::net::Ipv4Addr>,
}

impl InterconnectPortsLease {
    #[must_use]
    pub const fn ports(&self) -> InterconnectPorts {
        self.settings.ports
    }

    #[must_use]
    pub const fn scope(&self) -> InterconnectListenScope {
        self.settings.scope
    }

    pub(crate) fn server_bind_address(
        &self,
        candidates: &[String],
        port: u16,
    ) -> Result<std::net::SocketAddr, &'static str> {
        if !network_addresses::https_candidates_use_port(candidates, port) {
            return Err("interconnect.network.server_license_port_mismatch");
        }
        // Mutual-peer fixtures need distinct loopback IPs, never a wildcard bind.
        #[cfg(test)]
        if let Some(ip) = self.fixture_loopback {
            if ip.is_loopback() && candidates == [format!("https://{ip}:{port}")] {
                return Ok((ip, port).into());
            }
            return Err("interconnect.network.server_license_scope_mismatch");
        }
        if !network_addresses::https_candidates_match_scope(candidates, port, self.scope()) {
            return Err("interconnect.network.server_license_scope_mismatch");
        }
        Ok(network_addresses::listen_address(self.scope(), port))
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        directory: &Path,
        ports: InterconnectPorts,
    ) -> Result<Self, &'static str> {
        Self::for_test_on_loopback(directory, ports, std::net::Ipv4Addr::LOCALHOST)
    }

    #[cfg(test)]
    pub(crate) fn for_test_on_loopback(
        directory: &Path,
        ports: InterconnectPorts,
        ip: std::net::Ipv4Addr,
    ) -> Result<Self, &'static str> {
        if !ip.is_loopback() {
            return Err("interconnect.network.server_license_scope_mismatch");
        }
        fs::create_dir_all(directory).map_err(|_| "interconnect.network.settings_unavailable")?;
        let directory = directory
            .canonicalize()
            .map_err(|_| "interconnect.network.settings_unavailable")?;
        Ok(Self {
            settings: InterconnectListenSettings {
                ports,
                scope: InterconnectListenScope::LoopbackOnly,
            },
            fixture_loopback: (ip != std::net::Ipv4Addr::LOCALHOST).then_some(ip),
            _process_lock: Arc::new(acquire_process_lock(&directory, PROCESS_LOCK_TIMEOUT)?),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedNetworkSettings {
    schema_version: u16,
    revision: u64,
    personal_device_port: u16,
    circle_server_port: u16,
    #[serde(default, skip_serializing_if = "InterconnectListenScope::is_all_interfaces")]
    listen_scope: InterconnectListenScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suppressed_server_candidates: Option<SavedServerCandidates>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedServerCandidates {
    workspace_id: String,
    addresses: Vec<String>,
}

impl SavedServerCandidates {
    fn validate(&self) -> bool {
        self.workspace_id.len() == 32
            && self.workspace_id.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            && !self.addresses.is_empty()
            && self.addresses.len() <= SERVER_LICENSE_MAX_ADDRESSES
            && self.addresses.iter().all(|address| address.is_ascii() && address.len() <= 520)
            && self.addresses.windows(2).all(|pair| pair[0] < pair[1])
            && network_addresses::rebind_https_candidates(&self.addresses, 1).is_some()
    }

    fn for_workspace(&self, workspace_id: &str, port: u16) -> Option<Vec<String>> {
        if self.workspace_id != workspace_id {
            return None;
        }
        network_addresses::rebind_https_candidates(&self.addresses, port)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DurableNetworkUpdateJournal {
    schema_version: u16,
    previous: PersistedNetworkSettings,
    next_personal_device_port: u16,
    next_circle_server_port: u16,
    #[serde(default, skip_serializing_if = "InterconnectListenScope::is_all_interfaces")]
    next_listen_scope: InterconnectListenScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_suppressed_server_candidates: Option<SavedServerCandidates>,
    personal_changed: bool,
    server_changed: bool,
    restart_personal: bool,
    restart_server: bool,
    server_initialized: bool,
    firewall: DesktopFirewallPortMigrationSnapshot,
}

impl DurableNetworkUpdateJournal {
    fn validate(&self) -> bool {
        let request = InterconnectNetworkSettingsUpdateRequest {
            expected_revision: self.previous.revision,
            personal_device_port: self.next_personal_device_port,
            circle_server_port: self.next_circle_server_port,
            listen_scope: Some(self.next_listen_scope),
        };
        let scope_changed = self.scope_changed();
        let (firewall_personal, firewall_server) = self.firewall_changes();
        self.schema_version == journal_format_version(self.previous.listen_scope, self.next_listen_scope)
            && self.previous.validate()
            && self.next_settings().validate()
            && request.validate().is_ok()
            && self.personal_changed
                == (scope_changed || self.previous.personal_device_port != self.next_personal_device_port)
            && self.server_changed
                == (scope_changed || self.previous.circle_server_port != self.next_circle_server_port)
            && (self.personal_changed || self.server_changed)
            && (!self.restart_personal || self.personal_changed)
            && (!self.restart_server || self.server_changed)
            && self.firewall.personal.is_some() == firewall_personal
            && self.firewall.server.is_some() == firewall_server
            && (!self.server_initialized || self.server_changed)
    }

    fn scope_changed(&self) -> bool {
        self.previous.listen_scope != self.next_listen_scope
    }

    fn firewall_changes(&self) -> (bool, bool) {
        if self.previous.listen_scope.is_all_interfaces() && self.next_listen_scope.is_all_interfaces() {
            (self.personal_changed, self.server_changed)
        } else {
            (false, false)
        }
    }

    fn next_settings(&self) -> PersistedNetworkSettings {
        PersistedNetworkSettings {
            schema_version: settings_format_version(self.next_listen_scope),
            personal_device_port: self.next_personal_device_port,
            circle_server_port: self.next_circle_server_port,
            listen_scope: self.next_listen_scope,
            suppressed_server_candidates: self.next_suppressed_server_candidates.clone(),
            ..self.previous.clone()
        }
    }

    fn candidate_override(&self, previous: bool, workspace_id: &str) -> Option<Vec<String>> {
        let (scope, port) = if previous {
            (self.previous.listen_scope, self.previous.circle_server_port)
        } else {
            (self.next_listen_scope, self.next_circle_server_port)
        };
        if !scope.is_all_interfaces() {
            return Some(vec![network_addresses::loopback_https_candidate(port)]);
        }
        if !self.scope_changed() {
            return None;
        }
        let saved = if previous {
            self.next_suppressed_server_candidates.as_ref()
        } else {
            self.previous.suppressed_server_candidates.as_ref()
        };
        Some(saved.and_then(|saved| saved.for_workspace(workspace_id, port)).unwrap_or_else(|| {
            network_addresses::scoped_https_candidates(scope, port, &[])
        }))
    }

    fn restart_plan(&self) -> ListenerRestartPlan {
        ListenerRestartPlan {
            personal: self.restart_personal,
            server: self.restart_server,
        }
    }
}

impl PersistedNetworkSettings {
    fn defaults() -> Self {
        Self {
            schema_version: NETWORK_DEFAULT_FORMAT_VERSION,
            revision: 1,
            personal_device_port: INTERCONNECT_DEFAULT_PERSONAL_PORT,
            circle_server_port: INTERCONNECT_DEFAULT_SERVER_PORT,
            listen_scope: InterconnectListenScope::default(),
            suppressed_server_candidates: None,
        }
    }

    fn validate(&self) -> bool {
        self.schema_version == settings_format_version(self.listen_scope)
            && self.contract(InterconnectPortLocks::default()).validate().is_ok()
            && self.suppressed_server_candidates.as_ref().is_none_or(|saved| {
                !self.listen_scope.is_all_interfaces() && saved.validate()
            })
    }

    fn ports(&self) -> InterconnectPorts {
        InterconnectPorts {
            personal_device_port: self.personal_device_port,
            circle_server_port: self.circle_server_port,
        }
    }

    fn listen_settings(&self) -> InterconnectListenSettings {
        InterconnectListenSettings { ports: self.ports(), scope: self.listen_scope }
    }

    fn contract(&self, locks: InterconnectPortLocks) -> InterconnectNetworkSettings {
        InterconnectNetworkSettings {
            schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
            revision: self.revision,
            personal_device_port: self.personal_device_port,
            circle_server_port: self.circle_server_port,
            listen_scope: self.listen_scope,
            personal_device_port_locked: locks.personal_device_port_locked,
            circle_server_port_locked: locks.circle_server_port_locked,
        }
    }
}

fn settings_format_version(scope: InterconnectListenScope) -> u16 {
    if scope.is_all_interfaces() {
        NETWORK_DEFAULT_FORMAT_VERSION
    } else {
        NETWORK_SCOPED_FORMAT_VERSION
    }
}

fn journal_format_version(previous: InterconnectListenScope, next: InterconnectListenScope) -> u16 {
    settings_format_version(if previous.is_all_interfaces() { next } else { previous })
}

struct NetworkSettingsStore {
    directory: PathBuf,
    settings: PersistedNetworkSettings,
    process_lock: Weak<ProcessFileLock>,
}

pub struct DesktopInterconnectNetworkState {
    operation: Mutex<NetworkSettingsStore>,
    update_transaction: Mutex<()>,
    directory: PathBuf,
    process_lock_timeout: Duration,
    timing: NetworkTimingState,
}

struct NetworkUpdateLease<'a> {
    _operation: MutexGuard<'a, ()>,
    _process_lock: ProcessFileLock,
}

impl DesktopInterconnectNetworkState {
    pub fn new(data_root: &DataRootLayout) -> Result<Self, &'static str> {
        Self::open(data_root.directory(DataDirectory::System))
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        data_root: &DataRootLayout,
        ports: InterconnectPorts,
    ) -> Result<Self, &'static str> {
        let state = Self::new(data_root)?;
        state.update(
            &InterconnectNetworkSettingsUpdateRequest {
                expected_revision: 1,
                personal_device_port: ports.personal_device_port,
                circle_server_port: ports.circle_server_port,
                listen_scope: Some(InterconnectListenScope::LoopbackOnly),
            },
            || Ok(InterconnectPortLocks::default()),
            |_, _, _| Ok(()),
            |_, _| {},
        )?;
        Ok(state)
    }

    fn open(directory: PathBuf) -> Result<Self, &'static str> {
        Self::open_with_timeout(directory, PROCESS_LOCK_TIMEOUT)
    }

    fn open_with_timeout(
        directory: PathBuf,
        process_lock_timeout: Duration,
    ) -> Result<Self, &'static str> {
        fs::create_dir_all(&directory).map_err(|_| "interconnect.network.settings_unavailable")?;
        let directory = directory
            .canonicalize()
            .map_err(|_| "interconnect.network.settings_unavailable")?;
        let _process_lock = acquire_process_lock(&directory, process_lock_timeout)?;
        let settings = load_or_recover_settings(&directory)?;
        Ok(Self {
            operation: Mutex::new(NetworkSettingsStore {
                directory: directory.clone(),
                settings,
                process_lock: Weak::new(),
            }),
            update_transaction: Mutex::new(()),
            directory,
            process_lock_timeout,
            timing: NetworkTimingState::default(),
        })
    }

    #[must_use]
    pub fn timing(&self) -> &NetworkTimingState {
        &self.timing
    }

    pub fn with_listen_settings<R>(
        &self,
        operation: impl FnOnce(InterconnectListenSettings) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        let mut store = self.lock_operation()?;
        let _process_lock = self.acquire_or_reuse_process_lock(&mut store)?;
        refresh_settings(&mut store)?;
        operation(store.settings.listen_settings())
    }

    pub fn with_stable_listen_settings<R>(
        &self,
        operation: impl FnOnce(InterconnectListenSettings) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        let _transaction = self.acquire_update_transaction()?;
        self.reject_pending_scope_change()?;
        self.with_listen_settings(operation)
    }

    pub fn with_ports_lease<R>(
        &self,
        operation: impl FnOnce(InterconnectPortsLease) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        let _transaction = self.acquire_update_transaction()?;
        self.reject_pending_scope_change()?;
        self.with_ports_lease_during_update(operation)
    }

    fn with_ports_lease_during_update<R>(
        &self,
        operation: impl FnOnce(InterconnectPortsLease) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        let mut store = self.lock_operation()?;
        let process_lock = self.acquire_or_reuse_process_lock(&mut store)?;
        refresh_settings(&mut store)?;
        let lease = InterconnectPortsLease {
            settings: store.settings.listen_settings(),
            _process_lock: process_lock,
            #[cfg(test)]
            fixture_loopback: None,
        };
        // Keep the cross-process port lease, but do not make status reads wait for a
        // listener build. Same-process port mutation is serialized by the listener
        // lifecycle coordinator before the network transaction persists new settings.
        drop(store);
        operation(lease)
    }

    #[cfg(test)]
    fn ports_snapshot(&self) -> Result<InterconnectPorts, &'static str> {
        let mut store = self.lock_operation()?;
        let _process_lock = self.acquire_or_reuse_process_lock(&mut store)?;
        refresh_settings(&mut store)?;
        Ok(store.settings.ports())
    }

    fn status(
        &self,
        lock_snapshot: impl FnOnce() -> Result<InterconnectPortLocks, &'static str>,
    ) -> Result<InterconnectNetworkSettings, &'static str> {
        Ok(self.settings_snapshot()?.contract(lock_snapshot()?))
    }

    fn settings_snapshot(&self) -> Result<PersistedNetworkSettings, &'static str> {
        let mut store = self.lock_operation()?;
        let _process_lock = self.acquire_or_reuse_process_lock(&mut store)?;
        refresh_settings(&mut store)?;
        Ok(store.settings.clone())
    }

    #[cfg(test)]
    fn update(
        &self,
        request: &InterconnectNetworkSettingsUpdateRequest,
        lock_snapshot: impl FnOnce() -> Result<InterconnectPortLocks, &'static str>,
        before_settings_save: impl FnOnce(InterconnectPorts, bool, bool) -> Result<(), &'static str>,
        settings_saved: impl FnOnce(bool, bool),
    ) -> Result<InterconnectNetworkSettings, &'static str> {
        self.update_with_candidates(request, None, lock_snapshot, before_settings_save, settings_saved)
    }

    fn update_with_candidates(
        &self,
        request: &InterconnectNetworkSettingsUpdateRequest,
        saved_candidates: Option<&Option<SavedServerCandidates>>,
        lock_snapshot: impl FnOnce() -> Result<InterconnectPortLocks, &'static str>,
        before_settings_save: impl FnOnce(InterconnectPorts, bool, bool) -> Result<(), &'static str>,
        settings_saved: impl FnOnce(bool, bool),
    ) -> Result<InterconnectNetworkSettings, &'static str> {
        if request.personal_device_port == request.circle_server_port {
            return Err("interconnect.network.port_conflict");
        }
        if request.personal_device_port < INTERCONNECT_MIN_CONFIGURABLE_PORT
            || request.circle_server_port < INTERCONNECT_MIN_CONFIGURABLE_PORT
            || request.expected_revision == 0
        {
            return Err("interconnect.network.settings_invalid");
        }
        request
            .validate()
            .map_err(|_| "interconnect.network.settings_invalid")?;

        let mut store = self.lock_operation()?;
        let _process_lock = self.acquire_or_reuse_process_lock(&mut store)?;
        refresh_settings(&mut store)?;
        if request.expected_revision != store.settings.revision {
            return Err("interconnect.network.revision_conflict");
        }

        let scope = request.listen_scope.unwrap_or(store.settings.listen_scope);
        let scope_changed = scope != store.settings.listen_scope;
        let personal_port_changed = request.personal_device_port != store.settings.personal_device_port;
        let server_port_changed = request.circle_server_port != store.settings.circle_server_port;
        let personal_changed = scope_changed || personal_port_changed;
        let server_changed = scope_changed || server_port_changed;
        let locks = lock_snapshot()?;
        if personal_port_changed && locks.personal_device_port_locked {
            return Err("interconnect.network.personal_port_locked");
        }
        if server_port_changed && locks.circle_server_port_locked {
            return Err("interconnect.network.server_port_locked");
        }
        if !personal_changed && !server_changed {
            return Ok(store.settings.contract(locks));
        }

        // Keep every changed port reserved until the new settings have reached a durable slot.
        let mut probes = Vec::with_capacity(2);
        if personal_changed {
            probes.push(probe_port(scope, request.personal_device_port)?);
        }
        if server_changed {
            probes.push(probe_port(scope, request.circle_server_port)?);
        }

        before_settings_save(store.settings.ports(), personal_changed, server_changed)?;

        let revision = store
            .settings
            .revision
            .checked_add(1)
            .ok_or("interconnect.network.settings_invalid")?;
        let updated = PersistedNetworkSettings {
            schema_version: settings_format_version(scope),
            revision,
            personal_device_port: request.personal_device_port,
            circle_server_port: request.circle_server_port,
            listen_scope: scope,
            suppressed_server_candidates: if scope.is_all_interfaces() {
                None
            } else {
                saved_candidates.unwrap_or(&store.settings.suppressed_server_candidates).clone()
            },
        };
        persist_settings(&store.directory, &updated)?;
        store.settings = updated;
        settings_saved(personal_changed, server_changed);
        drop(probes);
        Ok(store.settings.contract(locks))
    }

    fn confirm_scope_settings(&self, expected_revision: u64) -> Result<(), &'static str> {
        let mut store = self.lock_operation()?;
        let _process_lock = self.acquire_or_reuse_process_lock(&mut store)?;
        refresh_settings(&mut store)?;
        if store.settings.revision != expected_revision {
            return Err("interconnect.network.revision_conflict");
        }
        // Keep the committed scope in both slots so a single damaged slot cannot
        // silently turn a successful loopback-only switch back into a LAN bind.
        persist_settings(&store.directory, &store.settings)
    }

    fn lock_operation(&self) -> Result<MutexGuard<'_, NetworkSettingsStore>, &'static str> {
        let started = Instant::now();
        loop {
            match self.operation.try_lock() {
                Ok(operation) => return Ok(operation),
                Err(TryLockError::Poisoned(_)) => {
                    return Err("interconnect.network.settings_unavailable");
                }
                Err(TryLockError::WouldBlock) if started.elapsed() < OPERATION_LOCK_TIMEOUT => {
                    thread::sleep(OPERATION_LOCK_POLL_INTERVAL);
                }
                Err(TryLockError::WouldBlock) => return Err("interconnect.network.busy"),
            }
        }
    }

    fn acquire_update_transaction(&self) -> Result<NetworkUpdateLease<'_>, &'static str> {
        let started = Instant::now();
        let operation = loop {
            match self.update_transaction.try_lock() {
                Ok(operation) => break operation,
                Err(TryLockError::Poisoned(_)) => {
                    return Err("interconnect.network.settings_unavailable");
                }
                Err(TryLockError::WouldBlock) if started.elapsed() < OPERATION_LOCK_TIMEOUT => {
                    thread::sleep(OPERATION_LOCK_POLL_INTERVAL);
                }
                Err(TryLockError::WouldBlock) => return Err("interconnect.network.busy"),
            }
        };
        let process_lock = acquire_named_process_lock(
            &self.directory,
            UPDATE_TRANSACTION_LOCK_FILE,
            self.process_lock_timeout,
        )?;
        Ok(NetworkUpdateLease {
            _operation: operation,
            _process_lock: process_lock,
        })
    }

    fn pending_update_journal(&self) -> Result<Option<DurableNetworkUpdateJournal>, &'static str> {
        read_update_journal(&self.directory)
    }

    pub(crate) fn reject_pending_scope_change(&self) -> Result<(), &'static str> {
        if self.pending_update_journal()?.is_some_and(|journal| journal.scope_changed()) {
            return Err("interconnect.network.recovery_required");
        }
        Ok(())
    }

    fn persist_update_journal(
        &self,
        journal: &DurableNetworkUpdateJournal,
    ) -> Result<(), &'static str> {
        persist_update_journal(&self.directory, journal)
    }

    fn clear_update_journal(&self) -> Result<(), &'static str> {
        clear_update_journal(&self.directory)
    }

    fn acquire_or_reuse_process_lock(
        &self,
        store: &mut NetworkSettingsStore,
    ) -> Result<Arc<ProcessFileLock>, &'static str> {
        if let Some(process_lock) = store.process_lock.upgrade() {
            return Ok(process_lock);
        }
        let process_lock = Arc::new(acquire_process_lock(
            &store.directory,
            self.process_lock_timeout,
        )?);
        store.process_lock = Arc::downgrade(&process_lock);
        Ok(process_lock)
    }
}

fn refresh_settings(store: &mut NetworkSettingsStore) -> Result<(), &'static str> {
    store.settings = load_or_recover_settings(&store.directory)?;
    Ok(())
}

fn load_or_recover_settings(directory: &Path) -> Result<PersistedNetworkSettings, &'static str> {
    let observed_a = read_slot(&directory.join(SETTINGS_SLOT_A))?;
    let observed_b = read_slot(&directory.join(SETTINGS_SLOT_B))?;
    match select_latest(&observed_a, &observed_b).cloned() {
        Some(settings) => Ok(settings),
        None => {
            let settings = PersistedNetworkSettings::defaults();
            persist_settings(directory, &settings)?;
            Ok(settings)
        }
    }
}

fn acquire_process_lock(
    directory: &Path,
    timeout: Duration,
) -> Result<ProcessFileLock, &'static str> {
    acquire_named_process_lock(directory, SETTINGS_LOCK_FILE, timeout)
}

fn acquire_named_process_lock(
    directory: &Path,
    file_name: &str,
    timeout: Duration,
) -> Result<ProcessFileLock, &'static str> {
    let started = Instant::now();
    loop {
        match try_acquire_process_lock(directory, file_name) {
            Ok(process_lock) => return Ok(process_lock),
            Err(_) if started.elapsed() < timeout => {
                thread::sleep(OPERATION_LOCK_POLL_INTERVAL);
            }
            Err(_) => return Err("interconnect.network.busy"),
        }
    }
}

#[cfg(windows)]
fn try_acquire_process_lock(directory: &Path, file_name: &str) -> std::io::Result<ProcessFileLock> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE_ACCESS)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(directory.join(file_name))
        .map(|file| ProcessFileLock { _file: file })
}

#[cfg(not(windows))]
fn try_acquire_process_lock(directory: &Path, file_name: &str) -> std::io::Result<ProcessFileLock> {
    let path = directory.join(file_name);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map(|file| ProcessFileLock { _file: file, path })
}

struct SlotObservation {
    settings: Option<PersistedNetworkSettings>,
}

fn read_slot(path: &Path) -> Result<SlotObservation, &'static str> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SlotObservation { settings: None });
        }
        Err(_) => return Err("interconnect.network.settings_unavailable"),
    };
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SETTINGS_BYTES {
        return Ok(SlotObservation { settings: None });
    }
    let settings = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PersistedNetworkSettings>(&bytes).ok())
        .filter(PersistedNetworkSettings::validate);
    Ok(SlotObservation { settings })
}

fn select_latest<'a>(
    observed_a: &'a SlotObservation,
    observed_b: &'a SlotObservation,
) -> Option<&'a PersistedNetworkSettings> {
    match (&observed_a.settings, &observed_b.settings) {
        (Some(a), Some(b)) if a.revision >= b.revision => Some(a),
        (Some(_), Some(b)) => Some(b),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn persist_settings(
    directory: &Path,
    settings: &PersistedNetworkSettings,
) -> Result<(), &'static str> {
    if !settings.validate() {
        return Err("interconnect.network.settings_invalid");
    }
    let path_a = directory.join(SETTINGS_SLOT_A);
    let path_b = directory.join(SETTINGS_SLOT_B);
    let observed_a = read_slot(&path_a)?;
    let observed_b = read_slot(&path_b)?;
    let revision_a = observed_a
        .settings
        .as_ref()
        .map(|value| value.revision)
        .unwrap_or(0);
    let revision_b = observed_b
        .settings
        .as_ref()
        .map(|value| value.revision)
        .unwrap_or(0);
    let target = if revision_a <= revision_b {
        path_a
    } else {
        path_b
    };
    let bytes =
        serde_json::to_vec(settings).map_err(|_| "interconnect.network.settings_invalid")?;
    if bytes.len() > MAX_SETTINGS_BYTES as usize {
        return Err("interconnect.network.settings_invalid");
    }
    fs::create_dir_all(directory).map_err(|_| "interconnect.network.settings_unavailable")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)
        .map_err(|_| "interconnect.network.settings_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "interconnect.network.settings_unavailable")
}

fn read_update_journal(
    directory: &Path,
) -> Result<Option<DurableNetworkUpdateJournal>, &'static str> {
    let path = directory.join(UPDATE_TRANSACTION_JOURNAL_FILE);
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("interconnect.network.recovery_unavailable"),
    };
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_UPDATE_JOURNAL_BYTES {
        return Err("interconnect.network.recovery_invalid");
    }
    let bytes = fs::read(path).map_err(|_| "interconnect.network.recovery_unavailable")?;
    let journal = serde_json::from_slice::<DurableNetworkUpdateJournal>(&bytes)
        .map_err(|_| "interconnect.network.recovery_invalid")?;
    if !journal.validate() {
        return Err("interconnect.network.recovery_invalid");
    }
    Ok(Some(journal))
}

fn persist_update_journal(
    directory: &Path,
    journal: &DurableNetworkUpdateJournal,
) -> Result<(), &'static str> {
    if !journal.validate() {
        return Err("interconnect.network.recovery_invalid");
    }
    let bytes = serde_json::to_vec(journal).map_err(|_| "interconnect.network.recovery_invalid")?;
    if bytes.is_empty() || bytes.len() > MAX_UPDATE_JOURNAL_BYTES as usize {
        return Err("interconnect.network.recovery_invalid");
    }
    let current = directory.join(UPDATE_TRANSACTION_JOURNAL_FILE);
    let next = directory.join(UPDATE_TRANSACTION_JOURNAL_NEXT_FILE);
    if current.exists() {
        return Err("interconnect.network.recovery_required");
    }
    match fs::remove_file(&next) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("interconnect.network.recovery_unavailable"),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&next)
        .map_err(|_| "interconnect.network.recovery_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "interconnect.network.recovery_unavailable")?;
    drop(file);
    fs::rename(next, current).map_err(|_| "interconnect.network.recovery_unavailable")
}

fn clear_update_journal(directory: &Path) -> Result<(), &'static str> {
    for path in [
        directory.join(UPDATE_TRANSACTION_JOURNAL_FILE),
        directory.join(UPDATE_TRANSACTION_JOURNAL_NEXT_FILE),
    ] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("interconnect.network.recovery_unavailable"),
        }
    }
    Ok(())
}

fn probe_port(scope: InterconnectListenScope, port: u16) -> Result<TcpListener, &'static str> {
    TcpListener::bind(network_addresses::listen_address(scope, port))
        .map_err(|_| "interconnect.network.port_unavailable")
}

pub fn status(
    identity: &DesktopIdentityState,
    state: &DesktopInterconnectNetworkState,
    runtime: &DesktopInterconnectState,
    server: &DesktopServerInitializationState,
    request: CommandEnvelope<InterconnectNetworkSettingsRequest>,
) -> Result<CommandResponseEnvelope<InterconnectNetworkSettings>, &'static str> {
    let trace = validate_request(&request, INTERCONNECT_NETWORK_SETTINGS_STATUS_COMMAND)?;
    require_authentication(identity)?;
    match state.status(|| port_locks(runtime, server)) {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err("interconnect.network.busy") => {
            failed_response(trace, request.command_id, "interconnect.network.busy")
        }
        Err(error) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn update(
    identity: &DesktopIdentityState,
    state: &DesktopInterconnectNetworkState,
    runtime: &DesktopInterconnectState,
    server: &DesktopServerInitializationState,
    firewall: &DesktopWindowsFirewallState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<InterconnectNetworkSettingsUpdateRequest>,
) -> Result<CommandResponseEnvelope<InterconnectNetworkSettings>, &'static str> {
    let trace = validate_request(&request, INTERCONNECT_NETWORK_SETTINGS_UPDATE_COMMAND)?;
    require_authentication(identity)?;
    let person_id = identity.authenticated_person_id().ok().flatten();
    let workspace_id = identity.authenticated_workspace_id().ok().flatten();
    let mut timing = match (person_id.as_deref(), workspace_id.as_deref()) {
        (Some(person_id), Some(workspace_id)) => state.timing().begin(
            person_id,
            workspace_id,
            &request.command_id,
            &trace.trace_id,
        ),
        _ => None,
    };
    // The lease spans listener, firewall, settings, license, and restart work.
    // It prevents both another Tauri command and another Yichen process from
    // interleaving a second network transaction between those phases.
    let _transaction = observe_network_timing(
        timing.as_ref(),
        NetworkTimingStage::TransactionLease,
        || state.acquire_update_transaction(),
    )?;
    if let Err(code) = observe_network_timing(timing.as_ref(), NetworkTimingStage::Recovery, || {
        recover_pending_network_update(identity, state, runtime, firewall, components, postgres)
    }) {
        fail_network_timing(&mut timing, code);
        if is_expected_update_error(code) {
            return failed_response(trace, request.command_id, code);
        }
        return Err(code);
    }
    let previous =
        observe_network_timing(timing.as_ref(), NetworkTimingStage::SettingsStatus, || {
            state.settings_snapshot()
        })?;
    if let Err(code) =
        observe_network_timing(timing.as_ref(), NetworkTimingStage::RevisionCheck, || {
            if request.payload.expected_revision == previous.revision {
                Ok(())
            } else {
                Err("interconnect.network.revision_conflict")
            }
        })
    {
        fail_network_timing(&mut timing, code);
        return failed_response(trace, request.command_id, code);
    }
    if request.payload.personal_device_port == request.payload.circle_server_port {
        fail_network_timing(&mut timing, "interconnect.network.port_conflict");
        return failed_response(trace, request.command_id, "interconnect.network.port_conflict");
    }
    if request.payload.validate().is_err() {
        fail_network_timing(&mut timing, "interconnect.network.settings_invalid");
        return failed_response(trace, request.command_id, "interconnect.network.settings_invalid");
    }
    let scope = request.payload.listen_scope.unwrap_or(previous.listen_scope);
    let scope_changed = scope != previous.listen_scope;
    let personal_port_changed = request.payload.personal_device_port != previous.personal_device_port;
    let server_port_changed = request.payload.circle_server_port != previous.circle_server_port;
    let personal_changed = scope_changed || personal_port_changed;
    let server_changed = scope_changed || server_port_changed;
    if !personal_changed && !server_changed {
        if let Some(timing) = timing.as_mut() {
            timing.set_flags(false, false, false, false);
            timing.complete();
        }
        return CommandResponseEnvelope::succeeded(trace, request.command_id, previous.contract(InterconnectPortLocks::default()))
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let restart =
        observe_network_timing(timing.as_ref(), NetworkTimingStage::ListenerPlan, || {
            let server = runtime.server_snapshot()?;
            Ok(ListenerRestartPlan {
                personal: personal_changed && runtime.personal_snapshot()?.enabled,
                server: server_changed && (server.enabled || (scope_changed && server.restore_in_progress)),
            })
        })?;
    if let Some(timing) = timing.as_ref() {
        timing.set_flags(
            personal_changed,
            server_changed,
            restart.personal,
            restart.server,
        );
    }
    let server_initialized = server_changed && server.server_workspace_initialized();
    let (server_authorization, current_server_candidates) = if server_initialized {
        match observe_network_timing(
            timing.as_ref(),
            NetworkTimingStage::ServerAuthorization,
            || authorize_server_network_change(identity, postgres, server_port_changed),
        ) {
            Ok((authorization, candidates)) => (Some(authorization), Some(candidates)),
            Err(code) if is_expected_update_error(code) => {
                fail_network_timing(&mut timing, code);
                return failed_response(trace, request.command_id, code);
            }
            Err(code) => {
                fail_network_timing(&mut timing, code);
                return Err(code);
            }
        }
    } else {
        (None, None)
    };
    let firewall_needed = previous.listen_scope.is_all_interfaces() && scope.is_all_interfaces();
    let firewall_snapshot =
        match observe_network_timing(timing.as_ref(), NetworkTimingStage::FirewallInspect, || {
            if !firewall_needed {
                return Ok(DesktopFirewallPortMigrationSnapshot::default());
            }
            let old_ports = DesktopInterconnectFirewallPorts::new(
                previous.personal_device_port,
                previous.circle_server_port,
            )?;
            let new_ports = DesktopInterconnectFirewallPorts::new(
                request.payload.personal_device_port,
                request.payload.circle_server_port,
            )?;
            firewall.inspect_changed_inbound_allow_rules(
                old_ports,
                new_ports,
                personal_port_changed,
                server_port_changed,
            )
        }) {
            Ok(snapshot) => snapshot,
            Err(code) if is_expected_update_error(code) => {
                fail_network_timing(&mut timing, code);
                return failed_response(trace, request.command_id, code);
            }
            Err(code) => {
                fail_network_timing(&mut timing, code);
                return Err(code);
            }
        };
    let journal = DurableNetworkUpdateJournal {
        schema_version: journal_format_version(previous.listen_scope, scope),
        next_suppressed_server_candidates: if scope.is_all_interfaces() {
            None
        } else if scope_changed {
            current_server_candidates
        } else {
            previous.suppressed_server_candidates.clone()
        },
        previous,
        next_personal_device_port: request.payload.personal_device_port,
        next_circle_server_port: request.payload.circle_server_port,
        next_listen_scope: scope,
        personal_changed,
        server_changed,
        restart_personal: restart.personal,
        restart_server: restart.server,
        server_initialized,
        firewall: firewall_snapshot,
    };
    observe_network_timing(timing.as_ref(), NetworkTimingStage::JournalPersist, || {
        state.persist_update_journal(&journal)
    })?;
    let mut backend = DesktopNetworkUpdateBackend {
        identity,
        state,
        runtime,
        firewall,
        components,
        postgres,
        request: &request.payload,
        journal: &journal,
        server_authorization,
        firewall_migration: None,
        updated: None,
    };
    let updated =
        match NetworkUpdateTransaction::new(&mut backend).execute_with_timing(timing.as_ref()) {
            Ok(updated) => updated,
            Err(code) if is_expected_update_error(code) => {
                fail_network_timing(&mut timing, code);
                return failed_response(trace, request.command_id, code);
            }
            Err(code) => {
                fail_network_timing(&mut timing, code);
                return Err(code);
            }
        };
    observe_network_timing(timing.as_ref(), NetworkTimingStage::JournalClear, || {
        state.clear_update_journal()
    })?;
    if let Some(timing) = timing.as_mut() {
        timing.complete();
    }

    CommandResponseEnvelope::succeeded(trace, request.command_id, updated)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn observe_network_timing<T>(
    timing: Option<&NetworkTimingRecorder<'_>>,
    stage: NetworkTimingStage,
    operation: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    match timing {
        Some(timing) => timing.observe(stage, operation),
        None => operation(),
    }
}

fn fail_network_timing(timing: &mut Option<NetworkTimingRecorder<'_>>, code: &str) {
    if let Some(timing) = timing.as_mut() {
        timing.fail(code);
    }
}

fn authorize_server_network_change(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    reject_active_members: bool,
) -> Result<(VerifiedServerOwnerBinding, SavedServerCandidates), &'static str> {
    let material = DesktopServerRuntimeMaterial::load(
        &postgres.primary_server_root(),
        ipc::unix_time_ms()?.max(1),
    )?;
    let workspace_id = material.license.claims.workspace_id.clone();
    let (mut client, authorization) =
        postgres.connect_primary_server_database_preflight_only(identity, &material.license)?;
    if reject_active_members {
        let members_table: Option<String> = client
            .query_one("SELECT to_regclass('yichen_server.members')::text", &[])
            .map_err(|_| "server.membership_unavailable")?
            .get(0);
        require_remote_dependency_table(members_table, "server.membership_unavailable")?;
        let retained_members = client
            .query_one(
                "SELECT count(*) FROM yichen_server.members
                 WHERE workspace_id = $1 AND status <> 'removed' AND role <> 'owner'",
                &[&workspace_id],
            )
            .map_err(|_| "server.membership_unavailable")?
            .get::<_, i64>(0);
        let applications_table: Option<String> = client
            .query_one(
                "SELECT to_regclass('yichen_server.registration_applications')::text",
                &[],
            )
            .map_err(|_| "server.registration_unavailable")?
            .get(0);
        require_remote_dependency_table(applications_table, "server.registration_unavailable")?;
        let pending_applications = client
            .query_one(
                "SELECT count(*) FROM yichen_server.registration_applications
                 WHERE workspace_id = $1 AND status IN ('submitted', 'pending_review')",
                &[&workspace_id],
            )
            .map_err(|_| "server.registration_unavailable")?
            .get::<_, i64>(0);
        if port_change_has_remote_dependents(retained_members, pending_applications) {
            return Err("interconnect.network.server_port_change_remote_dependents");
        }
    }
    Ok((authorization, SavedServerCandidates {
        workspace_id,
        addresses: material.license.claims.candidate_addresses,
    }))
}

fn port_change_has_remote_dependents(retained_members: i64, pending_applications: i64) -> bool {
    retained_members > 0 || pending_applications > 0
}

fn require_remote_dependency_table(
    table: Option<String>,
    error: &'static str,
) -> Result<(), &'static str> {
    table.map(drop).ok_or(error)
}

fn repair_server_license_with_transaction_authorization(
    postgres: &DesktopPostgresState,
    journal: &DurableNetworkUpdateJournal,
    now_unix_ms: u64,
    authorization: &VerifiedServerOwnerBinding,
) -> Result<(), &'static str> {
    let candidates = DesktopServerRuntimeMaterial::load_explicit_repair_candidates_read_only(
        &postgres.primary_server_root(),
        now_unix_ms,
    )?;
    let candidate = candidates
        .into_iter()
        .find(|candidate| authorization.verify_license(&candidate.license).is_ok())
        .ok_or("server.runtime_binding_invalid")?;
    DesktopServerRuntimeMaterial::repair_selected_candidate_for_port_authorized(
        &postgres.primary_server_root(),
        journal.previous.circle_server_port,
        now_unix_ms,
        authorization,
        &candidate,
        journal.candidate_override(true, &candidate.license.claims.workspace_id),
    )
    .map(drop)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn recover_pending_network_update_for_explicit_repair(
    identity: &DesktopIdentityState,
    state: &DesktopInterconnectNetworkState,
    runtime: &DesktopInterconnectState,
    firewall: &DesktopWindowsFirewallState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
) -> Result<(), &'static str> {
    let _transaction = state.acquire_update_transaction()?;
    recover_pending_network_update(identity, state, runtime, firewall, components, postgres)
}

#[allow(clippy::too_many_arguments)]
fn recover_pending_network_update(
    identity: &DesktopIdentityState,
    state: &DesktopInterconnectNetworkState,
    runtime: &DesktopInterconnectState,
    firewall: &DesktopWindowsFirewallState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
) -> Result<(), &'static str> {
    let Some(journal) = state.pending_update_journal()? else {
        return Ok(());
    };
    let repair_binding = if journal.server_initialized {
        let candidates = DesktopServerRuntimeMaterial::load_explicit_repair_candidates_read_only(
            &postgres.primary_server_root(),
            ipc::unix_time_ms()?.max(1),
        )?;
        let (material, authorization) =
            select_first_bound_repair_candidate(candidates, |material| {
                postgres
                    .connect_primary_server_database_preflight_only(identity, &material.license)
                    .map(|(_, authorization)| authorization)
            })
            .map_err(|(_, error)| error)?;
        Some((material, authorization))
    } else {
        None
    };

    let recover = || {
        let restart = journal.restart_plan();
        stop_changed_listeners(runtime, restart)?;
        // Publish LAN candidates only after returning to the wider settings;
        // publish loopback candidates before committing the matching scope.
        let restore_wide_scope = journal.scope_changed() && journal.previous.listen_scope.is_all_interfaces();
        if restore_wide_scope {
            restore_journal_settings(state, &journal)?;
        }
        if let Some((material, authorization)) = repair_binding {
            DesktopServerRuntimeMaterial::repair_selected_candidate_for_port_authorized(
                &postgres.primary_server_root(),
                journal.previous.circle_server_port,
                ipc::unix_time_ms()?,
                &authorization,
                &material,
                journal.candidate_override(true, &material.license.claims.workspace_id),
            )?;
        }
        if !restore_wide_scope {
            restore_journal_settings(state, &journal)?;
        }
        let (personal, server) = journal.firewall_changes();
        if personal || server {
            let old_ports = DesktopInterconnectFirewallPorts::new(
                journal.previous.personal_device_port,
                journal.previous.circle_server_port,
            )?;
            let new_ports = DesktopInterconnectFirewallPorts::new(
                journal.next_personal_device_port,
                journal.next_circle_server_port,
            )?;
            firewall.restore_changed_inbound_prior_states(old_ports, new_ports, personal, server, journal.firewall)?;
        }
        restart_changed_listeners(identity, runtime, state, components, postgres, restart)
    };
    recover().map_err(|_| "interconnect.network.recovery_failed")?;
    state.clear_update_journal()
}

fn same_network_configuration(left: &PersistedNetworkSettings, right: &PersistedNetworkSettings) -> bool {
    left.listen_settings() == right.listen_settings()
        && left.suppressed_server_candidates == right.suppressed_server_candidates
}

fn restore_journal_settings(
    state: &DesktopInterconnectNetworkState,
    journal: &DurableNetworkUpdateJournal,
) -> Result<(), &'static str> {
    let current = state.settings_snapshot()?;
    let revision = if same_network_configuration(&current, &journal.previous) {
        current.revision
    } else {
        if !same_network_configuration(&current, &journal.next_settings()) {
            return Err("interconnect.network.recovery_invalid");
        }
        state.update_with_candidates(
            &InterconnectNetworkSettingsUpdateRequest {
                expected_revision: current.revision,
                personal_device_port: journal.previous.personal_device_port,
                circle_server_port: journal.previous.circle_server_port,
                listen_scope: Some(journal.previous.listen_scope),
            },
            Some(&journal.previous.suppressed_server_candidates),
            || Ok(InterconnectPortLocks::default()),
            |_, _, _| Ok(()),
            |_, _| {},
        )?.revision
    };
    if journal.scope_changed() {
        state.confirm_scope_settings(revision)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NetworkUpdateProgress {
    listeners_touched: bool,
    firewall_migrated: bool,
    settings_persisted: bool,
    license_touched: bool,
}

trait NetworkUpdateOperations {
    fn license_before_settings(&self) -> bool { false }
    fn stop_changed_listeners(&mut self) -> Result<(), &'static str>;
    fn migrate_firewall(&mut self) -> Result<(), &'static str>;
    fn persist_settings(&mut self) -> Result<InterconnectNetworkSettings, &'static str>;
    fn reissue_server_license(&mut self) -> Result<(), &'static str>;
    fn restart_changed_listeners(&mut self) -> Result<(), &'static str>;
    fn rollback(&mut self, progress: NetworkUpdateProgress) -> Result<(), &'static str>;
}

struct NetworkUpdateTransaction<'a, O: NetworkUpdateOperations> {
    operations: &'a mut O,
    progress: NetworkUpdateProgress,
}

impl<'a, O: NetworkUpdateOperations> NetworkUpdateTransaction<'a, O> {
    fn new(operations: &'a mut O) -> Self {
        Self {
            operations,
            progress: NetworkUpdateProgress::default(),
        }
    }

    #[cfg(test)]
    fn execute(&mut self) -> Result<InterconnectNetworkSettings, &'static str> {
        self.execute_with_timing(None)
    }

    fn execute_with_timing(
        &mut self,
        timing: Option<&NetworkTimingRecorder<'_>>,
    ) -> Result<InterconnectNetworkSettings, &'static str> {
        self.progress.listeners_touched = true;
        if let Err(error) =
            observe_network_timing(timing, NetworkTimingStage::ListenersStop, || {
                self.operations.stop_changed_listeners()
            })
        {
            return self.fail_with_timing(error, timing);
        }
        if let Err(error) =
            observe_network_timing(timing, NetworkTimingStage::FirewallMigrate, || {
                self.operations.migrate_firewall()
            })
        {
            return self.fail_with_timing(error, timing);
        }
        self.progress.firewall_migrated = true;
        let license_first = self.operations.license_before_settings();
        if license_first {
            if let Err(error) = self.reissue_license(timing) {
                return self.fail_with_timing(error, timing);
            }
        }
        let updated =
            match observe_network_timing(timing, NetworkTimingStage::SettingsPersist, || {
                self.operations.persist_settings()
            }) {
                Ok(updated) => updated,
                Err(error) => return self.fail_with_timing(error, timing),
            };
        self.progress.settings_persisted = true;
        if !license_first {
            if let Err(error) = self.reissue_license(timing) {
                return self.fail_with_timing(error, timing);
            }
        }
        if let Err(error) =
            observe_network_timing(timing, NetworkTimingStage::ListenersRestart, || {
                self.operations.restart_changed_listeners()
            })
        {
            return self.fail_with_timing(error, timing);
        }
        Ok(updated)
    }

    fn reissue_license(&mut self, timing: Option<&NetworkTimingRecorder<'_>>) -> Result<(), &'static str> {
        self.progress.license_touched = true;
        observe_network_timing(timing, NetworkTimingStage::LicenseReissue, || {
            self.operations.reissue_server_license()
        })
    }

    #[cfg(test)]
    fn fail<T>(&mut self, error: &'static str) -> Result<T, &'static str> {
        self.fail_with_timing(error, None)
    }

    fn fail_with_timing<T>(
        &mut self,
        error: &'static str,
        timing: Option<&NetworkTimingRecorder<'_>>,
    ) -> Result<T, &'static str> {
        match observe_network_timing(timing, NetworkTimingStage::Rollback, || {
            self.operations.rollback(self.progress)
        }) {
            Ok(()) => Err(error),
            Err(_) => Err("interconnect.network.rollback_failed"),
        }
    }
}

struct DesktopNetworkUpdateBackend<'a> {
    identity: &'a DesktopIdentityState,
    state: &'a DesktopInterconnectNetworkState,
    runtime: &'a DesktopInterconnectState,
    firewall: &'a DesktopWindowsFirewallState,
    components: &'a DesktopComponentState,
    postgres: &'a DesktopPostgresState,
    request: &'a InterconnectNetworkSettingsUpdateRequest,
    journal: &'a DurableNetworkUpdateJournal,
    server_authorization: Option<VerifiedServerOwnerBinding>,
    firewall_migration: Option<DesktopFirewallPortMigration>,
    updated: Option<InterconnectNetworkSettings>,
}

impl NetworkUpdateOperations for DesktopNetworkUpdateBackend<'_> {
    fn license_before_settings(&self) -> bool {
        self.journal.scope_changed() && !self.journal.next_listen_scope.is_all_interfaces()
    }

    fn stop_changed_listeners(&mut self) -> Result<(), &'static str> {
        stop_changed_listeners(self.runtime, self.journal.restart_plan())
    }

    fn migrate_firewall(&mut self) -> Result<(), &'static str> {
        let (personal, server) = self.journal.firewall_changes();
        if !personal && !server {
            return Ok(());
        }
        let old_ports = DesktopInterconnectFirewallPorts::new(
            self.journal.previous.personal_device_port,
            self.journal.previous.circle_server_port,
        )?;
        let new_ports = DesktopInterconnectFirewallPorts::new(
            self.request.personal_device_port,
            self.request.circle_server_port,
        )?;
        self.firewall_migration = Some(self.firewall.migrate_changed_inbound_allow_rules(
            old_ports,
            new_ports,
            personal,
            server,
            self.journal.firewall,
        )?);
        Ok(())
    }

    fn persist_settings(&mut self) -> Result<InterconnectNetworkSettings, &'static str> {
        let updated = self.state.update_with_candidates(
            self.request,
            Some(&self.journal.next_suppressed_server_candidates),
            || Ok(InterconnectPortLocks::default()),
            |_, _, _| Ok(()),
            |personal_changed, server_changed| {
                let _ = self
                    .runtime
                    .clear_changed_port_bind_errors(personal_changed, server_changed);
            },
        )?;
        self.updated = Some(updated.clone());
        Ok(updated)
    }

    fn reissue_server_license(&mut self) -> Result<(), &'static str> {
        if self.journal.server_initialized {
            let authorization = self
                .server_authorization
                .as_ref()
                .ok_or("server.owner_authentication_required")?;
            let root = self.postgres.primary_server_root();
            let now = ipc::unix_time_ms()?;
            let material = DesktopServerRuntimeMaterial::load(&root, now)?;
            let candidates = self.journal.candidate_override(false, &material.license.claims.workspace_id);
            DesktopServerRuntimeMaterial::reissue_for_port_authorized(
                &root,
                self.request.circle_server_port,
                now,
                authorization,
                candidates,
            )
            .map(drop)?;
        }
        Ok(())
    }

    fn restart_changed_listeners(&mut self) -> Result<(), &'static str> {
        if self.journal.scope_changed() {
            let revision = self.updated.as_ref().ok_or("interconnect.network.settings_unavailable")?.revision;
            self.state.confirm_scope_settings(revision)?;
        }
        restart_changed_listeners(
            self.identity,
            self.runtime,
            self.state,
            self.components,
            self.postgres,
            self.journal.restart_plan(),
        )
    }

    fn rollback(&mut self, progress: NetworkUpdateProgress) -> Result<(), &'static str> {
        let restart = self.journal.restart_plan();
        if progress.listeners_touched {
            stop_changed_listeners(self.runtime, restart)?;
        }
        let restore_wide_scope = self.journal.scope_changed() && self.journal.previous.listen_scope.is_all_interfaces();
        // A failed sync may still leave a complete slot visible to the reader.
        let restore_settings = progress.settings_persisted || self.journal.scope_changed();
        if restore_settings && restore_wide_scope {
            restore_journal_settings(self.state, self.journal)?;
        }
        if progress.license_touched && self.journal.server_initialized {
            let authorization = self.server_authorization.as_ref().ok_or("server.owner_authentication_required")?;
            repair_server_license_with_transaction_authorization(self.postgres, self.journal, ipc::unix_time_ms()?, authorization)?;
        }
        if restore_settings && !restore_wide_scope {
            restore_journal_settings(self.state, self.journal)?;
        }
        if progress.firewall_migrated && let Some(migration) = &self.firewall_migration {
            self.firewall.rollback_port_migration(migration)?;
        }
        if progress.listeners_touched {
            restart_changed_listeners(
                self.identity,
                self.runtime,
                self.state,
                self.components,
                self.postgres,
                restart,
            )?;
        }
        self.state.clear_update_journal()
    }
}

#[derive(Clone, Copy)]
struct ListenerRestartPlan {
    personal: bool,
    server: bool,
}

fn stop_changed_listeners(
    runtime: &DesktopInterconnectState,
    plan: ListenerRestartPlan,
) -> Result<(), &'static str> {
    if plan.personal {
        runtime.stop_personal_listener()?;
    }
    if plan.server {
        runtime.stop_server_listener()?;
    }
    Ok(())
}

fn restart_changed_listeners(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    network: &DesktopInterconnectNetworkState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    plan: ListenerRestartPlan,
) -> Result<(), &'static str> {
    if plan.personal {
        network.with_ports_lease_during_update(|lease| {
            runtime.start_personal_listener_with_lease(identity, components, lease)
        })?;
    }
    if plan.server {
        identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        let catalog = crate::workspace_page::server_content_catalog(
            components.catalog_snapshot()?.components,
        );
        if let Err(error) = network.with_ports_lease_during_update(|lease| {
            runtime.start_server_listener_with_lease(identity, postgres, catalog, lease, None)
        }) {
            if plan.personal {
                let _ = runtime.stop_personal_listener();
            }
            return Err(error);
        }
    }
    Ok(())
}

fn port_locks(
    _runtime: &DesktopInterconnectState,
    _server: &DesktopServerInitializationState,
) -> Result<InterconnectPortLocks, &'static str> {
    // Port changes are orchestrated by `update`: active listeners are stopped,
    // the durable settings and server license are updated, then listeners are
    // restarted. The UI therefore does not need to force users to stop them.
    Ok(InterconnectPortLocks::default())
}

fn is_expected_update_error(code: &str) -> bool {
    matches!(
        code,
        "interconnect.network.revision_conflict"
            | "interconnect.network.port_conflict"
            | "interconnect.network.personal_port_locked"
            | "interconnect.network.server_port_locked"
            | "interconnect.network.port_unavailable"
            | "interconnect.network.busy"
            | "interconnect.network.settings_invalid"
            | "interconnect.network.listener_restart_failed"
            | "interconnect.network.rollback_failed"
            | "interconnect.network.recovery_required"
            | "interconnect.network.recovery_unavailable"
            | "interconnect.network.recovery_invalid"
            | "interconnect.network.recovery_failed"
            | "interconnect.network.server_port_change_remote_dependents"
            | "server.owner_authentication_required"
            | "server.membership_unavailable"
            | "server.registration_unavailable"
            | "server.license_candidate_update_failed"
            | "windows.firewall.query_timeout"
            | "windows.firewall.query_failed"
            | "windows.firewall.elevation_denied"
            | "windows.firewall.apply_timeout"
            | "windows.firewall.apply_failed"
            | "windows.firewall.operation_busy"
            | "windows.firewall.operation_unavailable"
            | "windows.firewall.rollback_failed"
    )
}

fn require_authentication(identity: &DesktopIdentityState) -> Result<(), &'static str> {
    if identity.is_authenticated()? {
        Ok(())
    } else {
        Err("identity.authentication_required")
    }
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn failed_response(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
) -> Result<CommandResponseEnvelope<InterconnectNetworkSettings>, &'static str> {
    let (category, retryability) = match code {
        "interconnect.network.revision_conflict"
        | "interconnect.network.personal_port_locked"
        | "interconnect.network.server_port_locked"
        | "interconnect.network.server_port_change_remote_dependents" => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
        "interconnect.network.port_unavailable" => {
            (ErrorCategory::DependencyUnavailable, Retryability::Manual)
        }
        "interconnect.network.listener_restart_failed"
        | "interconnect.network.rollback_failed"
        | "interconnect.network.recovery_required"
        | "interconnect.network.recovery_unavailable"
        | "interconnect.network.recovery_invalid"
        | "interconnect.network.recovery_failed"
        | "server.membership_unavailable"
        | "server.registration_unavailable"
        | "server.license_candidate_update_failed" => {
            (ErrorCategory::DependencyUnavailable, Retryability::Manual)
        }
        "interconnect.network.busy" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Automatic,
        ),
        "windows.firewall.elevation_denied" => (ErrorCategory::Authorization, Retryability::Manual),
        "windows.firewall.apply_timeout"
        | "windows.firewall.query_timeout"
        | "windows.firewall.operation_busy" => {
            (ErrorCategory::TemporarilyUnavailable, Retryability::Manual)
        }
        "windows.firewall.apply_failed"
        | "windows.firewall.query_failed"
        | "windows.firewall.operation_unavailable"
        | "windows.firewall.rollback_failed" => {
            (ErrorCategory::DependencyUnavailable, Retryability::Manual)
        }
        "server.owner_authentication_required" => {
            (ErrorCategory::Authorization, Retryability::AfterCondition)
        }
        _ => (ErrorCategory::Validation, Retryability::Never),
    };
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-interconnect-network-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test directory");
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind free port");
        listener.local_addr().expect("local address").port()
    }

    fn distinct_free_ports() -> (u16, u16) {
        let first = free_port();
        let mut second = free_port();
        while second == first {
            second = free_port();
        }
        (first, second)
    }

    fn unlocked() -> Result<InterconnectPortLocks, &'static str> {
        Ok(InterconnectPortLocks::default())
    }

    fn allow_firewall_cleanup(
        _old_ports: InterconnectPorts,
        _personal_changed: bool,
        _server_changed: bool,
    ) -> Result<(), &'static str> {
        Ok(())
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FaultPhase {
        Stop,
        Firewall,
        Persist,
        License,
        Restart,
        Rollback,
    }

    struct FakeNetworkUpdateOperations {
        fault: FaultPhase,
        license_first: bool,
        old_listener_running: bool,
        new_listener_running: bool,
        old_firewall_enabled: bool,
        new_firewall_enabled: bool,
        settings_new: bool,
        license_new: bool,
        events: Vec<&'static str>,
    }

    impl FakeNetworkUpdateOperations {
        fn new(fault: FaultPhase) -> Self {
            Self {
                fault,
                license_first: false,
                old_listener_running: true,
                new_listener_running: false,
                old_firewall_enabled: true,
                new_firewall_enabled: false,
                settings_new: false,
                license_new: false,
                events: Vec::new(),
            }
        }

        fn settings(&self) -> InterconnectNetworkSettings {
            InterconnectNetworkSettings {
                schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
                revision: if self.settings_new { 2 } else { 1 },
                personal_device_port: if self.settings_new { 38_001 } else { 28_451 },
                circle_server_port: if self.settings_new { 38_002 } else { 28_452 },
                listen_scope: InterconnectListenScope::AllInterfaces,
                personal_device_port_locked: false,
                circle_server_port_locked: false,
            }
        }

        fn assert_old_state(&self) {
            assert!(self.old_listener_running);
            assert!(!self.new_listener_running);
            assert!(self.old_firewall_enabled);
            assert!(!self.new_firewall_enabled);
            assert!(!self.settings_new);
            assert!(!self.license_new);
        }
    }

    impl NetworkUpdateOperations for FakeNetworkUpdateOperations {
        fn license_before_settings(&self) -> bool {
            self.license_first
        }

        fn stop_changed_listeners(&mut self) -> Result<(), &'static str> {
            self.events.push("stop");
            self.old_listener_running = false;
            if self.fault == FaultPhase::Stop {
                return Err("interconnect.network.listener_restart_failed");
            }
            Ok(())
        }

        fn migrate_firewall(&mut self) -> Result<(), &'static str> {
            if self.license_first {
                return Ok(());
            }
            self.events.push("firewall");
            if self.fault == FaultPhase::Firewall {
                return Err("windows.firewall.apply_failed");
            }
            self.old_firewall_enabled = false;
            self.new_firewall_enabled = true;
            Ok(())
        }

        fn persist_settings(&mut self) -> Result<InterconnectNetworkSettings, &'static str> {
            self.events.push("persist");
            if self.fault == FaultPhase::Persist {
                return Err("interconnect.network.settings_unavailable");
            }
            self.settings_new = true;
            Ok(self.settings())
        }

        fn reissue_server_license(&mut self) -> Result<(), &'static str> {
            self.events.push("license");
            if self.fault == FaultPhase::License {
                return Err("server.license_candidate_update_failed");
            }
            self.license_new = true;
            Ok(())
        }

        fn restart_changed_listeners(&mut self) -> Result<(), &'static str> {
            self.events.push("restart");
            if self.fault == FaultPhase::Restart {
                return Err("interconnect.network.listener_restart_failed");
            }
            self.new_listener_running = true;
            Ok(())
        }

        fn rollback(&mut self, _progress: NetworkUpdateProgress) -> Result<(), &'static str> {
            self.events.push("rollback");
            self.old_listener_running = true;
            self.new_listener_running = false;
            self.old_firewall_enabled = true;
            self.new_firewall_enabled = false;
            self.settings_new = false;
            self.license_new = false;
            if self.fault == FaultPhase::Rollback {
                Err("interconnect.network.rollback_failed")
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn transaction_restores_old_state_after_each_mutating_phase_fault() {
        for fault in [
            FaultPhase::Stop,
            FaultPhase::Firewall,
            FaultPhase::Persist,
            FaultPhase::License,
            FaultPhase::Restart,
        ] {
            let mut operations = FakeNetworkUpdateOperations::new(fault);
            assert!(
                NetworkUpdateTransaction::new(&mut operations)
                    .execute()
                    .is_err()
            );
            operations.assert_old_state();
            assert_eq!(
                operations.events.last(),
                Some(&"rollback"),
                "fault: {fault:?}"
            );
        }
    }

    #[test]
    fn persist_fault_after_firewall_migration_restores_old_inbound_rule() {
        let mut operations = FakeNetworkUpdateOperations::new(FaultPhase::Persist);
        assert_eq!(
            NetworkUpdateTransaction::new(&mut operations).execute(),
            Err("interconnect.network.settings_unavailable")
        );
        operations.assert_old_state();
        assert_eq!(
            operations.events,
            ["stop", "firewall", "persist", "rollback"]
        );
    }

    #[test]
    fn timed_transaction_preserves_failure_and_rollback_order() {
        use crate::interconnect_network_timing::{
            NetworkTimingCaptureState, NetworkTimingStageStatus,
        };

        let timing_state = NetworkTimingState::default();
        timing_state
            .arm("person-test", "workspace-test")
            .expect("arm timing");
        let mut timing = timing_state
            .begin(
                "person-test",
                "workspace-test",
                "network-update-test",
                "0123456789abcdef0123456789abcdef",
            )
            .expect("begin timing");
        let mut operations = FakeNetworkUpdateOperations::new(FaultPhase::Persist);

        let result =
            NetworkUpdateTransaction::new(&mut operations).execute_with_timing(Some(&timing));
        let error = result.expect_err("persist must fail");
        assert_eq!(error, "interconnect.network.settings_unavailable");
        timing.fail(error);
        assert_eq!(
            operations.events,
            ["stop", "firewall", "persist", "rollback"]
        );
        operations.assert_old_state();

        let snapshot = timing_state
            .read("person-test", "workspace-test", "network-update-test")
            .expect("read timing");
        assert_eq!(snapshot.state, NetworkTimingCaptureState::Failed);
        assert_eq!(
            snapshot.error_code,
            Some("interconnect.network.settings_unavailable")
        );
        let stages = snapshot
            .stages
            .iter()
            .map(|record| (record.stage, record.status))
            .collect::<Vec<_>>();
        assert_eq!(
            stages,
            [
                (
                    NetworkTimingStage::ListenersStop,
                    NetworkTimingStageStatus::Started
                ),
                (
                    NetworkTimingStage::ListenersStop,
                    NetworkTimingStageStatus::Succeeded
                ),
                (
                    NetworkTimingStage::FirewallMigrate,
                    NetworkTimingStageStatus::Started
                ),
                (
                    NetworkTimingStage::FirewallMigrate,
                    NetworkTimingStageStatus::Succeeded
                ),
                (
                    NetworkTimingStage::SettingsPersist,
                    NetworkTimingStageStatus::Started
                ),
                (
                    NetworkTimingStage::SettingsPersist,
                    NetworkTimingStageStatus::Failed
                ),
                (
                    NetworkTimingStage::Rollback,
                    NetworkTimingStageStatus::Started
                ),
                (
                    NetworkTimingStage::Rollback,
                    NetworkTimingStageStatus::Succeeded
                ),
            ]
        );
    }

    #[test]
    fn timed_success_records_each_inner_phase_once() {
        use crate::interconnect_network_timing::{
            NetworkTimingCaptureState, NetworkTimingStageStatus,
        };

        let timing_state = NetworkTimingState::default();
        timing_state
            .arm("person-test", "workspace-test")
            .expect("arm timing");
        let mut timing = timing_state
            .begin(
                "person-test",
                "workspace-test",
                "network-update-success",
                "0123456789abcdef0123456789abcdef",
            )
            .expect("begin timing");
        let mut operations = FakeNetworkUpdateOperations::new(FaultPhase::Rollback);

        NetworkUpdateTransaction::new(&mut operations)
            .execute_with_timing(Some(&timing))
            .expect("transaction success");
        timing.complete();
        assert_eq!(
            operations.events,
            ["stop", "firewall", "persist", "license", "restart"]
        );

        let snapshot = timing_state
            .read("person-test", "workspace-test", "network-update-success")
            .expect("read timing");
        assert_eq!(snapshot.state, NetworkTimingCaptureState::Completed);
        let stages = snapshot
            .stages
            .chunks_exact(2)
            .map(|records| {
                assert_eq!(records[0].status, NetworkTimingStageStatus::Started);
                assert_eq!(records[1].status, NetworkTimingStageStatus::Succeeded);
                assert_eq!(records[0].stage, records[1].stage);
                records[0].stage
            })
            .collect::<Vec<_>>();
        assert_eq!(
            stages,
            [
                NetworkTimingStage::ListenersStop,
                NetworkTimingStage::FirewallMigrate,
                NetworkTimingStage::SettingsPersist,
                NetworkTimingStage::LicenseReissue,
                NetworkTimingStage::ListenersRestart,
            ]
        );
    }

    #[test]
    fn rollback_failure_is_never_reported_as_the_original_phase_error() {
        let mut operations = FakeNetworkUpdateOperations::new(FaultPhase::Rollback);
        let mut transaction = NetworkUpdateTransaction::new(&mut operations);
        transaction.progress = NetworkUpdateProgress {
            listeners_touched: true,
            firewall_migrated: true,
            ..NetworkUpdateProgress::default()
        };
        assert_eq!(
            transaction.fail::<()>("interconnect.network.settings_unavailable"),
            Err("interconnect.network.rollback_failed")
        );
    }

    fn test_update_journal() -> DurableNetworkUpdateJournal {
        DurableNetworkUpdateJournal {
            schema_version: 1,
            previous: PersistedNetworkSettings {
                schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
                revision: 1,
                personal_device_port: 28_451,
                circle_server_port: 28_452,
                listen_scope: InterconnectListenScope::AllInterfaces,
                suppressed_server_candidates: None,
            },
            next_personal_device_port: 38_001,
            next_circle_server_port: 38_002,
            next_listen_scope: InterconnectListenScope::AllInterfaces,
            next_suppressed_server_candidates: None,
            personal_changed: true,
            server_changed: true,
            restart_personal: true,
            restart_server: true,
            server_initialized: true,
            firewall: DesktopFirewallPortMigrationSnapshot {
                personal: Some(crate::windows_firewall::DesktopFirewallRulePriorState {
                    old_enabled: true,
                    new_enabled: false,
                }),
                server: Some(crate::windows_firewall::DesktopFirewallRulePriorState {
                    old_enabled: false,
                    new_enabled: true,
                }),
            },
        }
    }

    #[test]
    fn loopback_scope_cold_read_survives_one_damaged_slot_and_legacy_request_does_not_widen() {
        let directory = TestDirectory::new();
        let first = probe_port(InterconnectListenScope::LoopbackOnly, 0).unwrap();
        let second = probe_port(InterconnectListenScope::LoopbackOnly, 0).unwrap();
        let personal_port = first.local_addr().unwrap().port();
        let server_port = second.local_addr().unwrap().port();
        drop((first, second));
        let v1 = serde_json::json!({
            "schema_version": 1,
            "revision": 8,
            "personal_device_port": personal_port,
            "circle_server_port": server_port,
        });
        fs::write(directory.0.join(SETTINGS_SLOT_A), serde_json::to_vec(&v1).unwrap()).unwrap();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).unwrap();
        assert_eq!(state.status(unlocked).unwrap().listen_scope, InterconnectListenScope::AllInterfaces);
        let mut request = InterconnectNetworkSettingsUpdateRequest {
            expected_revision: 8,
            personal_device_port: personal_port,
            circle_server_port: server_port,
            listen_scope: Some(InterconnectListenScope::LoopbackOnly),
        };
        let saved = state.update(&request, unlocked, |_, personal, server| {
            assert!(personal && server);
            Ok(())
        }, |_, _| {}).unwrap();
        assert_eq!(saved.revision, 9);
        assert_eq!(saved.listen_scope, InterconnectListenScope::LoopbackOnly);
        assert_eq!(state.settings_snapshot().unwrap().schema_version, NETWORK_SCOPED_FORMAT_VERSION);
        state.confirm_scope_settings(saved.revision).unwrap();
        drop(state);
        fs::write(directory.0.join(SETTINGS_SLOT_A), b"{").unwrap();
        let reopened = DesktopInterconnectNetworkState::open(directory.0.clone()).unwrap();
        request.expected_revision = saved.revision;
        request.listen_scope = None;
        assert_eq!(reopened.update(&request, unlocked, allow_firewall_cleanup, |_, _| {}).unwrap(), saved);
        reopened.with_ports_lease(|lease| {
            assert_eq!(lease.scope(), InterconnectListenScope::LoopbackOnly);
            assert_eq!(lease.ports().personal_device_port, personal_port);
            assert_eq!(lease.ports().circle_server_port, server_port);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn loopback_scope_journal_blocks_starts_and_retains_workspace_bound_lan_candidates() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).unwrap();
        let workspace_id = "1".repeat(32);
        let mut journal = test_update_journal();
        journal.schema_version = NETWORK_SCOPED_FORMAT_VERSION;
        journal.next_listen_scope = InterconnectListenScope::LoopbackOnly;
        journal.next_suppressed_server_candidates = Some(SavedServerCandidates {
            workspace_id: workspace_id.clone(),
            addresses: vec!["https://127.0.0.1:28452".to_owned(), "https://example.test:28452".to_owned()],
        });
        journal.firewall = DesktopFirewallPortMigrationSnapshot::default();
        assert!(journal.validate());
        assert_eq!(journal.firewall_changes(), (false, false));
        assert_eq!(journal.candidate_override(false, &workspace_id).unwrap(), ["https://127.0.0.1:38002"]);
        assert_eq!(journal.candidate_override(true, &workspace_id).unwrap(), ["https://127.0.0.1:28452", "https://example.test:28452"]);
        let local = journal.next_settings();
        let mut widen = journal.clone();
        widen.previous = local;
        widen.next_listen_scope = InterconnectListenScope::AllInterfaces;
        widen.next_suppressed_server_candidates = None;
        assert!(widen.validate());
        assert_eq!(widen.candidate_override(false, &workspace_id).unwrap(), ["https://127.0.0.1:38002", "https://example.test:38002"]);
        assert!(widen.previous.suppressed_server_candidates.as_ref().unwrap().for_workspace(&"2".repeat(32), 38002).is_none());

        state.persist_update_journal(&journal).unwrap();
        assert_eq!(state.with_ports_lease(|_| panic!("pending scope must not run a listener")), Err::<(), _>("interconnect.network.recovery_required"));
        assert_eq!(
            state.with_stable_listen_settings(|_| panic!("pending scope must not publish or inspect")),
            Err::<(), _>("interconnect.network.recovery_required"),
        );
        state.clear_update_journal().unwrap();
        state.with_ports_lease(|_| Ok(())).unwrap();
    }

    #[test]
    fn loopback_scope_license_reissue_precedes_settings_and_rolls_back_failed_write() {
        let mut operations = FakeNetworkUpdateOperations::new(FaultPhase::Persist);
        operations.license_first = true;
        assert_eq!(
            NetworkUpdateTransaction::new(&mut operations).execute(),
            Err("interconnect.network.settings_unavailable")
        );
        assert_eq!(operations.events, ["stop", "license", "persist", "rollback"]);
        operations.assert_old_state();
    }

    #[test]
    fn durable_update_journal_survives_state_reopen_until_explicitly_cleared() {
        let directory = TestDirectory::new();
        let first =
            DesktopInterconnectNetworkState::open(directory.0.clone()).expect("first state");
        let journal = test_update_journal();
        first
            .persist_update_journal(&journal)
            .expect("persist update journal");
        drop(first);

        let reopened =
            DesktopInterconnectNetworkState::open(directory.0.clone()).expect("reopened state");
        assert_eq!(
            reopened.pending_update_journal().expect("read journal"),
            Some(journal)
        );
        reopened.clear_update_journal().expect("clear journal");
        assert_eq!(
            reopened.pending_update_journal().expect("journal absent"),
            None
        );
    }

    #[test]
    fn every_crash_phase_keeps_the_same_durable_rollback_intent() {
        for phase in [
            FaultPhase::Stop,
            FaultPhase::Firewall,
            FaultPhase::Persist,
            FaultPhase::License,
            FaultPhase::Restart,
        ] {
            let directory = TestDirectory::new();
            let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
            let journal = test_update_journal();
            state
                .persist_update_journal(&journal)
                .expect("persist before first mutation");
            drop(state);
            let reopened = DesktopInterconnectNetworkState::open(directory.0.clone())
                .expect("reopen after simulated crash");
            assert_eq!(
                reopened.pending_update_journal().expect("durable intent"),
                Some(journal),
                "phase: {phase:?}"
            );
        }
    }

    #[test]
    fn server_port_change_dependency_boundary_is_conservative() {
        // The SQL caller excludes the owner principal and removed members from
        // `retained_members`, so owner-only and fully removed membership allow
        // a change.
        assert!(!port_change_has_remote_dependents(0, 0));
        // Active and suspended non-owner members are both retained.
        assert!(port_change_has_remote_dependents(1, 0));
        // An in-flight registration may still be polling the old endpoint.
        assert!(port_change_has_remote_dependents(0, 1));
        assert_eq!(
            require_remote_dependency_table(None, "server.membership_unavailable"),
            Err("server.membership_unavailable")
        );
        assert!(
            require_remote_dependency_table(
                Some("yichen_server.members".to_owned()),
                "server.membership_unavailable",
            )
            .is_ok()
        );
    }

    #[test]
    fn defaults_are_persisted_at_revision_one() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
        let status = state.status(unlocked).expect("status");
        assert_eq!(status.revision, 1);
        assert_eq!(
            status.personal_device_port,
            INTERCONNECT_DEFAULT_PERSONAL_PORT
        );
        assert_eq!(status.circle_server_port, INTERCONNECT_DEFAULT_SERVER_PORT);
        assert!(directory.0.join(SETTINGS_SLOT_A).is_file());
    }

    #[test]
    fn corrupt_newer_slot_falls_back_to_last_complete_settings() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
        let (personal_one, server_one) = distinct_free_ports();
        let revision_two = state
            .update(
                &InterconnectNetworkSettingsUpdateRequest {
                    expected_revision: 1,
                    personal_device_port: personal_one,
                    circle_server_port: server_one,
                    listen_scope: Some(InterconnectListenScope::LoopbackOnly),
                },
                unlocked,
                allow_firewall_cleanup,
                |_, _| {},
            )
            .expect("revision two");
        let (personal_two, server_two) = loop {
            let ports = distinct_free_ports();
            if ports != (personal_one, server_one) {
                break ports;
            }
        };
        state
            .update(
                &InterconnectNetworkSettingsUpdateRequest {
                    expected_revision: revision_two.revision,
                    personal_device_port: personal_two,
                    circle_server_port: server_two,
                    listen_scope: None,
                },
                unlocked,
                allow_firewall_cleanup,
                |_, _| {},
            )
            .expect("revision three");
        fs::write(directory.0.join(SETTINGS_SLOT_A), b"{").expect("corrupt newest slot");

        let restored = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("restore");
        let status = restored.status(unlocked).expect("status");
        assert_eq!(status.revision, revision_two.revision);
        assert_eq!(status.personal_device_port, personal_one);
        assert_eq!(status.circle_server_port, server_one);
    }

    #[test]
    fn two_corrupt_slots_recover_defaults_and_remain_restartable() {
        let directory = TestDirectory::new();
        fs::write(directory.0.join(SETTINGS_SLOT_A), b"{").expect("corrupt slot a");
        fs::write(directory.0.join(SETTINGS_SLOT_B), b"not-json").expect("corrupt slot b");

        let recovered =
            DesktopInterconnectNetworkState::open(directory.0.clone()).expect("recover defaults");
        let status = recovered.status(unlocked).expect("recovered status");
        assert_eq!(status.revision, 1);
        assert_eq!(
            status.personal_device_port,
            INTERCONNECT_DEFAULT_PERSONAL_PORT
        );
        assert_eq!(status.circle_server_port, INTERCONNECT_DEFAULT_SERVER_PORT);
        drop(recovered);

        let restarted =
            DesktopInterconnectNetworkState::open(directory.0.clone()).expect("restart state");
        assert_eq!(restarted.status(unlocked).expect("restart status"), status);
    }

    #[test]
    fn update_rejects_revision_port_conflict_and_locks() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
        let (personal, server) = distinct_free_ports();
        let base = InterconnectNetworkSettingsUpdateRequest {
            expected_revision: 1,
            personal_device_port: personal,
            circle_server_port: server,
            listen_scope: None,
        };
        let mut stale = base.clone();
        stale.expected_revision = 2;
        assert_eq!(
            state.update(&stale, unlocked, allow_firewall_cleanup, |_, _| {}),
            Err("interconnect.network.revision_conflict")
        );
        let mut conflict = base.clone();
        conflict.circle_server_port = conflict.personal_device_port;
        assert_eq!(
            state.update(&conflict, unlocked, allow_firewall_cleanup, |_, _| {}),
            Err("interconnect.network.port_conflict")
        );
        assert_eq!(
            state.update(
                &base,
                || {
                    Ok(InterconnectPortLocks {
                        personal_device_port_locked: true,
                        circle_server_port_locked: false,
                    })
                },
                allow_firewall_cleanup,
                |_, _| {},
            ),
            Err("interconnect.network.personal_port_locked")
        );
        assert_eq!(
            state.update(
                &base,
                || {
                    Ok(InterconnectPortLocks {
                        personal_device_port_locked: false,
                        circle_server_port_locked: true,
                    })
                },
                allow_firewall_cleanup,
                |_, _| {},
            ),
            Err("interconnect.network.server_port_locked")
        );
    }

    #[test]
    fn update_rejects_a_port_reserved_by_another_listener() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("occupied listener");
        let occupied_port = occupied.local_addr().expect("occupied address").port();
        let mut server = free_port();
        while server == occupied_port {
            server = free_port();
        }
        let result = state.update(
            &InterconnectNetworkSettingsUpdateRequest {
                expected_revision: 1,
                personal_device_port: occupied_port,
                circle_server_port: server,
                listen_scope: Some(InterconnectListenScope::LoopbackOnly),
            },
            unlocked,
            allow_firewall_cleanup,
            |_, _| {},
        );
        assert_eq!(result, Err("interconnect.network.port_unavailable"));
    }

    #[test]
    fn firewall_cleanup_failure_keeps_the_old_ports_durable() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
        let (personal, server) = distinct_free_ports();
        let cleanup_called = std::cell::Cell::new(false);
        let result = state.update(
            &InterconnectNetworkSettingsUpdateRequest {
                expected_revision: 1,
                personal_device_port: personal,
                circle_server_port: server,
                listen_scope: Some(InterconnectListenScope::LoopbackOnly),
            },
            unlocked,
            |old_ports, personal_changed, server_changed| {
                cleanup_called.set(true);
                assert_eq!(
                    old_ports,
                    InterconnectPorts {
                        personal_device_port: INTERCONNECT_DEFAULT_PERSONAL_PORT,
                        circle_server_port: INTERCONNECT_DEFAULT_SERVER_PORT,
                    }
                );
                assert!(personal_changed);
                assert!(server_changed);
                Err("windows.firewall.elevation_denied")
            },
            |_, _| panic!("failed cleanup must not report saved settings"),
        );

        assert!(cleanup_called.get());
        assert_eq!(result, Err("windows.firewall.elevation_denied"));
        let restored = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("restore");
        let status = restored.status(unlocked).expect("status");
        assert_eq!(status.revision, 1);
        assert_eq!(
            status.personal_device_port,
            INTERCONNECT_DEFAULT_PERSONAL_PORT
        );
        assert_eq!(status.circle_server_port, INTERCONNECT_DEFAULT_SERVER_PORT);
    }

    #[test]
    fn server_lock_allows_personal_only_change_and_same_value_no_op() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open(directory.0.clone()).expect("state");
        let (old_personal, server) = distinct_free_ports();
        let initial = state.update(
            &InterconnectNetworkSettingsUpdateRequest {
                expected_revision: 1,
                personal_device_port: old_personal,
                circle_server_port: server,
                listen_scope: Some(InterconnectListenScope::LoopbackOnly),
            },
            unlocked,
            allow_firewall_cleanup,
            |_, _| {},
        ).expect("start with loopback before locking the server port");
        let mut personal = free_port();
        while personal == old_personal || personal == server {
            personal = free_port();
        }
        let updated = state
            .update(
                &InterconnectNetworkSettingsUpdateRequest {
                    expected_revision: initial.revision,
                    personal_device_port: personal,
                    circle_server_port: server,
                    listen_scope: None,
                },
                || {
                    Ok(InterconnectPortLocks {
                        personal_device_port_locked: false,
                        circle_server_port_locked: true,
                    })
                },
                allow_firewall_cleanup,
                |_, _| {},
            )
            .expect("personal-only update");
        assert_eq!(updated.revision, initial.revision + 1);
        assert_eq!(updated.circle_server_port, server);

        let no_op = state
            .update(
                &InterconnectNetworkSettingsUpdateRequest {
                    expected_revision: updated.revision,
                    personal_device_port: updated.personal_device_port,
                    circle_server_port: updated.circle_server_port,
                    listen_scope: None,
                },
                || {
                    Ok(InterconnectPortLocks {
                        personal_device_port_locked: true,
                        circle_server_port_locked: true,
                    })
                },
                allow_firewall_cleanup,
                |_, _| panic!("no-op must not report a saved change"),
            )
            .expect("locked no-op");
        assert_eq!(no_op.revision, updated.revision);
    }

    #[test]
    fn stale_process_state_reloads_disk_before_revision_check() {
        let directory = TestDirectory::new();
        let first = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("first state");
        let second = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("second state");
        let (personal, server) = distinct_free_ports();
        let saved = first
            .update(
                &InterconnectNetworkSettingsUpdateRequest {
                    expected_revision: 1,
                    personal_device_port: personal,
                    circle_server_port: server,
                    listen_scope: Some(InterconnectListenScope::LoopbackOnly),
                },
                unlocked,
                allow_firewall_cleanup,
                |_, _| {},
            )
            .expect("first process update");
        assert_eq!(saved.revision, 2);

        assert_eq!(
            second.update(
                &InterconnectNetworkSettingsUpdateRequest {
                    expected_revision: 1,
                    personal_device_port: personal,
                    circle_server_port: server,
                    listen_scope: None,
                },
                unlocked,
                allow_firewall_cleanup,
                |_, _| {},
            ),
            Err("interconnect.network.revision_conflict")
        );
        assert_eq!(
            second.status(unlocked).expect("refreshed status").revision,
            saved.revision
        );
    }

    #[test]
    fn active_ports_lease_excludes_other_process_state_until_release() {
        let directory = TestDirectory::new();
        let first = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("first state");
        let second = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("second state");

        first
            .with_ports_lease(|_lease| {
                assert_eq!(second.ports_snapshot(), Err("interconnect.network.busy"));
                Ok(())
            })
            .expect("first process lease");
        second
            .ports_snapshot()
            .expect("lock becomes available after lease release");
    }

    #[test]
    fn ports_lease_releases_the_in_process_settings_guard_before_the_operation() {
        let directory = TestDirectory::new();
        let state = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("network state");
        let expected = state.ports_snapshot().expect("initial ports");

        state
            .with_ports_lease(|lease| {
                assert_eq!(lease.ports(), expected);
                assert_eq!(state.ports_snapshot().expect("nested ports read"), expected);
                Ok(())
            })
            .expect("ports lease");
    }

    #[test]
    fn with_ports_holds_process_lock_for_the_entire_operation() {
        let directory = TestDirectory::new();
        let first = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("first state");
        let second = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("second state");

        first
            .with_listen_settings(|_settings| {
                assert_eq!(second.ports_snapshot(), Err("interconnect.network.busy"));
                Ok(())
            })
            .expect("first process operation");
        second
            .ports_snapshot()
            .expect("lock becomes available after operation");
    }

    #[test]
    fn process_lock_wait_is_bounded_and_releases_cleanly() {
        let directory = TestDirectory::new();
        let directory = directory.0.canonicalize().expect("canonical directory");
        let first = acquire_process_lock(&directory, Duration::from_millis(50))
            .expect("first process lock");
        assert!(matches!(
            acquire_process_lock(&directory, Duration::from_millis(25)),
            Err("interconnect.network.busy")
        ));
        drop(first);
        acquire_process_lock(&directory, Duration::from_millis(50))
            .expect("process lock after release");
    }

    #[test]
    fn update_transaction_lease_is_cross_instance_and_releases_cleanly() {
        let directory = TestDirectory::new();
        let first = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("first state");
        let second = DesktopInterconnectNetworkState::open_with_timeout(
            directory.0.clone(),
            Duration::from_millis(50),
        )
        .expect("second state");

        let lease = first
            .acquire_update_transaction()
            .expect("first transaction lease");
        assert!(matches!(
            second.acquire_update_transaction(),
            Err("interconnect.network.busy")
        ));
        // The transaction lock is separate from the settings/listener lease,
        // so listener restart can still read the newly persisted ports.
        first
            .with_listen_settings(|_| Ok(()))
            .expect("settings remain readable");
        drop(lease);
        second
            .acquire_update_transaction()
            .expect("transaction lease after release");
    }
}
