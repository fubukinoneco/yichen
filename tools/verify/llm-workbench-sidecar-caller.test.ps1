#requires -Version 7.0

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $PSScriptRoot "..\sidecar\verify-llm-workbench-sidecar.ps1"), [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count -ne 0) { throw "The packaged Workbench verifier has syntax errors." }
$functionNames = @(
    "Get-SidecarResponseField", "Format-SidecarResponse", "Assert-SidecarFailure",
    "Get-SidecarRuntimeMode", "Invoke-SidecarContractChecks", "Invoke-SidecarOperation"
)
$definitions = @{}
foreach ($name in $functionNames) {
    $matches = @($ast.FindAll({ param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $true))
    if ($matches.Count -ne 1) { throw "Expected exactly one verifier function: $name" }
    $definitions[$name] = $matches[0].Extent.Text
    # Load caller functions only. No manifest scan, native process or verifier entry point runs.
    . ([ScriptBlock]::Create($definitions[$name]))
}

$script:assertions = 0
function Assert-Fixture {
    param([bool]$Condition, [string]$Message)
    $script:assertions += 1
    if (-not $Condition) { throw $Message }
}
function Assert-Rejected {
    param([scriptblock]$Action, [string]$Case, [string]$MessagePattern = "*")
    $failure = $null
    try { & $Action | Out-Null } catch { $failure = $_ }
    Assert-Fixture ($null -ne $failure) "$Case was unexpectedly accepted."
    if ($null -ne $failure) {
        Assert-Fixture ($failure.Exception.Message -like $MessagePattern) "$Case failed for an unexpected reason: $($failure.Exception.Message)"
    }
}
function Convert-Fixture {
    param([object]$Value)
    return ($Value | ConvertTo-Json -Compress -Depth 20 | ConvertFrom-Json -Depth 20)
}
function New-HealthFixture {
    param([switch]$Configured)
    $payload = [ordered]@{
        protocol = "yichen.llm-workbench-sidecar.v2"
        status = "ready"
        ocr = [ordered]@{ status = "healthy"; registered_models = 2; task_count = 0; active_tasks = 0 }
    }
    if (-not $Configured) {
        $payload.chat = [ordered]@{ status = "unconfigured"; diagnostic_code = "llm.workbench.chat_unconfigured" }
    }
    return Convert-Fixture @{ type = "result"; payload = $payload }
}
function New-FailureFixture {
    param([string]$Code)
    return Convert-Fixture @{ type = "failure"; code = $Code }
}
function Reset-Scenario {
    param([switch]$Configured)
    $script:configured = [bool]$Configured
    $script:calls = [Collections.Generic.List[object]]::new()
    $script:overrides = @{}
    $script:pulls = 0
    $script:sleeps = 0
}
function Invoke-SidecarOperation {
    param([object]$Process, [string]$Operation, [Collections.IDictionary]$Payload, [int]$TimeoutMilliseconds)
    $script:calls.Add([pscustomobject]@{ operation = $Operation; payload = $Payload })
    $key = if ($Operation -eq "llm.control.snapshot" -and $Payload.Contains("caller_grant")) { "control-injected" } else { $Operation }
    if ($script:overrides.ContainsKey($key)) { return $script:overrides[$key] }
    switch ($key) {
        "llm.control.snapshot" { return Convert-Fixture @{ type = "result"; payload = @{ operation = "llm.control.snapshot.result"; settings = @{ settings_revision = 7 } } } }
        "llm.ocr.catalog" { return Convert-Fixture @{ type = "result"; payload = @{ protocol = "yichen.llm-workbench.ocr.v1"; models = @(@{ id = 1 }, @{ id = 2 }) } } }
        "llm.control.apply" { return Convert-Fixture @{ type = "result"; payload = @{ operation = "llm.control.apply.result"; disposition = "applied" } } }
        "control-injected" { return New-FailureFixture "llm.workbench.request_invalid" }
        "llm.task.list" { return New-FailureFixture $(if ($script:configured) { "llm.workbench.request_invalid" } else { "llm.workbench.runtime_not_started" }) }
        "llm.task.submit" {
            if (-not $script:configured) { return New-FailureFixture "llm.workbench.chat_unconfigured" }
            return Convert-Fixture @{ type = "result"; payload = @{ admitted = $true; execution_ref = "execution:fixture" } }
        }
        "llm.task.cancel" { return Convert-Fixture @{ type = "result"; payload = @{ operation = "llm.task.cancel.result" } } }
        "llm.task.terminal-report.pull" {
            $script:pulls += 1
            $reports = if ($script:pulls -eq 1) { @() } else { @(@{ execution_ref = "execution:fixture"; report_ref = "report:fixture" }) }
            return Convert-Fixture @{ type = "result"; payload = @{ reports = @($reports) } }
        }
        "llm.task.terminal-report.ack" { return Convert-Fixture @{ type = "result"; payload = @{ acknowledged = $true } } }
        default { throw "Unexpected fixture operation: $key" }
    }
}
function Start-Sleep { param([int]$Milliseconds) $script:sleeps += 1 }

$process = [System.Diagnostics.Process]::new()
try {
    Reset-Scenario
    $result = Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture)
    Assert-Fixture ($result -ceq "unavailable_chat_unconfigured") "NoChat was claimed as a Task lifecycle success."
    $expected = "llm.control.snapshot,llm.ocr.catalog,llm.control.apply,llm.control.snapshot,llm.task.list,llm.task.submit"
    Assert-Fixture (($script:calls.operation -join ",") -ceq $expected) "NoChat omitted a common contract or entered the Task lifecycle."
    Assert-Fixture ($script:calls[3].payload.caller_grant.authenticated -eq $true) "Common Control schema rejection omitted the authority injection."
    Assert-Fixture ($script:calls[4].payload.caller_grant.authenticated -eq $true) "NoChat Task unavailable check omitted the original authority injection."
    Assert-Fixture ($script:calls[2].payload.expected_settings_revision -eq 7) "Control apply lost the snapshot revision."

    Reset-Scenario -Configured
    $result = Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture -Configured)
    Assert-Fixture ($result -ceq "lifecycle_verified") "Configured Task lifecycle was not verified."
    $expected += ",llm.task.cancel,llm.task.terminal-report.pull,llm.task.terminal-report.pull,llm.task.terminal-report.ack"
    Assert-Fixture (($script:calls.operation -join ",") -ceq $expected) "Configured submit/cancel/pull/ack sequence was reduced."
    Assert-Fixture ($script:pulls -eq 2 -and $script:sleeps -eq 1) "Configured terminal-report polling was bypassed."
    Assert-Fixture ($script:calls[5].payload.task_port_ref -ceq "port:llm-workbench-sidecar-v2") "The original smoke Task port changed."
    Assert-Fixture ($script:calls[5].payload.caller_idempotency_key -ceq "package-submit-cancel") "The original smoke idempotency key changed."
    Assert-Fixture ($script:calls[6].payload.execution_ref -ceq "execution:fixture") "Cancellation did not use the admitted execution reference."
    Assert-Fixture ($script:calls[9].payload.report_ref -ceq "report:fixture" -and $script:calls[9].payload.disposition -ceq "accepted") "Acknowledgement did not use the matching terminal report."

    foreach ($configuredCase in @($false, $true)) {
        foreach ($badControl in @(
            (Convert-Fixture @{ type = "result"; payload = @{ secret = "DO_NOT_PRINT_PAYLOAD" } }),
            (New-FailureFixture "llm.workbench.runtime_not_started")
        )) {
            Reset-Scenario -Configured:$configuredCase
            $script:overrides["control-injected"] = $badControl
            Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture -Configured:$configuredCase) } "Common authority rejection" "*operation=llm.control.snapshot type=*code=*"
            Assert-Fixture ($script:calls.Count -eq 4) "A failed common schema rejection continued into Task operations."
        }
        Reset-Scenario -Configured:$configuredCase
        $script:overrides["llm.task.list"] = New-FailureFixture $(if ($configuredCase) { "llm.workbench.runtime_not_started" } else { "llm.workbench.request_invalid" })
        Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture -Configured:$configuredCase) } "Mode-specific Task injection rejection" "*operation=llm.task.list*"
        Reset-Scenario -Configured:$configuredCase
        $script:overrides["llm.task.list"] = Convert-Fixture @{ type = "result"; payload = @{} }
        Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture -Configured:$configuredCase) } "Task injection unexpectedly returned a result" "*operation=llm.task.list type=result*"
    }

    $badSubmits = @(
        (Convert-Fixture @{ type = "result"; payload = @{ admitted = $true; execution_ref = "execution:unexpected" } }),
        (Convert-Fixture @{ type = "result"; payload = @{ admitted = $false } }),
        (New-FailureFixture "llm.workbench.runtime_not_started"),
        (New-FailureFixture "llm.workbench.request_invalid"),
        (Convert-Fixture @{ type = "failure" }),
        (Convert-Fixture @{ type = "failure"; code = "llm.workbench.chat_unconfigured"; admitted = $false }),
        (Convert-Fixture @{ type = "failure"; code = "llm.workbench.chat_unconfigured"; execution_ref = $null }),
        (Convert-Fixture @{ type = "failure"; code = "llm.workbench.chat_unconfigured"; payload = @{ admitted = $false } }),
        (Convert-Fixture @{ type = "failure"; code = "llm.workbench.chat_unconfigured"; payload = @{ execution_ref = $null } })
    )
    foreach ($badSubmit in $badSubmits) {
        Reset-Scenario
        $script:overrides["llm.task.submit"] = $badSubmit
        Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture) } "NoChat submit rejection" "*operation=llm.task.submit*"
        Assert-Fixture ($script:calls.Count -eq 6) "An invalid NoChat submit entered cancel/pull/ack."
    }

    $badHealthChanges = @(
        { param($h) $h.type = "failure" },
        { param($h) $h.payload.status = "starting" },
        { param($h) $h.payload.protocol = "other.protocol" },
        { param($h) $h.payload.chat = $null },
        { param($h) $h.payload.chat.status = "configured" },
        { param($h) $h.payload.chat.diagnostic_code = "llm.workbench.runtime_not_started" },
        { param($h) $h.payload.chat.PSObject.Properties.Remove("status"); $h.payload.chat | Add-Member Status "unconfigured" },
        { param($h) $h.payload.chat | Add-Member extra "unexpected" },
        { param($h) $h.payload.ocr = $null },
        { param($h) $h.payload.ocr.status = "unhealthy" },
        { param($h) $h.payload.ocr.registered_models = 1 },
        { param($h) $h.payload.ocr.registered_models = "2" },
        { param($h) $h.payload.ocr.task_count = $null },
        { param($h) $h.payload.ocr.task_count = "0" },
        { param($h) $h.payload.ocr.task_count = $false },
        { param($h) $h.payload.ocr.task_count = 0.0 },
        { param($h) $h.payload.ocr.PSObject.Properties.Remove("task_count") },
        { param($h) $h.payload.ocr.active_tasks = $null },
        { param($h) $h.payload.ocr.active_tasks = 1 },
        { param($h) $h.payload.ocr.PSObject.Properties.Remove("active_tasks") }
    )
    foreach ($change in $badHealthChanges) {
        Reset-Scenario
        $health = New-HealthFixture
        & $change $health
        Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth $health } "Inexact runtime health"
        Assert-Fixture ($script:calls.Count -eq 0) "Invalid runtime health reached Control or Task operations."
    }

    foreach ($operation in @("llm.task.submit", "llm.task.cancel", "llm.task.terminal-report.pull", "llm.task.terminal-report.ack")) {
        Reset-Scenario -Configured
        $script:overrides[$operation] = New-FailureFixture "llm.workbench.operation_failed"
        Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture -Configured) } "Configured $operation failure"
        Assert-Fixture ($script:calls[-1].operation -ceq $operation) "Configured $operation failure was ignored."
    }
    foreach ($badResult in @(
        @{ operation = "llm.task.submit"; payload = @{ admitted = $false; execution_ref = "execution:fixture" } },
        @{ operation = "llm.task.cancel"; payload = @{ operation = "llm.task.list.result" } },
        @{ operation = "llm.task.terminal-report.ack"; payload = @{ acknowledged = $false } }
    )) {
        Reset-Scenario -Configured
        $script:overrides[$badResult.operation] = Convert-Fixture @{ type = "result"; payload = $badResult.payload }
        Assert-Rejected { Invoke-SidecarContractChecks -Process $process -RuntimeHealth (New-HealthFixture -Configured) } "Configured $($badResult.operation) invalid result"
        Assert-Fixture ($script:calls[-1].operation -ceq $badResult.operation) "Configured lifecycle accepted an invalid result."
    }

    $summary = Format-SidecarResponse -Operation "llm.task.list" -Frame (Convert-Fixture @{
        type = "failure"; code = "llm.workbench.runtime_not_started"; payload = @{ secret = "DO_NOT_PRINT_PAYLOAD" }
    })
    Assert-Fixture ($summary -ceq "operation=llm.task.list type=failure code=llm.workbench.runtime_not_started") "Response diagnostics included payload or hid the actual code."

    . ([ScriptBlock]::Create($definitions["Invoke-SidecarOperation"]))
    function Write-SidecarFrame { param([object]$Process, [Collections.IDictionary]$Frame) $script:lastRequest = $Frame }
    function Read-SidecarFrame {
        param([object]$Process, [int]$TimeoutMilliseconds)
        return Convert-Fixture @{ type = "failure"; protocol_version = $script:responseVersion; request_id = $script:responseId; code = "llm.workbench.request_invalid" }
    }
    $script:requestSequence = 0
    $script:responseVersion = 3
    $script:responseId = "v2-package-1"
    $correlated = Invoke-SidecarOperation -Process $process -Operation "llm.task.list" -Payload @{}
    Assert-Fixture ($correlated.request_id -ceq "v2-package-1" -and $script:lastRequest.request_id -ceq "v2-package-1") "Caller lost exact request correlation."
    Assert-Rejected { Invoke-SidecarOperation -Process $process -Operation "llm.task.list" -Payload @{} } "Mismatched response request ID" "*response correlation failed*"
    $script:responseId = "v2-package-3"
    $script:responseVersion = 2
    Assert-Rejected { Invoke-SidecarOperation -Process $process -Operation "llm.task.list" -Payload @{} } "Mismatched response protocol" "*response correlation failed*"
} finally {
    $process.Dispose()
}

[pscustomobject]@{
    kind = "llm_workbench_packaged_caller_pure_fixture"
    assertions_passed = $script:assertions
    native_processes_started = 0
    model_calls = 0
    production_configuration_writes = 0
} | ConvertTo-Json
