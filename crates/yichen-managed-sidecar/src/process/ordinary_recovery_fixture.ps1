function Write-Frame($frame) {
    [Console]::Out.WriteLine(($frame | ConvertTo-Json -Compress -Depth 8))
}
function Reply($request, $payload) {
    Write-Frame @{type='result'; protocol_version=$request.protocol_version;
        request_id=$request.request_id; sequence=2; payload=$payload}
}
function Send-Callback($request, $suffix) {
    Write-Frame @{type='host_request'; protocol_version=$request.protocol_version;
        parent_request_id=$request.request_id; gateway_request_id=($request.request_id + $suffix);
        operation='fixture.authorize'; payload=@{}}
}
function Finish-Held($request) {
    Write-Frame @{type='event'; protocol_version=$request.protocol_version;
        request_id=$request.request_id; sequence=1; event='status'; payload=@{late=$true}}
    Reply $request @{late=$true}
    Write-Frame @{type='cancel_accepted'; protocol_version=$request.protocol_version;
        request_id=$request.request_id; accepted=$false}
}

$held = @{}
$healthCount = 0
$firstHealth = $null
$scenario = $env:BEICHEN_FIXTURE_SCENARIO
while ($null -ne ($line = [Console]::In.ReadLine())) {
    [IO.File]::AppendAllText($env:BEICHEN_FIXTURE_LOG, $line + [Environment]::NewLine)
    $request = ConvertFrom-Json -InputObject $line
    if ($request.type -eq 'shutdown') { break }
    if ($request.type -ne 'request') { continue }
    if ($request.operation -eq 'system.health') {
        ++$healthCount
        foreach ($entry in $held.Values) {
            if ($entry.payload.probe_callback) { Send-Callback $entry '-probe' }
        }
        $reportedGeneration = if ($scenario -eq 'wrong_generation') { 9 } else { 1 }
        $snapshot = @{status='ready'; protocol='beichen-sidecar-bootstrap.v2';
            bootstrap_contract='beichen.supervised.v1'; worker_mode='normal';
            runtime_state='ready'; stage='bootstrap.ready'; progress_sequence=7;
            incident_id=$null; diagnostic_code=$null;
            effects_gate_state='open'; effects_gate_enforced=$true;
            worker_generation=$reportedGeneration; data_generation='fixture-data'}
        if ($scenario -eq 'stale_health') {
            if ($healthCount -eq 1) { $firstHealth = $request }
            if ($healthCount -eq 2) { Reply $firstHealth $snapshot }
            continue
        }
        if ($scenario -eq 'alternating' -and $healthCount -eq 5) { continue }
        if ($scenario -eq 'release_slot' -and $healthCount -eq 6) {
            Finish-Held $held['slot-0']
            $held.Remove('slot-0')
        }
        Reply $request $snapshot
        continue
    }
    if ($request.operation -eq 'fixture.malformed') {
        [Console]::Out.WriteLine('{not-a-frame')
        continue
    }
    if ($request.payload.mutate) {
        [IO.File]::AppendAllText($env:BEICHEN_FIXTURE_WRITES, $request.request_id + [Environment]::NewLine)
    }
    if ($request.payload.hold) {
        $held[$request.request_id] = $request
        if ($request.payload.start_callback) { Send-Callback $request '-started' }
        continue
    }
    if ($request.payload.release) {
        $old = $held[$request.payload.release]
        Send-Callback $old '-late'
        Finish-Held $old
        $held.Remove($request.payload.release)
    }
    Reply $request @{id=$request.request_id}
}
