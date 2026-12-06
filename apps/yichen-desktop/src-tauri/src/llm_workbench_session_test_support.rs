use super::NativeWorkbenchSession;
use crate::auth::AuthenticatedInterconnectScope;
use std::path::PathBuf;
use yichen_contracts::{SIDECAR_PROTOCOL_VERSION, SidecarHelloAccepted, SidecarOutboundFrame};
use yichen_managed_sidecar::{ManagedSidecarConfig, ManagedSidecarManager, ManagedSidecarProfile, ManagedSidecarRuntimeWitness};
use yichen_runtime::{ProcessPhase, StopReason};

/// A real managed OS child with only the authentication/health fixture wire.
/// It proves lifetime/owner fencing, not Workbench AI or model execution.
pub(crate) struct NativeSessionFixture {
    manager: ManagedSidecarManager,
    scope: AuthenticatedInterconnectScope,
    manager_id: String,
    root: PathBuf,
    boundary: PathBuf,
}

impl NativeSessionFixture {
    pub(crate) fn start(scope: &AuthenticatedInterconnectScope) -> Self {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        let boundary = workspace.join(".validation/native-session-fixtures");
        let root = boundary.join(crate::ipc::random_hex(12).unwrap());
        let runtime = root.join("runtime");
        let resources = runtime.join("_internal");
        std::fs::create_dir_all(&resources).unwrap();
        let accepted = serde_json::to_string(&SidecarOutboundFrame::HelloAccepted(
            SidecarHelloAccepted::current(),
        ))
        .unwrap();
        let script = format!(
            r#"$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $frame = $line | ConvertFrom-Json
  if ($frame.type -eq 'hello') {{
    if ($frame.session_token -ne $env:YICHEN_NATIVE_SESSION_FIXTURE_TOKEN) {{ exit 23 }}
    [Console]::Out.WriteLine('{accepted}')
  }} elseif ($frame.type -eq 'request') {{
    $reply = @{{ type='result'; protocol_version={SIDECAR_PROTOCOL_VERSION}; request_id=$frame.request_id; sequence=1; payload=@{{ status='ready'; protocol='fixture.native-session.v1' }} }}
    [Console]::Out.WriteLine(($reply | ConvertTo-Json -Compress))
  }} elseif ($frame.type -eq 'shutdown') {{ break }}
}}
"#
        );
        std::fs::write(runtime.join("fixture.ps1"), script).unwrap();
        let executable = runtime.join("fixture.cmd");
        std::fs::write(&executable, "@echo off\r\npwsh.exe -NoLogo -NoProfile -NonInteractive -File \"%~dp0fixture.ps1\"\r\n").unwrap();
        let profile = ManagedSidecarProfile::new(
            "fixture.native.session",
            "YICHEN_NATIVE_SESSION_FIXTURE_TOKEN",
            "fixture.native-session.v1",
            "fixture.native.session",
        )
        .unwrap();
        let config =
            ManagedSidecarConfig::new(profile, executable, resources, root.join("data")).unwrap();
        let mut manager = ManagedSidecarManager::new(config).unwrap();
        manager
            .start()
            .expect("real authenticated managed fixture child");
        assert!(manager.worker_generation_witness().is_current());
        Self {
            manager,
            scope: scope.clone(),
            manager_id: crate::ipc::random_hex(12).unwrap(),
            root,
            boundary,
        }
    }

    pub(crate) fn session(&self) -> NativeWorkbenchSession {
        let witness = self.manager.worker_generation_witness();
        assert!(
            witness.is_current(),
            "fixture does not manufacture a current session"
        );
        NativeWorkbenchSession::from_active(
            &self.scope,
            format!("{}:{}", self.manager_id, witness.worker_generation()),
            witness,
        )
    }

    pub(crate) fn running_worker(&self) -> ManagedSidecarRuntimeWitness {
        assert_eq!(self.manager.snapshot().phase, ProcessPhase::Running);
        self.manager.worker_generation_witness()
    }

    pub(crate) fn stop(&mut self) {
        self.manager
            .stop(StopReason::UserRequest)
            .expect("actual child stopped/reaped");
    }

    pub(crate) fn restart(&mut self) {
        self.manager
            .restart(StopReason::UserRequest)
            .expect("actual native generation change");
    }
}

impl Drop for NativeSessionFixture {
    fn drop(&mut self) {
        let _ = self.manager.stop(StopReason::ApplicationShutdown);
        if let (Ok(root), Ok(boundary)) = (self.root.canonicalize(), self.boundary.canonicalize()) {
            if root != boundary && root.starts_with(&boundary) {
                let _ = std::fs::remove_dir_all(root);
            }
        }
    }
}
