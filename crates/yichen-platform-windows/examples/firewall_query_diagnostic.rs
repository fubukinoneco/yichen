use std::path::PathBuf;
use std::process::ExitCode;

use yichen_platform_windows::{
    FirewallQueryDiagnosticOutcome, FirewallRuleRequest, InterconnectFirewallService,
    WindowsFirewallRuleManager,
};

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let Some(executable) = arguments.next().map(PathBuf::from) else {
        return invalid_input();
    };
    let mut ports = Vec::with_capacity(4);
    for _ in 0..4 {
        let Some(raw) = arguments.next() else {
            return invalid_input();
        };
        let Some(raw) = raw.to_str() else {
            return invalid_input();
        };
        let Ok(port) = raw.parse::<u16>() else {
            return invalid_input();
        };
        if port == 0 {
            return invalid_input();
        }
        ports.push(port);
    }
    if arguments.next().is_some() {
        return invalid_input();
    }
    let services = [
        InterconnectFirewallService::PersonalDevice,
        InterconnectFirewallService::PersonalDevice,
        InterconnectFirewallService::CircleServer,
        InterconnectFirewallService::CircleServer,
    ];
    let requests = services
        .into_iter()
        .zip(ports)
        .map(|(service, port)| FirewallRuleRequest::inbound(service, executable.clone(), port))
        .collect::<Result<Vec<_>, _>>();
    let Ok(requests) = requests else {
        return invalid_input();
    };
    let outcome = WindowsFirewallRuleManager::new().status_many_diagnostic(&requests);
    print_outcome(&outcome);
    if outcome.error.is_none() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn invalid_input() -> ExitCode {
    println!(
        "{{\"schema_version\":\"yichen.firewall-query-diagnostic.v1\",\
         \"status\":\"error\",\"error_code\":\"invalid_input\"}}"
    );
    ExitCode::from(2)
}

fn print_outcome(outcome: &FirewallQueryDiagnosticOutcome) {
    let diagnostics = &outcome.diagnostics;
    let timings = &diagnostics.timings;
    let status = if outcome.error.is_none() {
        "ok"
    } else {
        "error"
    };
    let error_code = outcome
        .error
        .map(|error| format!("\"{}\"", error.code()))
        .unwrap_or_else(|| "null".to_owned());
    let failure_stage = diagnostics
        .failure_stage
        .map(|stage| format!("\"{}\"", stage.as_str()))
        .unwrap_or_else(|| "null".to_owned());
    let telemetry_gap_stage = diagnostics
        .telemetry_gap_stage
        .map(|stage| format!("\"{}\"", stage.as_str()))
        .unwrap_or_else(|| "null".to_owned());
    let script_total = optional_u64(timings.script_total_millis);
    let host_prepare = optional_u64(timings.host_prepare_micros);
    let host_spawn = optional_u64(timings.host_spawn_micros);
    let host_wait = optional_u64(timings.host_wait_micros);
    let host_output = optional_u64(timings.host_output_micros);
    let host_parse = optional_u64(timings.host_parse_micros);
    let query_millis = timings
        .query_millis
        .iter()
        .map(|value| optional_u64(*value))
        .collect::<Vec<_>>()
        .join(",");
    let enabled = outcome
        .statuses
        .iter()
        .map(|status| status.enabled.to_string())
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "{{\"schema_version\":\"yichen.firewall-query-diagnostic.v1\",\
         \"status\":\"{status}\",\"error_code\":{error_code},\
         \"failure_stage\":{failure_stage},\
         \"telemetry_gap_stage\":{telemetry_gap_stage},\
         \"request_count\":{},\"unique_display_name_count\":{},\
         \"host_micros\":{{\"prepare\":{},\"spawn\":{},\"wait\":{},\
         \"output\":{},\"parse\":{}}},\
         \"script_total_millis\":{script_total},\
         \"query_millis\":[{query_millis}],\"enabled\":[{enabled}]}}",
        diagnostics.request_count,
        diagnostics.unique_display_name_count,
        host_prepare,
        host_spawn,
        host_wait,
        host_output,
        host_parse,
    );
}

fn optional_u64(value: Option<u64>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| value.to_string())
}
