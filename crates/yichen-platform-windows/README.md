# Yichen Windows platform helpers

## Firewall query diagnostic

The `firewall_query_diagnostic` example is a read-only companion probe for an
active standard test window. It calls the same library implementation as
`WindowsFirewallRuleManager::status_many`, but enables bounded timing markers.
It does not add, remove, enable, disable, or deduplicate rules, and it does not
force a NetSecurity module import.

Build the example before starting the measured application window. During that
window, pass the exact test executable followed by the current and comparison
ports for Personal Device, then the current and comparison ports for Circle
Server:

```powershell
cargo build -p yichen-platform-windows --example firewall_query_diagnostic
target\debug\examples\firewall_query_diagnostic.exe `
  I:\candidate\yichen.exe 28450 28451 38450 38451
```

The single JSON result contains only a fixed schema/status/error/stage, request
and unique-name counts, host and PowerShell stopwatch durations, and enabled
booleans in input order. It never prints the executable path, display names,
rule objects, stdout, or stderr. A `null` timing means the stage was not observed;
it is not replaced with zero.

This probe is same-library read-only evidence, not proof that it shared the
desktop application's exact transaction, PowerShell process, or concurrent
firewall state.
