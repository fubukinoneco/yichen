#requires -Version 7.0

param(
    [string]$BundleRoot = "",
    [string]$ManifestPath = "",
    [ValidateSet('bundled', 'external')][string]$LocalRuntimeLayout = 'bundled'
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $BundleRoot) {
    $BundleRoot = Join-Path $root "build\runtime\llm-workbench-sidecar"
}
if (-not $ManifestPath) {
    $ManifestPath = Join-Path $root "build\runtime\llm-workbench-sidecar-manifest.json"
}
$bundle = (Resolve-Path -LiteralPath $BundleRoot).Path
$manifestFile = (Resolve-Path -LiteralPath $ManifestPath).Path
$executable = Join-Path $bundle "llm-workbench-sidecar.exe"
$resourceRoot = Join-Path $bundle "_internal"
foreach ($requiredRuntimePath in @(
    $executable,
    (Join-Path $resourceRoot "base_library.zip"),
    (Join-Path $resourceRoot "python313.dll"),
    (Join-Path $resourceRoot "tool_packages\browser.service\manifest.json"),
    (Join-Path $resourceRoot "tool_packages\beichen.target\manifest.json"),
    (Join-Path $resourceRoot "tool_packages\resource_index.structure\manifest.json")
)) {
    if (-not (Test-Path -LiteralPath $requiredRuntimePath -PathType Leaf)) {
        throw "LLM Workbench V2 runtime is missing: $requiredRuntimePath"
    }
}

$forbidden = @(
    "core\beichen_hub",
    "core\llm_core",
    "core\yichen_llm_workbench\frontend",
    "sherpa_onnx"
)
foreach ($relative in $forbidden) {
    if (Test-Path -LiteralPath (Join-Path $resourceRoot $relative)) {
        throw "LLM workbench bundle contains forbidden runtime content: $relative"
    }
}

$manifest = Get-Content -Raw -Encoding UTF8 -LiteralPath $manifestFile | ConvertFrom-Json
if (
    $manifest.schema_version -ne 1 -or
    $manifest.runtime_id -ne "llm-workbench-sidecar" -or
    $manifest.runtime_version -ne "0.2.0"
) {
    throw "LLM workbench manifest runtime_id is invalid."
}
$entries = @($manifest.files)
if ($entries.Count -lt 1) {
    throw "LLM workbench manifest contains no files."
}
$bundlePrefix = $bundle.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
$manifestPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$manifestEntriesByPath = @{}
foreach ($entry in $entries) {
    $relative = [string]$entry.path
    $segments = @($relative.Split([char]'/'))
    if (
        [string]::IsNullOrWhiteSpace($relative) -or
        [System.IO.Path]::IsPathRooted($relative) -or
        $relative.Contains('\') -or
        $relative.Contains(':') -or
        $segments.Count -lt 1 -or
        @($segments | Where-Object { $_ -in @("", ".", "..") }).Count -gt 0
    ) {
        throw "LLM workbench manifest path is invalid: $relative"
    }
    if (-not $manifestPaths.Add($relative)) {
        throw "LLM workbench manifest contains a duplicate path: $relative"
    }
    $manifestEntriesByPath[$relative] = $entry
    try {
        $expectedLength = [System.Convert]::ToInt64($entry.length)
    } catch {
        throw "LLM workbench manifest length is invalid: $relative"
    }
    $expectedHash = [string]$entry.sha256
    if ($expectedLength -lt 0 -or $expectedHash -notmatch '^[0-9a-fA-F]{64}$') {
        throw "LLM workbench manifest file metadata is invalid: $relative"
    }
    $path = [System.IO.Path]::GetFullPath((Join-Path $bundle ($relative.Replace('/', '\'))))
    if (-not $path.StartsWith($bundlePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "LLM workbench manifest path escaped the bundle: $relative"
    }
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "LLM workbench manifest file is missing: $relative"
    }
    $hash = Get-Sha256Hex -LiteralPath $path
    if ($hash -ne $expectedHash.ToLowerInvariant() -or (Get-Item -LiteralPath $path).Length -ne $expectedLength) {
        throw "LLM workbench manifest verification failed: $relative"
    }
}
$bundleFiles = @(Get-ChildItem -LiteralPath $bundle -File -Recurse)
if ($bundleFiles.Count -ne $entries.Count) {
    throw "LLM workbench manifest does not describe the complete bundle."
}
foreach ($file in $bundleFiles) {
    $relative = $file.FullName.Substring($bundle.Length).TrimStart([char]'\').Replace('\', '/')
    if (-not $manifestPaths.Contains($relative)) {
        throw "LLM workbench bundle contains an unlisted file: $relative"
    }
}

$localDeployRelative = "_internal/core/yichen_llm_workbench/local_deploy"
$localDeployRoot = Join-Path $bundle "_internal\core\yichen_llm_workbench\local_deploy"
$localManifestPath = Join-Path $localDeployRoot "local_llm_assets.json"
if (-not (Test-Path -LiteralPath $localManifestPath -PathType Leaf)) {
    throw "LLM workbench local asset manifest is unavailable."
}
$localManifest = Get-Content -Raw -Encoding UTF8 -LiteralPath $localManifestPath | ConvertFrom-Json
if ($localManifest.schema_version -ne "1.0" -or $localManifest.purpose -ne "local_resource_classification_trial") {
    throw "LLM workbench local asset manifest identity is invalid."
}
function Assert-LocalAssetManifestEntry {
    param([string]$RelativePath, [long]$Length, [string]$Sha256)
    $relative = "$localDeployRelative/$RelativePath"
    $entry = $manifestEntriesByPath[$relative]
    if ($null -eq $entry) {
        throw "LLM workbench local asset is absent from the bundle manifest: $relative"
    }
    if (
        [long]$entry.length -ne $Length -or
        ([string]$entry.sha256).ToLowerInvariant() -ne $Sha256.ToLowerInvariant()
    ) {
        throw "LLM workbench local asset metadata does not match its pinned manifest: $relative"
    }
}
foreach ($file in $localManifest.runtime.files) {
    $relative = (([string]$localManifest.runtime.directory).TrimEnd("/") + "/" + [string]$file.path)
    if ($LocalRuntimeLayout -eq 'bundled') {
        Assert-LocalAssetManifestEntry -RelativePath $relative -Length ([long]$file.size) -Sha256 ([string]$file.sha256)
    }
}
if ($LocalRuntimeLayout -eq 'external') {
    foreach ($relative in $manifestPaths) {
        if ($relative.StartsWith("$localDeployRelative/runtime/", [StringComparison]::OrdinalIgnoreCase)) {
            throw "External dependency layout must not embed optional local runtime files: $relative"
        }
    }
}
foreach ($model in $localManifest.models) {
    $relative = (([string]$model.directory).TrimEnd("/") + "/" + [string]$model.file.path)
    if ($manifestEntriesByPath.ContainsKey("$localDeployRelative/$relative")) {
        throw "LLM workbench sidecar must not embed model payloads: $relative"
    }
}
foreach ($notice in $localManifest.notices) {
    Assert-LocalAssetManifestEntry -RelativePath ([string]$notice.path) -Length ([long]$notice.size) -Sha256 ([string]$notice.sha256)
}
$projectors = @(Get-ChildItem -LiteralPath $localDeployRoot -Recurse -File -Filter "mmproj*")
if ($projectors.Count -gt 0) {
    throw "LLM workbench local text trial must not bundle vision projector files."
}

$workerStart = New-Object System.Diagnostics.ProcessStartInfo
$workerStart.FileName = $executable
$workerStart.Arguments = "--ocr-worker"
$workerStart.UseShellExecute = $false
$workerStart.CreateNoWindow = $true
$workerStart.RedirectStandardInput = $true
$workerStart.RedirectStandardOutput = $true
$workerStart.RedirectStandardError = $true
$workerProcess = New-Object System.Diagnostics.Process
$workerProcess.StartInfo = $workerStart
$workerStarted = $false
try {
    if (-not $workerProcess.Start()) {
        throw "Failed to start packaged LLM workbench OCR worker."
    }
    $workerStarted = $true
    $workerStdoutTask = $workerProcess.StandardOutput.ReadToEndAsync()
    $workerStderrTask = $workerProcess.StandardError.ReadToEndAsync()
    $workerProbe = [ordered]@{
        protocol = "yichen.llm-workbench-ocr-worker.v1"
        operation = "probe"
        engine = "pp_ocr_v5_mobile_cpu"
        checked_at_unix_ms = 1
        limits = [ordered]@{
            timeout_ms = 5000
            max_input_bytes = 1048576
            max_output_bytes = 262144
            max_rss_bytes = 536870912
        }
    } | ConvertTo-Json -Compress -Depth 4
    $workerProcess.StandardInput.Write($workerProbe)
    $workerProcess.StandardInput.Close()
    if (-not $workerProcess.WaitForExit(15000)) {
        throw "Packaged LLM workbench OCR worker probe timed out; process $($workerProcess.Id) was not terminated."
    }
    $workerStdout = $workerStdoutTask.GetAwaiter().GetResult()
    $workerStderr = $workerStderrTask.GetAwaiter().GetResult()
    if ($workerProcess.ExitCode -ne 0) {
        throw "Packaged LLM workbench OCR worker failed: $workerStderr"
    }
    if ($workerStderr.Trim().Length -ne 0) {
        throw "Packaged LLM workbench OCR worker wrote unexpected stderr output."
    }
    $workerResult = $workerStdout | ConvertFrom-Json
    if (
        $workerResult.ok -ne $true -or
        $workerResult.capability.engine_id -ne "pp-ocrv5-mobile-cpu"
    ) {
        throw "Packaged LLM workbench OCR worker probe response is invalid."
    }
} finally {
    if (-not $workerStarted -or $workerProcess.HasExited) {
        $workerProcess.Dispose()
    }
}

$verifyRoot = Join-Path $root "var\verify"
New-Item -ItemType Directory -Force -Path $verifyRoot | Out-Null
$verifyRootResolved = (Resolve-Path -LiteralPath $verifyRoot).Path.TrimEnd("\")
$dataRoot = Join-Path $verifyRootResolved ("yichen-llm-workbench-" + [guid]::NewGuid().ToString("N"))
$healthVerified = $false
try {
    $health = & $executable `
        --health-check `
        --data-root $dataRoot `
        --resource-root $resourceRoot
    if ($LASTEXITCODE -ne 0) {
        throw "LLM workbench packaged health check failed."
    }
    $result = $health | ConvertFrom-Json
    if ($result.protocol -ne "yichen-llm-workbench-bootstrap.v1" -or $result.status -ne "ready") {
        throw "LLM workbench packaged health response is invalid."
    }
    $healthVerified = $true
} finally {
    if ($healthVerified -and (Test-Path -LiteralPath $dataRoot)) {
        $dataRootResolved = (Resolve-Path -LiteralPath $dataRoot).Path
        if (-not $dataRootResolved.StartsWith($verifyRootResolved + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to remove an LLM workbench verification path outside var\verify."
        }
        Remove-Item -LiteralPath $dataRootResolved -Recurse -Force
    } elseif (-not $healthVerified) {
        Write-Warning "LLM workbench health verification failed; isolated data retained at $dataRoot"
    }
}

$stdioDataRoot = Join-Path $verifyRootResolved ("yichen-llm-workbench-v2-" + [guid]::NewGuid().ToString("N"))
$sessionToken = "c" * 64
$sidecarStart = New-Object System.Diagnostics.ProcessStartInfo
$sidecarStart.FileName = $executable
$sidecarStart.UseShellExecute = $false
$sidecarStart.CreateNoWindow = $true
$sidecarStart.RedirectStandardInput = $true
$sidecarStart.RedirectStandardOutput = $true
$sidecarStart.RedirectStandardError = $true
$sidecarStart.WorkingDirectory = $bundle
$sidecarStart.Environment["YICHEN_LLM_WORKBENCH_SESSION_TOKEN"] = $sessionToken
$sidecarStart.ArgumentList.Add("--staged-stdio")
$sidecarStart.ArgumentList.Add("--data-root")
$sidecarStart.ArgumentList.Add($stdioDataRoot)
$sidecarStart.ArgumentList.Add("--resource-root")
$sidecarStart.ArgumentList.Add($resourceRoot)
$sidecarProcess = New-Object System.Diagnostics.Process
$sidecarProcess.StartInfo = $sidecarStart
$sidecarStarted = $false
$stdioVerified = $false
$shutdownSent = $false
$stdinClosed = $false
$exitWaitAttempted = $false

function Write-SidecarFrame {
    param(
        [System.Diagnostics.Process]$Process,
        [System.Collections.IDictionary]$Frame
    )
    $Process.StandardInput.WriteLine(($Frame | ConvertTo-Json -Compress -Depth 12))
    $Process.StandardInput.Flush()
}

function Read-SidecarFrame {
    param([System.Diagnostics.Process]$Process, [int]$TimeoutMilliseconds = 60000)
    $read = $Process.StandardOutput.ReadLineAsync()
    if (-not $read.Wait($TimeoutMilliseconds)) {
        throw "Packaged LLM Workbench V2 sidecar response timed out."
    }
    $line = $read.GetAwaiter().GetResult()
    if ([string]::IsNullOrWhiteSpace($line)) {
        throw "Packaged LLM Workbench V2 sidecar exited before responding."
    }
    return $line | ConvertFrom-Json
}

function Get-SidecarResponseField {
    param([object]$Value, [string]$Name)
    if ($null -eq $Value) { return $null }
    $property = $Value.PSObject.Properties[$Name]
    if ($null -eq $property -or $property.Name -cne $Name) { return $null }
    return $property.Value
}

function Format-SidecarResponse {
    param([string]$Operation, [object]$Frame)
    $fields = foreach ($value in @(
        $Operation,
        (Get-SidecarResponseField -Value $Frame -Name "type"),
        (Get-SidecarResponseField -Value $Frame -Name "code")
    )) {
        if ($value -is [string] -and $value -cmatch '^[a-zA-Z0-9_.:-]{1,160}$') { $value }
        else { "<missing-or-invalid>" }
    }
    return "operation=$($fields[0]) type=$($fields[1]) code=$($fields[2])"
}

function Assert-SidecarFailure {
    param([string]$Operation, [object]$Frame, [string]$Code, [switch]$RejectAdoption)
    $type = Get-SidecarResponseField -Value $Frame -Name "type"
    $actualCode = Get-SidecarResponseField -Value $Frame -Name "code"
    if ($type -cne "failure" -or $actualCode -cne $Code) {
        throw "Packaged sidecar unexpected rejection: $(Format-SidecarResponse -Operation $Operation -Frame $Frame); expected failure/$Code."
    }
    if ($RejectAdoption) {
        $payload = Get-SidecarResponseField -Value $Frame -Name "payload"
        foreach ($value in @($Frame, $payload)) {
            if ($null -ne $value -and @($value.PSObject.Properties.Name | Where-Object { $_ -in @("admitted", "execution_ref") }).Count -gt 0) {
                throw "Packaged sidecar unconfigured Task response contains adoption fields: $(Format-SidecarResponse -Operation $Operation -Frame $Frame)"
            }
        }
    }
}

function Get-SidecarRuntimeMode {
    param([object]$RuntimeHealth)
    $health = Get-SidecarResponseField -Value $RuntimeHealth -Name "payload"
    if (
        (Get-SidecarResponseField -Value $RuntimeHealth -Name "type") -cne "result" -or
        (Get-SidecarResponseField -Value $health -Name "protocol") -cne "yichen.llm-workbench-sidecar.v2" -or
        (Get-SidecarResponseField -Value $health -Name "status") -cne "ready"
    ) {
        throw "Packaged sidecar ready health is invalid: $(Format-SidecarResponse -Operation 'system.health' -Frame $RuntimeHealth)"
    }
    $ocr = Get-SidecarResponseField -Value $health -Name "ocr"
    if ((Get-SidecarResponseField -Value $ocr -Name "status") -cne "healthy") {
        throw "Packaged sidecar OCR health is not healthy."
    }
    foreach ($name in @("registered_models", "task_count", "active_tasks")) {
        $value = Get-SidecarResponseField -Value $ocr -Name $name
        $expected = if ($name -eq "registered_models") { 2 } else { 0 }
        if (($value -isnot [int] -and $value -isnot [long]) -or $value -ne $expected) {
            throw "Packaged sidecar OCR health $name is invalid."
        }
    }
    if (@($health.PSObject.Properties.Name) -notcontains "chat") { return "configured" }
    $chat = Get-SidecarResponseField -Value $health -Name "chat"
    if (
        $null -eq $chat -or @($chat.PSObject.Properties).Count -ne 2 -or
        (Get-SidecarResponseField -Value $chat -Name "status") -cne "unconfigured" -or
        (Get-SidecarResponseField -Value $chat -Name "diagnostic_code") -cne "llm.workbench.chat_unconfigured"
    ) {
        throw "Packaged sidecar chat health is neither configured nor exactly unconfigured."
    }
    return "unconfigured"
}

$requestSequence = 0
function Invoke-SidecarOperation {
    param(
        [System.Diagnostics.Process]$Process,
        [string]$Operation,
        [System.Collections.IDictionary]$Payload,
        [int]$TimeoutMilliseconds = 60000
    )
    $script:requestSequence += 1
    $requestId = "v2-package-$script:requestSequence"
    Write-SidecarFrame -Process $Process -Frame ([ordered]@{
        type = "request"
        protocol_version = 3
        request_id = $requestId
        operation = $Operation
        trace = [ordered]@{
            trace_id = "1" * 32
            span_id = "2" * 16
        }
        payload = $Payload
        max_output_bytes = 1048576
    })
    $response = Read-SidecarFrame -Process $Process -TimeoutMilliseconds $TimeoutMilliseconds
    if (
        (Get-SidecarResponseField -Value $response -Name "request_id") -cne $requestId -or
        (Get-SidecarResponseField -Value $response -Name "protocol_version") -ne 3
    ) {
        throw "Packaged sidecar response correlation failed: $(Format-SidecarResponse -Operation $Operation -Frame $response)"
    }
    return $response
}

function Invoke-SidecarContractChecks {
    param([System.Diagnostics.Process]$Process, [object]$RuntimeHealth)
    $mode = Get-SidecarRuntimeMode -RuntimeHealth $RuntimeHealth
    $snapshot = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.control.snapshot" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.control.snapshot"
        })
    if (
        $snapshot.type -ne "result" -or
        $snapshot.payload.operation -ne "llm.control.snapshot.result"
    ) {
        throw "Packaged sidecar standard Control snapshot failed."
    }

    $ocrCatalog = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.ocr.catalog" `
        -Payload @{}
    if (
        $ocrCatalog.type -ne "result" -or
        $ocrCatalog.payload.protocol -ne "yichen.llm-workbench.ocr.v1" -or
        @($ocrCatalog.payload.models).Count -ne 2
    ) {
        throw "Packaged sidecar standard OCR catalog failed."
    }
    $settingsRevision = [int]$snapshot.payload.settings.settings_revision
    $apply = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.control.apply" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.control.apply"
            caller_idempotency_key = "package-context-128k"
            expected_settings_revision = $settingsRevision
            patch = [ordered]@{ compression_target_tokens = 128000 }
        })
    if (
        $apply.type -ne "result" -or
        $apply.payload.operation -ne "llm.control.apply.result" -or
        $apply.payload.disposition -notin @("applied", "no-change", "replayed")
    ) {
        throw "Packaged sidecar standard Control apply failed."
    }

    $controlInjected = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.control.snapshot" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.control.snapshot"
            caller_grant = [ordered]@{ authenticated = $true }
        })
    Assert-SidecarFailure -Operation "llm.control.snapshot" -Frame $controlInjected -Code "llm.workbench.request_invalid"

    $injected = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.task.list" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.task.list"
            caller_grant = [ordered]@{ authenticated = $true }
        })
    $injectedCode = if ($mode -ceq "unconfigured") { "llm.workbench.runtime_not_started" } else { "llm.workbench.request_invalid" }
    Assert-SidecarFailure -Operation "llm.task.list" -Frame $injected -Code $injectedCode

    $submit = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.task.submit" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.task.submit"
            caller_idempotency_key = "package-submit-cancel"
            task_port_ref = "port:llm-workbench-sidecar-v2"
            goal = "Accept this package smoke task and then honor cancellation."
            acceptance_contract = [ordered]@{
                summary = "The task lifecycle closes through the standard port."
                criteria = @("A terminal report can be acknowledged.")
            }
        })
    if ($mode -ceq "unconfigured") {
        Assert-SidecarFailure -Operation "llm.task.submit" -Frame $submit -Code "llm.workbench.chat_unconfigured" -RejectAdoption
        return "unavailable_chat_unconfigured"
    }
    if ($submit.type -ne "result" -or $submit.payload.admitted -ne $true) {
        throw "Packaged sidecar standard Task submit failed: $(Format-SidecarResponse -Operation 'llm.task.submit' -Frame $submit)"
    }
    $executionRef = [string]$submit.payload.execution_ref
    $cancel = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.task.cancel" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.task.cancel"
            caller_idempotency_key = "package-submit-cancel-request"
            execution_ref = $executionRef
            reason = "Complete the bounded package lifecycle smoke test."
        })
    if ($cancel.type -ne "result" -or $cancel.payload.operation -ne "llm.task.cancel.result") {
        throw "Packaged sidecar standard Task cancel failed."
    }

    $terminalReport = $null
    for ($attempt = 0; $attempt -lt 240 -and $null -eq $terminalReport; $attempt += 1) {
        $pull = Invoke-SidecarOperation `
            -Process $Process `
            -Operation "llm.task.terminal-report.pull" `
            -Payload ([ordered]@{
                schema_version = "2.0"
                operation = "llm.task.terminal-report.pull"
                limit = 10
            })
        if ($pull.type -ne "result") {
            throw "Packaged sidecar terminal report pull failed: $(Format-SidecarResponse -Operation 'llm.task.terminal-report.pull' -Frame $pull)"
        }
        $terminalReport = @($pull.payload.reports) |
            Where-Object { $_.execution_ref -eq $executionRef } |
            Select-Object -First 1
        if ($null -eq $terminalReport) {
            Start-Sleep -Milliseconds 250
        }
    }
    if ($null -eq $terminalReport) {
        throw "Packaged sidecar did not publish the cancelled Task terminal report."
    }
    $ack = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.task.terminal-report.ack" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.task.terminal-report.ack"
            caller_idempotency_key = "package-terminal-report-ack"
            report_ref = [string]$terminalReport.report_ref
            disposition = "accepted"
        })
    if ($ack.type -ne "result" -or $ack.payload.acknowledged -ne $true) {
        throw "Packaged sidecar terminal report acknowledgement failed."
    }
    return "lifecycle_verified"
}

try {
    $initializationClock = [System.Diagnostics.Stopwatch]::StartNew()
    if (-not $sidecarProcess.Start()) {
        throw "Failed to start packaged LLM Workbench V2 sidecar."
    }
    $sidecarStarted = $true
    $stderrTask = $sidecarProcess.StandardError.ReadToEndAsync()
    Write-SidecarFrame -Process $sidecarProcess -Frame ([ordered]@{
        type = "hello"
        protocol_version = 3
        session_token = $sessionToken
    })
    $hello = Read-SidecarFrame -Process $sidecarProcess -TimeoutMilliseconds 8000
    if ($hello.type -ne "hello_accepted" -or $hello.protocol_version -ne 3) {
        throw "Packaged LLM Workbench V2 sidecar authentication failed."
    }

    while ($true) {
        $remaining = 180000 - $initializationClock.ElapsedMilliseconds
        if ($remaining -le 0) {
            throw "Packaged sidecar initialization deadline expired."
        }
        $runtimeHealth = Invoke-SidecarOperation `
            -Process $sidecarProcess `
            -Operation "system.health" `
            -Payload @{} `
            -TimeoutMilliseconds ([int][Math]::Min(8000, $remaining))
        if (
            $runtimeHealth.type -ne "result" -or
            $runtimeHealth.payload.protocol -ne "yichen.llm-workbench-sidecar.v2" -or
            $runtimeHealth.payload.status -notin @("starting", "ready")
        ) {
            throw "Packaged sidecar did not publish the V2 runtime."
        }
        if ($runtimeHealth.payload.status -eq "ready") { break }
        Start-Sleep -Milliseconds 250
    }

    $taskVerification = Invoke-SidecarContractChecks -Process $sidecarProcess -RuntimeHealth $runtimeHealth

    Write-SidecarFrame -Process $sidecarProcess -Frame ([ordered]@{
        type = "shutdown"
        protocol_version = 3
    })
    $shutdownSent = $true
    $sidecarProcess.StandardInput.Close()
    $stdinClosed = $true
    $stdoutTask = $sidecarProcess.StandardOutput.ReadToEndAsync()
    $exitWaitAttempted = $true
    if (-not $sidecarProcess.WaitForExit(60000)) {
        throw "Packaged LLM Workbench V2 sidecar did not stop cleanly."
    }
    if (-not [System.Threading.Tasks.Task]::WaitAll([System.Threading.Tasks.Task[]]@($stdoutTask, $stderrTask), 8000)) {
        throw "Packaged LLM Workbench V2 sidecar output streams did not reach EOF."
    }
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    if ($sidecarProcess.ExitCode -ne 0) {
        throw "Packaged LLM Workbench V2 sidecar exited with code $($sidecarProcess.ExitCode)."
    }
    if ($stdout.Length -ne 0) {
        throw "Packaged LLM Workbench V2 sidecar wrote unexpected trailing stdout output."
    }
    if ($stderr.Trim().Length -ne 0) {
        throw "Packaged LLM Workbench V2 sidecar wrote unexpected stderr output."
    }
    $stdioVerified = $true
} finally {
    if ($sidecarStarted -and -not $sidecarProcess.HasExited) {
        if (-not $shutdownSent) {
            try {
                Write-SidecarFrame -Process $sidecarProcess -Frame ([ordered]@{ type = "shutdown"; protocol_version = 3 })
            } catch {
                Write-Warning "LLM Workbench verification shutdown frame could not be sent."
            }
        }
        if (-not $stdinClosed) {
            try { $sidecarProcess.StandardInput.Close() } catch {
                Write-Warning "LLM Workbench verification stdin could not be closed."
            }
        }
        if (-not $exitWaitAttempted) {
            try {
                if (-not $sidecarProcess.WaitForExit(60000)) {
                    Write-Warning "LLM Workbench verification process $($sidecarProcess.Id) did not exit naturally; it was not terminated."
                }
            } catch {
                Write-Warning "LLM Workbench verification natural exit could not be confirmed."
            }
        }
    }
    if (-not $sidecarStarted -or $sidecarProcess.HasExited) {
        $sidecarProcess.Dispose()
    }
    if ($stdioVerified -and (Test-Path -LiteralPath $stdioDataRoot)) {
        $stdioDataRootResolved = (Resolve-Path -LiteralPath $stdioDataRoot).Path
        if (-not $stdioDataRootResolved.StartsWith($verifyRootResolved + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to remove an LLM Workbench V2 verification path outside var\verify."
        }
        Remove-Item -LiteralPath $stdioDataRootResolved -Recurse -Force
    } elseif (-not $stdioVerified) {
        Write-Warning "LLM Workbench verification failed; isolated data retained at $stdioDataRoot"
    }
}

if ($taskVerification -ceq "unavailable_chat_unconfigured") {
    Write-Output "LLM Workbench Task lifecycle unavailable: llm.workbench.chat_unconfigured; no admission or lifecycle success asserted."
} else {
    Write-Output "LLM Workbench configured Task submit/cancel/pull/ack lifecycle verified."
}
Write-Output "YiChen LLM workbench sidecar bundle verified at $bundle"
