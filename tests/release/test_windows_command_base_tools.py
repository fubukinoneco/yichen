from __future__ import annotations

from contextlib import contextmanager, nullcontext
import hashlib
import io
import json
import os
from pathlib import Path
from types import SimpleNamespace
import zipfile

import pytest

from core.shared import windows_command_tools as tools
from core.shared import windows_mxc as mxc
from core.shared import windows_mxc_installation as install
from tools.release import windows_command_sandbox_assets as assets
from tools.release.release_source_inputs import ROOT, selected


def archive_bytes(extra=None):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w", zipfile.ZIP_DEFLATED) as archive:
        for name in sorted(tools._PYTHON_REQUIRED):
            archive.writestr(name, f"inert fixture: {name}")
        if extra is not None:
            archive.writestr(extra, "unsafe extra")
    return stream.getvalue()


def java_archive_bytes(extra=None, missing=None):
    stream = io.BytesIO()
    prefix = f"jdk-{tools.JAVA_VERSION}"
    with zipfile.ZipFile(stream, "w", zipfile.ZIP_DEFLATED) as archive:
        for name in sorted(tools._JAVA_REQUIRED - {missing}):
            archive.writestr(f"{prefix}/{name}", f"inert fixture: {name}")
        if extra is not None:
            archive.writestr(f"{prefix}/{extra}", "unsafe extra")
    return stream.getvalue()


def lock(raw):
    return tools.FileLock(len(raw), hashlib.sha256(raw).hexdigest())


@pytest.fixture
def bundle(tmp_path, monkeypatch):
    repository = tmp_path / "repo"
    program = repository / "build" / "fixture"
    sandbox = program / assets.SLOT
    sandbox.mkdir(parents=True)
    (sandbox / assets.EXE).write_bytes(b"inert App Server fixture")
    node = program / tools.NODE_SLOT
    node.mkdir(parents=True)
    node_files = {"node.exe": b"inert node fixture", "LICENSE": b"fixture notices"}
    for name, raw in node_files.items():
        (node / name).write_bytes(raw)
    monkeypatch.setattr(tools, "NODE_LOCKS", {name: lock(raw) for name, raw in node_files.items()})
    source = repository / tools.PYTHON_NAME
    raw = archive_bytes()
    source.write_bytes(raw)
    monkeypatch.setattr(tools, "PYTHON_LOCK", lock(raw))
    pin = {"schema_version": 1, "platform": "windows-x86_64", "version": tools.PYTHON_VERSION,
           "archive_url": tools.PYTHON_URL, "archive": assets.byte_lock(f"{tools.TOOLS_SLOT}/{source.name}", raw)}
    path = repository / assets.TOOLS_PIN
    path.parent.mkdir()
    path.write_text(json.dumps(pin), encoding="ascii")
    return SimpleNamespace(root=repository, program=program, sandbox=sandbox, source=source, pin=pin)


@pytest.fixture
def java_bundle(bundle, monkeypatch):
    pin, _ = assets.load_java_source()
    raw = java_archive_bytes()
    source = bundle.root / tools.JAVA_NAME
    source.write_bytes(raw)
    pin["archive"] = assets.byte_lock(pin["archive"]["path"], raw)
    monkeypatch.setattr(tools, "JAVA_LOCK", lock(raw))
    (bundle.root / assets.JAVA_PIN).write_text(json.dumps(pin), encoding="ascii")
    bundle.java, bundle.java_pin = source, pin
    return bundle


def internal_manifest(*, with_tools=True):
    return {"schema_version": 2, "package_profile": "internal", "release_channel": "internal",
            "release_role": "baseline", "distribution": "portable-release", "temporary_auth_bypass_capable": False,
            "runtime_directories": [assets.SLOT, *([tools.TOOLS_SLOT] if with_tools else [])],
            "activation": {"startup_protocol": 2}}


def test_publishable_bytes_are_not_sources_and_the_two_node_pins_agree():
    archival, _ = assets.load_tools_source()
    assert archival["archive"]["size_bytes"] == tools.PYTHON_LOCK.size
    assert selected(assets.TOOLS_PIN) and not selected(archival["archive"]["path"])
    assert not selected(f"var/build-tools/windows-command-tools/{tools.PYTHON_NAME}")
    jdk, _ = assets.load_java_source()
    assert selected(assets.JAVA_PIN) and not selected(jdk["archive"]["path"])
    assert not selected(f"var/build-tools/windows-command-tools/{tools.JAVA_NAME}")
    pin = json.loads((ROOT / "third_party/node/windows-x86_64.json").read_bytes())
    assert pin["version"] == tools.NODE_VERSION and pin["release_directory"] == tools.NODE_SLOT
    assert {row["path"]: tools.FileLock(row["size_bytes"], row["sha256"]) for row in pin["files"]} == tools.NODE_LOCKS


@pytest.mark.parametrize("extra", ["../python.exe", "DLLs/escape.pyd", "PYTHON.EXE", "nul.dll", "sitecustomize.py", "a.dll:stream"])
def test_flat_python_layout_never_extracts_extra_path_forms(tmp_path, extra):
    with pytest.raises(ValueError, match="layout_invalid"):
        tools.python_archive_files(io.BytesIO(archive_bytes(extra)), tmp_path)
    assert not list(tmp_path.iterdir())


def test_stage_rejects_size_preserving_tamper_before_creating_payload(bundle):
    bundle.source.write_bytes(b"x" * tools.PYTHON_LOCK.size)
    with pytest.raises(ValueError, match="python_archive_mismatch"):
        assets.stage_tools(bundle.source, bundle.program, "internal", repository=bundle.root)
    assert not (bundle.program / tools.TOOLS_SLOT).exists()


@pytest.mark.parametrize("extra", ["../java.exe", "bin/../java.exe", "BIN/different.dll", "bin/aux.dll", "bin/part. /a.exe",
                                    "bin/injected.dll:stream", "bin/java.exe/child", "bin//fake.exe"])
def test_jdk_layout_rejects_windows_aliases_before_any_extraction(tmp_path, extra):
    with pytest.raises(ValueError, match="java_archive_layout_invalid"):
        tools.java_archive_files(io.BytesIO(java_archive_bytes(extra)), tmp_path)
    assert not list(tmp_path.iterdir())


def test_runtime_requires_jdk_compiler_and_preserves_upstream_legal_tree(tmp_path):
    with pytest.raises(ValueError, match="java_archive_layout_invalid"):
        tools.java_archive_files(io.BytesIO(java_archive_bytes(missing="bin/javac.exe")), tmp_path)
    files, directories = tools.java_archive_files(io.BytesIO(java_archive_bytes()), tmp_path)
    assert (tmp_path / "bin" / "javac.exe").is_file()
    assert "legal/java.base" in directories
    assert files["legal/java.base/LICENSE"] == lock((tmp_path / "legal/java.base/LICENSE").read_bytes())


def test_stage_java_rejects_internal_tamper_and_external_profile_before_publishing(java_bundle):
    b = java_bundle
    assets.stage_tools(b.source, b.program, "internal", repository=b.root)
    with pytest.raises(ValueError, match="redistribution_not_admitted"):
        assets.stage_java(b.java, b.program, "official", repository=b.root)
    b.java.write_bytes(b"x" * tools.JAVA_LOCK.size)
    with pytest.raises(ValueError, match="java_archive_mismatch"):
        assets.stage_java(b.java, b.program, "internal", repository=b.root)
    assert not (b.program / tools.JAVA_SLOT).exists()
    assert (b.program / b.pin["archive"]["path"]).read_bytes() == b.source.read_bytes()


def test_new_java_slot_is_source_bound_and_never_added_to_the_legacy_signed_recipe(java_bundle, monkeypatch):
    b = java_bundle
    manifest = {**internal_manifest(), "version": "0.2.2", "platform": "windows-x86_64", "model_assets": "embedded",
                "release_role": "update"}
    command_tools = assets.tool_artifact(b.pin)
    verify = lambda manifest, sidecars=None: assets.candidate_java_artifact(
        b.program, 2, manifest, sidecars or {}, command_tools=command_tools, repository=b.root, sealed=True)
    assert verify(manifest) is None
    pin = assets.byte_lock(assets.JAVA_PIN, (b.root / assets.JAVA_PIN).read_bytes())
    (b.program / "release-source-inputs.json").write_text(json.dumps({"files": [pin]}), encoding="ascii")
    with pytest.raises(ValueError, match="java_internal_v2_slot_required"):
        verify(manifest)
    assets.stage_tools(b.source, b.program, "internal", repository=b.root)
    assets.stage_java(b.java, b.program, "internal", repository=b.root)
    assert (b.program / b.java_pin["archive"]["path"]).read_bytes() == b.java.read_bytes()
    backend = assets.artifact(*assets.load_source())
    node = [{"path": f"{tools.NODE_SLOT}/{name}", "size_bytes": entry.size, "sha256": entry.sha256}
            for name, entry in tools.NODE_LOCKS.items()]
    manifest["program_files"] = [*backend["probe"]["files"], b.pin["archive"], *node, *assets._symphonia_locks(assets.SYMPHONIA_DOCS)]
    # Both full selectors use the exact reviewed dependency rows for their profile.
    load_tools_source, load_java_source = assets.load_tools_source, assets.load_java_source
    monkeypatch.setattr(assets, "load_tools_source", lambda repository=b.root: load_tools_source(repository))
    monkeypatch.setattr(assets, "load_java_source", lambda repository=b.root: load_java_source(repository))
    catalog = {"schema_version": 2, "artifacts": [backend, command_tools], "sources": []}
    assert assets.admit_sealed_catalog(manifest, catalog, signing=True)
    assert not assets.local_only_command_payload(manifest)
    manifest["runtime_directories"].append(tools.JAVA_SLOT)
    manifest["program_files"].append(b.java_pin["archive"])
    java = verify(manifest)
    assert java == assets.java_artifact(b.java_pin) and java["redistribution"] == "blocked" and not java["startup_required"]
    catalog["artifacts"].append(java)
    assert assets.admit_sealed_catalog(manifest, catalog, signing=False)
    assert assets.local_only_command_payload(manifest)
    with pytest.raises(ValueError, match="java_redistribution_not_admitted"):
        assets.admit_sealed_catalog(manifest, catalog, signing=True)
    alias = {**b.java_pin["archive"], "path": "runtime/renamed.zip"}
    assert assets.sandbox_payload({"program_files": [alias]})
    with pytest.raises(ValueError, match="java_slot_must_be_shared"):
        verify(manifest, {"beichen": {"files": [alias]}})
    manifest["program_files"].append(alias)
    with pytest.raises(ValueError, match="java_sealed_inventory_mismatch"):
        assets.admit_sealed_catalog(manifest, catalog, signing=False)


def test_public_command_sources_require_exact_archive_members_and_target_name(tmp_path, monkeypatch):
    file = tmp_path / "YiChen-0.2.5-Notices-and-Sources.zip"
    member = "command/test-source"
    expected = b"source"
    monkeypatch.setattr(assets, "_REVIEWED_COMMAND_SOURCES", {member: (len(expected), hashlib.sha256(expected).hexdigest())})
    for value, sandbox in ((b"broken", assets.SYMPHONIA_EXE_SHA256), (expected, "other"), (expected, assets.SYMPHONIA_EXE_SHA256)):
        with zipfile.ZipFile(file, "w") as archive:
            archive.writestr(member, value)
            archive.writestr("command-sandbox-sources.md", sandbox)
            archive.writestr("command-runtime-sources.md", f"{tools.JAVA_LOCK.sha256} {tools.PYTHON_LOCK.sha256}")
        if value != expected or sandbox != assets.SYMPHONIA_EXE_SHA256:
            with pytest.raises(ValueError, match="command_sources_mismatch"):
                assets._require_command_sources("0.2.5", file)
    assets._require_command_sources("0.2.5", file)
    with pytest.raises(ValueError, match="redistribution_not_admitted"):
        assets._require_command_sources("0.2.6", file)
    with pytest.raises(ValueError, match="redistribution_not_admitted"):
        assets._require_command_sources("0.2.5", None)
    with zipfile.ZipFile(file, "a") as archive:
        archive.writestr(member.upper(), expected)
    with pytest.raises(ValueError, match="command_sources_mismatch"):
        assets._require_command_sources("0.2.5", file)


def test_omit_command_java_requires_explicit_opt_out_and_absent_inventory(java_bundle):
    b = java_bundle
    pin = assets.byte_lock(assets.JAVA_PIN, (b.root / assets.JAVA_PIN).read_bytes())
    (b.program / "release-source-inputs.json").write_text(json.dumps({"files": [pin]}), encoding="ascii")
    manifest = internal_manifest()
    kwargs = dict(command_tools=assets.tool_artifact(b.pin), repository=b.root, sealed=False)
    with pytest.raises(ValueError, match="java_internal_v2_slot_required"):
        assets.candidate_java_artifact(b.program, 2, manifest, {}, **kwargs)
    assert assets.candidate_java_artifact(b.program, 2, manifest, {}, include_command_java=False, **kwargs) is None
    for declared in (
        {**manifest, "runtime_directories": [*manifest["runtime_directories"], tools.JAVA_SLOT]},
        {**manifest, "program_files": [{**b.java_pin["archive"], "path": "runtime/renamed.zip"}]},
    ):
        with pytest.raises(ValueError, match="java_omitted_but_present"):
            assets.candidate_java_artifact(b.program, 2, declared, {}, include_command_java=False, **kwargs)
    (b.program / tools.JAVA_SLOT).mkdir()
    with pytest.raises(ValueError, match="java_omitted_but_present"):
        assets.candidate_java_artifact(b.program, 2, manifest, {}, include_command_java=False, **kwargs)


def test_new_internal_catalog_binds_python_and_existing_node_closure(bundle):
    backend = {"id": assets.RUNTIME_ID}
    legacy = internal_manifest(with_tools=False)
    assert assets.candidate_tool_artifact(bundle.program, 2, legacy, {}, command_sandbox=backend,
                                          repository=bundle.root, sealed=False) is None
    (bundle.program / "release-source-inputs.json").write_text(json.dumps({"files": [
        assets.byte_lock(assets.TOOLS_PIN, (bundle.root / assets.TOOLS_PIN).read_bytes())]}), encoding="ascii")
    with pytest.raises(ValueError, match="internal_v2_slot_required"):
        assets.candidate_tool_artifact(bundle.program, 2, legacy, {}, command_sandbox=backend,
                                      repository=bundle.root, sealed=False)
    assets.stage_tools(bundle.source, bundle.program, "internal", repository=bundle.root)
    manifest = internal_manifest()
    assert (bundle.program / bundle.pin["archive"]["path"]).read_bytes() == bundle.source.read_bytes()
    row = assets.tool_artifact(bundle.pin)
    assert assets.candidate_tool_artifact(bundle.program, 2, manifest, {}, command_sandbox=backend,
                                          repository=bundle.root, sealed=False) == row
    assert row["startup_required"] is False and row["redistribution"] == "blocked"
    manifest["program_files"] = [bundle.pin["archive"], *[
        {"path": f"{tools.NODE_SLOT}/{name}", "size_bytes": entry.size, "sha256": entry.sha256}
        for name, entry in tools.NODE_LOCKS.items()]]
    assets._validate_sealed_tools(manifest, row)
    with pytest.raises(ValueError, match="sealed_inventory_mismatch"):
        assets._validate_sealed_tools({**manifest, "program_files": manifest["program_files"][:-1]}, row)
    alias = {**bundle.pin["archive"], "path": "runtime/renamed.zip"}
    with pytest.raises(ValueError, match="sealed_inventory_mismatch"):
        assets._validate_sealed_tools({**manifest, "program_files": [*manifest["program_files"], alias]}, row)
    assert assets.sandbox_payload({"program_files": [alias]})
    with pytest.raises(ValueError, match="slot_must_be_shared"):
        assets.candidate_tool_artifact(bundle.program, 2, manifest, {"beichen": {"files": [alias]}},
                                      command_sandbox=backend, repository=bundle.root, sealed=True)


@pytest.mark.skipif(os.name != "nt", reason="Windows file and directory handles")
@pytest.mark.parametrize("with_java", [False, True])
def test_shared_tool_tree_is_pinned_read_only_and_tamper_fails_before_dispatch(bundle, tmp_path, monkeypatch, request, with_java):
    assets.stage_tools(bundle.source, bundle.program, "internal", repository=bundle.root)
    if with_java:
        b = request.getfixturevalue("java_bundle")
        assets.stage_java(b.java, b.program, "internal", repository=b.root)
    local, system, data, workspace = [tmp_path / name for name in ("local", "system", "data", "workspace")]
    for directory in (local, system, data, workspace):
        directory.mkdir()
    monkeypatch.setattr(install, "windows_system_directory", lambda: system)
    monkeypatch.setattr(install, "windows_local_appdata", lambda: local)

    @contextmanager
    def fake_backend():
        yield bundle.sandbox / assets.EXE

    installation = SimpleNamespace(slot=bundle.sandbox, verified_executable=fake_backend)
    hosts = [install.MxcHost(installation, data, name) for name in ("beichen", "llm-workbench")]
    shell_cache = hosts[0].tool_cache.with_name("ps-fixture")
    shell_cache.mkdir(parents=True)
    shell_exe = shell_cache / "pwsh.exe"
    shell_exe.touch()
    shell = SimpleNamespace(cache=shell_cache, executable=shell_exe, verified=lambda: nullcontext(shell_exe))
    workspace_scope = mxc.MxcScope(workspace, workspace, "write", (bundle.program,))
    calls = []

    async def execute(worker, scope, argv, *, environment, timeout_ms, output_limit, **options):
        protected = worker._check(scope, argv, timeout_ms, output_limit)
        config = mxc._profile_config(scope, protected, worker.state_parent / "isolated")
        assert f'{mxc._toml_string(bundle.program)} = "deny"' in config
        assert f'{mxc._toml_string(hosts[0].tool_cache)} = "read"' in config
        expected_paths = [str(shell_cache), str(system), str(hosts[0].tool_cache / "p"), str(hosts[0].tool_cache / "n")]
        if with_java:
            java = hosts[0].tool_cache / "j"
            assert environment["JAVA_HOME"] == str(java)
            expected_paths.insert(0, str(java / "bin"))
            assert (java / "bin" / "javac.exe").read_bytes() == b"inert fixture: bin/javac.exe"
            with pytest.raises(OSError):
                (java / "bin" / "server" / "jvm.dll").write_bytes(b"must not replace pinned JDK")
        else:
            assert "JAVA_HOME" not in environment
        assert environment["PATH"].split(";") == expected_paths
        assert '[permissions.yichen-command.network]\nenabled = false' in config
        assert environment["NODE_OPTIONS"] == "--no-global-search-paths" and environment["PIP_NO_INDEX"] == "1"
        assert not {"USERPROFILE", "HOME", "PYTHONPATH", "NODE_PATH"} & environment.keys()
        assert Path(argv[0]) == shell_exe
        python = hosts[0].bundled_python()
        assert python.read_bytes() == b"inert fixture: python.exe"
        with pytest.raises(OSError):
            python.write_bytes(b"must not replace pinned bytes")
        with pytest.raises(OSError):
            python.parent.rename(python.parent.with_name("substitute"))
        calls.append(worker.state_parent)
        return mxc.MxcResult("exited", 0, "fixture", "", 0.01)

    monkeypatch.setattr(mxc.WindowsMxc, "execute", execute)
    for host in hosts:
        host.run_powershell(shell, workspace_scope, "Get-Command python", use_base_tools=True,
                            assert_current=lambda: None, is_cancelled=lambda: False, timeout_ms=1000, output_limit=256)
    assert hosts[0].tool_cache == hosts[1].tool_cache and calls[0] != calls[1]
    assert hosts[0].base_tools_identity == (tools.TOOLSET_ID if with_java else tools.LEGACY_TOOLSET_ID)
    python = hosts[0].bundled_python()
    affected = hosts[0].tool_cache / "j/bin/server/jvm.dll" if with_java else python
    before = affected.stat()
    affected.write_bytes(b"x" * before.st_size)
    os.utime(affected, ns=(before.st_atime_ns, before.st_mtime_ns))
    with pytest.raises(mxc.MxcNotStarted, match="base_tools_unverified"):
        hosts[0].run_powershell(shell, workspace_scope, "Get-Command python", use_base_tools=True,
                                assert_current=lambda: None, is_cancelled=lambda: False, timeout_ms=1000, output_limit=256)
    assert len(calls) == 2


@pytest.mark.skipif(os.name != "nt", reason="Windows MXC policy spelling")
def test_tool_allowance_cannot_override_a_protected_ancestor(tmp_path):
    runtime, state, system, work = (tmp_path / name for name in ("runtime", "state", "system", "work"))
    for path in (runtime, state, system, work):
        path.mkdir()
    server = runtime / assets.EXE
    server.touch()
    tool_leaf = runtime / "tools"
    tool_leaf.mkdir()
    with pytest.raises(mxc.MxcNotStarted, match="base_tools_path_conflict"):
        mxc.WindowsMxc(server, system_directory=system, state_parent=state)._check(
            mxc.MxcScope(work, work, "write", (), read_only_tools=tool_leaf), (str(system / "cmd.exe"),), 1000, 256)
