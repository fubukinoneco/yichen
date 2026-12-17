use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, DESKTOP_INTERCONNECT_SCHEMA_VERSION,
    InterconnectListenScope, WindowsFirewallRuleState, WindowsFirewallServiceEnabledSetRequest, WindowsFirewallServiceScope,
    WindowsFirewallStatus, WindowsFirewallStatusRequest,
};
use yichen_platform_windows::{
    FirewallDirection, FirewallRuleRequest, InterconnectFirewallService, WindowsFirewallRuleManager,
};
#[cfg(test)]
use yichen_platform_windows::{FirewallRuleScope, FirewallRuleStatus, WindowsFirewallError};

use crate::auth::DesktopIdentityState;
use crate::ipc;

pub const WINDOWS_FIREWALL_STATUS_COMMAND: &str = "windows.firewall.status";
pub const WINDOWS_FIREWALL_SERVICE_ENABLED_SET_COMMAND: &str =
    "windows.firewall.service_enabled_set";
const OPERATION_LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const OPERATION_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopInterconnectFirewallPorts {
    personal: u16,
    server: u16,
}

pub struct DesktopFirewallPortMigration {
    transitions: Vec<DesktopFirewallRuleTransition>,
}

struct DesktopFirewallRuleTransition {
    old: FirewallRuleRequest,
    new: FirewallRuleRequest,
    prior: DesktopFirewallRulePriorState,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DesktopFirewallRulePriorState {
    pub old_enabled: bool,
    pub new_enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DesktopFirewallPortMigrationSnapshot {
    pub personal: Option<DesktopFirewallRulePriorState>,
    pub server: Option<DesktopFirewallRulePriorState>,
}

impl DesktopInterconnectFirewallPorts {
    pub fn new(personal: u16, server: u16) -> Result<Self, &'static str> {
        if personal == 0 || server == 0 || personal == server {
            return Err("windows.firewall.ports_invalid");
        }
        Ok(Self { personal, server })
    }
}

pub struct DesktopWindowsFirewallState {
    manager: WindowsFirewallRuleManager,
    executable_path: PathBuf,
    operation: Mutex<()>,
    status_cache: Mutex<Option<DesktopFirewallStatusCache>>,
}

#[derive(Clone)]
struct DesktopFirewallStatusCache {
    ports: DesktopInterconnectFirewallPorts,
    personal: Result<WindowsFirewallStatus, &'static str>,
    server: Result<WindowsFirewallStatus, &'static str>,
}

impl DesktopWindowsFirewallState {
    pub fn new() -> Result<Self, &'static str> {
        let executable_path =
            std::env::current_exe().map_err(|_| "windows.firewall.executable_path_unavailable")?;
        Ok(Self {
            manager: WindowsFirewallRuleManager::new(),
            executable_path,
            operation: Mutex::new(()),
            status_cache: Mutex::new(None),
        })
    }

    pub fn new_initialized(ports: DesktopInterconnectFirewallPorts) -> Result<Self, &'static str> {
        let state = Self::new()?;
        state.initialize_status_cache(ports)?;
        Ok(state)
    }

    fn status(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
        refresh: bool,
    ) -> Result<WindowsFirewallStatus, &'static str> {
        if !refresh {
            return self.cached_status(ports, service_scope);
        }
        let _operation = self.lock_operation()?;
        self.refresh_status_unlocked(ports, service_scope)
    }

    fn cached_status(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
    ) -> Result<WindowsFirewallStatus, &'static str> {
        let cache = self
            .status_cache
            .lock()
            .map_err(|_| "windows.firewall.operation_unavailable")?;
        let cache = cache
            .as_ref()
            .filter(|cache| cache.ports == ports)
            .ok_or("windows.firewall.status_unknown")?;
        match service_scope {
            WindowsFirewallServiceScope::PersonalDevice => cache.personal.clone(),
            WindowsFirewallServiceScope::Server => cache.server.clone(),
        }
    }

    fn refresh_status_unlocked(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
    ) -> Result<WindowsFirewallStatus, &'static str> {
        self.refresh_status_with(ports, service_scope, |requests| {
            self.query_statuses(requests)
        })
    }

    fn query_statuses(
        &self,
        requests: &[FirewallRuleRequest],
    ) -> Result<
        Vec<yichen_platform_windows::FirewallRuleStatus>,
        yichen_platform_windows::WindowsFirewallError,
    > {
        let started = Instant::now();
        let outcome = self.manager.status_many_diagnostic(requests);
        let timings = &outcome.diagnostics.timings;
        let code = outcome.error.map(map_query_error);
        // This record measures the whole query up to its terminal stage.
        let stage = match outcome.diagnostics.failure_stage {
            Some(yichen_platform_windows::FirewallQueryStage::Validation) => {
                "firewall.query.failed.validation"
            }
            Some(yichen_platform_windows::FirewallQueryStage::Prepare) => {
                "firewall.query.failed.prepare"
            }
            Some(yichen_platform_windows::FirewallQueryStage::Spawn) => {
                "firewall.query.failed.spawn"
            }
            Some(yichen_platform_windows::FirewallQueryStage::Wait) => "firewall.query.failed.wait",
            Some(yichen_platform_windows::FirewallQueryStage::Output) => {
                "firewall.query.failed.output"
            }
            Some(yichen_platform_windows::FirewallQueryStage::ProcessExit) => {
                "firewall.query.failed.process_exit"
            }
            Some(yichen_platform_windows::FirewallQueryStage::Parse) => {
                "firewall.query.failed.parse"
            }
            None => "firewall.query",
        };
        crate::interconnect_debug::record(
            stage,
            code,
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            None,
            None,
        );
        for (stage, micros) in [
            ("firewall.query.prepare", timings.host_prepare_micros),
            ("firewall.query.spawn", timings.host_spawn_micros),
            ("firewall.query.wait", timings.host_wait_micros),
            ("firewall.query.output", timings.host_output_micros),
            ("firewall.query.parse", timings.host_parse_micros),
        ] {
            if let Some(micros) = micros {
                crate::interconnect_debug::record(stage, None, micros / 1_000, None, None);
            }
        }
        match outcome.error {
            Some(error) => Err(error),
            None => Ok(outcome.statuses),
        }
    }

    fn refresh_status_with(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
        query: impl FnOnce(
            &[FirewallRuleRequest],
        ) -> Result<
            Vec<yichen_platform_windows::FirewallRuleStatus>,
            yichen_platform_windows::WindowsFirewallError,
        >,
    ) -> Result<WindowsFirewallStatus, &'static str> {
        let requests = self.all_requests(ports, service_scope)?;
        let result = query(&requests)
            .map_err(map_query_error)
            .and_then(|statuses| Self::contract_status(&statuses, service_scope));
        match &result {
            Ok(status) => self.remember_verified_status(ports, status.clone()),
            Err(code) => {
                if let Ok(mut cache) = self.status_cache.lock() {
                    if cache.as_ref().is_none_or(|cached| cached.ports != ports) {
                        *cache = Some(DesktopFirewallStatusCache {
                            ports,
                            personal: Err("windows.firewall.status_unknown"),
                            server: Err("windows.firewall.status_unknown"),
                        });
                    }
                    if let Some(cache) = cache.as_mut() {
                        match service_scope {
                            WindowsFirewallServiceScope::PersonalDevice => {
                                cache.personal = Err(*code)
                            }
                            WindowsFirewallServiceScope::Server => cache.server = Err(*code),
                        }
                    }
                }
            }
        }
        result
    }

    fn initialize_status_cache(
        &self,
        ports: DesktopInterconnectFirewallPorts,
    ) -> Result<(), &'static str> {
        self.initialize_status_cache_with(ports, |requests| self.query_statuses(requests))
    }

    fn initialize_status_cache_with(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        query: impl FnOnce(
            &[FirewallRuleRequest],
        ) -> Result<
            Vec<yichen_platform_windows::FirewallRuleStatus>,
            yichen_platform_windows::WindowsFirewallError,
        >,
    ) -> Result<(), &'static str> {
        let requests = self.startup_requests(ports)?;
        let result = query(&requests)
            .map_err(map_query_error)
            .and_then(|statuses| Self::startup_contract_statuses(&requests, &statuses));
        let (personal, server) = match result {
            Ok((personal, server)) => (Ok(personal), Ok(server)),
            Err(error) => (Err(error), Err(error)),
        };
        *self
            .status_cache
            .lock()
            .map_err(|_| "windows.firewall.operation_unavailable")? =
            Some(DesktopFirewallStatusCache {
                ports,
                personal,
                server,
            });
        Ok(())
    }

    fn startup_contract_statuses(
        requests: &[FirewallRuleRequest],
        statuses: &[yichen_platform_windows::FirewallRuleStatus],
    ) -> Result<(WindowsFirewallStatus, WindowsFirewallStatus), &'static str> {
        if requests.len() != 3
            || statuses.len() != requests.len()
            || requests
                .iter()
                .zip(statuses)
                .any(|(request, status)| request.scope != status.scope)
        {
            return Err("windows.firewall.query_failed");
        }
        let personal = Self::contract_status(
            &[statuses[0].clone(), statuses[2].clone()],
            WindowsFirewallServiceScope::PersonalDevice,
        )?;
        let server = Self::contract_status(
            &[statuses[1].clone(), statuses[2].clone()],
            WindowsFirewallServiceScope::Server,
        )?;
        Ok((personal, server))
    }

    fn contract_status(
        statuses: &[yichen_platform_windows::FirewallRuleStatus],
        service_scope: WindowsFirewallServiceScope,
    ) -> Result<WindowsFirewallStatus, &'static str> {
        let inbound = statuses
            .iter()
            .filter(|status| status.scope.direction() == FirewallDirection::Inbound)
            .collect::<Vec<_>>();
        let outbound = statuses
            .iter()
            .filter(|status| status.scope.direction() == FirewallDirection::Outbound)
            .collect::<Vec<_>>();
        if inbound.len() != 1 || outbound.len() != 1 {
            return Err("windows.firewall.query_failed");
        }
        Ok(WindowsFirewallStatus {
            schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
            supported: true,
            can_manage: true,
            requires_elevation: true,
            service_scope,
            inbound: WindowsFirewallRuleState {
                enabled: inbound[0].enabled,
                managed: true,
            },
            outbound: WindowsFirewallRuleState {
                enabled: outbound[0].enabled,
                managed: true,
            },
            outbound_shared: true,
        })
    }

    fn set_service_enabled(
        &self,
        enabled: bool,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
    ) -> Result<WindowsFirewallStatus, &'static str> {
        let _operation = self.lock_operation()?;
        let inbound = self.requests(FirewallDirection::Inbound, ports, service_scope)?;
        let other_scope = match service_scope {
            WindowsFirewallServiceScope::PersonalDevice => WindowsFirewallServiceScope::Server,
            WindowsFirewallServiceScope::Server => WindowsFirewallServiceScope::PersonalDevice,
        };
        let other_inbound = self.requests(FirewallDirection::Inbound, ports, other_scope)?;
        let other_enabled = self
            .query_statuses(&other_inbound)
            .map_err(map_query_error)?
            .iter()
            .all(|status| status.enabled);
        let outbound = self.requests(FirewallDirection::Outbound, ports, service_scope)?;
        let observations = self.all_requests(ports, service_scope)?;
        let changes = vec![
            (inbound[0].clone(), enabled),
            (outbound[0].clone(), enabled || other_enabled),
        ];
        let statuses = self
            .manager
            .set_target_states_and_status(&changes, &observations)
            .map_err(map_apply_error)?;
        let status = Self::contract_status(&statuses, service_scope)?;
        self.remember_verified_status(ports, status.clone());
        Ok(status)
    }

    fn remember_verified_status(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        status: WindowsFirewallStatus,
    ) {
        let Ok(mut cache) = self.status_cache.lock() else {
            return;
        };
        if cache.as_ref().is_none_or(|cached| cached.ports != ports) {
            *cache = Some(DesktopFirewallStatusCache {
                ports,
                personal: Err("windows.firewall.status_unknown"),
                server: Err("windows.firewall.status_unknown"),
            });
        }
        let Some(cache) = cache.as_mut() else {
            return;
        };
        let shared_outbound = status.outbound.clone();
        match status.service_scope {
            WindowsFirewallServiceScope::PersonalDevice => cache.personal = Ok(status),
            WindowsFirewallServiceScope::Server => cache.server = Ok(status),
        }
        for cached in [&mut cache.personal, &mut cache.server]
            .into_iter()
            .flatten()
        {
            cached.outbound = shared_outbound.clone();
        }
    }

    pub fn inspect_changed_inbound_allow_rules(
        &self,
        old_ports: DesktopInterconnectFirewallPorts,
        new_ports: DesktopInterconnectFirewallPorts,
        personal_changed: bool,
        server_changed: bool,
    ) -> Result<DesktopFirewallPortMigrationSnapshot, &'static str> {
        self.inspect_changed_inbound_allow_rules_with(
            old_ports,
            new_ports,
            personal_changed,
            server_changed,
            |requests| self.query_statuses(requests),
        )
    }

    fn inspect_changed_inbound_allow_rules_with(
        &self,
        old_ports: DesktopInterconnectFirewallPorts,
        new_ports: DesktopInterconnectFirewallPorts,
        personal_changed: bool,
        server_changed: bool,
        query: impl FnOnce(
            &[FirewallRuleRequest],
        ) -> Result<
            Vec<yichen_platform_windows::FirewallRuleStatus>,
            yichen_platform_windows::WindowsFirewallError,
        >,
    ) -> Result<DesktopFirewallPortMigrationSnapshot, &'static str> {
        let _operation = self.lock_operation()?;
        let transitions = self.changed_inbound_request_pairs(
            old_ports,
            new_ports,
            personal_changed,
            server_changed,
        )?;
        if transitions.is_empty() {
            return Ok(DesktopFirewallPortMigrationSnapshot::default());
        }
        let requests = transitions
            .iter()
            .flat_map(|(_, old, new)| [old.clone(), new.clone()])
            .collect::<Vec<_>>();
        let statuses = query(&requests).map_err(map_query_error)?;
        if statuses.len() != requests.len() {
            return Err("windows.firewall.query_failed");
        }
        let mut snapshot = DesktopFirewallPortMigrationSnapshot::default();
        for ((scope, old, new), prior) in transitions.iter().zip(statuses.chunks_exact(2)) {
            if prior[0].scope != old.scope || prior[1].scope != new.scope {
                return Err("windows.firewall.query_failed");
            }
            let prior = DesktopFirewallRulePriorState {
                old_enabled: prior[0].enabled,
                new_enabled: prior[1].enabled,
            };
            match *scope {
                WindowsFirewallServiceScope::PersonalDevice if snapshot.personal.is_none() => {
                    snapshot.personal = Some(prior);
                }
                WindowsFirewallServiceScope::Server if snapshot.server.is_none() => {
                    snapshot.server = Some(prior);
                }
                _ => return Err("windows.firewall.query_failed"),
            }
        }
        Ok(snapshot)
    }

    pub fn migrate_changed_inbound_allow_rules(
        &self,
        old_ports: DesktopInterconnectFirewallPorts,
        new_ports: DesktopInterconnectFirewallPorts,
        personal_changed: bool,
        server_changed: bool,
        snapshot: DesktopFirewallPortMigrationSnapshot,
    ) -> Result<DesktopFirewallPortMigration, &'static str> {
        let _operation = self.lock_operation()?;
        let transitions = self.transitions_from_snapshot(
            old_ports,
            new_ports,
            personal_changed,
            server_changed,
            snapshot,
        )?;
        let mut applied = Vec::new();
        for transition in transitions {
            if let Err(error) = apply_transition(&self.manager, &transition) {
                let restored_current = restore_transition(&self.manager, &transition).is_ok();
                let restored_previous = restore_migrated_rules(&self.manager, &applied).is_ok();
                if !restored_current || !restored_previous {
                    return Err("windows.firewall.rollback_failed");
                }
                return Err(error);
            }
            applied.push(transition);
        }
        Ok(DesktopFirewallPortMigration {
            transitions: applied,
        })
    }

    pub fn rollback_port_migration(
        &self,
        migration: &DesktopFirewallPortMigration,
    ) -> Result<(), &'static str> {
        let _operation = self.lock_operation()?;
        restore_migrated_rules(&self.manager, &migration.transitions)
    }

    pub fn restore_changed_inbound_prior_states(
        &self,
        old_ports: DesktopInterconnectFirewallPorts,
        new_ports: DesktopInterconnectFirewallPorts,
        personal_changed: bool,
        server_changed: bool,
        snapshot: DesktopFirewallPortMigrationSnapshot,
    ) -> Result<(), &'static str> {
        let _operation = self.lock_operation()?;
        let transitions = self.transitions_from_snapshot(
            old_ports,
            new_ports,
            personal_changed,
            server_changed,
            snapshot,
        )?;
        restore_migrated_rules(&self.manager, &transitions)
    }

    fn changed_inbound_request_pairs(
        &self,
        old_ports: DesktopInterconnectFirewallPorts,
        new_ports: DesktopInterconnectFirewallPorts,
        personal_changed: bool,
        server_changed: bool,
    ) -> Result<
        Vec<(
            WindowsFirewallServiceScope,
            FirewallRuleRequest,
            FirewallRuleRequest,
        )>,
        &'static str,
    > {
        let mut pairs = Vec::new();
        for (changed, scope) in [
            (
                personal_changed,
                WindowsFirewallServiceScope::PersonalDevice,
            ),
            (server_changed, WindowsFirewallServiceScope::Server),
        ] {
            if !changed {
                continue;
            }
            let old = self.requests(FirewallDirection::Inbound, old_ports, scope)?;
            let new = self.requests(FirewallDirection::Inbound, new_ports, scope)?;
            pairs.push((scope, old[0].clone(), new[0].clone()));
        }
        Ok(pairs)
    }

    fn transitions_from_snapshot(
        &self,
        old_ports: DesktopInterconnectFirewallPorts,
        new_ports: DesktopInterconnectFirewallPorts,
        personal_changed: bool,
        server_changed: bool,
        snapshot: DesktopFirewallPortMigrationSnapshot,
    ) -> Result<Vec<DesktopFirewallRuleTransition>, &'static str> {
        if snapshot.personal.is_some() != personal_changed
            || snapshot.server.is_some() != server_changed
        {
            return Err("windows.firewall.migration_snapshot_invalid");
        }
        self.changed_inbound_request_pairs(old_ports, new_ports, personal_changed, server_changed)?
            .into_iter()
            .map(|(scope, old, new)| {
                let prior = match scope {
                    WindowsFirewallServiceScope::PersonalDevice => snapshot.personal,
                    WindowsFirewallServiceScope::Server => snapshot.server,
                }
                .ok_or("windows.firewall.migration_snapshot_invalid")?;
                Ok(DesktopFirewallRuleTransition { old, new, prior })
            })
            .collect()
    }

    fn requests(
        &self,
        direction: FirewallDirection,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
    ) -> Result<Vec<FirewallRuleRequest>, &'static str> {
        match direction {
            FirewallDirection::Inbound => {
                let (service, local_port) = match service_scope {
                    WindowsFirewallServiceScope::PersonalDevice => {
                        (InterconnectFirewallService::PersonalDevice, ports.personal)
                    }
                    WindowsFirewallServiceScope::Server => {
                        (InterconnectFirewallService::CircleServer, ports.server)
                    }
                };
                FirewallRuleRequest::inbound(service, self.executable_path.clone(), local_port)
                    .map_err(|_| "windows.firewall.rule_invalid")
                    .map(|request| vec![request])
            }
            FirewallDirection::Outbound => {
                FirewallRuleRequest::outbound(self.executable_path.clone())
                    .map_err(|_| "windows.firewall.rule_invalid")
                    .map(|request| vec![request])
            }
        }
    }

    fn all_requests(
        &self,
        ports: DesktopInterconnectFirewallPorts,
        service_scope: WindowsFirewallServiceScope,
    ) -> Result<Vec<FirewallRuleRequest>, &'static str> {
        [FirewallDirection::Inbound, FirewallDirection::Outbound]
            .into_iter()
            .map(|direction| self.requests(direction, ports, service_scope))
            .collect::<Result<Vec<_>, _>>()
            .map(|requests| requests.into_iter().flatten().collect())
    }

    fn startup_requests(
        &self,
        ports: DesktopInterconnectFirewallPorts,
    ) -> Result<Vec<FirewallRuleRequest>, &'static str> {
        let personal = self.requests(
            FirewallDirection::Inbound,
            ports,
            WindowsFirewallServiceScope::PersonalDevice,
        )?;
        let server = self.requests(
            FirewallDirection::Inbound,
            ports,
            WindowsFirewallServiceScope::Server,
        )?;
        let outbound = self.requests(
            FirewallDirection::Outbound,
            ports,
            WindowsFirewallServiceScope::PersonalDevice,
        )?;
        Ok(vec![
            personal[0].clone(),
            server[0].clone(),
            outbound[0].clone(),
        ])
    }

    fn lock_operation(&self) -> Result<MutexGuard<'_, ()>, &'static str> {
        let started = Instant::now();
        loop {
            match self.operation.try_lock() {
                Ok(operation) => return Ok(operation),
                Err(TryLockError::Poisoned(_)) => {
                    return Err("windows.firewall.operation_unavailable");
                }
                Err(TryLockError::WouldBlock) if started.elapsed() < OPERATION_LOCK_TIMEOUT => {
                    thread::sleep(OPERATION_LOCK_POLL_INTERVAL);
                }
                Err(TryLockError::WouldBlock) => return Err("windows.firewall.operation_busy"),
            }
        }
    }
}

fn restore_migrated_rules(
    manager: &WindowsFirewallRuleManager,
    migrated: &[DesktopFirewallRuleTransition],
) -> Result<(), &'static str> {
    let mut failed = false;
    for transition in migrated.iter().rev() {
        if restore_transition(manager, transition).is_err() {
            failed = true;
        }
    }
    if failed {
        Err("windows.firewall.rollback_failed")
    } else {
        Ok(())
    }
}

fn apply_transition(
    manager: &WindowsFirewallRuleManager,
    transition: &DesktopFirewallRuleTransition,
) -> Result<(), &'static str> {
    if !transition.prior.old_enabled {
        return Ok(());
    }
    set_rule_state_if_changed(manager, &transition.old, false)?;
    set_rule_state_if_changed(manager, &transition.new, true)
}

fn restore_transition(
    manager: &WindowsFirewallRuleManager,
    transition: &DesktopFirewallRuleTransition,
) -> Result<(), &'static str> {
    let mut failed = false;
    if set_rule_state_if_changed(manager, &transition.new, transition.prior.new_enabled).is_err() {
        failed = true;
    }
    if set_rule_state_if_changed(manager, &transition.old, transition.prior.old_enabled).is_err() {
        failed = true;
    }
    if failed {
        Err("windows.firewall.rollback_failed")
    } else {
        Ok(())
    }
}

fn set_rule_state_if_changed(
    manager: &WindowsFirewallRuleManager,
    request: &FirewallRuleRequest,
    enabled: bool,
) -> Result<(), &'static str> {
    let current = manager.status(request).map_err(map_query_error)?.enabled;
    if current == enabled {
        return Ok(());
    }
    manager
        .set_enabled(request, enabled)
        .map_err(map_apply_error)
        .map(drop)
}

fn map_query_error(error: yichen_platform_windows::WindowsFirewallError) -> &'static str {
    match error {
        yichen_platform_windows::WindowsFirewallError::PowerShellUnavailable => {
            "windows.firewall.powershell_unavailable"
        }
        yichen_platform_windows::WindowsFirewallError::QueryAccessDenied => {
            "windows.firewall.query_access_denied"
        }
        yichen_platform_windows::WindowsFirewallError::QueryCommandUnavailable => {
            "windows.firewall.query_command_unavailable"
        }
        yichen_platform_windows::WindowsFirewallError::TimedOut => "windows.firewall.query_timeout",
        _ => "windows.firewall.query_failed",
    }
}

fn map_apply_error(error: yichen_platform_windows::WindowsFirewallError) -> &'static str {
    match error {
        yichen_platform_windows::WindowsFirewallError::PowerShellUnavailable
        | yichen_platform_windows::WindowsFirewallError::QueryAccessDenied
        | yichen_platform_windows::WindowsFirewallError::QueryCommandUnavailable => {
            map_query_error(error)
        }
        yichen_platform_windows::WindowsFirewallError::ElevationDenied => {
            "windows.firewall.elevation_denied"
        }
        yichen_platform_windows::WindowsFirewallError::TimedOut => "windows.firewall.apply_timeout",
        _ => "windows.firewall.apply_failed",
    }
}

#[test]
fn firewall_query_dependency_and_access_errors_keep_specific_codes() {
    for (error, code) in [
        (
            WindowsFirewallError::PowerShellUnavailable,
            "windows.firewall.powershell_unavailable",
        ),
        (
            WindowsFirewallError::QueryAccessDenied,
            "windows.firewall.query_access_denied",
        ),
        (
            WindowsFirewallError::QueryCommandUnavailable,
            "windows.firewall.query_command_unavailable",
        ),
    ] {
        assert_eq!(map_query_error(error), code);
        assert_eq!(map_apply_error(error), code);
    }
}

pub fn status(
    identity: &DesktopIdentityState,
    state: &DesktopWindowsFirewallState,
    ports: DesktopInterconnectFirewallPorts,
    listen_scope: InterconnectListenScope,
    request: CommandEnvelope<WindowsFirewallStatusRequest>,
) -> Result<CommandResponseEnvelope<WindowsFirewallStatus>, &'static str> {
    let trace = validate_request(&request, WINDOWS_FIREWALL_STATUS_COMMAND)?;
    require_authentication(identity)?;
    if !listen_scope.is_all_interfaces() {
        return Err("windows.firewall.loopback_only");
    }
    let result = state.status(
        ports,
        request.payload.service_scope,
        request.payload.refresh,
    )?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn set_service_enabled(
    identity: &DesktopIdentityState,
    state: &DesktopWindowsFirewallState,
    ports: DesktopInterconnectFirewallPorts,
    listen_scope: InterconnectListenScope,
    request: CommandEnvelope<WindowsFirewallServiceEnabledSetRequest>,
) -> Result<CommandResponseEnvelope<WindowsFirewallStatus>, &'static str> {
    let trace = validate_request(&request, WINDOWS_FIREWALL_SERVICE_ENABLED_SET_COMMAND)?;
    require_authentication(identity)?;
    if !listen_scope.is_all_interfaces() {
        return Err("windows.firewall.loopback_only");
    }
    let result = state.set_service_enabled(
        request.payload.enabled,
        ports,
        request.payload.service_scope,
    )?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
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
) -> Result<yichen_contracts::TraceContext, &'static str> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbound_is_scoped_to_one_service_while_outbound_is_shared() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let ports = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("ports");
        let personal = state
            .requests(
                FirewallDirection::Inbound,
                ports,
                WindowsFirewallServiceScope::PersonalDevice,
            )
            .expect("personal inbound request");
        let server = state
            .requests(
                FirewallDirection::Inbound,
                ports,
                WindowsFirewallServiceScope::Server,
            )
            .expect("server inbound request");
        let outbound = state
            .requests(
                FirewallDirection::Outbound,
                ports,
                WindowsFirewallServiceScope::PersonalDevice,
            )
            .expect("outbound request");

        assert_eq!(personal.len(), 1);
        assert_eq!(server.len(), 1);
        assert_eq!(
            personal[0].scope,
            FirewallRuleScope::InboundLocalPort {
                service: InterconnectFirewallService::PersonalDevice,
                local_port: 39_001,
            }
        );
        assert_eq!(
            server[0].scope,
            FirewallRuleScope::InboundLocalPort {
                service: InterconnectFirewallService::CircleServer,
                local_port: 39_002,
            }
        );
        assert_eq!(outbound.len(), 1);
        assert_eq!(outbound[0].scope, FirewallRuleScope::OutboundAnyRemotePort);
    }

    #[test]
    fn outbound_request_does_not_change_with_local_listener_ports() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let first = state
            .requests(
                FirewallDirection::Outbound,
                DesktopInterconnectFirewallPorts::new(31_001, 31_002).expect("first ports"),
                WindowsFirewallServiceScope::PersonalDevice,
            )
            .expect("first outbound");
        let second = state
            .requests(
                FirewallDirection::Outbound,
                DesktopInterconnectFirewallPorts::new(41_001, 41_002).expect("second ports"),
                WindowsFirewallServiceScope::Server,
            )
            .expect("second outbound");
        assert_eq!(first, second);
    }

    #[test]
    fn listener_ports_must_be_distinct_and_nonzero() {
        assert!(DesktopInterconnectFirewallPorts::new(0, 39_002).is_err());
        assert!(DesktopInterconnectFirewallPorts::new(39_001, 39_001).is_err());
        assert!(DesktopInterconnectFirewallPorts::new(39_001, 39_002).is_ok());
    }

    #[test]
    fn port_migration_plan_keeps_personal_and_server_rules_separate() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let old = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("old ports");
        let new = DesktopInterconnectFirewallPorts::new(40_001, 40_002).expect("new ports");

        let personal = state
            .changed_inbound_request_pairs(old, new, true, false)
            .expect("personal migration");
        let server = state
            .changed_inbound_request_pairs(old, new, false, true)
            .expect("server migration");

        assert_eq!(personal.len(), 1);
        assert_eq!(server.len(), 1);
        assert!(matches!(
            personal[0].1.scope,
            FirewallRuleScope::InboundLocalPort {
                service: InterconnectFirewallService::PersonalDevice,
                local_port: 39_001
            }
        ));
        assert!(matches!(
            personal[0].2.scope,
            FirewallRuleScope::InboundLocalPort {
                service: InterconnectFirewallService::PersonalDevice,
                local_port: 40_001
            }
        ));
        assert!(matches!(
            server[0].1.scope,
            FirewallRuleScope::InboundLocalPort {
                service: InterconnectFirewallService::CircleServer,
                local_port: 39_002
            }
        ));
        assert!(matches!(
            server[0].2.scope,
            FirewallRuleScope::InboundLocalPort {
                service: InterconnectFirewallService::CircleServer,
                local_port: 40_002
            }
        ));
    }

    #[test]
    fn changed_rule_inspection_uses_one_ordered_batch_for_both_scopes() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let old = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("old ports");
        let new = DesktopInterconnectFirewallPorts::new(40_001, 40_002).expect("new ports");
        let calls = std::cell::Cell::new(0);

        let snapshot = state
            .inspect_changed_inbound_allow_rules_with(old, new, true, true, |requests| {
                calls.set(calls.get() + 1);
                assert_eq!(requests.len(), 4);
                assert!(matches!(
                    requests[0].scope,
                    FirewallRuleScope::InboundLocalPort {
                        service: InterconnectFirewallService::PersonalDevice,
                        local_port: 39_001,
                    }
                ));
                assert!(matches!(
                    requests[1].scope,
                    FirewallRuleScope::InboundLocalPort {
                        service: InterconnectFirewallService::PersonalDevice,
                        local_port: 40_001,
                    }
                ));
                assert!(matches!(
                    requests[2].scope,
                    FirewallRuleScope::InboundLocalPort {
                        service: InterconnectFirewallService::CircleServer,
                        local_port: 39_002,
                    }
                ));
                assert!(matches!(
                    requests[3].scope,
                    FirewallRuleScope::InboundLocalPort {
                        service: InterconnectFirewallService::CircleServer,
                        local_port: 40_002,
                    }
                ));
                Ok(requests
                    .iter()
                    .zip([true, false, false, true])
                    .map(|(request, enabled)| FirewallRuleStatus {
                        scope: request.scope,
                        enabled,
                    })
                    .collect())
            })
            .expect("batched snapshot");

        assert_eq!(calls.get(), 1);
        assert_eq!(
            snapshot,
            DesktopFirewallPortMigrationSnapshot {
                personal: Some(DesktopFirewallRulePriorState {
                    old_enabled: true,
                    new_enabled: false,
                }),
                server: Some(DesktopFirewallRulePriorState {
                    old_enabled: false,
                    new_enabled: true,
                }),
            }
        );
    }

    #[test]
    fn changed_rule_inspection_preserves_single_scope_and_empty_shapes() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let old = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("old ports");
        let new = DesktopInterconnectFirewallPorts::new(40_001, 40_002).expect("new ports");

        for (personal_changed, server_changed, expected_personal, expected_server) in
            [(true, false, true, false), (false, true, false, true)]
        {
            let calls = std::cell::Cell::new(0);
            let snapshot = state
                .inspect_changed_inbound_allow_rules_with(
                    old,
                    new,
                    personal_changed,
                    server_changed,
                    |requests| {
                        calls.set(calls.get() + 1);
                        assert_eq!(requests.len(), 2);
                        Ok(requests
                            .iter()
                            .zip([true, false])
                            .map(|(request, enabled)| FirewallRuleStatus {
                                scope: request.scope,
                                enabled,
                            })
                            .collect())
                    },
                )
                .expect("single-scope snapshot");
            assert_eq!(calls.get(), 1);
            assert_eq!(snapshot.personal.is_some(), expected_personal);
            assert_eq!(snapshot.server.is_some(), expected_server);
            let prior = snapshot
                .personal
                .or(snapshot.server)
                .expect("one prior state");
            assert_eq!(
                prior,
                DesktopFirewallRulePriorState {
                    old_enabled: true,
                    new_enabled: false,
                }
            );
        }

        let empty = state
            .inspect_changed_inbound_allow_rules_with(old, new, false, false, |_| {
                panic!("empty transition set must not query the platform")
            })
            .expect("empty snapshot");
        assert_eq!(empty, DesktopFirewallPortMigrationSnapshot::default());
    }

    #[test]
    fn changed_rule_inspection_rejects_incomplete_or_misaligned_batches() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let old = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("old ports");
        let new = DesktopInterconnectFirewallPorts::new(40_001, 40_002).expect("new ports");

        let incomplete =
            state.inspect_changed_inbound_allow_rules_with(old, new, true, true, |requests| {
                Ok(requests[..3]
                    .iter()
                    .map(|request| FirewallRuleStatus {
                        scope: request.scope,
                        enabled: false,
                    })
                    .collect())
            });
        assert_eq!(incomplete, Err("windows.firewall.query_failed"));

        let misaligned =
            state.inspect_changed_inbound_allow_rules_with(old, new, true, false, |requests| {
                Ok(vec![
                    FirewallRuleStatus {
                        scope: requests[1].scope,
                        enabled: true,
                    },
                    FirewallRuleStatus {
                        scope: requests[0].scope,
                        enabled: false,
                    },
                ])
            });
        assert_eq!(misaligned, Err("windows.firewall.query_failed"));
    }

    #[test]
    fn changed_rule_batch_errors_keep_the_existing_query_codes() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let old = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("old ports");
        let new = DesktopInterconnectFirewallPorts::new(40_001, 40_002).expect("new ports");

        let timeout = state.inspect_changed_inbound_allow_rules_with(old, new, true, false, |_| {
            Err(WindowsFirewallError::TimedOut)
        });
        assert_eq!(timeout, Err("windows.firewall.query_timeout"));
        let failed = state.inspect_changed_inbound_allow_rules_with(old, new, false, true, |_| {
            Err(WindowsFirewallError::QueryFailed)
        });
        assert_eq!(failed, Err("windows.firewall.query_failed"));
    }

    #[test]
    fn startup_snapshot_is_queried_once_and_reused_by_concurrent_pages() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let ports = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("ports");
        let queries = AtomicUsize::new(0);
        state
            .initialize_status_cache_with(ports, |requests| {
                queries.fetch_add(1, Ordering::SeqCst);
                assert_eq!(requests.len(), 3);
                Ok(statuses_with_enabled(requests, &[true, false, true]))
            })
            .expect("startup snapshot");

        std::thread::scope(|scope| {
            let personal = scope
                .spawn(|| state.status(ports, WindowsFirewallServiceScope::PersonalDevice, false));
            let server =
                scope.spawn(|| state.status(ports, WindowsFirewallServiceScope::Server, false));
            assert!(
                personal
                    .join()
                    .expect("personal page")
                    .expect("personal")
                    .inbound
                    .enabled
            );
            assert!(
                !server
                    .join()
                    .expect("server page")
                    .expect("server")
                    .inbound
                    .enabled
            );
        });
        assert_eq!(queries.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_manual_refresh_requeries_and_replaces_the_selected_snapshot() {
        use std::cell::Cell;

        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let ports = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("ports");
        let queries = Cell::new(0);
        state
            .initialize_status_cache_with(ports, |requests| {
                queries.set(queries.get() + 1);
                Ok(statuses_with_enabled(requests, &[false, false, false]))
            })
            .expect("startup snapshot");

        let cached = state
            .status(ports, WindowsFirewallServiceScope::Server, false)
            .expect("cached status");
        assert!(!cached.inbound.enabled);
        assert_eq!(queries.get(), 1);

        let refreshed = state
            .refresh_status_with(ports, WindowsFirewallServiceScope::Server, |requests| {
                queries.set(queries.get() + 1);
                Ok(statuses_with_enabled(requests, &[true, true]))
            })
            .expect("manual refresh");
        assert!(refreshed.inbound.enabled);
        assert!(
            state
                .status(ports, WindowsFirewallServiceScope::Server, false)
                .expect("updated cache")
                .inbound
                .enabled
        );
        assert_eq!(queries.get(), 2);
    }

    #[test]
    fn changed_ports_are_unknown_until_manually_refreshed() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let original = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("ports");
        state
            .initialize_status_cache_with(original, |requests| {
                Ok(statuses_with_enabled(requests, &[true, true, true]))
            })
            .expect("startup snapshot");
        let changed = DesktopInterconnectFirewallPorts::new(40_001, 39_002).expect("changed");

        assert_eq!(
            state.status(changed, WindowsFirewallServiceScope::PersonalDevice, false,),
            Err("windows.firewall.status_unknown")
        );
    }

    #[test]
    fn startup_query_errors_remain_unknown_instead_of_becoming_disabled_rules() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let ports = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("ports");
        state
            .initialize_status_cache_with(ports, |_| Err(WindowsFirewallError::TimedOut))
            .expect("failed query is cached as an error");

        assert_eq!(
            state.status(ports, WindowsFirewallServiceScope::Server, false),
            Err("windows.firewall.query_timeout")
        );
    }

    #[test]
    fn failed_firewall_refresh_replaces_stale_success_with_the_query_error() {
        let state = DesktopWindowsFirewallState::new().expect("firewall state");
        let ports = DesktopInterconnectFirewallPorts::new(39_001, 39_002).expect("ports");
        state
            .initialize_status_cache_with(ports, |requests| {
                Ok(statuses_with_enabled(requests, &[true, true, true]))
            })
            .expect("startup snapshot");
        assert_eq!(
            state.refresh_status_with(ports, WindowsFirewallServiceScope::Server, |_| {
                Err(WindowsFirewallError::PowerShellUnavailable)
            }),
            Err("windows.firewall.powershell_unavailable"),
        );
        assert_eq!(
            state.status(ports, WindowsFirewallServiceScope::Server, false),
            Err("windows.firewall.powershell_unavailable"),
        );
        assert!(
            state
                .status(ports, WindowsFirewallServiceScope::PersonalDevice, false)
                .expect("other scope is unchanged")
                .inbound
                .enabled
        );
    }

    fn statuses_with_enabled(
        requests: &[FirewallRuleRequest],
        enabled: &[bool],
    ) -> Vec<FirewallRuleStatus> {
        assert_eq!(requests.len(), enabled.len());
        requests
            .iter()
            .zip(enabled)
            .map(|(request, enabled)| FirewallRuleStatus {
                scope: request.scope,
                enabled: *enabled,
            })
            .collect()
    }
}
