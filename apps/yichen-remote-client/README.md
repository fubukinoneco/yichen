# Yichen Remote Client

This is the independent third-step first increment, not a second host or the complete third step.
It uses the original native identity/device owner, pinned interconnect transport and server account contracts.
The first proved projection is the host's published forum read projection. Conversation basics and ordinary
forum writes are an implemented increment with a separate actual Host gate passed in 37.67s. Files, transfers,
pixel room, other modules, remote components and persistent receive cache remain separate open work.

## Entries

- `npm run remote-client:dev`: independent Tauri shell and local bundled frontend.
- `npm run remote-client:typecheck`, `remote-client:test`, `remote-client:build`: frontend-only gates.
- Native library without the shell: `cargo test -p yichen-remote-client --lib --no-default-features`.
- Native shell type gate: `cargo check -p yichen-remote-client --locked --offline`.

The browser-only frontend is not an authenticated native client. It cannot import identities, sign,
read credentials or connect without its fixed Tauri broker. The shell uses the original icon assets,
not a new design system. Final UI audit and release/package validation are not part of these entries.

## Boundaries

Only the main bundled window has the fifteen fixed broker operations. Native dialogs choose identity
input and feedback output; renderer arguments cannot supply a path, session, grant, signer or arbitrary
wire operation. Passwords are transient trusted-shell inputs. Metadata may contain original public
server licenses, member cards and page declarations, but never account secrets or an offline authority.
The selected epoch/workspace/source revision is a display-race precondition; the native owner derives
and rechecks the actual identity, registered device and active source before publishing results.

Closing a forum view only releases that projection. Native maintenance owns connection intent and
keeps each source independently due every sixty seconds, using at most four live jobs at a 500 ms
scheduler cadence. A failed source does not abort the batch. A forgotten or retired source's old job
keeps its physical slot until it actually returns; its late refresh cannot recreate metadata or secrets.

Each maintenance job has one thirty-second enclosing **network** deadline, including refresh,
connect, challenge/completion exchanges, keepalive and the original single read-only reauthentication.
The shared pool's `checkout_until` only shortens its original request timeout. Returning a healthy
connection clears that deadline before reuse. Maintenance skips a busy authentication gate rather
than joining an unbounded authentication queue. Full Desktop caller cadence/defaults are unchanged.

OS secret-store/native calls are not interruptible by this network deadline. The current native
identity admission and scope locks can remain held across original filesystem or OS store calls;
the scope lock intentionally serializes a physical grant write/delete with forget and identity change.
This is a pending target-platform behavior/exit test, not a total shutdown or seventeen-minute
cross-platform guarantee. Shutdown never labels a still-live native job as joined.

Original DNS resolution remains the system resolver. Sixteen process-wide live resolver slots bound
the original spawning point. A waiting request timing out does not release a still-running slot;
actual resolver return/thread exit does. Numeric IP candidates do not consume these slots. Uncancelable
system DNS calls are not claimed joined on exit and do not create an unbounded handle registry.

## Unknown Logout

The original `Logout { all_devices: false }` revokes all grants for the same account/person/device,
not just the UI's currently displayed session. One pending fact is stored in the existing source
metadata **before sending**; save failure means zero sends. Any reply without a fully correlated,
validated terminal result leaves the fact pending. Restart preserves it and never automatically
replays it. The server currently has no durable logout-receipt query that this client could claim to use.

Local disconnect is still allowed. An explicit password login that actually succeeds supersedes the
old fact as "old result unknown", not "logout succeeded"; original account locking/session retirement
prevents that old request affecting the new grant. Source revisions reject late old replies. Deliberate
forget removes this source's local metadata/credential after warning that remote logout was unconfirmed;
it is not remote logout and is not a generic permission to forget file/money mutations.

## Platform And Feedback

The neutral credential owner retains the original service, reference and create/replace contract.
Windows uses Credential Manager, Mac uses Keychain and Linux selects encrypted persistent Secret
Service with the pinned keyring backend. An unavailable backend fails closed, with no plaintext or
memory fallback. Backend selection is not real system-store verification. The ignored OS gate writes
only its unique synthetic service/reference, never the production namespace or existing credentials.

Manual feedback is one bounded whitelist JSON: compiled OS/architecture, app/protocol/schema versions,
selected backend capability and up to 256 fixed stage/error/timing events. It contains no raw errors,
paths, account/identity/source names or addresses, credentials, business text, environment dump or
system logs; there is no automatic upload. An injected fixture store is identified as injected.

Windows native type/runtime/credential and actual client-to-Host tests are distinct gates. Mac and
Linux still need their own SDK/toolchain, native-store, network, WebView, sleep/resume and package
checks; no hardware or Mac acceptance is inferred from a Windows/TypeScript build. External debugging
can use the same deliberately sanitized feedback without copying secrets or changing a real profile.

## Current Actual Evidence

The one owned Windows client-to-original-Host gate passed **1/1, 42.04s**: two imported copies of one formal
credential registered distinct devices; a third independent native identity logged into the same original
server account/member. All three read the same Host forum. Normal maintenance, restart grant refresh,
old-scope rejection, one-device logout leaving both others active, local forget without remote logout,
actual sanitized feedback file/create-new protection and owned shutdown passed. Exact artifacts, UTC,
raw output and assertion anchors are in [the gate record](../../nascabos-research-20261003/implementation-20261005/REMOTE_CLIENT_ACTUAL_HOST_GATE_20261008.md#actual-result-and-reproduction).

Only the physical secret backend was injected in that network gate. The separate Windows system-store
single-value create/replace/delete test is not substituted for it. The Host used actual Wry without windows;
no thin client WebviewWindow/picker, final UI audit or Mac/Linux native acceptance is claimed. Provider calls
remain zero. The functional conversation slice provides the original server directory, public/direct/group history,
ordinary sending and read cursors, then forum topic creation/replies. Group/host/framework management is not
exposed. Its [handoff](../../nascabos-research-20261003/implementation-20261005/REMOTE_CLIENT_CONVERSATION_FORUM_HANDOFF_20261008.md)
separates pure/DOM contracts from the actual public/direct conversation and ordinary forum write evidence.
Group/live/framework and remaining module coverage are still separate. Exact original mutation keys/payloads are
retained only in the same current application session, outside view mounting. Unknown is not "not sent";
manual retry reuses that original request. Changing identity/account/source revision retires the local intent,
and real application exit restores history from the server rather than resending a saved draft. All other
module, file, package-isolation/cache, final UI and platform gaps remain in the formal third-step plan.
