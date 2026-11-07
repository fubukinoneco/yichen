//! Spawns the bundled PostgreSQL server process.
//!
//! The official Windows PostgreSQL binaries refuse to run the server when the
//! launching process has administrative rights. Windows Server sessions often
//! run the whole desktop with an elevated Administrator token, so this crate
//! derives a PostgreSQL-compatible restricted token (Administrators and Power
//! Users disabled, server privileges reduced) and launches the server with it
//! whenever the current process belongs to either privileged group. Official
//! PostgreSQL frontend tools keep their own upstream self-restriction logic;
//! the bundled runtime stays untouched.

#[cfg(windows)]
mod acl;
mod child;
#[cfg(all(windows, feature = "process-times-diagnostics"))]
mod process_times;
#[cfg(windows)]
mod restricted;
#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
mod tcp_table;

pub use child::Child;
#[cfg(all(windows, feature = "process-times-diagnostics"))]
pub use process_times::ProcessTimesHandle;
#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
pub use tcp_table::{
    TcpDiagnosticContext, TcpEndpoint, TcpRawEndpoint, TcpSocketAcceptConnObservation,
    TcpSocketDiagnosticObservation, TcpSocketDiagnosticUnknown, TcpSocketInfoObservation,
    TcpTableComparison, TcpTable2Observation,
    compare_tcp_tables_for_process_or_port, observe_tcp_endpoints_for_process_or_port,
    compare_tcp_tables_with_buffer_canary,
    read_current_tcp_diagnostic_context, read_owned_tcp_socket_diagnostic,
    observe_tcp_table2_for_process_or_port,
};

#[cfg(all(test, windows))]
static SPAWN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, windows))]
fn lock_spawn_tests() -> std::sync::MutexGuard<'static, ()> {
    SPAWN_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Adds an explicit, inheritable full-control ACE for the current account to a
/// newly created PostgreSQL cluster staging directory while preserving its
/// existing DACL entries.
pub fn prepare_cluster_directory(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        acl::grant_current_user_access(path, acl::PathAccess::ClusterDirectory)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Adds an explicit read ACE for the current account to a newly created
/// initdb password file while preserving its existing DACL entries.
pub fn prepare_password_file(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        acl::grant_current_user_access(path, acl::PathAccess::PasswordFile)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Spawns the PostgreSQL server process described by `command`.
///
/// On Windows, when the current process belongs to Administrators or Power
/// Users, the child is created with the restricted-token policy used by
/// PostgreSQL's `pg_ctl`; otherwise (and on all other platforms) the regular
/// `Command` spawn path is used.
pub fn spawn(command: &mut std::process::Command) -> std::io::Result<Child> {
    #[cfg(windows)]
    {
        if restricted::process_requires_restricted_token()? {
            return restricted::spawn_with_restricted_token(command);
        }
    }
    Ok(Child::from_std(command.spawn()?))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn spawn_handles_elevated_and_regular_paths() {
        let _spawn_lock = lock_spawn_tests();
        let mut command = std::process::Command::new("cmd.exe");
        command.arg("/C").arg("exit 0");
        let mut child = spawn(&mut command).expect("spawn cmd.exe");
        let status = child.wait().expect("wait for cmd.exe");
        assert!(status.success());
    }

    #[test]
    fn restricted_spawn_actually_removes_admin_rights() {
        let _spawn_lock = lock_spawn_tests();
        if !restricted::process_requires_restricted_token().unwrap_or(false) {
            return;
        }
        // `net session` requires elevation; under the restricted token the
        // child must fail, proving the Administrators group is not enabled.
        let mut command = std::process::Command::new("cmd.exe");
        command.arg("/C").arg("net session");
        let mut child = spawn(&mut command).expect("spawn cmd.exe");
        let status = child.wait().expect("wait for cmd.exe");
        assert!(
            !status.success(),
            "restricted child must not retain admin rights"
        );
    }
}
