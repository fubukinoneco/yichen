import asyncio
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import subprocess
from threading import Barrier
from types import SimpleNamespace
import sys
import tomllib

import pytest

from core.shared import windows_mxc as mxc
from core.shared import windows_mxc_installation as catalog
from core.shared.windows_mxc_installation import default_command_workspace_root


class Peer:
    def __init__(self, fate):
        self.fate = fate
        self.stdout = asyncio.StreamReader()
        self.stdin = self
        self.returncode = None
        self.sent = []
        self.closed = asyncio.Event()
        self.dispatched = asyncio.Event()

    def _reply(self, request_id, value):
        self.stdout.feed_data(json.dumps({"id": request_id, "result": value}).encode() + b"\n")

    def write(self, frame):
        message = json.loads(frame)
        self.sent.append(message)
        if message["method"] == "initialize":
            self._reply(message["id"], {"userAgent": "fixture"})
        elif message["method"] == "windowsSandbox/readiness":
            self._reply(message["id"], {"status": "notConfigured" if self.fate == "unsupported" else "ready"})
        elif message["method"] == "command/exec":
            self.dispatched.set()
            if self.fate == "disconnect":
                self.close()
            elif self.fate == "success":
                self._reply(message["id"], {"exitCode": 19, "stdout": "abc", "stderr": "def"})
        elif message["method"] == "command/exec/terminate":
            self._reply(message["id"], {})
            if self.fate == "terminate":
                self._reply(3, {"exitCode": 137, "stdout": "", "stderr": ""})

    async def drain(self):
        pass

    def close(self):
        if self.returncode is None:
            self.stdout.feed_eof()
            self.returncode = 0
            self.closed.set()

    def kill(self):
        self.close()

    async def wait(self):
        await self.closed.wait()


@pytest.fixture
def runtime(tmp_path, monkeypatch):
    if os.name != "nt":
        pytest.skip("Windows MXC transport")
    roots = {name: tmp_path / name for name in ("app", "workspace", "data", "system")}
    for root in roots.values():
        root.mkdir()
    subdir = roots["workspace"] / "subdirectory"
    subdir.mkdir()
    executable = roots["app"] / "fixture-app-server.exe"
    executable.touch()
    backend = mxc.WindowsMxc(executable, system_directory=roots["system"], state_parent=roots["data"])
    scope = mxc.MxcScope(roots["workspace"], subdir, "write", (roots["data"],))
    argv = [str(roots["system"] / "test-command.exe")]
    peers, configs, appdata = [], [], []

    def run(fate, *, timeout_ms=2000, cancellation=None, current=lambda: None, effect_scope=scope):
        before = len(peers)
        async def spawn(cwd, state, scratch, runtime_appdata):
            assert cwd == scope.workspace and state.parent == roots["data"]
            assert scratch.is_dir() and scratch.parent == state
            assert runtime_appdata.is_dir() and runtime_appdata.parent == state and runtime_appdata != scratch
            configs.append(tomllib.loads((state / "config.toml").read_text(encoding="utf-8")))
            appdata.append(runtime_appdata)
            peers.append(Peer(fate))
            return peers[-1]

        monkeypatch.setattr(backend, "_spawn", spawn)
        return asyncio.run(backend.execute(effect_scope, argv,
            timeout_ms=timeout_ms, output_limit=5, assert_current=current,
            is_cancelled=(lambda: len(peers) > before and cancellation()) if cancellation else (lambda: False)))

    return SimpleNamespace(run=run, scope=scope, roots=roots, peers=peers, configs=configs, appdata=appdata, backend=backend, argv=argv)


def commands(peer):
    return [item for item in peer.sent if item["method"] == "command/exec"]


def test_pinned_profile_keeps_project_root_with_nested_cwd_and_combined_output_budget(runtime):
    result = runtime.run("success")
    assert (result.status, result.exit_code, result.stdout, result.stderr, result.output_limited) == ("exited", 19, "abc", "de", True)
    params = commands(runtime.peers[0])[0]["params"]
    assert params["cwd"] == str(runtime.scope.cwd)
    assert params["permissionProfile"] == "yichen-command"
    config = runtime.configs[0]
    profile = config["permissions"]["yichen-command"]
    assert profile["extends"] == ":workspace"
    assert profile["workspace_roots"] == {str(runtime.scope.workspace): True}
    assert profile["filesystem"][str(runtime.roots["data"])] == "deny"
    assert profile["filesystem"][":tmpdir"] == "deny"
    assert profile["filesystem"][str(runtime.appdata[0])] == "write"
    assert config["projects"][str(runtime.scope.cwd)]["trust_level"] == "untrusted"
    assert list(runtime.roots["data"].iterdir()) == []


def test_unsupported_and_revoked_are_no_effect(runtime):
    with pytest.raises(mxc.MxcNotStarted, match="not_ready"):
        runtime.run("unsupported")
    assert commands(runtime.peers[-1]) == []

    def revoked():
        raise mxc.MxcNotStarted("owner_revoked")

    with pytest.raises(mxc.MxcNotStarted, match="owner_revoked"):
        runtime.run("success", current=revoked)
    assert commands(runtime.peers[-1]) == []


def test_disconnect_after_dispatch_is_not_replayed_and_next_worker_can_run(runtime):
    with pytest.raises(mxc.MxcResultUnknown):
        runtime.run("disconnect")
    first = runtime.peers[-1]
    assert len(commands(first)) == 1 and first.closed.is_set()
    runtime.run("success")
    assert len(commands(runtime.peers[-1])) == 1
    assert commands(first)[0]["params"]["processId"] != commands(runtime.peers[-1])[0]["params"]["processId"]


def test_cancel_requires_original_terminal_not_ack(runtime, monkeypatch):
    monkeypatch.setattr(mxc, "_STOP_SECONDS", 0.1)
    def cancelled():
        return bool(runtime.peers and commands(runtime.peers[-1]))

    with pytest.raises(mxc.MxcResultUnknown):
        runtime.run("ack_only", cancellation=cancelled)
    assert runtime.peers[-1].closed.is_set()
    result = runtime.run("terminate", cancellation=cancelled)
    assert result.status == "cancelled" and result.exit_code == 137
    assert len(commands(runtime.peers[-1])) == 1


def test_concurrent_commands_share_only_approved_workspace_not_transport_or_host_temp(runtime, monkeypatch):
    async def exercise():
        ready = asyncio.Event()
        cancelled = asyncio.Event()
        peers = []
        states = []

        async def spawn(cwd, state, scratch, runtime_appdata):
            assert cwd == runtime.scope.workspace
            assert scratch.parent == runtime_appdata.parent == state and state.parent == runtime.roots["data"]
            states.append((state, scratch, runtime_appdata))
            peer = Peer("terminate" if not peers else "success")
            peers.append(peer)
            ready.set()
            return peer

        monkeypatch.setattr(runtime.backend, "_spawn", spawn)

        def execute(is_cancelled):
            return runtime.backend.execute(runtime.scope, runtime.argv, timeout_ms=3000, output_limit=5,
                                           assert_current=lambda: None, is_cancelled=is_cancelled)

        running = asyncio.create_task(execute(cancelled.is_set))
        await asyncio.wait_for(ready.wait(), 2)
        await asyncio.wait_for(peers[0].dispatched.wait(), 2)
        try:
            other = await execute(lambda: False)
            assert other.status == "exited" and other.exit_code == 19
            assert not running.done() and not peers[0].closed.is_set()
            assert all(item.is_dir() for item in states[0])
            assert not any(item.exists() for item in states[1])
            assert not set(states[0]) & set(states[1])
            left, right = (commands(item)[0]["params"]["processId"] for item in peers)
            assert left != right
        finally:
            cancelled.set()
            assert (await running).status == "cancelled"
        assert list(runtime.roots["data"].iterdir()) == []
        assert all(peer.closed.is_set() for peer in peers)
        assert not any(frame["method"] == "command/exec/terminate" for frame in peers[1].sent)

    asyncio.run(exercise())


def test_deadline_requests_stop_and_only_releases_on_terminal(runtime):
    result = runtime.run("terminate", timeout_ms=10)
    assert result.status == "timed_out"
    assert result.exit_code == 137
    assert [item["method"] for item in runtime.peers[-1].sent].count("command/exec/terminate") == 1


def test_private_ancestor_never_becomes_a_workspace(runtime):
    protected = runtime.roots["workspace"].parent
    scope = mxc.MxcScope(runtime.scope.workspace, runtime.scope.cwd, "write", (protected,))
    with pytest.raises(mxc.MxcNotStarted, match="conflicts_with_protected"):
        runtime.run("success", effect_scope=scope)
    assert not runtime.peers


def test_default_root_is_external_stable_and_not_materialized(tmp_path):
    local, data, program = (tmp_path / name for name in ("local", "data", "program"))
    for root in (local, data, program):
        root.mkdir()
    root = default_command_workspace_root(local_appdata=local, data_root=data, protected=(data, program))
    assert root.parent == local / "YichenCommandWorkspaces"
    assert root == default_command_workspace_root(local_appdata=local, data_root=data, protected=(data, program))
    assert not root.exists()
    with pytest.raises(mxc.MxcNotStarted, match="conflicts_with_protected"):
        default_command_workspace_root(local_appdata=local, data_root=data, protected=(local,))


@pytest.fixture
def runtime_hosts(tmp_path, monkeypatch):
    if os.name != "nt":
        pytest.skip("Windows runtime directory pin")
    data, local, system, source, project = (tmp_path / part for part in ("data", "local", "sys", "bin", "project"))
    for parent in (data, local, system, source, project):
        parent.mkdir()
    monkeypatch.setattr(catalog, "windows_system_directory", lambda: system)
    monkeypatch.setattr(catalog, "windows_local_appdata", lambda: local)
    monkeypatch.setattr(catalog.tempfile, "tempdir", str(tmp_path))

    @contextmanager
    def pinned_executable():
        yield source / catalog.MXC_EXECUTABLE

    installation = SimpleNamespace(slot=source / "runtime" / "slot", verified_executable=pinned_executable)
    owners = {}
    for role in ("beichen", "llm-workbench"):
        sidecar = data / "sidecars" / role / ("e" * 64)
        sidecar.mkdir(parents=True)
        owners[role] = catalog.MxcHost(installation, sidecar, role)
    with pytest.raises(mxc.MxcNotStarted, match="owner_unverified"):
        catalog.MxcHost(installation, data, "renderer-selected-owner")
    return data, project, owners


def test_host_creates_separate_short_runtime_parents_concurrently(runtime_hosts, monkeypatch):
    data, project, hosts = runtime_hosts
    original_scope = mxc.MxcScope(project, project, "write", ())
    barrier = Barrier(2, timeout=5)

    async def execute(worker, scope, argv, **arguments):
        assert worker.state_parent.is_dir()
        assert scope.protected_roots == (data,)
        assert scope.workspace == original_scope.workspace and scope.cwd == original_scope.cwd
        with pytest.raises(OSError):
            worker.state_parent.rename(worker.state_parent.with_name("unowned"))
        barrier.wait()
        return worker.state_parent

    monkeypatch.setattr(mxc.WindowsMxc, "execute", execute)
    assert not (data / "mx").exists() and not hosts["beichen"].workspace_root.exists()
    with ThreadPoolExecutor(max_workers=2) as threads:
        pending = [threads.submit(host.run, original_scope, ()) for host in hosts.values()]
        assert {job.result() for job in pending} == {data / "mx" / "b", data / "mx" / "w"}
    assert hosts["beichen"].workspace_root == hosts["llm-workbench"].workspace_root
    assert not hosts["beichen"].workspace_root.exists()


def test_probe_only_creates_its_owner_parent(runtime_hosts, monkeypatch):
    data, _, hosts = runtime_hosts

    async def execute(worker, scope, argv, **arguments):
        assert worker.state_parent == data / "mx" / "w"
        assert scope.workspace.parent == data.parent and scope.workspace.name.startswith("mxp-")
        assert scope.access == "read" and scope.protected_roots == (data,)
        assert argv[1:] == ("/d", "/c", "echo", "MXC_READY")
        return mxc.MxcResult("exited", 0, "MXC_READY", "", 0.1)

    monkeypatch.setattr(mxc.WindowsMxc, "execute", execute)
    hosts["llm-workbench"].probe(())
    assert (data / "mx" / "w").is_dir() and not (data / "mx" / "b").exists()
    assert not hosts["llm-workbench"].workspace_root.exists()


def test_redirected_runtime_parent_is_refused_before_spawn(runtime_hosts, monkeypatch):
    data, project, hosts = runtime_hosts
    destination = data.parent / "not-runtime"
    destination.mkdir()
    redirect = data / "mx"
    created = subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(redirect), str(destination)],
        capture_output=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW)
    if created.returncode != 0:
        pytest.skip("Windows junction creation is unavailable")
    monkeypatch.setattr(mxc.WindowsMxc, "execute", lambda *args, **kw: pytest.fail("redirected runtime started"))
    try:
        with pytest.raises(OSError, match="reparse point"):
            hosts["beichen"].run(mxc.MxcScope(project, project, "read", ()), ())
        assert not list(destination.iterdir())
    finally:
        redirect.rmdir()


def test_new_workbench_default_uses_original_grant_and_does_not_move_legacy_directory(tmp_path):
    from core.conversation_framework.contracts import FrameworkActor
    from core.conversation_framework.directory_grants import ProjectDirectoryAuthority

    grants = tmp_path / "data" / "project_directories"
    external = tmp_path / "separate" / "workbench"
    actor = FrameworkActor(subject_id="fixture", workspace_id="workspace-a", core_admin=True)
    old = ProjectDirectoryAuthority(grants, native_select=lambda: None)
    try:
        old_grant = old.create_internal(actor, "a" * 32)
        previous = old.grant_identity(actor, old_grant.grant_ref)
    finally:
        old.close()
    current = ProjectDirectoryAuthority(grants, native_select=lambda: None, managed_workspace_parent=external)
    try:
        assert not external.exists()
        assert current.create_internal(actor, "a" * 32) == old_grant
        assert current.grant_identity(actor, old_grant.grant_ref) == previous
        new_grant = current.create_internal(actor, "b" * 32)
        assert current.resolve_grant(actor, new_grant.grant_ref).is_relative_to(external)
        assert current.resolve_grant(actor, old_grant.grant_ref) == previous[0]
    finally:
        current.close()


def test_installed_beichen_with_missing_backend_never_calls_ordinary_runner(tmp_path, monkeypatch):
    from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
    from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
    from core.beichen_hub.errors import HubRuntimeError

    provider = EngineeringCapabilityProvider(config=EngineeringConfig(), project_root=str(tmp_path),
        workspace_root=str(tmp_path), native_command_runtime=(None, ()))
    monkeypatch.setattr(provider.runner, "run", lambda *args, **kwargs: pytest.fail("ordinary process fallback"))
    with pytest.raises(HubRuntimeError) as raised:
        provider.commands.run("git_status", {}, None)
    assert raised.value.details["disposition"] == "no_effect"


def test_beichen_paths_and_sandbox_share_a_host_owned_cwd(tmp_path, monkeypatch):
    from core.beichen_hub.capabilities.engineering import mxc_profiles
    from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
    from core.beichen_hub.contracts import ControlMode

    private = tmp_path / "product-data"
    private.mkdir()
    shared = tmp_path / "external-defaults"
    captures = []

    def sandbox(scope, argv, **options):
        options["assert_current"]()
        captures.append((scope, argv, options["environment"]))
        return mxc.MxcResult("exited", 0, "", "", 0.1)

    host = SimpleNamespace(workspace_root=shared, app_data=private, system=tmp_path / "System32",
        installation=SimpleNamespace(slot=tmp_path / "program" / "runtime" / "windows-command-sandbox"), run=sandbox)
    monkeypatch.setattr(mxc_profiles.MxcHost, "discover", lambda *_: host)
    monkeypatch.setattr(mxc_profiles._ProfileRunner, "check_executable", lambda _: None)
    service = mxc_profiles.MxcProfileService(EngineeringConfig(), data_root=private,
        resource_root=None, protected_roots=(), test_profiles=False)
    context = SimpleNamespace(begin_effect=lambda: None, is_cancelled=lambda: False, control_mode=ControlMode.PROJECT)
    service.run("git_diff", {"paths": ["file.txt"]}, context)
    [(scope, argv, env)] = captures
    assert scope.cwd == scope.workspace and scope.workspace.is_relative_to(shared / "beichen")
    assert private in scope.protected_roots and shared / "workbench" in scope.protected_roots
    assert scope.access == "read" and argv[1:3] == ("--no-pager", "diff") and argv[-2:] == ("--", "file.txt")
    service.run("git_status", {}, context, authorize_workspace_write=lambda: True)
    write_scope, _, env = captures[-1]
    assert write_scope.workspace == scope.workspace and write_scope.access == "write"
    assert env["GIT_OPTIONAL_LOCKS"] == "0" and env["GIT_CONFIG_VALUE_0"] == "false"
    allowed = iter((True, False))
    with pytest.raises(mxc_profiles.HubRuntimeError) as revoked:
        service.run("git_status", {}, context, authorize_workspace_write=lambda: next(allowed))
    assert revoked.value.details["reason"] == "sandbox_workspace_write_revoked"
    assert len(captures) == 2


@pytest.mark.skipif(os.name != "nt", reason="Windows packaged executable pin")
def test_catalog_pins_reviewed_file_and_rejects_adjacent_dll(tmp_path, monkeypatch):
    from core.shared import windows_mxc_installation as catalog

    runtime = tmp_path / "program" / "runtime"
    wb = runtime / "llm-workbench-sidecar" / "_internal"
    beichen = runtime / "beichen-sidecar" / "_internal"
    slot = runtime / "windows-command-sandbox"
    for directory in (wb, beichen, slot):
        directory.mkdir(parents=True)
    binary = slot / catalog.MXC_EXECUTABLE
    sample = b"synthetic, never executed"
    binary.write_bytes(sample)
    verified_hash = hashlib.sha256(sample).hexdigest()
    (slot / "manifest.json").write_text(json.dumps({"protocol": catalog.MXC_PROTOCOL,
        "codex_commit": catalog.MXC_SOURCE, "executable": catalog.MXC_EXECUTABLE,
        "sha256": verified_hash}), encoding="ascii")
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(catalog, "platform_eligible", lambda: True)
    monkeypatch.setattr(catalog, "_REVIEWED_MXC_EXECUTABLES", frozenset({verified_hash}))
    assert catalog.load_packaged_mxc(wb).slot == catalog.load_packaged_mxc(beichen).slot == slot
    helper = catalog.load_packaged_mxc(wb)
    with helper.verified_executable() as pinned:
        assert pinned == binary
    (slot / "ambient.dll").touch()
    with pytest.raises(mxc.MxcNotStarted, match="artifact_unverified"), helper.verified_executable():
        pytest.fail("an unrelated DLL was admitted next to the executable")
