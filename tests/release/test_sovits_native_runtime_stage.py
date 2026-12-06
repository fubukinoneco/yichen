"""Execute the native stager's finite path policy and real file hash guard without a model runtime."""
from __future__ import annotations

import json
import hashlib
from pathlib import Path
import shutil
import subprocess


ROOT = Path(__file__).resolve().parents[2]
STAGER = ROOT / "tools/release/stage-windows-sovits-native-files.ps1"
REFERENCE_MODULES = {
    "python-runtime/Lib/site-packages/fsspec/implementations/reference.py":
        "d29eae2633d4d383c47a4b94909588fb214a2154d023c90b59ef7c85e9afc446",
    "python-runtime/Lib/site-packages/torch/utils/_sympy/reference.py":
        "3658c05d73c8bc5cf3708db11b09789e0b138923304be8658945a0bd598f88c3",
}


def _ast_setup() -> str:
    script = "'" + str(STAGER).replace("'", "''") + "'"
    return f"""$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$tokens = $null
$issues = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile({script}, [ref]$tokens, [ref]$issues)
if ($issues.Count -ne 0) {{ throw 'Native stager AST has parse errors' }}
"""


def _run(command: str, records: list[dict]) -> list[dict]:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    result = subprocess.run([pwsh, "-NoProfile", "-NonInteractive", "-Command", command],
        input=json.dumps(records), capture_output=True, text=True, encoding="utf-8", check=False, timeout=60)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def _io_setup() -> str:
    return _ast_setup() + """
$deadline = [Diagnostics.Stopwatch]::StartNew()
foreach ($name in @('Assert-StageBudget', 'Get-OptionalPathAttributes', 'Assert-PlainPath', 'Read-BoundedJson', 'Stream-OwnedFile')) {
    $functions = @($ast.FindAll({ param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq $name
    }, $true))
    if ($functions.Count -ne 1) { throw 'Expected exactly one original I/O guard' }
    . ([scriptblock]::Create($functions[0].Extent.Text))
}
"""


def _tree_setup() -> str:
    return _io_setup() + """
$ProgramOnly = $false
$settings = @($ast.EndBlock.Statements | Where-Object {
    $_ -is [System.Management.Automation.Language.AssignmentStatementAst] -and $_.Left.Extent.Text -cin @(
        '$enumerationOptions', '$enumerationOptions.AttributesToSkip',
        '$enumerationOptions.IgnoreInaccessible', '$enumerationOptions.RecurseSubdirectories')
})
if ($settings.Count -ne 4) { throw 'Expected the production enumeration settings' }
foreach ($setting in $settings) { . ([scriptblock]::Create($setting.Extent.Text)) }
$loops = @($ast.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.WhileStatementAst] -and
    $node.Condition.Extent.Text -ceq '$pending.Count -gt 0'
}, $true))
if ($loops.Count -ne 1) { throw 'Expected exactly one production tree walk' }
$treeScan = [scriptblock]::Create($loops[0].Extent.Text)
"""


def test_runtime_policy_only_allows_the_two_exact_pinned_reference_modules() -> None:
    cases = [{"path": path, "sha256": sha, "allowed": True} for path, sha in REFERENCE_MODULES.items()]
    for path in REFERENCE_MODULES:
        cases.append({"path": path, "sha256": "a" * 64, "allowed": False})
        cases.append({"path": path.upper(), "sha256": REFERENCE_MODULES[path], "allowed": False})
    first_sha = next(iter(REFERENCE_MODULES.values()))
    for path in (
        "minimal/reference.wav", "minimal/reference.json", "minimal/reference.txt",
        "python-runtime/Lib/site-packages/other/reference.py",
        "python-runtime/Lib/site-packages/fsspec/implementations/reference.wav",
        "minimal/voice.json", "python-runtime/pyvenv.cfg",
        "python-runtime/Lib/site-packages/_virtualenv.py", "minimal/run_onnx_inference.py",
        "minimal/private.ckpt", "minimal/private.pth", "unowned/reference.py",
    ):
        cases.append({"path": path, "sha256": first_sha, "allowed": False})
    cases.append({"path": "licenses/NOTICE.txt", "sha256": "a" * 64, "allowed": True})
    command = _ast_setup() + """
$gates = @($ast.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.IfStatementAst] -and
    $node.Parent.Parent -is [System.Management.Automation.Language.ForEachStatementAst] -and
    $node.Clauses[0].Item1.Extent.Text -ceq '$Kind -eq ''runtime''' -and
    $node.Extent.Text.Contains('Runtime manifest path is outside native runtime layout')
}, $true))
if ($gates.Count -ne 1) { throw 'Expected exactly one runtime manifest record policy' }
$policy = [scriptblock]::Create($gates[0].Extent.Text)
$Kind = 'runtime'
$results = foreach ($record in ([Console]::In.ReadToEnd() | ConvertFrom-Json)) {
    $relative = [string]$record.path
    try {
        & $policy
        [pscustomobject]@{path = $relative; allowed = $true; error = $null}
    } catch {
        [pscustomobject]@{path = $relative; allowed = $false; error = $_.Exception.Message}
    }
}
ConvertTo-Json -InputObject @($results) -Depth 4 -Compress
"""
    results = _run(command, cases)
    assert len(results) == len(cases)
    for expected, observed in zip(cases, results):
        assert observed["path"] == expected["path"]
        assert observed["allowed"] is expected["allowed"], observed
        if not expected["allowed"]:
            assert expected["path"] in observed["error"]


def test_a_pinned_manifest_claim_does_not_bypass_real_dependency_content_hashing(tmp_path: Path) -> None:
    payload = b"not the pinned dependency source\n"
    records = []
    for relative, sha in REFERENCE_MODULES.items():
        path = tmp_path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(payload)
        records.append({"path": str(path), "sha256": sha, "length": len(payload)})
    command = _io_setup() + """
$results = foreach ($record in ([Console]::In.ReadToEnd() | ConvertFrom-Json)) {
    try {
        Stream-OwnedFile ([string]$record.path) $null ([string]$record.sha256) ([long]$record.length)
        [pscustomobject]@{path = $record.path; allowed = $true; error = $null}
    } catch {
        [pscustomobject]@{path = $record.path; allowed = $false; error = $_.Exception.Message}
    }
}
ConvertTo-Json -InputObject @($results) -Depth 4 -Compress
"""
    results = _run(command, records)
    assert len(results) == len(records)
    for record, observed in zip(records, results):
        assert observed["allowed"] is False
        assert "Manifest file digest mismatch:" in observed["error"]
        assert record["path"] in observed["error"]
        assert Path(record["path"]).read_bytes() == payload


def test_dotnet_plain_paths_and_streams_keep_missing_destinations_hashes_and_create_new(tmp_path: Path) -> None:
    source = tmp_path / "plain.bin"
    payload = b"bounded native file guard fixture\n"
    source.write_bytes(payload)
    document = tmp_path / "plain.json"
    document.write_text('{"finite":true}', encoding="utf-8")
    target = tmp_path / "new-parent" / "new.bin"
    record = {"source": str(source), "document": str(document), "target": str(target),
        "sha256": hashlib.sha256(payload).hexdigest(), "length": len(payload)}
    command = _io_setup() + """
$fixture = ([Console]::In.ReadToEnd() | ConvertFrom-Json)[0]
Assert-PlainPath $fixture.source
Assert-PlainPath $fixture.target $false
if ($null -ne (Get-OptionalPathAttributes $fixture.target)) { throw 'A missing destination was treated as existing' }
$missingRejected = $false
try { Assert-PlainPath $fixture.target } catch { $missingRejected = $_.Exception.Message -like '*Required plain path is missing*' }
if (-not $missingRejected) { throw 'A required missing file was accepted' }
if (-not (Read-BoundedJson $fixture.document).finite) { throw 'Bounded JSON reading changed' }
Stream-OwnedFile $fixture.source $fixture.target $fixture.sha256 $fixture.length
$existingRejected = $false
try { Stream-OwnedFile $fixture.source $fixture.target $fixture.sha256 $fixture.length } catch { $existingRejected = $true }
if (-not $existingRejected) { throw 'CreateNew destination was overwritten' }
$badHashRejected = $false
try { Stream-OwnedFile $fixture.source $null ('a' * 64) $fixture.length } catch {
    $badHashRejected = $_.Exception.Message -like '*Manifest file digest mismatch:*'
}
if (-not $badHashRejected) { throw 'Changed content was accepted' }
ConvertTo-Json -InputObject @([pscustomobject]@{passed = $true}) -Compress
"""
    assert _run(command, [record]) == [{"passed": True}]
    assert source.read_bytes() == target.read_bytes() == payload


def test_dotnet_ancestor_rechecks_and_tree_walk_reject_directory_junctions(tmp_path: Path) -> None:
    real = tmp_path / "real"
    real.mkdir()
    sentinel = real / "retained.bin"
    sentinel.write_bytes(b"retained")
    checked = tmp_path / "checked"
    checked.mkdir()
    scan = tmp_path / "scan"
    scan.mkdir()
    command = _tree_setup() + """
$fixture = ([Console]::In.ReadToEnd() | ConvertFrom-Json)[0]
$root = [IO.Path]::GetFullPath($fixture.root) + [IO.Path]::DirectorySeparatorChar
$checked = [IO.Path]::GetFullPath((Join-Path $fixture.root 'checked'))
$scan = [IO.Path]::GetFullPath((Join-Path $fixture.root 'scan'))
$link = Join-Path $scan 'linked'
if (-not $checked.StartsWith($root, [StringComparison]::OrdinalIgnoreCase) -or
    -not $link.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { throw 'Fixture path escaped its exact root' }
Assert-PlainPath (Join-Path $checked 'future.bin') $false
[IO.Directory]::Delete($checked)
$checkedCreated = $false
$linkCreated = $false
try {
    [void](New-Item -ItemType Junction -Path $checked -Target $fixture.real)
    $checkedCreated = $true
    [void](New-Item -ItemType Junction -Path $link -Target $fixture.real)
    $linkCreated = $true
    foreach ($path in @((Join-Path $checked 'retained.bin'), (Join-Path $checked 'missing/future.bin'))) {
        $rejected = $false
        try { Assert-PlainPath $path $false } catch { $rejected = $_.Exception.Message -like '*Links/reparse points*' }
        if (-not $rejected) { throw 'An ancestor result was reused or a destination junction was accepted' }
    }
    $source = $scan
    $manifestName = 'manifest.json'
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $observedCount = 0
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($source)
    $treeRejected = $false
    try { . $treeScan } catch { $treeRejected = $_.Exception.Message -like '*Native source tree contains a link:*' }
    if (-not $treeRejected) { throw 'The tree walker followed a directory junction' }
} finally {
    if ($checkedCreated) { [IO.Directory]::Delete($checked) }
    if ($linkCreated) { [IO.Directory]::Delete($link) }
}
ConvertTo-Json -InputObject @([pscustomobject]@{passed = $true}) -Compress
"""
    assert _run(command, [{"root": str(tmp_path), "real": str(real)}]) == [{"passed": True}]
    assert sentinel.read_bytes() == b"retained"
    assert not checked.exists() and not (scan / "linked").exists()


def test_dotnet_enumeration_includes_hidden_system_and_unlisted_files(tmp_path: Path) -> None:
    (tmp_path / "manifest.json").write_bytes(b"manifest")
    (tmp_path / "ordinary.bin").write_bytes(b"ordinary")
    (tmp_path / "hidden-system.bin").write_bytes(b"hidden")
    command = _tree_setup() + """
$fixture = ([Console]::In.ReadToEnd() | ConvertFrom-Json)[0]
$source = [string]$fixture.root
$manifestName = 'manifest.json'
$hidden = Join-Path $source 'hidden-system.bin'
[IO.File]::SetAttributes($hidden, [IO.FileAttributes]::Hidden -bor [IO.FileAttributes]::System)
$paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
[void]$paths.Add('ordinary.bin')
[void]$paths.Add('hidden-system.bin')
$observedCount = 0
$pending = [Collections.Generic.Stack[string]]::new()
$pending.Push($source)
. $treeScan
if ($observedCount -ne 3) { throw 'The tree walk skipped hidden/system files' }
$paths.Remove('hidden-system.bin') | Out-Null
$observedCount = 0
$pending.Push($source)
$unlistedRejected = $false
try { . $treeScan } catch {
    $unlistedRejected = $_.Exception.Message -like '*Native source contains an unlisted file: hidden-system.bin*'
}
if (-not $unlistedRejected) { throw 'An unlisted hidden/system entry was skipped' }
[IO.File]::SetAttributes($hidden, [IO.FileAttributes]::Normal)
ConvertTo-Json -InputObject @([pscustomobject]@{passed = $true}) -Compress
"""
    assert _run(command, [{"root": str(tmp_path)}]) == [{"passed": True}]


def test_optional_attribute_errors_only_collapse_missing_not_wrapped_denial_or_io(tmp_path: Path) -> None:
    command = _io_setup() + """
$fixture = ([Console]::In.ReadToEnd() | ConvertFrom-Json)[0]
$function = @($ast.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Get-OptionalPathAttributes'
}, $true))[0]
$guard = @($function.Body.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.TryStatementAst]
}, $true))
if ($guard.Count -ne 1 -or $guard[0].CatchClauses.Count -ne 1) { throw 'Expected the original exception filter' }
$handler = ($guard[0].CatchClauses[0].Body.Statements | ForEach-Object { $_.Extent.Text }) -join "`n"
$probe = [scriptblock]::Create('param([Exception]$injected) try { throw $injected } catch {' + "`n" + $handler + "`n}")
$wrapped = $null
try { [IO.File]::ReadAllText($fixture.root) | Out-Null } catch { $wrapped = $_.Exception }
if ($wrapped -isnot [Management.Automation.MethodInvocationException] -or
    $wrapped.GetBaseException() -isnot [UnauthorizedAccessException]) { throw 'Expected a real wrapped directory-read denial' }
$cases = @(
    [pscustomobject]@{name = 'missing-file'; failure = [IO.FileNotFoundException]::new('missing'); rejected = $false},
    [pscustomobject]@{name = 'missing-directory'; failure = [IO.DirectoryNotFoundException]::new('missing'); rejected = $false},
    [pscustomobject]@{name = 'denied'; failure = [UnauthorizedAccessException]::new('denied'); rejected = $true},
    [pscustomobject]@{name = 'io'; failure = [IO.IOException]::new('io'); rejected = $true},
    [pscustomobject]@{name = 'denied-with-inner-missing'; failure = [UnauthorizedAccessException]::new('denied', [IO.FileNotFoundException]::new('missing')); rejected = $true},
    [pscustomobject]@{name = 'io-with-inner-missing'; failure = [IO.IOException]::new('io', [IO.FileNotFoundException]::new('missing')); rejected = $true},
    [pscustomobject]@{name = 'wrapped-denied'; failure = $wrapped; rejected = $true}
)
$results = foreach ($case in $cases) {
    $rejected = $false
    try { & $probe $case.failure } catch { $rejected = $true }
    if ($rejected -ne $case.rejected) { throw ('Exception filter changed: ' + $case.name) }
    [pscustomobject]@{name = $case.name; rejected = $rejected}
}
ConvertTo-Json -InputObject @($results) -Depth 4 -Compress
"""
    results = _run(command, [{"root": str(tmp_path)}])
    assert [row["rejected"] for row in results] == [False, False, True, True, True, True, True]


def test_one_entry_budget_covers_metadata_tree_and_stream_boundaries(tmp_path: Path) -> None:
    source = tmp_path / "plain.json"
    source.write_text('{"finite":true}', encoding="utf-8")
    command = _io_setup() + """
$fixture = ([Console]::In.ReadToEnd() | ConvertFrom-Json)[0]
$start = @($ast.EndBlock.Statements | Where-Object {
    $_ -is [System.Management.Automation.Language.AssignmentStatementAst] -and $_.Left.Extent.Text -ceq '$deadline'
})
$sourceStatement = @($ast.EndBlock.Statements | Where-Object {
    $_ -is [System.Management.Automation.Language.AssignmentStatementAst] -and $_.Left.Extent.Text -ceq '$source'
})
if ($start.Count -ne 1 -or $sourceStatement.Count -ne 1 -or
    $start[0].Extent.StartOffset -ge $sourceStatement[0].Extent.StartOffset) { throw 'The shared timer starts after source inspection' }
$deadline = [pscustomobject]@{Elapsed = [TimeSpan]::FromSeconds(1500)}
$stagedFiles = @([pscustomobject]@{path = 'plain.json'})
$pending = [Collections.Generic.Stack[string]]::new()
$pending.Push($fixture.root)
$phases = [Collections.Generic.List[scriptblock]]::new()
$phases.Add({ Assert-PlainPath $fixture.file })
$phases.Add({ Read-BoundedJson $fixture.file })
$phases.Add({ Stream-OwnedFile $fixture.file $null ('a' * 64) 0 })
foreach ($loop in $ast.EndBlock.Statements) {
    if (($loop -is [System.Management.Automation.Language.ForEachStatementAst] -and
         $loop.Variable.Extent.Text -ceq '$record' -and $loop.Condition.Extent.Text -ceq '$stagedFiles') -or
        ($loop -is [System.Management.Automation.Language.WhileStatementAst] -and
         $loop.Condition.Extent.Text -ceq '$pending.Count -gt 0')) {
        $phases.Add([scriptblock]::Create($loop.Extent.Text))
    }
}
if ($phases.Count -ne 6) { throw 'Expected path/JSON/stream and metadata/tree/hash-loop phases' }
foreach ($phase in $phases) {
    $rejected = $false
    try { & $phase } catch { $rejected = $_.Exception.Message -like '*finite 25-minute deadline*' }
    if (-not $rejected) { throw 'A preflight phase ignored its expired shared budget' }
}
ConvertTo-Json -InputObject @([pscustomobject]@{passed = $true}) -Compress
"""
    assert _run(command, [{"root": str(tmp_path), "file": str(source)}]) == [{"passed": True}]
