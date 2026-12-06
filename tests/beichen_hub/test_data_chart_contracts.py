from __future__ import annotations

import base64
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from types import SimpleNamespace

import pytest

from core.beichen_hub.capabilities.engineering.process import MAX_PROCESS_INPUT_BYTES
from core.beichen_hub.capabilities.packages import package_id_for_capability
from core.beichen_hub.contracts import AttachmentReference, new_run_id
from core.beichen_hub.data_chart_toolkit.provider import DataChartCapabilityProvider
from core.beichen_hub.data_chart_toolkit.service import (
    ASSET_ROOT,
    MAX_DIAGNOSTIC_BYTES,
    ChartRuntime,
    DataChartService,
)
from core.beichen_hub.data_chart_toolkit.source_registry import ChartSourceRegistry, inspect_png
from core.beichen_hub.errors import (
    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
    HUB_ENGINEERING_PROCESS_CANCELLED,
    HUB_ENGINEERING_PROCESS_FAILED,
    HUB_ENGINEERING_PROCESS_TIMEOUT,
    HubRuntimeError,
)
from core.beichen_hub.sequence_protocol.data_chart_design import data_chart_protocol_provider


PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4////fwAJ+wP9KobjigAAAABJRU5ErkJggg=="
)
WINDOWS_ONLY = pytest.mark.skipif(os.name != "nt", reason="requires real Windows drive paths")
WINDOWS_VERBATIM = pytest.param(True, marks=WINDOWS_ONLY, id="verbatim")


def _verbatim(path: Path) -> Path:
    return Path("\\\\?\\" + str(path))


class StubRunner:
    def __init__(self, callback=None):
        self.calls = []
        self.callback = callback

    def run(self, command, **kwargs):
        self.calls.append((command, kwargs))
        assert (kwargs["cwd"] / ".execute.lock").is_file()
        if self.callback is not None:
            return self.callback(command, kwargs)
        return SimpleNamespace(exit_code=0, stdout='{"ok":true}')


def context(run_id=None, *, cancelled=False):
    return SimpleNamespace(
        run_id=run_id or new_run_id(), is_cancelled=lambda: cancelled,
    )


def runtime_at(root):
    paths = [root / name for name in ("runtime/data-chart/node/node.exe", "runtime/data-chart/yichen-data-chart-renderer.exe")]
    for path in paths:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"inert test runtime placeholder")
    return ChartRuntime(*paths, root)


@pytest.fixture
def chart_service(tmp_path):
    runner = StubRunner()
    service = DataChartService(
        tmp_path / "artifacts", runtime=runtime_at(tmp_path / "runtime"), runner=runner,
    )
    return service, runner


def test_fixed_tools_belong_to_independent_root_package(tmp_path):
    registrations = DataChartCapabilityProvider(tmp_path).load()
    assert {item.definition.capability_id for item in registrations} == {
        "beichen.data_chart.design_stage", "beichen.data_chart.render",
    }
    for item in registrations:
        definition = item.definition
        assert definition.package_id == "beichen.tools.data_chart"
        assert package_id_for_capability(definition.capability_id) == "beichen.tools.data_chart"
        assert definition.input_schema["additionalProperties"] is False
        assert set(definition.input_schema["properties"]) == set(definition.input_schema["required"])
        assert not {"out_dir", "command"} & set(definition.input_schema["properties"])


def test_independent_ability_is_only_fixed_tool_then_output():
    protocols = data_chart_protocol_provider().load()
    assert len(protocols) == 1
    protocol = protocols[0]
    assert protocol.protocol_id == "beichen.data_chart.design"
    assert protocol.group_id is None
    assert [node.node_type for node in protocol.nodes] == ["tool", "output"]
    tool, output = protocol.nodes
    assert protocol.entry_node == tool.node_id
    assert tool.interface_ref.kind == "tool"
    assert tool.interface_ref.ref_id == "beichen.data_chart.design_stage"
    assert output.interface_ref is None
    assert len(protocol.bindings) == 1
    binding = protocol.bindings[0]
    assert (binding.from_node, binding.to_node) == (tool.node_id, output.node_id)
    assert binding.condition is None


@pytest.mark.parametrize("operation,arguments", [
    ("render", {"registration": {}, "out_dir": "elsewhere"}),
    ("render", {"registration": {}, "command": "arbitrary"}),
    ("design_stage", {"request": {}, "out_dir": "elsewhere"}),
    ("design_stage", {"request": {}, "command": "arbitrary"}),
    ("command", {"command": "arbitrary"}),
])
def test_caller_cannot_choose_output_directory_or_command(chart_service, operation, arguments):
    service, runner = chart_service
    with pytest.raises(HubRuntimeError) as captured:
        service.execute(operation, arguments, context())
    assert captured.value.code == "data_chart.invalid_request"
    assert runner.calls == []


def test_over_one_mib_is_rejected_before_runtime_or_process(tmp_path):
    runner = StubRunner()
    service = DataChartService(tmp_path, runner=runner)
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {"text": "x" * MAX_PROCESS_INPUT_BYTES}}, context())
    assert captured.value.code == "data_chart.input_limit"
    assert runner.calls == []
    assert not service.root.exists()


@pytest.mark.parametrize("unavailable", ["node", "renderer"])
def test_missing_runtime_component_does_not_start_process(chart_service, unavailable):
    service, runner = chart_service
    getattr(service.runtime, unavailable).unlink()
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, context())
    assert captured.value.code == "data_chart.runtime_unavailable"
    assert runner.calls == []
    assert not service.root.exists()


def test_pre_cancelled_operation_does_not_start_process(chart_service):
    service, runner = chart_service
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, context(cancelled=True))
    assert captured.value.code == "data_chart.cancelled"
    assert runner.calls == []
    assert not service.root.exists()


@pytest.mark.parametrize("verbatim", [False, WINDOWS_VERBATIM])
def test_bundled_runtime_uses_installed_program_not_pyinstaller_payload(tmp_path, monkeypatch, verbatim):
    executable = tmp_path / "program/runtime/beichen-sidecar/beichen-sidecar.exe"
    executable.parent.mkdir(parents=True)
    executable.touch()
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(_verbatim(executable) if verbatim else executable))
    monkeypatch.setattr(sys, "_MEIPASS", str(tmp_path / "untrusted-payload"), raising=False)
    runtime = ChartRuntime.bundled()
    assert runtime.program_root == tmp_path / "program"
    assert runtime.node == runtime.program_root / "runtime/data-chart/node/node.exe"
    assert runtime.renderer == runtime.program_root / "runtime/data-chart/yichen-data-chart-renderer.exe"


def test_bundled_runtime_rejects_unknown_install_layout(tmp_path, monkeypatch):
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(tmp_path / "unexpected/beichen-sidecar.exe"))
    with pytest.raises(HubRuntimeError, match="program root"):
        ChartRuntime.bundled()


def test_distinct_trusted_run_ids_receive_distinct_host_directories(chart_service):
    service, runner = chart_service
    contexts = [context(), context()]
    for current in contexts:
        service.execute("render", {"registration": {"id": "same-chart"}}, current)
    directories = [call[1]["cwd"] for call in runner.calls]
    assert directories[0] != directories[1]
    for current, directory in zip(contexts, directories, strict=True):
        assert directory == service.root / sha256(str(current.run_id).encode("utf-8")).hexdigest()
        assert directory.parent == service.root
        assert not (directory / ".execute.lock").exists()


def test_existing_same_run_lock_is_rejected_and_preserved(chart_service):
    service, runner = chart_service
    current = context()
    work = service.root / sha256(str(current.run_id).encode("utf-8")).hexdigest()
    work.mkdir(parents=True)
    lock = work / ".execute.lock"
    lock.write_bytes(b"earlier invocation owns this lock")
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, current)
    assert captured.value.code == "data_chart.execution_busy"
    assert lock.read_bytes() == b"earlier invocation owns this lock"
    assert runner.calls == []


@pytest.mark.parametrize("outcome", ["exit", "nonzero", "invalid_json", "exception"])
def test_current_invocation_lock_is_released_after_exit_or_failure(chart_service, outcome):
    service, runner = chart_service

    def finish(_command, _options):
        if outcome == "exception":
            raise RuntimeError("synthetic runner failure")
        if outcome == "nonzero":
            return SimpleNamespace(exit_code=1, stdout="")
        return SimpleNamespace(exit_code=0, stdout="not JSON" if outcome == "invalid_json" else '{"stage":"exited"}')

    runner.callback = finish
    if outcome == "exit":
        assert service.execute("design_stage", {"request": {"action": "exit"}}, context())["stage"] == "exited"
    else:
        expected = RuntimeError if outcome == "exception" else HubRuntimeError
        with pytest.raises(expected):
            service.execute("render", {"registration": {}}, context())
    assert len(runner.calls) == 1
    assert not (runner.calls[0][1]["cwd"] / ".execute.lock").exists()


def test_fixed_runner_uses_replacement_environment_without_parent_secrets(chart_service, monkeypatch):
    service, runner = chart_service
    forbidden = {
        "NODE_OPTIONS": "--require=untrusted.cjs",
        "HTTP_PROXY": "http://synthetic-proxy.invalid",
        "HTTPS_PROXY": "http://synthetic-proxy.invalid",
        "ALL_PROXY": "socks5://synthetic-proxy.invalid",
        "OPENAI_API_KEY": "synthetic-not-a-key",
        "YICHEN_SIDECAR_SESSION_TOKEN": "synthetic-not-a-token",
        "CHART_TOOLKIT_DATA_ROOT": "caller-owned-directory",
        "CHART_TOOLKIT_RENDER_SCRATCH_ROOT": "caller-owned-scratch",
        "WEBVIEW2_USER_DATA_FOLDER": "caller-owned-profile",
        "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER": "caller-owned-browser",
        "CHART_TOOLKIT_CHROME": "caller-owned-chrome",
        "CHART_TOOLKIT_PLAYWRIGHT_PACKAGE": "caller-owned-package",
    }
    for name, value in forbidden.items():
        monkeypatch.setenv(name, value)
    service.execute("render", {"registration": {"id": "chart"}}, context())
    command, options = runner.calls[0]
    assert command == [str(service.runtime.renderer), "--tool-host"]
    assert options["environment_mode"] == "replace"
    environment = options["environment"]
    assert not (set(forbidden) - {"CHART_TOOLKIT_DATA_ROOT", "CHART_TOOLKIT_RENDER_SCRATCH_ROOT"}) & set(environment)
    assert environment["CHART_TOOLKIT_DATA_ROOT"] == str(options["cwd"])
    assert environment["TEMP"] == environment["TMP"] == str(options["cwd"] / "temporary")
    assert environment["CHART_TOOLKIT_RENDER_SCRATCH_ROOT"] == str(options["cwd"].parent / ".toolkit-scratch")
    assert environment["CHART_TOOLKIT_RENDERER"] == str(service.runtime.renderer)
    assert environment["CHART_TOOLKIT_PROGRAM_ROOT"] == str(service.runtime.program_root)
    assert "PATH" not in environment
    assert not any(name.upper().startswith("WEBVIEW2_") for name in environment)
    assert json.loads(options["input_bytes"]) == {"operation": "render", "registration": {"id": "chart"}}


def test_chart_runner_does_not_replace_a_conflicting_scratch_path(chart_service):
    service, runner = chart_service
    service.root.mkdir(parents=True)
    scratch = service.root / ".toolkit-scratch"
    scratch.write_bytes(b"Keep this existing file")
    with pytest.raises(HubRuntimeError) as caught:
        service.execute("render", {"registration": {"id": "chart"}}, context())
    assert caught.value.code == "data_chart.unsafe_path"
    assert scratch.read_bytes() == b"Keep this existing file"
    assert runner.calls == []


@pytest.mark.parametrize("receipt_key", ["images", "completed"])
def test_returned_png_satisfies_existing_attachment_reference_contract(chart_service, receipt_key):
    service, runner = chart_service

    def render(_command, options):
        png = options["cwd"] / "artifacts" / "chart.png"
        png.parent.mkdir()
        png.write_bytes(PNG)
        return SimpleNamespace(exit_code=0, stdout=json.dumps({receipt_key: [{"id": "chart", "png": "artifacts/chart.png"}]}))

    runner.callback = render
    result = service.execute("render", {"registration": {}}, context())
    attachments = result["_response_attachments"]
    assert len(attachments) == 1
    attachment = AttachmentReference.model_validate(attachments[0])
    assert attachment.media_type == "image"
    assert attachment.filename == f"chart-{attachment.attachment_id[4:]}.png"
    assert attachment.mime_type == "image/png"
    assert attachment.size_bytes == len(PNG)
    assert len(attachment.locators) == 1
    locator = attachment.locators[0]
    assert locator.kind == "local_path"
    assert locator.temporary is True
    assert Path(locator.value).read_bytes() == PNG
    assert Path(locator.value).is_relative_to(runner.calls[0][1]["cwd"])


@pytest.mark.parametrize("verbatim_artifacts", [False, WINDOWS_VERBATIM])
@pytest.mark.parametrize("operation,receipt_key,output_scope", [
    ("render", "images", "render-00000000-0000-0000-0000-000000000000"),
    ("design_stage", "completed", "primary"),
])
def test_fixed_producer_png_references_are_portable_without_browser(
        chart_service, operation, receipt_key, output_scope, verbatim_artifacts):
    node = shutil.which("node")
    assert node, "Node is required for the pure producer path contract test."
    registration = json.loads((Path(__file__).with_name("fixtures") / "data_chart/pie.json").read_text(encoding="utf-8"))
    script = """
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {mock} from 'node:test';
const fixture=JSON.parse(fs.readFileSync(0,'utf8'));
let rasterCalls=0;
mock.module(fixture.rendererModule,{namedExports:{renderStatic:async(_input,{screenshotPath})=>{
  rasterCalls++;
  fs.writeFileSync(screenshotPath,Buffer.from(fixture.png,'base64'),{flag:'wx'});
  return {fixture:true};
}}});
const {renderChart}=await import(fixture.toolkitModule);
const receipt=await renderChart(fixture.registration,{outDir:fixture.outputDirectory});
assert.equal(rasterCalls,1);
process.stdout.write(JSON.stringify({[fixture.receiptKey]:[{
  id:receipt.id,png:receipt.png,receipt:receipt.png.replace(/\\.png$/,'.receipt.json'),
}]}));
"""
    service, runner = chart_service
    if verbatim_artifacts:
        service = DataChartService(_verbatim(service.root.parent), runtime=service.runtime, runner=runner)
    relative = f"outputs/{output_scope}/pie.png"

    def render(_command, options):
        environment = {name: value for name, value in os.environ.items()
                       if name.upper() in {"SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATH"}}
        for name in ("CHART_TOOLKIT_DATA_ROOT", "CHART_TOOLKIT_RENDER_SCRATCH_ROOT"):
            environment[name] = options["environment"][name]
        process = subprocess.run(
            [node, "--experimental-test-module-mocks", "--input-type=module", "-e", script],
            input=json.dumps({"toolkitModule": (ASSET_ROOT / "toolkit.mjs").as_uri(),
                              "rendererModule": (ASSET_ROOT / "toolkit-render.mjs").as_uri(),
                              "registration": registration, "outputDirectory": f"outputs/{output_scope}",
                              "receiptKey": receipt_key, "png": base64.b64encode(PNG).decode("ascii")}),
            cwd=options["cwd"], env=environment, capture_output=True, encoding="utf-8", errors="replace", timeout=15,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        assert process.returncode == 0, process.stderr
        assert json.loads(process.stdout)[receipt_key][0]["png"] == relative
        return SimpleNamespace(exit_code=0, stdout=process.stdout)

    runner.callback = render
    arguments = {"registration": {}} if operation == "render" else {"request": {}}
    result = service.execute(operation, arguments, context())
    work = runner.calls[0][1]["cwd"]
    receipt_relative = relative[:-4] + ".receipt.json"
    assert json.loads((work / receipt_relative).read_text(encoding="utf-8"))["png"] == relative
    registry = json.loads((work / ".chart-sources.v1.json").read_text(encoding="utf-8"))
    assert set(registry["images"]) == {relative}
    assert {relative, receipt_relative} <= set(registry["files"])
    attachment = AttachmentReference.model_validate(result["_response_attachments"][0])
    assert attachment.metadata["chart_id"] == "pie"
    assert Path(attachment.locators[0].value) == work / relative
    assert Path(attachment.locators[0].value).read_bytes() == PNG
    assert not any((work.parent / ".toolkit-scratch").iterdir())


def _run_node_path_contract(script, fixture, cwd, **settings):
    node = shutil.which("node")
    assert node, "Node is required for the native path contract test."
    environment = {name: value for name, value in os.environ.items()
                   if name.upper() in {"SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATH"}}
    process = subprocess.run(
        [node, "--no-warnings", "--experimental-test-module-mocks", "--input-type=module", "-e", script],
        input=json.dumps(fixture), cwd=cwd, env={**environment, **settings}, capture_output=True,
        encoding="utf-8", errors="replace", timeout=15, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    assert process.returncode == 0, process.stderr


@WINDOWS_ONLY
def test_configured_verbatim_scratch_rejects_junction_before_realpath(tmp_path):
    import _winapi

    work, scratch, outside = (tmp_path / name for name in ("work", ".toolkit-scratch", "outside"))
    work.mkdir()
    outside.mkdir()
    _winapi.CreateJunction(str(outside), str(scratch))
    script = """
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {mock} from 'node:test';
const fixture=JSON.parse(fs.readFileSync(0,'utf8'));
const scratchSpellings=[fixture.scratch,process.env.CHART_TOOLKIT_RENDER_SCRATCH_ROOT].map(value=>value.toLowerCase());
const isScratch=value=>typeof value==='string'&&scratchSpellings.includes(value.toLowerCase());
const lstat=fs.lstatSync,realpath=fs.realpathSync.native;
let checked=false;
mock.method(fs,'lstatSync',(value,...args)=>{
  if(isScratch(value))checked=true;
  return lstat(value,...args);
});
mock.method(fs.realpathSync,'native',(value,...args)=>{
  assert.ok(!isScratch(value),'the redirected scratch path must not be followed');
  return realpath(value,...args);
});
const {renderChart}=await import(fixture.toolkit);
await assert.rejects(renderChart(fixture.registration),{code:'safety/path-escape'});
assert.ok(checked,'the lexical spelling match must still check the owned sibling');
"""
    try:
        registration = json.loads((Path(__file__).with_name("fixtures") / "data_chart/pie.json").read_text(encoding="utf-8"))
        _run_node_path_contract(script, {"toolkit": (ASSET_ROOT / "toolkit.mjs").as_uri(),
                                         "scratch": str(scratch), "registration": registration}, work,
                                CHART_TOOLKIT_DATA_ROOT=str(_verbatim(work)),
                                CHART_TOOLKIT_RENDER_SCRATCH_ROOT=str(_verbatim(scratch)))
        assert not any(outside.iterdir())
    finally:
        scratch.rmdir()


@WINDOWS_ONLY
@pytest.mark.parametrize("verbatim_program,verbatim_helper", [(True, True), (True, False), (False, True)])
def test_render_static_uses_plain_short_program_and_exact_helper(tmp_path, verbatim_program, verbatim_helper):
    runtime = runtime_at(tmp_path / "program")
    other = runtime_at(tmp_path / "other")
    (runtime.renderer.parent / "runtime-selection.json").write_text(json.dumps({
        "schema_version": 1, "platform": "windows-x86_64", "distribution_mode": "fixed_version",
    }), encoding="utf-8")
    workspace = tmp_path / "render"
    workspace.mkdir()
    script = """
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {mock} from 'node:test';
const fixture=JSON.parse(fs.readFileSync(0,'utf8'));
const {ordinaryDriveSpelling}=await import(fixture.paths);
for(const value of fixture.nonDriveAliases)assert.equal(ordinaryDriveSpelling(value),value);
let launches=0;
mock.module('node:child_process',{namedExports:{spawnSync:(command,args,options)=>{
  launches++;
  assert.equal(command,fixture.helper);
  assert.deepEqual(args,[]);
  const request=JSON.parse(options.input);
  assert.equal(request.program_root,fixture.program);
  assert.equal(options.env.WEBVIEW2_BROWSER_EXECUTABLE_FOLDER,path.join(fixture.program,'runtime','webview2'));
  assert.equal(options.env.WEBVIEW2_USER_DATA_FOLDER,undefined);
  return {status:1,stdout:JSON.stringify({schema_version:1,ok:false,error:'output/exists'})};
}}});
const {renderStatic}=await import(fixture.renderer);
const options={readText:()=>'',screenshotPath:path.join(fixture.workspace,'artifact.png'),audit:{}};
await assert.rejects(renderStatic(fixture.registration,options),{code:'output/exists'});
assert.equal(launches,1);
process.env.CHART_TOOLKIT_RENDERER=fixture.otherHelper;
await assert.rejects(renderStatic(fixture.registration,options),{code:'runtime/renderer'});
assert.equal(launches,1);
"""
    registration = json.loads((Path(__file__).with_name("fixtures") / "data_chart/pie.json").read_text(encoding="utf-8"))
    _run_node_path_contract(script, {
        "paths": (ASSET_ROOT / "toolkit-paths.mjs").as_uri(),
        "renderer": (ASSET_ROOT / "toolkit-render.mjs").as_uri(),
        "registration": registration, "workspace": str(workspace),
        "helper": str(runtime.renderer), "program": str(runtime.program_root),
        "otherHelper": str(_verbatim(other.renderer)),
        "nonDriveAliases": [r"\\?\UNC\server\share\program", r"\\.\C:\program",
                            r"\\?\GLOBALROOT\Device\Volume\program", r"\\?\C:\program.\part"],
    }, workspace, CHART_TOOLKIT_PROGRAM_ROOT=str(_verbatim(runtime.program_root) if verbatim_program else runtime.program_root),
       CHART_TOOLKIT_RENDERER=str(_verbatim(runtime.renderer) if verbatim_helper else runtime.renderer),
       WEBVIEW2_USER_DATA_FOLDER="not-an-owned-profile", WEBVIEW2_BROWSER_EXECUTABLE_FOLDER="not-the-owned-runtime")


@WINDOWS_ONLY
@pytest.mark.parametrize("verbatim_receipt", [False, True])
def test_outgoing_frozen_descriptor_retains_identity_across_drive_spellings(
        chart_service, tmp_path, verbatim_receipt):
    import _winapi

    service, runner = chart_service
    run_id, execution_id = str(new_run_id()), "tool-original"
    artifact_root = service.root.parent
    work = service.root / sha256(run_id.encode("utf-8")).hexdigest()
    work.mkdir(parents=True)
    registry = ChartSourceRegistry(work, run_id, now_ms=1, create=True)
    image = work / "chart.png"
    image.write_bytes(PNG)
    record = registry.image("chart.png", "chart", inspect_png(image), execution_id)
    submitted = tmp_path / "submitted-media" / "frozen.png"
    submitted.parent.mkdir()
    submitted.write_bytes(PNG)
    locator = _verbatim(submitted) if verbatim_receipt else submitted
    value = record["attachment"]
    value["locators"][0]["value"] = str(locator)
    value["metadata"]["_native_generated_chart_producer_v1"] = {"run_id": run_id, "tool_execution_id": execution_id}
    attachment = AttachmentReference.model_validate(value)
    registry.materialized("chart.png", attachment.model_dump(mode="json"), {
        "version": 2, "kind": "generated_chart", "run_id": run_id,
        "tool_execution_id": execution_id, "request_id": record["request_id"], "snapshot_id": "a" * 32,
        "attachment_id": value["attachment_id"], "sha256": value["metadata"]["sha256"],
    })
    reopened = DataChartService(artifact_root if verbatim_receipt else _verbatim(artifact_root),
                                runtime=service.runtime, runner=runner)
    assert reopened.outgoing_path(attachment) == locator
    value["locators"][0]["value"] = str(submitted if verbatim_receipt else _verbatim(submitted))
    with pytest.raises(HubRuntimeError) as changed:
        reopened.outgoing_path(AttachmentReference.model_validate(value))
    assert changed.value.code == "data_chart.source_scope_invalid"

    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / submitted.name).write_bytes(PNG)
    submitted.unlink()
    submitted.parent.rmdir()
    _winapi.CreateJunction(str(outside), str(submitted.parent))
    try:
        with pytest.raises(HubRuntimeError) as redirected:
            reopened.outgoing_path(attachment)
        assert redirected.value.code == "data_chart.unsafe_path"
    finally:
        submitted.parent.rmdir()


@pytest.mark.parametrize("render_failure,cleanup_failure", [
    ("toolkit", None),
    ("toolkit", "EPERM"),
    ("raw", "EPERM"),
    (None, "EPERM"),
    (None, "unknown"),
    ("toolkit", "guard"),
    (None, "guard"),
])
def test_render_cleanup_preserves_primary_failure_and_fails_closed(
        chart_service, render_failure, cleanup_failure):
    node = shutil.which("node")
    assert node, "Node is required for the pure cleanup failure contract test."
    registration = json.loads((Path(__file__).with_name("fixtures") / "data_chart/pie.json").read_text(encoding="utf-8"))
    script = """
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {mock} from 'node:test';
const fixture=JSON.parse(process.argv[1]);
const {ToolkitError}=await import(fixture.validationModule);
const original=fixture.renderFailure==='toolkit'
  ?new ToolkitError('native/render','Original renderer failure',{original:true})
  :fixture.renderFailure==='raw'?Object.assign(new Error('Original renderer failure'),{code:'EIO'}):null;
const originalRm=fs.rmSync,originalLstat=fs.lstatSync;
let rasterCalls=0,cleanupCalls=0,scratch;
mock.method(fs,'lstatSync',(target,...args)=>{
  const info=originalLstat(target,...args);
  if(fixture.cleanupFailure==='guard'&&scratch&&path.resolve(target)===scratch)
    return {isSymbolicLink:()=>true};
  return info;
});
mock.method(fs,'rmSync',(target,options)=>{
  cleanupCalls++;
  assert.equal(path.dirname(target),process.env.CHART_TOOLKIT_RENDER_SCRATCH_ROOT);
  assert.match(path.basename(target),/^run-/);
  assert.deepEqual(options,{recursive:true,force:false,maxRetries:5,retryDelay:50});
  if(fixture.cleanupFailure)throw Object.assign(new Error('private-cleanup-body C:\\\\private-cleanup-path'),{
    code:fixture.cleanupFailure==='unknown'?'private-cleanup-code':fixture.cleanupFailure,
    path:'C:\\\\private-cleanup-path',syscall:'private-cleanup-syscall',
  });
  return originalRm(target,options);
});
mock.module(fixture.rendererModule,{namedExports:{renderStatic:async(_input,{screenshotPath})=>{
  rasterCalls++;
  scratch=path.dirname(screenshotPath);
  if(original)throw original;
  fs.writeFileSync(screenshotPath,Buffer.from(fixture.png,'base64'),{flag:'wx'});
  return {fixture:true};
}}});
await import(fixture.hostModule);
assert.equal(process.exitCode,1);
assert.equal(rasterCalls,1);
assert.equal(cleanupCalls,fixture.cleanupFailure==='guard'?0:1);
if(original){
  assert.equal(original.message,'Original renderer failure');
  assert.equal(original.code,fixture.renderFailure==='toolkit'?'native/render':'EIO');
  if(fixture.renderFailure==='toolkit')assert.equal(original.details.original,true);
}
"""
    service, runner = chart_service
    trace = {}

    def render(_command, options):
        environment = {name: value for name, value in os.environ.items()
                       if name.upper() in {"SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATH"}}
        environment["CHART_TOOLKIT_DATA_ROOT"] = str(options["cwd"])
        environment["CHART_TOOLKIT_RENDER_SCRATCH_ROOT"] = options["environment"]["CHART_TOOLKIT_RENDER_SCRATCH_ROOT"]
        fixture = {"hostModule": (ASSET_ROOT / "host.mjs").as_uri(),
                   "rendererModule": (ASSET_ROOT / "toolkit-render.mjs").as_uri(),
                   "validationModule": (ASSET_ROOT / "toolkit-validation.mjs").as_uri(),
                   "png": base64.b64encode(PNG).decode("ascii"),
                   "renderFailure": render_failure, "cleanupFailure": cleanup_failure}
        process = subprocess.run(
            [node, "--no-warnings", "--experimental-test-module-mocks", "--input-type=module", "-e", script,
             json.dumps(fixture)],
            input=options["input_bytes"].decode("utf-8"), cwd=options["cwd"], env=environment,
            capture_output=True, encoding="utf-8", errors="replace", timeout=15,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        assert process.returncode == 1, process.stderr
        assert process.stdout == ""
        trace["failure"] = json.loads(process.stderr)
        assert "private-cleanup" not in process.stderr
        return SimpleNamespace(exit_code=process.returncode, stdout=process.stdout, stderr=process.stderr)

    runner.callback = render
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": registration}, context())
    failure = trace["failure"]
    expected_code = ("native/render" if render_failure == "toolkit" else "EIO") if render_failure else (
        "safety/path-link" if cleanup_failure == "guard" else "safety/cleanup")
    assert set(failure) == {"code", "message", "details"}
    assert failure["code"] == expected_code
    if render_failure:
        assert failure["message"] == "Original renderer failure"
    if cleanup_failure:
        assert failure["details"]["cleanup"] == {
            "status": "failed", "phase": "path_check" if cleanup_failure == "guard" else "remove",
            "code": "safety/path-link" if cleanup_failure == "guard" else (
                "unknown" if cleanup_failure == "unknown" else cleanup_failure),
        }
    else:
        assert failure["details"] == {"original": True}
    assert captured.value.code == "data_chart.execution_failed"
    if render_failure == "raw":
        assert captured.value.details == {"renderer_code": "unrecognized_receipt", "exit_code": 1}
    else:
        assert set(captured.value.details) == {"renderer_code", "exit_code", "repair"}
        assert captured.value.details["renderer_code"] == expected_code
    assert "private-cleanup" not in json.dumps(captured.value.details)
    work = runner.calls[0][1]["cwd"]
    scratch = list((work.parent / ".toolkit-scratch").iterdir())
    assert len(scratch) == bool(cleanup_failure)
    images = list((work / "outputs").rglob("*.png"))
    assert len(images) == (0 if render_failure else 1)
    if images:
        assert images[0].read_bytes() == PNG
        assert json.loads(images[0].with_suffix(".receipt.json").read_text(encoding="utf-8"))["ok"] is True


@pytest.mark.parametrize("invalid", [
    "escape", "absolute", "backslash", "colon", "empty_segment", "dot_segment", "magic", "too_many",
])
def test_unsafe_or_invalid_png_receipts_are_rejected(chart_service, tmp_path, invalid):
    service, runner = chart_service
    outside = tmp_path / "outside.png"
    outside.write_bytes(PNG)

    def render(_command, options):
        png = options["cwd"] / "chart.png"
        png.write_bytes(b"not a PNG" if invalid == "magic" else PNG)
        reference = "chart.png"
        if invalid == "escape":
            reference = "../outside.png"
        elif invalid == "absolute":
            reference = str(outside)
        elif invalid == "backslash":
            reference = "outputs\\primary\\chart.png"
        elif invalid == "colon":
            reference = "chart.png:stream"
        elif invalid == "empty_segment":
            reference = "outputs//chart.png"
        elif invalid == "dot_segment":
            reference = "outputs/./chart.png"
        images = [{"id": "chart", "png": reference}] * (15 if invalid == "too_many" else 1)
        return SimpleNamespace(exit_code=0, stdout=json.dumps({"images": images}))

    runner.callback = render
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, context())
    assert captured.value.code == {
        "escape": "data_chart.invalid_output", "absolute": "data_chart.invalid_output",
        "backslash": "data_chart.invalid_output", "colon": "data_chart.invalid_output",
        "empty_segment": "data_chart.invalid_output", "dot_segment": "data_chart.invalid_output",
        "magic": "data_chart.invalid_image", "too_many": "data_chart.invalid_result",
    }[invalid]
    assert not (runner.calls[0][1]["cwd"] / ".execute.lock").exists()
    assert outside.read_bytes() == PNG


def _host_error(code="native/schema", details=None):
    return json.dumps({"code": code, "message": "private host path: C:\\private\\credentials", "details": details or {}})


def _failed_chart(service, runner, *, stderr, stdout="", exit_code=1):
    runner.callback = lambda _command, _options: SimpleNamespace(exit_code=exit_code, stdout=stdout, stderr=stderr)
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, context())
    error = captured.value
    assert error.code == "data_chart.execution_failed"
    assert error.retryable is False
    assert len(runner.calls) == 1
    assert not (runner.calls[0][1]["cwd"] / ".execute.lock").exists()
    assert "private" not in json.dumps({"message": str(error), "details": error.details})
    return error


def test_native_schema_error_returns_only_fixed_code_path_and_known_enum(chart_service):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=_host_error(details={"diagnostics": [{
        "code": "schema/enum", "severity": "warning", "message": "C:\\private\\schema.json",
        "subject": {"diagramType": "class", "path": "/relationships/0/kind", "identity": "C:\\private\\user"},
        "evidence": {"keyword": "enum", "allowedValues": ["C:\\private\\secret"], "expected": "private"},
        "supportedFixes": ["Read C:\\private\\credentials"],
    }], "stdout": "private", "stderr": "private", "stack": "private"}))
    assert error.details["renderer_code"] == "native/schema"
    diagnostic = error.details["diagnostics"][0]
    assert diagnostic["subject"] == {"diagramType": "class", "path": "/relationships/0/kind"}
    assert diagnostic["severity"] == "error"
    assert diagnostic["evidence"] == {"keyword": "enum", "allowedValues": [
        "dependency", "association", "inheritance", "realization", "composition", "aggregation",
    ]}
    assert diagnostic["supportedFixes"] == [diagnostic["message"]]
    assert set(error.details) == {"renderer_code", "exit_code", "repair", "diagnostics"}


def test_schema_missing_field_is_bounded_and_untrusted_diagnostics_are_dropped(chart_service):
    service, runner = chart_service
    diagnostics = [
        {"code": "schema/required", "subject": {"diagramType": "timeline", "path": "/meta"}, "evidence": {"keyword": "required", "missingProperty": "evidence"}},
        {"code": "schema/required", "subject": {"diagramType": "timeline", "path": "/meta"}, "evidence": {"keyword": "required", "missingProperty": {"private": "value"}}},
        {"code": "schema/type", "subject": {"diagramType": "class", "path": "/types/0/kind"}, "evidence": {"keyword": "type", "type": ["private"]}},
        {"code": "schema/enum", "subject": {"diagramType": "class", "path": "/Users/private"}, "evidence": {"keyword": "enum"}},
        {"code": "schema/enum", "subject": {"diagramType": "class", "path": "C:\\private\\file"}, "evidence": {"keyword": "enum"}},
        {"code": "schema/enum", "subject": {"diagramType": "class", "path": "/types/../../private"}, "evidence": {"keyword": "enum"}},
        {"code": "schema/enum", "subject": {"diagramType": "class", "path": "/types/0/kind"}, "evidence": {"keyword": "required"}},
        {"code": "schema/private", "subject": {"diagramType": "class", "path": "/types/0/kind"}, "evidence": {"keyword": "private"}},
        {"code": "schema/enum", "subject": {"diagramType": {"private": "value"}, "path": "/types/0/kind"}, "evidence": {"keyword": "enum"}},
    ]
    error = _failed_chart(service, runner, stderr=_host_error(details={"diagnostics": diagnostics}))
    safe = error.details["diagnostics"]
    assert len(safe) == 3
    assert safe[0]["evidence"] == {"keyword": "required", "missingProperty": "evidence"}
    assert safe[1]["evidence"] == {"keyword": "required"}
    assert safe[2]["evidence"] == {"keyword": "type"}


@pytest.mark.parametrize("code", ["input/text", "input/type", "graph/missing-reference", "chart/date", "ERR_ASSERTION", "output/exists", "render/timeout"])
def test_known_fixed_error_codes_keep_nonzero_failure_and_local_repair(chart_service, code, caplog):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=_host_error(code, {"path": "C:\\private\\user", "cause": "private"}))
    assert error.details["renderer_code"] == code
    assert error.details["exit_code"] == 1
    assert f"renderer_code={code} exit_code=1" in caplog.text and "private" not in caplog.text
    assert error.details["repair"]
    assert "path" not in error.details
    if code == "input/type":
        assert len(error.details["allowed_values"]) == 17


def test_fixed_native_exit_diagnostic_does_not_expand_public_error_details(chart_service):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=_host_error("render/browser", {
        "native_error": "runtime/browser-exit-timeout",
        "cleanup": {"status": "failed", "phase": "remove", "code": "EPERM"},
        "path": "C:\\private\\profile", "stderr": "private native body",
    }))
    assert set(error.details) == {"renderer_code", "exit_code", "repair"}
    assert error.details["renderer_code"] == "render/browser"
    assert error.details["repair"]
    assert "native_error" not in error.details
    assert "runtime/browser-exit-timeout" not in json.dumps(error.details)


@pytest.mark.parametrize("field", ["semantics.ordering", "semantics.measurement"])
def test_design_assertion_identifies_exact_form_field_without_echoing_stderr(chart_service, field):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=json.dumps({
        "code": "ERR_ASSERTION", "message": f"{field} requires nonempty text of at most 8000 characters",
        "details": {"path": r"C:\private\credentials", "input": "private source"},
    }))
    assert error.details["field"] == field
    assert field in error.details["repair"]


@pytest.mark.parametrize("message", [
    r"C:\private\semantics.ordering requires nonempty text of at most 8000 characters",
    "semantics.ordering requires nonempty text of at most 8000 characters\nprivate text",
    "semantics.private requires nonempty text of at most 8000 characters",
])
def test_design_assertion_unknown_or_embedded_message_has_no_field(chart_service, message):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=json.dumps({
        "code": "ERR_ASSERTION", "message": message, "details": {"missingProperty": "private"},
    }))
    assert set(error.details) == {"renderer_code", "exit_code", "repair"}


@pytest.mark.parametrize("stderr,stdout", [
    ("not JSON", ""),
    ("{", ""),
    ("[]", ""),
    (_host_error("unknown/code"), ""),
    (json.dumps({"code": "input/text", "message": "private", "details": None}), ""),
    (json.dumps({"code": "input/text", "message": ["private"], "details": {}}), ""),
    (_host_error() + "\nlog tail", ""),
    ("log prefix\n" + _host_error(), ""),
    (_host_error() + "\n" + _host_error(), ""),
    (_host_error(), "log on stdout"),
    ('{"code":"input/text","code":"native/schema","message":"private","details":{}}', ""),
    ('{"code":"input/text","message":"private","details":{"value":NaN}}', ""),
    (json.dumps({"code": "input/text", "message": "private", "details": {}, "extra": True}), ""),
    (_host_error(details={"padding": "x" * MAX_DIAGNOSTIC_BYTES}), ""),
    ("[" * 2000 + "]" * 2000, ""),
    (b"not a decoded receipt", ""),
])
def test_malformed_oversized_or_log_mixed_errors_remain_generic(chart_service, stderr, stdout):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=stderr, stdout=stdout)
    assert error.details == {"renderer_code": "unrecognized_receipt", "exit_code": 1}


@pytest.mark.parametrize("exit_code", [-9, 0xC0000005, 2**32, -(2**31)-1, True, "private"])
def test_unrecognized_renderer_failure_logs_only_bounded_process_status(chart_service, exit_code, caplog):
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr="private raw process output", exit_code=exit_code)
    expected = {"renderer_code": "unrecognized_receipt"}
    if exit_code in (-9, 0xC0000005):
        expected["exit_code"] = exit_code
    assert error.details == expected
    assert f"renderer_code=unrecognized_receipt exit_code={expected.get('exit_code')}" in caplog.text
    assert "private" not in caplog.text


@pytest.mark.parametrize("nested_log", [False, True])
def test_native_renderer_diagnostics_require_one_complete_nested_receipt(chart_service, nested_log):
    service, runner = chart_service
    nested = json.dumps({"schemaVersion": 1, "ok": False, "source": "renderer", "error": "private", "diagnostics": [{
        "code": "class/realization-target", "subject": {"diagramType": "class", "path": "/relationships/0"},
        "message": "private", "evidence": {"from": "private"}, "supportedFixes": ["private"],
    }]})
    if nested_log:
        nested = "private log\n" + nested
    error = _failed_chart(service, runner, stderr=_host_error("native/render", {"stderr": nested, "stdout": "private"}))
    assert error.details["renderer_code"] == "native/render"
    if nested_log:
        assert "diagnostics" not in error.details
    else:
        assert error.details["diagnostics"][0]["code"] == "class/realization-target"


@pytest.mark.parametrize("code,outcome", [
    (HUB_ENGINEERING_PROCESS_TIMEOUT, "timed_out"),
    (HUB_ENGINEERING_PROCESS_CANCELLED, "cancelled"),
    (HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED, "output_limit_exceeded"),
    (HUB_ENGINEERING_PROCESS_FAILED, "io_incomplete"),
])
def test_controlled_process_unknown_failures_keep_code_but_not_raw_output(chart_service, code, outcome):
    service, runner = chart_service

    def fail(_command, _options):
        raise HubRuntimeError(code, "C:\\private\\user", retryable=True, details={
            "outcome": outcome, "exit_code": -1, "stdout": "private", "stderr": "private", "duration_seconds": 1,
        })

    runner.callback = fail
    with pytest.raises(HubRuntimeError) as captured:
        service.execute("render", {"registration": {}}, context())
    assert captured.value.code == code
    assert captured.value.retryable is False
    assert captured.value.details == {"outcome": outcome, "exit_code": -1}
    assert "private" not in str(captured.value)
    assert len(runner.calls) == 1
    assert not (runner.calls[0][1]["cwd"] / ".execute.lock").exists()


def test_real_host_schema_failure_is_safe_without_starting_native_or_browser(chart_service, tmp_path):
    node = shutil.which("node")
    assert node, "Node is required for the pure schema error boundary test."
    registration = json.loads((Path(__file__).with_name("fixtures") / "data_chart/class.json").read_text(encoding="utf-8"))
    # A nondefault output forces pure schema preflight before the native callback.
    registration["data"]["meta"]["output"] = "native-preflight.html"
    registration["data"]["relationships"][0]["kind"] = "unsupported-kind"
    data_root = tmp_path / "pure-schema-host"
    data_root.mkdir()
    environment = {name: value for name, value in os.environ.items() if name.upper() in {"SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATH"}}
    environment["CHART_TOOLKIT_DATA_ROOT"] = str(data_root)
    process = subprocess.run(
        [node, str(ASSET_ROOT / "host.mjs")],
        input=json.dumps({"operation": "render", "registration": registration}),
        cwd=data_root, env=environment, capture_output=True, encoding="utf-8", errors="replace", timeout=15,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    assert process.returncode != 0
    assert json.loads(process.stderr)["code"] == "native/schema"
    assert not list(data_root.iterdir())
    service, runner = chart_service
    error = _failed_chart(service, runner, stderr=process.stderr, stdout=process.stdout)
    diagnostic = error.details["diagnostics"][0]
    assert diagnostic["subject"]["path"] == "/relationships/0/kind"
    assert "realization" in diagnostic["evidence"]["allowedValues"]
