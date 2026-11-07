use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RULE_GROUP: &str = "Yichen Interconnect";
const QUERY_TIMEOUT: Duration = Duration::from_secs(12);
const APPLY_TIMEOUT: Duration = Duration::from_secs(40);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterconnectFirewallService {
    PersonalDevice,
    CircleServer,
}

impl InterconnectFirewallService {
    const fn rule_stem(self) -> &'static str {
        match self {
            Self::PersonalDevice => "Personal Device",
            Self::CircleServer => "Circle Server",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallDirection {
    Inbound,
    Outbound,
}

impl FirewallDirection {
    const fn powershell_name(self) -> &'static str {
        match self {
            Self::Inbound => "Inbound",
            Self::Outbound => "Outbound",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallRuleScope {
    InboundLocalPort {
        service: InterconnectFirewallService,
        local_port: u16,
    },
    OutboundAnyRemotePort,
}

impl FirewallRuleScope {
    #[must_use]
    pub const fn direction(self) -> FirewallDirection {
        match self {
            Self::InboundLocalPort { .. } => FirewallDirection::Inbound,
            Self::OutboundAnyRemotePort => FirewallDirection::Outbound,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallRuleRequest {
    pub scope: FirewallRuleScope,
    pub executable_path: PathBuf,
}

impl FirewallRuleRequest {
    pub fn inbound(
        service: InterconnectFirewallService,
        executable_path: impl Into<PathBuf>,
        local_port: u16,
    ) -> Result<Self, WindowsFirewallError> {
        let executable_path = executable_path.into();
        if local_port == 0 || !executable_path.is_absolute() || !executable_path.is_file() {
            return Err(WindowsFirewallError::InvalidRule);
        }
        Ok(Self {
            scope: FirewallRuleScope::InboundLocalPort {
                service,
                local_port,
            },
            executable_path,
        })
    }

    pub fn outbound(executable_path: impl Into<PathBuf>) -> Result<Self, WindowsFirewallError> {
        let executable_path = executable_path.into();
        if !executable_path.is_absolute() || !executable_path.is_file() {
            return Err(WindowsFirewallError::InvalidRule);
        }
        Ok(Self {
            scope: FirewallRuleScope::OutboundAnyRemotePort,
            executable_path,
        })
    }

    fn display_name(&self) -> String {
        match self.scope {
            FirewallRuleScope::InboundLocalPort { service, .. } => {
                format!("Yichen Interconnect - {} - Inbound", service.rule_stem())
            }
            FirewallRuleScope::OutboundAnyRemotePort => "Yichen Interconnect - Outbound".into(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallRuleStatus {
    pub scope: FirewallRuleScope,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirewallQueryStage {
    Validation,
    Prepare,
    Spawn,
    Wait,
    Output,
    ProcessExit,
    Parse,
}

impl FirewallQueryStage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::Prepare => "prepare",
            Self::Spawn => "spawn",
            Self::Wait => "wait",
            Self::Output => "output",
            Self::ProcessExit => "process_exit",
            Self::Parse => "parse",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FirewallQueryTimings {
    pub host_prepare_micros: Option<u64>,
    pub host_spawn_micros: Option<u64>,
    pub host_wait_micros: Option<u64>,
    pub host_output_micros: Option<u64>,
    pub host_parse_micros: Option<u64>,
    pub script_total_millis: Option<u64>,
    pub query_millis: Vec<Option<u64>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallQueryDiagnostics {
    pub request_count: usize,
    pub unique_display_name_count: usize,
    pub timings: FirewallQueryTimings,
    pub failure_stage: Option<FirewallQueryStage>,
    pub telemetry_gap_stage: Option<FirewallQueryStage>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirewallQueryDiagnosticOutcome {
    pub statuses: Vec<FirewallRuleStatus>,
    pub error: Option<WindowsFirewallError>,
    pub diagnostics: FirewallQueryDiagnostics,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowsFirewallError {
    InvalidRule,
    PowerShellUnavailable,
    QueryAccessDenied,
    QueryCommandUnavailable,
    QueryFailed,
    ElevationDenied,
    ApplyFailed,
    TimedOut,
}

impl WindowsFirewallError {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRule => "invalid_rule",
            Self::PowerShellUnavailable => "powershell_unavailable",
            Self::QueryAccessDenied => "query_access_denied",
            Self::QueryCommandUnavailable => "query_command_unavailable",
            Self::QueryFailed => "query_failed",
            Self::ElevationDenied => "elevation_denied",
            Self::ApplyFailed => "apply_failed",
            Self::TimedOut => "timed_out",
        }
    }
}

impl fmt::Display for WindowsFirewallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidRule => "the firewall rule parameters are invalid",
            Self::PowerShellUnavailable => "PowerShell 7 (pwsh.exe) could not be found",
            Self::QueryAccessDenied => "Windows denied access to the firewall query",
            Self::QueryCommandUnavailable => "the Windows firewall query commands are unavailable",
            Self::QueryFailed => "the Windows firewall state could not be read",
            Self::ElevationDenied => "administrator approval was not granted",
            Self::ApplyFailed => "the Windows firewall rule could not be changed",
            Self::TimedOut => "the Windows firewall operation timed out",
        })
    }
}

impl std::error::Error for WindowsFirewallError {}

#[derive(Default)]
pub struct WindowsFirewallRuleManager;

impl WindowsFirewallRuleManager {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    pub fn status(
        &self,
        request: &FirewallRuleRequest,
    ) -> Result<FirewallRuleStatus, WindowsFirewallError> {
        self.status_many(std::slice::from_ref(request))
            .map(|mut statuses| statuses.remove(0))
    }

    pub fn status_many(
        &self,
        requests: &[FirewallRuleRequest],
    ) -> Result<Vec<FirewallRuleStatus>, WindowsFirewallError> {
        match status_many_impl(requests, false) {
            Ok((statuses, _)) => Ok(statuses),
            Err((error, _)) => Err(error),
        }
    }

    #[must_use]
    pub fn status_many_diagnostic(
        &self,
        requests: &[FirewallRuleRequest],
    ) -> FirewallQueryDiagnosticOutcome {
        match status_many_impl(requests, true) {
            Ok((statuses, diagnostics)) => FirewallQueryDiagnosticOutcome {
                statuses,
                error: None,
                diagnostics,
            },
            Err((error, diagnostics)) => FirewallQueryDiagnosticOutcome {
                statuses: Vec::new(),
                error: Some(error),
                diagnostics: *diagnostics,
            },
        }
    }

    pub fn set_enabled(
        &self,
        request: &FirewallRuleRequest,
        enabled: bool,
    ) -> Result<FirewallRuleStatus, WindowsFirewallError> {
        self.set_enabled_many(std::slice::from_ref(request), enabled)
            .map(|mut statuses| statuses.remove(0))
    }

    pub fn set_enabled_many(
        &self,
        requests: &[FirewallRuleRequest],
        enabled: bool,
    ) -> Result<Vec<FirewallRuleStatus>, WindowsFirewallError> {
        self.set_enabled_many_and_status(requests, requests, enabled)
    }

    pub fn set_enabled_many_and_status(
        &self,
        requests: &[FirewallRuleRequest],
        observations: &[FirewallRuleRequest],
        enabled: bool,
    ) -> Result<Vec<FirewallRuleStatus>, WindowsFirewallError> {
        let changes = requests
            .iter()
            .cloned()
            .map(|request| (request, enabled))
            .collect::<Vec<_>>();
        self.set_target_states_and_status(&changes, observations)
    }

    pub fn set_target_states_and_status(
        &self,
        changes: &[(FirewallRuleRequest, bool)],
        observations: &[FirewallRuleRequest],
    ) -> Result<Vec<FirewallRuleStatus>, WindowsFirewallError> {
        if changes.is_empty() {
            return Err(WindowsFirewallError::InvalidRule);
        }
        for (request, _) in changes {
            validate_request(request)?;
        }
        if observations.is_empty()
            || observations
                .iter()
                .any(|observation| validate_request(observation).is_err())
            || changes
                .iter()
                .any(|(request, _)| !observations.contains(request))
            || changes.iter().enumerate().any(|(index, (request, _))| {
                changes[index + 1..]
                    .iter()
                    .any(|(candidate, _)| candidate == request)
            })
        {
            return Err(WindowsFirewallError::InvalidRule);
        }
        let previous = self.status_many(
            &changes
                .iter()
                .map(|(request, _)| request.clone())
                .collect::<Vec<_>>(),
        )?;
        let rollback = changes
            .iter()
            .zip(previous.iter())
            .map(|((request, _), status)| apply_script(request, status.enabled))
            .collect::<Vec<_>>()
            .join(" ");
        let change_script = changes
            .iter()
            .map(|(request, enabled)| apply_script(request, *enabled))
            .collect::<Vec<_>>()
            .join(" ");
        let elevated_script = format!(
            "$ErrorActionPreference='Stop'; try {{ {change_script} }} \
             catch {{ {rollback} exit 1 }}"
        );
        run_elevated(&elevated_script, &rollback)?;
        let statuses = self.status_many(observations)?;
        for (request, observed) in observations.iter().zip(&statuses) {
            if let Some((_, expected)) = changes.iter().find(|(changed, _)| changed == request)
                && observed.enabled != *expected
            {
                return Err(WindowsFirewallError::ApplyFailed);
            }
        }
        Ok(statuses)
    }
}

type StatusManyResult = Result<
    (Vec<FirewallRuleStatus>, FirewallQueryDiagnostics),
    (WindowsFirewallError, Box<FirewallQueryDiagnostics>),
>;

fn status_many_impl(requests: &[FirewallRuleRequest], diagnostic: bool) -> StatusManyResult {
    let prepare_started = Instant::now();
    let mut diagnostics = FirewallQueryDiagnostics {
        request_count: requests.len(),
        unique_display_name_count: if diagnostic {
            requests
                .iter()
                .map(FirewallRuleRequest::display_name)
                .collect::<BTreeSet<_>>()
                .len()
        } else {
            0
        },
        timings: FirewallQueryTimings {
            query_millis: if diagnostic {
                vec![None; requests.len()]
            } else {
                Vec::new()
            },
            ..FirewallQueryTimings::default()
        },
        failure_stage: None,
        telemetry_gap_stage: None,
    };
    if requests.is_empty()
        || requests
            .iter()
            .any(|request| validate_request(request).is_err())
    {
        diagnostics.timings.host_prepare_micros = Some(elapsed_micros(prepare_started));
        diagnostics.failure_stage = Some(FirewallQueryStage::Validation);
        return Err((WindowsFirewallError::InvalidRule, Box::new(diagnostics)));
    }
    let script = status_query_script(requests, diagnostic);
    diagnostics.timings.host_prepare_micros = Some(elapsed_micros(prepare_started));
    let output =
        match command_output_with_timeout_diagnostic(hidden_powershell(&script), QUERY_TIMEOUT) {
            Ok((output, host)) => {
                diagnostics.timings.host_spawn_micros = host.spawn_micros;
                diagnostics.timings.host_wait_micros = host.wait_micros;
                diagnostics.timings.host_output_micros = host.output_micros;
                output
            }
            Err((error, host, stage)) => {
                diagnostics.timings.host_spawn_micros = host.spawn_micros;
                diagnostics.timings.host_wait_micros = host.wait_micros;
                diagnostics.timings.host_output_micros = host.output_micros;
                diagnostics.failure_stage = Some(stage);
                let error = match error {
                    CommandTimeoutError::NotFound => WindowsFirewallError::PowerShellUnavailable,
                    CommandTimeoutError::LaunchOrWait => WindowsFirewallError::QueryFailed,
                    CommandTimeoutError::TimedOut => WindowsFirewallError::TimedOut,
                };
                return Err((error, Box::new(diagnostics)));
            }
        };
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || query_output_error(&stdout).is_some() {
        diagnostics.failure_stage = Some(FirewallQueryStage::ProcessExit);
        return Err((
            query_output_error(&stdout).unwrap_or(WindowsFirewallError::QueryFailed),
            Box::new(diagnostics),
        ));
    }
    let parse_started = Instant::now();
    let parsed = parse_status_query_output(requests, &stdout, diagnostic);
    diagnostics.timings.host_parse_micros = Some(elapsed_micros(parse_started));
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            diagnostics.failure_stage = Some(FirewallQueryStage::Parse);
            return Err((error, Box::new(diagnostics)));
        }
    };
    diagnostics.timings.script_total_millis = parsed.script_total_millis;
    diagnostics.timings.query_millis = parsed.query_millis;
    if diagnostic
        && (diagnostics.timings.script_total_millis.is_none()
            || diagnostics.timings.query_millis.iter().any(Option::is_none))
    {
        diagnostics.telemetry_gap_stage = Some(FirewallQueryStage::Parse);
    }
    Ok((parsed.statuses, diagnostics))
}

fn status_query_script(requests: &[FirewallRuleRequest], diagnostic: bool) -> String {
    let mut groups = BTreeMap::<String, Vec<(usize, &FirewallRuleRequest)>>::new();
    for (index, request) in requests.iter().enumerate() {
        groups
            .entry(request.display_name())
            .or_default()
            .push((index, request));
    }
    let queries = groups
        .into_iter()
        .enumerate()
        .map(|(group_index, (display_name, requests))| {
            let rules = format!("$__yichen_rules_{group_index}");
            let lookup = rules_lookup_script(&display_name, &rules);
            let evaluations = requests
                .iter()
                .map(|(index, request)| {
                    query_evaluation_script(
                        request,
                        &format!("YICHEN_FIREWALL_RULE_{index}"),
                        &rules,
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            if !diagnostic {
                return format!("{lookup} {evaluations}");
            }
            let timing_markers = requests
                .iter()
                .map(|(index, _)| {
                    format!(
                        "Write-Output ('YICHEN_FIREWALL_DIAG_QUERY_{index}_MS=' + \
                         $__yichen_query_sw_{group_index}.ElapsedMilliseconds);"
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "$__yichen_query_sw_{group_index}=\
                 [System.Diagnostics.Stopwatch]::StartNew(); {lookup} {evaluations} \
                 $__yichen_query_sw_{group_index}.Stop(); {timing_markers}"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let body = if diagnostic {
        format!(
            "$__yichen_script_sw=[System.Diagnostics.Stopwatch]::StartNew(); {queries} \
             $__yichen_script_sw.Stop(); \
             Write-Output ('YICHEN_FIREWALL_DIAG_SCRIPT_MS=' + \
             $__yichen_script_sw.ElapsedMilliseconds);"
        )
    } else {
        queries
    };
    // Only fixed error markers cross the process boundary, never localized
    // exception text or paths. A partial batch must never look like a denial.
    format!(
        "$ErrorActionPreference='Stop'; try {{ {body} }} catch {{ \
         if ($_.Exception -is [System.Management.Automation.CommandNotFoundException]) {{ \
         Write-Output 'YICHEN_FIREWALL_ERROR=query_command_unavailable' \
         }} elseif (($_.CategoryInfo.Category -in @('PermissionDenied','SecurityError','AuthenticationError')) \
         -or ($_.Exception -is [System.UnauthorizedAccessException]) \
         -or ($_.Exception.HResult -eq -2147024891)) {{ \
         Write-Output 'YICHEN_FIREWALL_ERROR=query_access_denied' \
         }} else {{ Write-Output 'YICHEN_FIREWALL_ERROR=query_failed' }}; exit 1 }}"
    )
}

fn query_output_error(stdout: &str) -> Option<WindowsFirewallError> {
    stdout.lines().find_map(|line| {
        line.trim()
            .strip_prefix("YICHEN_FIREWALL_ERROR=")
            .map(|code| match code {
                "query_access_denied" => WindowsFirewallError::QueryAccessDenied,
                "query_command_unavailable" => WindowsFirewallError::QueryCommandUnavailable,
                _ => WindowsFirewallError::QueryFailed,
            })
    })
}

struct ParsedStatusQuery {
    statuses: Vec<FirewallRuleStatus>,
    script_total_millis: Option<u64>,
    query_millis: Vec<Option<u64>>,
}

fn parse_status_query_output(
    requests: &[FirewallRuleRequest],
    stdout: &str,
    diagnostic: bool,
) -> Result<ParsedStatusQuery, WindowsFirewallError> {
    if let Some(error) = query_output_error(stdout) {
        return Err(error);
    }
    let lines = stdout.lines().map(str::trim).collect::<Vec<_>>();
    let statuses = requests
        .iter()
        .enumerate()
        .map(|(index, request)| {
            let enabled_marker = format!("YICHEN_FIREWALL_RULE_{index}=1");
            let disabled_marker = format!("YICHEN_FIREWALL_RULE_{index}=0");
            let enabled = if lines.iter().any(|line| *line == enabled_marker) {
                true
            } else if lines.iter().any(|line| *line == disabled_marker) {
                false
            } else {
                return Err(WindowsFirewallError::QueryFailed);
            };
            Ok(FirewallRuleStatus {
                scope: request.scope,
                enabled,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut query_millis = vec![None; requests.len()];
    let mut script_total_millis = None;
    if diagnostic {
        for line in lines {
            if let Some(value) = line.strip_prefix("YICHEN_FIREWALL_DIAG_SCRIPT_MS=") {
                script_total_millis = value.parse::<u64>().ok();
                continue;
            }
            for (index, slot) in query_millis.iter_mut().enumerate() {
                let marker = format!("YICHEN_FIREWALL_DIAG_QUERY_{index}_MS=");
                if let Some(value) = line.strip_prefix(&marker) {
                    *slot = value.parse::<u64>().ok();
                    break;
                }
            }
        }
    }
    Ok(ParsedStatusQuery {
        statuses,
        script_total_millis,
        query_millis,
    })
}

fn elapsed_micros(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn run_elevated(
    elevated_script: &str,
    timeout_cleanup_script: &str,
) -> Result<(), WindowsFirewallError> {
    let encoded_worker = encode_powershell_script(elevated_script);
    let encoded_cleanup = encode_powershell_script(timeout_cleanup_script);
    let elevated_wrapper = format!(
        "$ErrorActionPreference='Stop'; \
         $worker=Start-Process -FilePath 'pwsh.exe' \
         -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden',\
         '-EncodedCommand','{encoded_worker}') -WindowStyle Hidden -PassThru; \
         if(-not $worker.WaitForExit(25000)) {{ \
         try {{ $worker.Kill() }} catch {{ }}; \
         $cleanup=Start-Process -FilePath 'pwsh.exe' \
         -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden',\
         '-EncodedCommand','{encoded_cleanup}') -WindowStyle Hidden -PassThru; \
         if(-not $cleanup.WaitForExit(5000)) {{ try {{ $cleanup.Kill() }} catch {{ }} }}; \
         exit 124 }}; exit $worker.ExitCode"
    );
    let encoded_wrapper = encode_powershell_script(&elevated_wrapper);
    let launcher = format!(
        "$ErrorActionPreference='Stop'; \
             $p=Start-Process -FilePath 'pwsh.exe' \
             -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden',\
             '-EncodedCommand','{}') -Verb RunAs -WindowStyle Hidden -PassThru; \
             if(-not $p.WaitForExit(33000)) {{ try {{ $p.Kill() }} catch {{ }}; exit 124 }}; \
             if ($p.ExitCode -ne 0) {{ exit $p.ExitCode }}",
        encoded_wrapper
    );
    let output = command_output_with_timeout(hidden_powershell(&launcher), APPLY_TIMEOUT).map_err(
        |error| match error {
            CommandTimeoutError::NotFound => WindowsFirewallError::PowerShellUnavailable,
            CommandTimeoutError::LaunchOrWait => WindowsFirewallError::ElevationDenied,
            CommandTimeoutError::TimedOut => WindowsFirewallError::TimedOut,
        },
    )?;
    if output.status.code() == Some(124) {
        return Err(WindowsFirewallError::TimedOut);
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("canceled by the user")
            || stderr.contains("cancelled by the user")
            || stderr.contains("1223")
        {
            return Err(WindowsFirewallError::ElevationDenied);
        }
        return Err(WindowsFirewallError::ApplyFailed);
    }
    Ok(())
}

fn validate_request(request: &FirewallRuleRequest) -> Result<(), WindowsFirewallError> {
    if !request.executable_path.is_absolute()
        || !request.executable_path.is_file()
        || matches!(
            request.scope,
            FirewallRuleScope::InboundLocalPort { local_port: 0, .. }
        )
    {
        return Err(WindowsFirewallError::InvalidRule);
    }
    Ok(())
}

#[cfg(test)]
fn query_script(request: &FirewallRuleRequest) -> String {
    query_script_with_marker(request, "YICHEN_FIREWALL_RULE")
}

#[cfg(test)]
fn query_script_with_marker(request: &FirewallRuleRequest, marker: &str) -> String {
    let rules = "$rules";
    format!(
        "{} {}",
        rules_lookup_script(&request.display_name(), rules),
        query_evaluation_script(request, marker, rules)
    )
}

fn rules_lookup_script(display_name: &str, rules: &str) -> String {
    let name = quote_powershell(display_name);
    // An absent DisplayName is a normal disabled rule. Preserve only that
    // specific CIM query miss; permission/provider/module errors remain errors.
    format!(
        "$__yichen_lookup_errors=@(); \
         {rules}=@(Get-NetFirewallRule -DisplayName {name} \
         -ErrorAction SilentlyContinue -ErrorVariable __yichen_lookup_errors); \
         foreach ($__yichen_error in $__yichen_lookup_errors) {{ \
         if (($__yichen_error.CategoryInfo.Category -ne 'ObjectNotFound') -or \
         ($__yichen_error.FullyQualifiedErrorId -ne \
         'CmdletizationQuery_NotFound_DisplayName,Get-NetFirewallRule')) {{ throw $__yichen_error }} }};"
    )
}

fn query_evaluation_script(request: &FirewallRuleRequest, marker: &str, rules: &str) -> String {
    let executable = quote_powershell_path(&request.executable_path);
    let group = quote_powershell(RULE_GROUP);
    let direction = request.scope.direction().powershell_name();
    let port_match = match request.scope {
        FirewallRuleScope::InboundLocalPort { local_port, .. } => {
            format!("([string]$port.LocalPort -eq '{local_port}')")
        }
        FirewallRuleScope::OutboundAnyRemotePort => "([string]$port.LocalPort -ieq 'Any') -and \
             ([string]$port.RemotePort -ieq 'Any')"
            .into(),
    };
    format!(
        "$ok=$false; foreach($rule in {rules}) {{ \
         $app=Get-NetFirewallApplicationFilter -AssociatedNetFirewallRule $rule -ErrorAction Stop; \
         $port=Get-NetFirewallPortFilter -AssociatedNetFirewallRule $rule -ErrorAction Stop; \
         if (($rule.Enabled -eq 'True') -and ($rule.Action -eq 'Allow') -and \
         ($rule.Direction -eq '{direction}') -and \
         ($rule.Group -eq {group}) -and ([string]$rule.Profile -match 'Domain') -and \
         ([string]$rule.Profile -match 'Private') -and \
         ([string]$rule.Profile -notmatch 'Public') -and \
         ($app.Program -ieq {executable}) -and ($port.Protocol -eq 'TCP') -and \
         ({port_match})) {{ $ok=$true }} }}; \
         if($ok) {{ Write-Output '{marker}=1' }} \
         else {{ Write-Output '{marker}=0' }}"
    )
}

fn apply_script(request: &FirewallRuleRequest, enabled: bool) -> String {
    let name = quote_powershell(&request.display_name());
    let executable = quote_powershell_path(&request.executable_path);
    let direction = request.scope.direction().powershell_name();
    let port_parameter = match request.scope {
        FirewallRuleScope::InboundLocalPort { local_port, .. } => {
            format!("-LocalPort {local_port}")
        }
        FirewallRuleScope::OutboundAnyRemotePort => String::new(),
    };
    let create = if enabled {
        format!(
            "New-NetFirewallRule -DisplayName {name} -Group {} \
             -Direction {direction} -Action Allow -Enabled True -Profile Domain,Private \
             -Program {executable} -Protocol TCP {port_parameter} | Out-Null;",
            quote_powershell(RULE_GROUP)
        )
    } else {
        String::new()
    };
    let removal_scope = if enabled {
        RemovalScope::AllManaged
    } else {
        RemovalScope::ManagedAllows
    };
    format!(
        "{} {create}",
        removal_script(request, "Stop", removal_scope)
    )
}

#[cfg(test)]
fn remove_allow_rule_script(request: &FirewallRuleRequest) -> String {
    removal_script(request, "SilentlyContinue", RemovalScope::ManagedAllows)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RemovalScope {
    ManagedAllows,
    AllManaged,
}

fn removal_script(
    request: &FirewallRuleRequest,
    remove_error_action: &str,
    removal_scope: RemovalScope,
) -> String {
    let lookups = managed_rule_names(request)
        .iter()
        .map(|name| {
            format!(
                "$targets+=@(Get-NetFirewallRule -DisplayName {} \
                 -ErrorAction SilentlyContinue);",
                quote_powershell(name)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let rule_filter = match removal_scope {
        RemovalScope::ManagedAllows => format!(
            "($_.Group -eq {}) -and ($_.Action -eq 'Allow')",
            quote_powershell(RULE_GROUP)
        ),
        RemovalScope::AllManaged => {
            format!("$_.Group -eq {}", quote_powershell(RULE_GROUP))
        }
    };
    format!(
        "$targets=@(); {lookups} $targets | \
         Where-Object {{ {rule_filter} }} | \
         Remove-NetFirewallRule -ErrorAction {remove_error_action};"
    )
}

fn managed_rule_names(request: &FirewallRuleRequest) -> Vec<String> {
    match request.scope {
        FirewallRuleScope::InboundLocalPort { .. } => vec![request.display_name()],
        FirewallRuleScope::OutboundAnyRemotePort => vec![
            request.display_name(),
            "Yichen Interconnect - Personal Device - Outbound".into(),
            "Yichen Interconnect - Circle Server - Outbound".into(),
        ],
    }
}

fn hidden_powershell(script: &str) -> Command {
    let mut command = Command::new("pwsh.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommandTimeoutError {
    NotFound,
    LaunchOrWait,
    TimedOut,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CommandHostTimings {
    spawn_micros: Option<u64>,
    wait_micros: Option<u64>,
    output_micros: Option<u64>,
}

fn command_output_with_timeout(
    command: Command,
    timeout: Duration,
) -> Result<Output, CommandTimeoutError> {
    command_output_with_timeout_diagnostic(command, timeout)
        .map(|(output, _)| output)
        .map_err(|(error, _, _)| error)
}

fn command_output_with_timeout_diagnostic(
    mut command: Command,
    timeout: Duration,
) -> Result<
    (Output, CommandHostTimings),
    (CommandTimeoutError, CommandHostTimings, FirewallQueryStage),
> {
    let mut timings = CommandHostTimings::default();
    let spawn_started = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            timings.spawn_micros = Some(elapsed_micros(spawn_started));
            return Err((
                if error.kind() == std::io::ErrorKind::NotFound {
                    CommandTimeoutError::NotFound
                } else {
                    CommandTimeoutError::LaunchOrWait
                },
                timings,
                FirewallQueryStage::Spawn,
            ));
        }
    };
    timings.spawn_micros = Some(elapsed_micros(spawn_started));
    let started = Instant::now();
    loop {
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(_) => {
                timings.wait_micros = Some(elapsed_micros(started));
                return Err((
                    CommandTimeoutError::LaunchOrWait,
                    timings,
                    FirewallQueryStage::Wait,
                ));
            }
        };
        if status.is_some() {
            timings.wait_micros = Some(elapsed_micros(started));
            let output_started = Instant::now();
            return match child.wait_with_output() {
                Ok(output) => {
                    timings.output_micros = Some(elapsed_micros(output_started));
                    Ok((output, timings))
                }
                Err(_) => {
                    timings.output_micros = Some(elapsed_micros(output_started));
                    Err((
                        CommandTimeoutError::LaunchOrWait,
                        timings,
                        FirewallQueryStage::Output,
                    ))
                }
            };
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            timings.wait_micros = Some(elapsed_micros(started));
            return Err((
                CommandTimeoutError::TimedOut,
                timings,
                FirewallQueryStage::Wait,
            ));
        }
        thread::sleep(PROCESS_POLL_INTERVAL);
    }
}

fn quote_powershell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn quote_powershell_path(path: &Path) -> String {
    quote_powershell(&path.to_string_lossy())
}

fn encode_powershell_script(script: &str) -> String {
    let bytes = script
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    base64_encode(&bytes)
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(ALPHABET[(first >> 2) as usize] as char);
        encoded.push(ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            encoded.push(ALPHABET[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char);
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(ALPHABET[(third & 0x3f) as usize] as char);
        } else {
            encoded.push('=');
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_rule_names_are_stable_and_service_specific() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::inbound(
            InterconnectFirewallService::PersonalDevice,
            executable,
            28_450,
        )
        .expect("request");
        assert_eq!(
            request.display_name(),
            "Yichen Interconnect - Personal Device - Inbound"
        );
    }

    #[test]
    fn outbound_rule_allows_any_remote_port_for_the_yichen_executable() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::outbound(executable).expect("request");
        let query = query_script(&request);
        let apply = apply_script(&request, true);
        assert_eq!(request.display_name(), "Yichen Interconnect - Outbound");
        assert!(query.contains("$port.RemotePort -ieq 'Any'"));
        assert!(query.contains("$port.LocalPort -ieq 'Any'"));
        assert!(apply.contains("-Direction Outbound"));
        assert!(apply.contains("-Protocol TCP"));
        assert!(!apply.contains("-RemotePort"));
        assert!(!apply.contains("28450"));
        assert!(!apply.contains("28451"));
    }

    #[test]
    fn outbound_updates_remove_legacy_service_scoped_rules() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::outbound(executable).expect("request");
        let removal = remove_allow_rule_script(&request);
        assert!(removal.contains("Yichen Interconnect - Outbound"));
        assert!(removal.contains("Yichen Interconnect - Personal Device - Outbound"));
        assert!(removal.contains("Yichen Interconnect - Circle Server - Outbound"));
        assert!(removal.contains("$_.Group -eq 'Yichen Interconnect'"));
        assert!(removal.contains("$_.Action -eq 'Allow'"));
        assert!(!removal.contains("New-NetFirewallRule"));
    }

    #[test]
    fn disabling_a_rule_deletes_managed_allows_without_recreating_them() {
        let executable = std::env::current_exe().expect("current exe");
        let inbound = FirewallRuleRequest::inbound(
            InterconnectFirewallService::PersonalDevice,
            executable.clone(),
            39_001,
        )
        .expect("inbound");
        let outbound = FirewallRuleRequest::outbound(executable).expect("outbound");
        for request in [&inbound, &outbound] {
            let script = apply_script(request, false);
            assert!(script.contains("Remove-NetFirewallRule"));
            assert!(script.contains("$_.Group -eq 'Yichen Interconnect'"));
            assert!(script.contains("$_.Action -eq 'Allow'"));
            assert!(!script.contains("New-NetFirewallRule"));
        }
    }

    #[test]
    fn enabling_replaces_all_managed_rules_before_creating_the_allow() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::inbound(
            InterconnectFirewallService::PersonalDevice,
            executable,
            39_001,
        )
        .expect("inbound");
        let script = apply_script(&request, true);

        assert!(script.contains("Remove-NetFirewallRule"));
        assert!(script.contains("Where-Object { $_.Group -eq 'Yichen Interconnect' }"));
        assert!(!script.contains("$_.Action -eq 'Allow'"));
        assert!(script.contains("New-NetFirewallRule"));
        assert!(script.contains("-Action Allow"));
    }

    #[test]
    fn cleanup_only_removes_managed_allows_and_never_creates_a_rule() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::inbound(
            InterconnectFirewallService::CircleServer,
            executable,
            39_001,
        )
        .expect("inbound");
        let script = remove_allow_rule_script(&request);

        assert!(script.contains("Remove-NetFirewallRule"));
        assert!(script.contains("$_.Group -eq 'Yichen Interconnect'"));
        assert!(script.contains("$_.Action -eq 'Allow'"));
        assert!(!script.contains("New-NetFirewallRule"));
    }

    #[test]
    fn inbound_rules_are_limited_to_the_configured_local_port() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::inbound(
            InterconnectFirewallService::CircleServer,
            executable,
            39_001,
        )
        .expect("request");
        let query = query_script(&request);
        let apply = apply_script(&request, true);
        assert!(query.contains("$port.LocalPort -eq '39001'"));
        assert!(apply.contains("-LocalPort 39001"));
        assert!(!apply.contains("-RemotePort"));
    }

    #[test]
    fn powershell_values_are_literal_and_encoded_commands_are_utf16le() {
        assert_eq!(
            quote_powershell("C:\\it's\\yichen.exe"),
            "'C:\\it''s\\yichen.exe'"
        );
        assert_eq!(encode_powershell_script("A"), "QQA=");
    }

    #[test]
    fn batched_queries_use_distinct_result_markers() {
        let executable = std::env::current_exe().expect("current exe");
        let inbound = FirewallRuleRequest::inbound(
            InterconnectFirewallService::PersonalDevice,
            executable.clone(),
            28_450,
        )
        .expect("inbound request");
        let outbound = FirewallRuleRequest::outbound(executable).expect("outbound request");

        let first = query_script_with_marker(&inbound, "YICHEN_FIREWALL_RULE_0");
        let second = query_script_with_marker(&outbound, "YICHEN_FIREWALL_RULE_1");
        assert!(first.contains("YICHEN_FIREWALL_RULE_0=1"));
        assert!(second.contains("YICHEN_FIREWALL_RULE_1=0"));
        assert!(!first.contains("YICHEN_FIREWALL_RULE_1"));
    }

    #[test]
    fn external_process_deadlines_are_finite() {
        assert_eq!(QUERY_TIMEOUT, Duration::from_secs(12));
        assert_eq!(APPLY_TIMEOUT, Duration::from_secs(40));
        assert!(PROCESS_POLL_INTERVAL < QUERY_TIMEOUT);
    }

    #[test]
    fn diagnostic_batch_keeps_all_queries_ordered_and_read_only() {
        let executable = std::env::current_exe().expect("current exe");
        let requests = vec![
            FirewallRuleRequest::inbound(
                InterconnectFirewallService::PersonalDevice,
                executable.clone(),
                28_450,
            )
            .expect("personal current"),
            FirewallRuleRequest::inbound(
                InterconnectFirewallService::PersonalDevice,
                executable.clone(),
                28_451,
            )
            .expect("personal previous"),
            FirewallRuleRequest::inbound(
                InterconnectFirewallService::CircleServer,
                executable.clone(),
                38_450,
            )
            .expect("circle current"),
            FirewallRuleRequest::inbound(
                InterconnectFirewallService::CircleServer,
                executable,
                38_451,
            )
            .expect("circle previous"),
        ];

        let script = status_query_script(&requests, true);
        assert_eq!(
            script.matches("Get-NetFirewallRule -DisplayName ").count(),
            2
        );
        for display_name in requests
            .iter()
            .map(FirewallRuleRequest::display_name)
            .collect::<BTreeSet<_>>()
        {
            let lookup = format!(
                "Get-NetFirewallRule -DisplayName {} ",
                quote_powershell(&display_name),
            );
            assert_eq!(script.matches(&lookup).count(), 1);
        }
        assert_eq!(
            script
                .matches("[System.Diagnostics.Stopwatch]::StartNew()")
                .count(),
            3
        );
        for index in 0..4 {
            assert!(script.contains(&format!("YICHEN_FIREWALL_RULE_{index}=1")));
            assert!(script.contains(&format!("YICHEN_FIREWALL_DIAG_QUERY_{index}_MS=")));
        }
        assert!(script.contains("YICHEN_FIREWALL_DIAG_SCRIPT_MS="));
        for forbidden in [
            "Import-Module",
            "New-NetFirewallRule",
            "Set-NetFirewallRule",
            "Remove-NetFirewallRule",
            "Enable-NetFirewallRule",
            "Disable-NetFirewallRule",
        ] {
            assert!(!script.contains(forbidden));
        }
        assert_eq!(
            requests
                .iter()
                .map(FirewallRuleRequest::display_name)
                .collect::<BTreeSet<_>>()
                .len(),
            2
        );
    }

    #[test]
    fn diagnostic_fixture_parses_statuses_and_independent_stopwatches() {
        let executable = std::env::current_exe().expect("current exe");
        let requests = [
            FirewallRuleRequest::inbound(
                InterconnectFirewallService::PersonalDevice,
                executable.clone(),
                28_450,
            )
            .expect("first"),
            FirewallRuleRequest::inbound(
                InterconnectFirewallService::PersonalDevice,
                executable,
                28_451,
            )
            .expect("second"),
        ];
        let stdout = "noise\n\
            YICHEN_FIREWALL_RULE_0=1\n\
            YICHEN_FIREWALL_DIAG_QUERY_0_MS=321\n\
            YICHEN_FIREWALL_RULE_1=0\n\
            YICHEN_FIREWALL_DIAG_QUERY_1_MS=654\n\
            YICHEN_FIREWALL_DIAG_SCRIPT_MS=1001\n";

        let parsed = parse_status_query_output(&requests, stdout, true).expect("fixture parses");
        assert_eq!(
            parsed
                .statuses
                .iter()
                .map(|status| status.enabled)
                .collect::<Vec<_>>(),
            vec![true, false]
        );
        assert_eq!(parsed.query_millis, vec![Some(321), Some(654)]);
        assert_eq!(parsed.script_total_millis, Some(1001));
    }

    #[test]
    fn diagnostic_fixture_keeps_missing_telemetry_unknown_and_rejects_missing_status() {
        let executable = std::env::current_exe().expect("current exe");
        let request = FirewallRuleRequest::inbound(
            InterconnectFirewallService::CircleServer,
            executable,
            38_450,
        )
        .expect("request");
        let parsed = parse_status_query_output(
            std::slice::from_ref(&request),
            "YICHEN_FIREWALL_RULE_0=1\n",
            true,
        )
        .expect("status remains usable");
        assert_eq!(parsed.query_millis, vec![None]);
        assert_eq!(parsed.script_total_millis, None);
        let error = parse_status_query_output(std::slice::from_ref(&request), "noise\n", true)
            .err()
            .expect("missing status must fail");
        assert_eq!(error, WindowsFirewallError::QueryFailed);
    }

    #[test]
    fn diagnostic_spawn_failure_has_a_specific_stage() {
        let failure = command_output_with_timeout_diagnostic(
            Command::new("yichen-definitely-missing-diagnostic-command.exe"),
            Duration::from_millis(100),
        )
        .expect_err("missing fixture executable must fail");
        assert_eq!(failure.0, CommandTimeoutError::NotFound);
        assert_eq!(failure.2, FirewallQueryStage::Spawn);
        assert!(failure.1.spawn_micros.is_some());
        assert_eq!(failure.1.wait_micros, None);
        assert_eq!(failure.1.output_micros, None);
    }

    #[test]
    fn query_error_markers_override_partial_or_disabled_statuses() {
        let request = FirewallRuleRequest::outbound(std::env::current_exe().expect("executable"))
            .expect("request");
        for (marker, expected) in [
            (
                "query_access_denied",
                WindowsFirewallError::QueryAccessDenied,
            ),
            (
                "query_command_unavailable",
                WindowsFirewallError::QueryCommandUnavailable,
            ),
            ("query_failed", WindowsFirewallError::QueryFailed),
            ("unrecognized_code", WindowsFirewallError::QueryFailed),
        ] {
            let stdout = format!("YICHEN_FIREWALL_RULE_0=0\nYICHEN_FIREWALL_ERROR={marker}\n");
            assert_eq!(
                parse_status_query_output(std::slice::from_ref(&request), &stdout, false).err(),
                Some(expected),
            );
        }
        let parsed = parse_status_query_output(
            std::slice::from_ref(&request),
            "YICHEN_FIREWALL_RULE_0=0\n",
            false,
        )
        .expect("verified absence is not a query error");
        assert!(!parsed.statuses[0].enabled);
    }

    #[test]
    fn query_scripts_fail_closed_except_for_exact_missing_display_name() {
        let request = FirewallRuleRequest::outbound(std::env::current_exe().expect("executable"))
            .expect("request");
        let script = status_query_script(std::slice::from_ref(&request), false);
        assert!(script.starts_with("$ErrorActionPreference='Stop'; try"));
        assert!(script.contains("-ErrorVariable __yichen_lookup_errors"));
        assert!(script.contains("CmdletizationQuery_NotFound_DisplayName,Get-NetFirewallRule"));
        assert!(script.contains("CategoryInfo.Category -ne 'ObjectNotFound'"));
        assert!(script.contains("throw $__yichen_error"));
        assert!(script.contains(
            "Get-NetFirewallApplicationFilter -AssociatedNetFirewallRule $rule -ErrorAction Stop"
        ));
        assert!(script.contains(
            "Get-NetFirewallPortFilter -AssociatedNetFirewallRule $rule -ErrorAction Stop"
        ));
        assert!(!script.contains("RunAs"));
        assert!(!script.contains("Install-"));
    }

    #[test]
    fn mocked_query_process_distinguishes_absence_access_and_provider_failures() {
        let request = FirewallRuleRequest::outbound(std::env::current_exe().expect("executable"))
            .expect("request");
        for (body, expected) in [
            ("return", None),
            (
                "$PSCmdlet.WriteError([System.Management.Automation.ErrorRecord]::new(\
                 [System.Exception]::new('fixture'), 'CmdletizationQuery_NotFound_DisplayName', \
                 [System.Management.Automation.ErrorCategory]::ObjectNotFound, $DisplayName))",
                None,
            ),
            (
                "throw [System.UnauthorizedAccessException]::new('fixture')",
                Some(WindowsFirewallError::QueryAccessDenied),
            ),
            (
                "$PSCmdlet.WriteError([System.Management.Automation.ErrorRecord]::new(\
                 [System.Exception]::new('fixture'), 'DeniedFixture', \
                 [System.Management.Automation.ErrorCategory]::PermissionDenied, $DisplayName))",
                Some(WindowsFirewallError::QueryAccessDenied),
            ),
            (
                "[pscustomobject]@{DisplayName=$DisplayName}",
                Some(WindowsFirewallError::QueryFailed),
            ),
            (
                "throw [System.Management.Automation.CommandNotFoundException]::new('fixture')",
                Some(WindowsFirewallError::QueryCommandUnavailable),
            ),
            (
                "$PSCmdlet.WriteError([System.Management.Automation.ErrorRecord]::new(\
                 [System.Exception]::new('fixture'), 'ProviderMissing', \
                 [System.Management.Automation.ErrorCategory]::ObjectNotFound, $DisplayName))",
                Some(WindowsFirewallError::QueryFailed),
            ),
        ] {
            let Some(output) = mocked_query_output(
                &request,
                body,
                "throw 'filter fixture failure'",
                "throw 'filter fixture failure'",
            ) else {
                return;
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert_eq!(query_output_error(&stdout), expected, "{body}");
            assert_eq!(output.status.success(), expected.is_none(), "{body}");
            if expected.is_none() {
                let parsed =
                    parse_status_query_output(std::slice::from_ref(&request), &stdout, false)
                        .expect("absent fixture result");
                assert!(!parsed.statuses[0].enabled);
            }
        }
    }

    #[test]
    fn mocked_filter_failures_are_not_reported_as_disabled_rules() {
        let request = FirewallRuleRequest::outbound(std::env::current_exe().expect("executable"))
            .expect("request");
        for (app, port, expected) in [
            (
                "throw [System.UnauthorizedAccessException]::new('fixture')",
                "throw 'unexpected port fixture'",
                WindowsFirewallError::QueryAccessDenied,
            ),
            (
                "[pscustomobject]@{Program='fixture'}",
                "Write-Error -Message 'fixture' -Category PermissionDenied -ErrorId DeniedPortFixture",
                WindowsFirewallError::QueryAccessDenied,
            ),
            (
                "[pscustomobject]@{Program='fixture'}",
                "throw [System.Management.Automation.CommandNotFoundException]::new('fixture')",
                WindowsFirewallError::QueryCommandUnavailable,
            ),
        ] {
            let Some(output) = mocked_query_output(
                &request,
                "[pscustomobject]@{DisplayName=$DisplayName}",
                app,
                port,
            ) else {
                return;
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(!output.status.success());
            assert_eq!(query_output_error(&stdout), Some(expected));
            assert!(!stdout.contains("YICHEN_FIREWALL_RULE_0=0"));
        }
    }

    fn mocked_query_output(
        request: &FirewallRuleRequest,
        lookup_body: &str,
        app_body: &str,
        port_body: &str,
    ) -> Option<Output> {
        // All firewall commands are shadowed by process-local fixtures;
        // this helper never reads or changes the machine's firewall rules.
        let script = format!(
            "function Get-NetFirewallRule {{ [CmdletBinding()] param([string]$DisplayName) {lookup_body} }}; \
             function Get-NetFirewallApplicationFilter {{ [CmdletBinding()] param($AssociatedNetFirewallRule) {app_body} }}; \
             function Get-NetFirewallPortFilter {{ [CmdletBinding()] param($AssociatedNetFirewallRule) {port_body} }}; {}",
            status_query_script(std::slice::from_ref(request), false),
        );
        match command_output_with_timeout(hidden_powershell(&script), QUERY_TIMEOUT) {
            Ok(output) => Some(output),
            Err(CommandTimeoutError::NotFound) => {
                eprintln!(
                    "SKIP: PowerShell 7 is unavailable; mocked firewall script execution was not verified"
                );
                None
            }
            Err(error) => panic!("mock query host failed: {error:?}"),
        }
    }

    #[test]
    fn public_diagnostic_preserves_validation_failure_receipt() {
        let outcome = WindowsFirewallRuleManager::new().status_many_diagnostic(&[]);
        assert!(outcome.statuses.is_empty());
        assert_eq!(outcome.error, Some(WindowsFirewallError::InvalidRule));
        assert_eq!(
            outcome.diagnostics.failure_stage,
            Some(FirewallQueryStage::Validation)
        );
        assert_eq!(outcome.diagnostics.request_count, 0);
        assert_eq!(outcome.diagnostics.unique_display_name_count, 0);
        assert!(outcome.diagnostics.timings.host_prepare_micros.is_some());
        assert_eq!(outcome.diagnostics.timings.host_spawn_micros, None);
        assert_eq!(outcome.diagnostics.timings.host_wait_micros, None);
        assert_eq!(outcome.diagnostics.timings.host_output_micros, None);
        assert_eq!(outcome.diagnostics.timings.host_parse_micros, None);
        assert!(outcome.diagnostics.timings.script_total_millis.is_none());
    }

    #[test]
    fn changed_rules_must_be_present_in_the_observed_batch() {
        let executable = std::env::current_exe().expect("current exe");
        let inbound = FirewallRuleRequest::inbound(
            InterconnectFirewallService::PersonalDevice,
            executable.clone(),
            28_450,
        )
        .expect("inbound request");
        let outbound = FirewallRuleRequest::outbound(executable).expect("outbound request");

        let error = WindowsFirewallRuleManager::new()
            .set_enabled_many_and_status(&[inbound], &[outbound], true)
            .expect_err("missing changed rule must fail before applying");
        assert_eq!(error, WindowsFirewallError::InvalidRule);
    }

    #[test]
    fn base64_encoder_handles_padding() {
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
    }
}
