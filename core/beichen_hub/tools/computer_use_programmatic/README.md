# Restricted Programmatic Computer Use

This is an opt-in Beichen controller for a dedicated external HTTPS fixture or
an explicitly reviewed local application endpoint. It is not the Yichen
managed browser, visible Computer Use, a Workbench Task, Sequence browser
automation, or a host shell. There is no default provider registration or
target enrollment. It does not control an installed personal browser or an
arbitrary loopback or Internet service.

## Host Composition

- Construct `PlaywrightChromium` with an enrolled Windows Chromium headless
  executable and dedicated disposable scratch root; construct one
  `ComputerUseProgrammaticService` per runtime and close it on shutdown.
  The binary, its dependencies, and scratch directories are host-owned, never
  tool arguments. The host must qualify the actual runtime before exposure.
- Enroll an exact literal IPv4 loopback port, endpoint TLS certificate, read
  paths and optionally one POST path. The TLS transport verifies the endpoint
  and the exact leaf before HTTP bytes are written. No system CAs, proxies,
  redirects or retries are used. There is no custom HTTP proof API or site
  authentication mechanism. Use a dedicated target whose GETs are safe and
  whose approved form and independent readback have meaningful semantics.
- Supply `ProgrammaticComputerUseProvider` to Beichen's registry and its normal
  contextual disclosure gate only in a qualified host composition. D3 is
  required, not approval. `resolve_grant(context)` must read a non-blocking
  native authority snapshot, reassess current identity/worker/source on each
  call, and return the original `Grant` or `None`. The grant is distinct from
  visible CU permission, work mode, the D3 receipt, and generic auto-approval.
  No capability handler issues or extends a grant. If normal policy requires
  an additional confirmation for start, this adapter does not override it.
  Its status and cancel adapters ask for no new write approval.

## Plan and Receipts

The plan is a bounded list of `navigate`, `read`, `fill`, and `submit` steps.
It begins at an enrolled path and addresses a unique `data-testid`. It can
observe, or fill plain text controls and activate one explicit submit button.
Submit must be the last step and must declare a distinct GET readback. The
service observes that value before the write and again after a fresh request;
an already-matching prestate or mismatching poststate does not count as a
verified effect. Model arguments cannot select a host, port, certificate,
profile, executable, script, shell, browser tab, file, or desktop window.

The Chromium context is new and offline. A separate in-process broker permits
at most the exact expected main-frame request for each step. Page scripts,
service workers, WebSockets, subresources, popups and downloads cannot open
additional broker routes. This is a restricted controller for reviewed targets,
not a general untrusted-site sandbox or a network/desktop VM. Site code that
requires scripts, assets, sign-in or a redirect is out of scope. The host's
OS, browser distribution and arbitrary webpage exploit resistance have not
been qualified by the fixture.

`start` acceptance only grants a `job_id`. `status` and `cancel` use that ID
with the original live owner, direct native Run and grant. Admission is keyed
to the host's exact execution ID: the same operation can only read its original
receipt; separate confirmed jobs may use the same grant. There is one active
job, up to eight steps, a 30-second job deadline, bounded output, and sixteen
process-local receipts. Cancellation stops the job, not any effect already
dispatched at the target. `effect=unknown` means the POST may have run but the
original readback did not confirm it. That route is quarantined for this
runtime; changing the grant does not replay or bypass it. A separate authorized
read-only observation can investigate without changing the original receipt.
Nothing is automatically resumed after process replacement, expiry or revocation.
A browser cleanup that cannot be confirmed stops further job admissions.

Only the isolated fixture composes the provider at present. Production still
requires a separately approved enrollment/revocation owner and qualified
distribution of the Playwright/headless runtime. A synthetic D3 tool Run using
a real Chromium process and self-built HTTPS target is not packaged Desktop,
real-provider, public-browser, or arbitrary headless-system acceptance.
