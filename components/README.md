# YiChen component packages

Each built-in author component is a direct child of `components/system` and has
exactly one author manifest named `component.json`. `yichen-components/build.rs`
discovers and embeds these manifests at build time; adding a package does not
require a Rust registration edit.

The [joint component and plugin authoring guide](../00_project_guidance/COMPONENT_AUTHORING_HANDBOOK.md)
is the normative author workflow. A validation author first
reads `00_project_guidance/reports/COMPONENT_VALIDATION_STATUS.json` to distinguish
the historical framework gates from current integration evidence. The original
V1/V2 components are retired; their passed results do not certify replacement
modules or new components, which need their own current validation. It then reads the
guide, `STANDARD_TOOL_CATALOG.json`, this file, `.tmp/yichen-contracts/index.ts`,
and the two public author APIs. It may follow an export/import to only the named
generated `.tmp/yichen-contracts/<TypeName>.ts` files needed for its component;
those files are generated contracts, not host implementation. Reading another
component's business source is not an authoring prerequisite.

V1, V2, and V3 are ordered validation gates for this component system, not a
three-item feature backlog. Historically, V1 used the journal to prove that the base author,
tool, content, instance, and projection contracts can carry a complete working
component. V2 then used a fresh-context, handbook-first music build to expose
missing authoring instructions or extension points. Only after both passed did
V3 reuse those components as workloads for startup, layout,
diagnostics, isolation, loading, and resource audits. A component can therefore
be both a delivered feature and gate evidence; it never passes a later gate by
merely rendering the requested UI.

Every `schema_ref` and `*_schema_ref` in an author manifest is resolved inside
the same package, validated as a real strict-JSON file, and embedded in stable
component-id/path order. Component content tool disclosures are generated only
from the embedded manifest plus those schema files; tool schemas, versions,
permissions, read/write effect, confirmation policy, and result limit have no
second Rust definition. Desktop startup compares the generated tool ids with
the registered handler ids and fails before publishing a new catalog when a
handler is missing, duplicated, or orphaned.

`content.manual_ref` is a stable dotted manual-registry namespace such as
`manual.component.yichen_journal`; it is not a package-relative file path.
Package prose, when present, remains the separate root `COMPONENT.md` file.

Content tool `runtime_kind` is a closed declarative bridge contract. Schema
compatibility is checked before a package enters the tool catalog:

| `runtime_kind` | Required input fields | Exact output fields | Security semantics |
| --- | --- | --- | --- |
| `rich_document_inspect` | `instance_id` (`start`, `end`, `max_chars` are the only optional fields) | `instance_id`, `revision`, `title`, `format_id`, `text`, `truncated` | read, no expected revision, no confirmation |
| `rich_document_patch` | `instance_id`, `expected_revision`, `patch` | `status=queued`, `instance_id`, `expected_revision`, `patch_id` | write, expected revision, confirmation before execution |
| `instance_command` | `instance_id`, `expected_revision`, object `command` | `status=queued`, `component_id`, `instance_id`, `expected_revision`, `command_id` | write, expected revision, confirmation before execution |

All input and output schemas above must be root objects with
`additionalProperties: false`; their declared property sets must match the
bridge exactly. This prevents a manifest from disclosing arguments the runtime
would reject or outputs the gateway could not validate.

`instance_command` uses the host command broker rather than a component-owned
queue. Enqueue checks the active runtime owner, authenticated person/workspace
scope, and exact instance revision. `expected_revision` is this admission
precondition and remains immutable provenance after enqueue; it is not a
delivery lease. Later status publications therefore never invalidate an
admitted command. At most one unacknowledged command may be queued for an
instance revision; queues preserve admission order, have bounded per-instance
and global capacity, and are cleared when the instance or person scope is
destroyed. Pull still requires the same active owner/person/workspace scope. A
stored revision newer than the live runtime is impossible through admission,
so the broker clears it and fails closed as corrupt state. The event is only a
wake-up hint. Persistent, redelivered pull is the source of truth.
Acknowledgement must name the exact delivered command id; unknown or
cross-scope acknowledgement fails closed. Ack means terminal consumption, not
merely a successful execution attempt.

An author controller consumes commands in this order:

1. Pull through its host-bound runtime port, which supplies its own instance id.
2. Recheck the envelope component and instance before acting. Treat
   `expected_revision` as admission provenance; do not require it to equal the
   current revision after status ticks.
3. Execute through component logic and its declared host ports. The broker
   handler itself never invokes another registered tool.
4. On success, publish the resulting normalized instance status first, then
   acknowledge the exact command id. Ack remains valid after status advances.
5. On a retryable failure, do not acknowledge. Keep the command for redelivery
   and retry with bounded backoff so a broken dependency cannot create a hot
   loop.
6. On a non-retryable failure, publish a bounded safe error status and emit the
   corresponding YiChen system notification, then acknowledge the exact id so
   the terminal failure is not replayed forever.

The public author runtime may subscribe to `subscribeCommandHints`, pull, and
acknowledge only for its bound component instance. A hint carries no command
payload: the author must call `pullCommands`, treat that queue as the source of
truth, and acknowledge only after execution. The port never accepts a
caller-supplied instance id, and components must not import the lower-level
platform command API directly. Out-of-scope data returned from a pull or
content read fails closed; global event hints for other instances are ignored.

Every built-in package also owns `frontend/index.tsx`. That entry exports one
side-effect-free `componentRenderers` object literal whose quoted keys exactly
match the package manifest's `host_builtin` renderer ids. Values implement the
`ComponentAuthorRendererMap` loader contract and receive only
`ComponentAuthorRendererProps` (`instanceId`, `viewportStyleId`, `workspaceId`,
and a host-bound `runtime`). The runtime port can read/publish status and content,
reject one exact content patch, subscribe to patches, consume pull-based
command hints, and register one
projection-handoff flush for that one
component instance; it accepts no caller-supplied component or instance id and
exposes no catalog or lifecycle controls.

The same scoped runtime exposes `acquireInstanceResource(resourceId, create)`
for a side-effect owner that must survive a host-controlled projection remount
without becoming an unbounded component-global cache. The host keys the owner
by component + instance + resource id, runs the factory once, transfers the
same value during a bounded handoff, and disposes it after an ordinary unmount,
handoff timeout, instance suspend/destroy, identity switch/logout, or app
teardown. Each renderer cleanup
must call the returned idempotent `release`; factories supply an idempotent
resource disposer. This is the required owner for continuous media across a
window/full-page rebind.

The owner fails closed above 16 distinct resources per component instance, 256
resources globally, or 8 live leases for one resource. Factory reservations
prevent reentrant creation from bypassing those bounds. A failed factory always
releases its reservation. Disposal is deliberately stricter: a synchronous
throw or asynchronous rejection leaves that key permanently quarantined, and a
timed-out disposal remains quarantined and consumes both instance and global
capacity until its original promise explicitly resolves. A promise that never
settles therefore retains capacity permanently. The host reports these states
through disposal metrics and YiChen diagnostics rather than constructing an
unsafe replacement. Components must not bypass this owner with a Worker,
`setInterval`, or background polling loop.

Before a host rebinds, refreshes, closes, or remounts a component projection, it
awaits the bound handoff with a finite timeout. Authors must clear debounce
timers, drain patch/content/status queues, publish content before its summary,
and unregister on unmount. A rejected or timed-out handoff fails closed and
keeps the current projection; cleanup must not start an unawaited final write.
Renderer, controller, model, and style source belongs under the package's own
`frontend` directory and may reach desktop services only through the public
`component-host-api` ports and declared single-tool
`component-standard-tools/<tool>` ports. Future components add package files
only; they must not edit the desktop host renderer registry, import the
aggregate tool registry, or import another component.

Tool handles, options, content models, and request/result types are exported by
their matching `component-standard-tools/<tool>` module, never by
`component-host-api` or the generic author runtime. Type-only imports still
require the package in `content.tool_requirements`; generator tests fail closed
if tool types flow back through the non-tool host API.

LLM callers use the public `component-standard-tools/llm-workbench.js` facade
and declare the actual `yichen.workbench` Task slices. The six Task methods are
the standard execution boundary; no component owns provider settings, a native
token, or a Beichen model entry. A text or nonpersistent structured-result
contract may consume `result_summary`, as the inspiration generator does. A
task required to write a managed business target must instead read back that
same target before accepting the report.

Private domain tools additionally declare a package-local
`frontend/tool-workers.json` with a stable `module_ref`, relative entry, and
exact package/version/handler/host-operation/export bindings. The standard
build freezes the source closure and emits the self-hosted worker assets.
Production `privateTools.prepare` requires the verified module and rejects
main-thread `handlers` closures or arbitrary script URLs. The worker receives
only business arguments, read-only invocation facts, and declared bounded IO;
original document namespaces retain their existing store, CAS, and serialized
writer. Native code binds actual effect and measurement to the full call.

The prepared handle submits one complete Task with the original idempotency
key; an unknown response does not authorize a fresh task or mutation. When a
private owner handoff is declared, persist and read back the business decision,
consume it, acknowledge the original report, persist/read back delivery, and
finish before claiming full release in the original live runtime. Execution
release is not business delivery. Normal uninstall first rejects new work and
drains admitted work without replacing its tools. After a Workbench crash or
restart, queued and running tasks are cleared, not resumed, replayed, corrected,
or settled by cross-process Task get/ACK or restored grants. Confirmed durable
outputs remain. Residual unknown records are interrupted/unconfirmed evidence,
not occupants of new-task capacity; fresh user tasks use new IDs and task
namespaces isolated from old files and receipts. A cleared abnormal queue must
not cause an indefinite drain. This supersedes the earlier U37 cold-finalization
design. Current durable and dynamic-installation work must not be described as
verified until its actual contracts and gates are frozen.
The operational source of truth is section 10 of the standard integration
handbook, not a component-specific copy of the host runtime.

The handoff handler receives a host-owned context with orthogonal execution
and resource decisions. `executionDisposition` is `continue`, `pause`, or
`suspend`; `resourceDisposition` is `transfer`, `retain_instance`, or
`release`. Style, refresh, and full-page remounts use `continue + transfer`.
The music player uses `pause + retain_instance` for a logical-desktop switch:
it keeps the source, position, and note, but a returning projection must not
autoplay. A final `suspend + release` flush stops side effects and successfully
publishes the bounded post-release truth before unsubscription and disposal.
A player with no persisted source publishes empty/null title rather than an
unplayable paused track, so Beichen cannot observe stale media facts. A
stronger release request arriving behind an in-flight transfer is serialized
as a second handoff rather than being lost in coalescing.

Status hydration, an owned resource snapshot, and the immediate first callback
from a subscription replay existing facts; they are not new notification
events. A remounted controller establishes its notification-deduplication
baseline from those snapshots before enabling live event notifications. Tests
must prove one error is notified once across preserving style/full-page
handoffs while a later distinct error can still notify normally.

Content owners install `subscribeContentPatches` before their initial
`getContent`, buffer/deduplicate envelopes by `patch_id`, and merge that buffer
with `getContent().pending_patches`. All local edits, imports, remote patches,
and handoff flushes share one Promise queue. Initial content publishes at
revision `0`; later publishes use only `snapshot.revision` and atomically include
the ids actually applied to the submitted document. The returned state becomes
the next truth before draining more work. Patch events are wake-ups, while
`getContent().pending_patches` is remount recovery. Content is published before
the status summary derived from it. A pending patch has exactly two terminal
paths at its admitted revision: publish the complete resulting document with
the exact pending patch-id sequence, or reject that exact patch with a bounded
component-scoped cause. A stale, locally unsynchronized, or unsupported patch
is rejected instead of being blindly rebased onto a different revision.
Beichen/tool callers treat the write tool's `status=queued` response as
admission, not completion, and query
`yichen.component_content.patch_status` for the bounded
`queued|applied|rejected` outcome. Only that status read is generically retried,
with bounded backoff. `applied` and `rejected` are terminal; unknown, evicted,
or out-of-scope status fails closed and never authorizes inference or automatic
resubmission. Each instance retains at most 64 terminal outcomes in FIFO order;
pending patches are not part of that history.

The author runtime deliberately has no patch-outcome query port. Before every
first attempt or retry, a controller calls `getContent()` and continues only if
the same immutable `patch_id` and `expected_revision` still appear in
`pending_patches`. It rebuilds from the fully rolled-back snapshot and sends the
same structurally equal document plus exact ordered ids, or repeats the same
rejection cause; it never applies an append twice to the live editor. Journal
evidence uses bounded exponential retry from 500 ms through 30 seconds for
transient get/publish/reject failures. CAS or IPC failure rolls the captured
title, rich document, text, and dirty state back before that retry. If the exact
pending fact or an equivalent isolated snapshot cannot be proven, processing
stops fail closed. Cleanup never starts an unawaited final write.

The checked-in lazy frontend registry is generated deterministically:

```powershell
npm run component-renderers:generate
npm run component-renderers:check
npm run component-renderers:test
```

Generation rejects missing or linked entries, package path escapes, duplicate
global renderer ids, unknown Surface render targets, and manifest/export
mismatches. It also rejects frontend source imports outside the component package
unless they target the public authoring, host, or single-tool APIs. Named
standard-tool helper imports from a public single-tool module must match
`content.tool_requirements`; aliases are resolved to the original helper, while
namespace, wildcard, and dynamic API access fail closed. Surfaces that share one
renderer must declare exactly the same feature slices so a loader cannot receive
an ambiguous grant. Frontend development, build, typecheck, and test scripts
refresh the registry; frontend lint checks that the committed result is current.

Each author package provides exactly one `.css` file. `content.style_scope`
declares one globally unique lowercase class selector, the renderer statically
renders that class at its root, and every selector and keyframe is validated
against that scope. Authors never import or install their CSS. The generated
registry loads the stylesheet with the lazy renderer, and the host alone owns
its reference-counted installation. Both generation and runtime read the shared
`components/COMPONENT_AUTHORING_LIMITS.json` limit of 262,144 UTF-8 bytes;
component rules do not enter `main.css` and disappear after the last projection
releases them.

The TypeScript/CSS source gate is a reviewed built-in package audit, not a
JavaScript security sandbox. It reduces accidental ambient browser, Tauri, DOM,
dynamic-import, CSS, and undeclared-tool access, but cannot prove isolation
against hostile executable source. Only reviewed `System`/`host_builtin`
packages are enabled through this path. Executable untrusted packages and
`TrustedLocalBundle` loading remain disabled until they run in an isolated
WebView or realm with a restrictive CSP, no Tauri globals, and host-issued
capability tokens.

`viewport_styles.surface_defaults` must contain exactly one compatible default
for every `(surface_id, host_kind)` pair declared by a Surface. Missing,
duplicate, unknown, or incompatible entries reject the manifest. Author
Surfaces may use only `window` and `full_page`; `summary` remains a compiled
host/catalog concept and cannot be declared by a component author. The profile
named by `default_style_id` selects the component's default Surface; `window`
is preferred when that profile supports both hosts, so Surface array order has
no opening behavior.

Profile geometry is an executable contract for both `window` and `full_page`,
not advisory design metadata. Every dimension is a JSON `u16` integer:
`min_width >= 240`, `min_height >= 160`, both defaults are at least their
matching minimums, and each non-null maximum is at least its matching default.
When `resizable` is false, a non-null maximum must equal its matching default
(a null maximum is also accepted). Negative, fractional, and greater-than-65535
values fail deserialization. Full-page profiles may choose larger dimensions or
null maxima, but they do not use a separate validation rule.

Numeric validity is not proof that a declared size is usable. For every profile,
the production renderer gate must exercise both its declared minimum and default
geometry with empty, loading, busy, error, longest-title/long-word, and required
control states. Host/renderer rectangles, client/scroll dimensions, visible text,
and essential controls must prove containment; clipping, overlap, or a root
scrollbar cannot disguise an unrealistic minimum. Only an explicit internal
content region may scroll while primary status and recovery controls remain
reachable. Raise the manifest minimum when the worst valid state cannot fit.

`Surface.visible_fields` is the namespaced information envelope that Surface may
render. A profile's `information_fields` is the subset actually shown by that
style; it is presentation, not authorization or a second state store.
`activity_projection` is the closed host-fact list (`active_surface`,
`capability_summary`, committed title/summary, component, instance, workspace,
page mode, draft presence, and reference-only selection); visible content never
enters Beichen context automatically. Profile `effect_ids` declare standard
namespaced effects such as `effect.fade_in`, not arbitrary scripts or business
effects.

Manifest policy enums are closed. Instance persistence is
`none|metadata|durable`; content persistence is
`none|file_reference_only|memory_until_export|business_store`; unsaved close is
`discard|confirm|business_owned`; instance background is
`stop|suspend_when_unprojected|job_owned`; initialization is `lazy|eager`; media
policy is `stop_when_unmounted|suspend_when_unmounted|not_applicable`; profile
background is `none|user_image_allowed`; density is
`compact|comfortable|full`. Select only implemented behavior: an opaque file
reference is never a persisted path, `job_owned` requires a real job owner, and
media suspension requires an independent owner that can actually reattach.

The LLM-readable standard tool registry is generated from the Rust definitions:

```powershell
cargo run -p yichen-standard-tools --example export_catalog -- components/STANDARD_TOOL_CATALOG.json
```

CI tests compare the generated value and the checked-in catalog byte for byte.

#### Domain tools (`yichen.music` / `yichen.video`)

The music and video author components reference domain aggregation tools instead
of the low-level media/parsing tools:

- `yichen.music`: audio playback, local/network sources, lyrics parsing and
  sync (`music.playback`, `music.source.local`, `music.source.network`,
  `music.file_picker`, `music.lyrics.parse`, `music.lyrics.sync`).
- `yichen.video`: video playback, local/network sources, subtitle/danmaku
  parsing, a tool-owned overlay surface, and danmaku fetching
  (`video.playback`, `video.source.local`, `video.source.network`,
  `video.file_picker`, `video.subtitle.parse`, `video.subtitle.overlay`,
  `video.danmaku.parse`, `video.danmaku.overlay`, `video.danmaku.fetch`).

Domain tools compose the low-level tool implementations in code (media player
core, timed-text parser, file picker); they never invoke another registered
tool through the registry or gateway. Components may still reference generic
tools directly (file picker, annotation store, plain-text buffer). Network
media sources are host-mediated: the desktop registers a stream token in Rust,
and components only receive managed `yichen-media` URLs, never upstream URLs or
credentials. After changing tool definitions, regenerate the catalog and run
`npm run component-renderers:generate` and `npm run component-renderers:check`.

Adding a missing reusable tool is a closed registration change, not a catalog
edit. Define the package, tools, schemas, limits, and feature slices in
`crates/yichen-standard-tools/src/lib.rs`, and include the same identity/version
in both `standard_tool_packages()` and `standard_component_dependencies()`.
`execution_limits` is mode-specific: it must be null for `frontend_only`, whose
byte/string/result/timeout/concurrency bounds live in its closed schemas,
public constants and frontend tests; `immediate` and `task` tools must provide
the shared execution-limits object. Catalog tests assert the selected branch so
a frontend null is an explicit contract, not an omission.
Catalog schemas and public TypeScript helpers must still describe the same
semantic payload: source discriminators, bytes-versus-Blob policy,
required/optional/null fields, and string/numeric bounds cannot drift merely
because one side uses snake_case and the other camelCase. JavaScript string
checks implement JSON Schema `maxLength` in Unicode code points rather than
UTF-16 units, and numeric/byte limits are enforced by implementation boundary
tests. Regenerate the catalog from the Rust source after every public API change.
Implement the independent frontend tool below
`apps/yichen-desktop-ui/src/tools/<tool>/`; it may use a narrow browser/OS port
but must not call another registered tool. Register its narrow union member in
`standard-tools/types.ts`, its value and host `requireStandard<Tool>Tool` helper in a
single-tool `standard-tools/<tool>.ts` entry, and aggregate that entry in
`standard-tool-registry.ts`; re-export only that public helper/type from
`component-standard-tools/<tool>.ts` while keeping non-tool host ports in
`component-host-api.ts`; then add the public-module
`helper -> package + required_feature_slices` mapping and rejection tests in
`tools/frontend/generate-component-renderers.mjs` and its test file. A generic
renderer helper may have no single minimum slice, but a headless/specialized
helper must list every slice required merely to call it.
Regenerate the catalog and run the catalog byte-equality, registry, host API,
independence, typecheck, and build tests. A helper without this static mapping is
unknown and fails closed; a declared package that omits the helper's minimum
slice also fails closed.

A component importing a named `requireStandard*Tool` helper must declare the
matching non-empty `content.tool_requirements` item and actual feature slices;
each Surface lists only the declared slices it exposes in
`tool_feature_slices`. Author code calls
`requireStandard<Tool>Tool(runtime)`: the generated renderer binds that exact
runtime object to the manifest grants, and the returned per-tool facade checks
the relevant feature slice again at each operation, renderer configuration, or
media-handle method. The aggregate registry is neither an author API nor a
runtime authorization boundary. The generator catches calls without package
declarations; runtime checks catch an unbound runtime, wrong package, unknown
slice, or operation outside the granted slice. Review must also remove
declarations that are never called. A missing media
tool at the start of V2 is deliberately a validation finding, not a handbook
blocker and not permission to hide playback inside the music component.

Custom UI can reuse a tool capability without reusing the tool renderer. For
plain text, declare `yichen.text_editor` with `text.plain` on both the package
requirement and Surface, import the single standard tool module
`component-standard-tools/text-editor.ts`, and create a bounded headless buffer
through `requireStandardTextEditorTool(runtime).createBuffer(...)`. The
component owns its textarea/input, validation presentation, and layout; local
React state alone is not standard-tool reuse. `text.plain` never grants
`yichen.document_io`. The standalone plain-text wrapper module was removed:
plain and rich editing are both served by the standard `yichen.text_editor`
tool. The full text-editor renderer, Lexical, and `text-editor.css` stay outside
a plain-only component closure; the complete tool stylesheet is
reference-counted by the full renderer. Main CSS retains a few legacy
`.standard-text-editor` compatibility selectors, which are not the full tool
stylesheet and must be reported separately.

`StandardFilePickerTool.readFile` is the complete bounded read operation:
`readFile(referenceId, { maxBytes?, signal? }): Promise<Uint8Array>`. It owns
chunk offsets, progress checks, the abort boundary, and the 33,554,432-byte
public maximum. Author components pass the selected opaque `item_ref` once;
they must not call the low-level `{ reference_id, offset, max_bytes }` port or
duplicate its chunk loop. The in-memory media tool uses the same 33,554,432-byte
limit; larger media requires a future streaming or file-reference tool rather
than a larger resident byte array.

Component distribution drafts are built in memory with
`ComponentPackageBuilder::author_component_package`. Their root `component.json`
is always the validated v2 `ComponentAuthorManifest`; the compiled runtime
manifest is not an authoring source. Additional inputs must be classified as
`COMPONENT.md`, JSON schemas below `schemas/`, or frontend source below
`frontend/`. Every schema referenced by the author manifest is required.
Reserved package metadata paths, path traversal, duplicates, invalid JSON
schemas, and user-data inputs are rejected. The builder performs no directory
reads and does not create ZIP files.

`instance_rules.status_summary.fields` names the unqualified fields of the
normalized status projection. Standard top-level fields such as `title`,
`dirty`, and `selection_reference`, plus host-derived fields such as
`draft_presence`, may be listed directly. A component-owned `safe_fields` key
must be the full `<component_id>.<field>` name; the host strips that exact
prefix and requires the remaining suffix to be declared in `fields`. Every
declared component-owned field must be published exactly once; undeclared,
missing, duplicate, wrongly prefixed, and host-reserved safe fields are rejected.
Before an author component status reaches the shared instance runtime, the host
also requires its serialized draft to fit that manifest's `max_bytes`. The
contract-wide ceiling is 61,440 bytes, leaving a fixed 4,096-byte wrapper reserve
inside the 65,536-byte status-tool result limit.

The complete reserved projection field set is `title`, `summary`, `dirty`,
`current_object_reference`, `selection_reference`, `available_commands`, and
host-derived `draft_presence`. Draft input uses `current_object_ref` and
`selection_ref`; the normalized projection uses the longer `*_reference`
names. `InstanceStatusDraft` always contains all seven draft members and safe
values are tagged string/integer/boolean values. `getStatus()` returns the bound
`InstanceRuntimeEntry`; `publishStatus(entry.instance.revision, draft)` is the
author CAS. It does not return the public normalized wrapper.

Every author package's status schema is checked during source initialization.
Its root must be a strict object whose `required` and `properties` names exactly
equal `status_summary.fields`. The executable schema subset is `type`, `const`,
`enum`, `minimum`/`maximum`, length/item/property bounds, `items`, nested
`properties`/`required`, and boolean `additionalProperties`, plus annotation
keywords. Unsupported assertion or composition keywords reject the package
rather than being silently ignored. The same subset is executed against the
normalized projection both before status publication and when a cached status
is read.

More exactly, root keywords are `type`, `properties`, `required`, boolean
`additionalProperties`, property bounds, and annotations. Value schemas may use
`type`, `const`, `enum`, numeric/length/item/property bounds, `items`, nested
`properties`/`required`, boolean `additionalProperties`, and annotations.
`oneOf`, `anyOf`, `allOf`, `not`, conditionals, `$ref`, `pattern`, `format`,
`uniqueItems`, and `propertyNames` are unsupported for status and reject the
package. This status restriction does not prohibit a strict `oneOf` inside an
`instance_command.command` payload schema.

`yichen.component_instances.status` returns the public
`NormalizedAuthorComponentStatus` contract only: `schema_version`,
`component_id`, `instance_id`, `instance_revision`, `lifecycle_state`, nullable
`status_revision`, and nullable bounded `projection`. Extra top-level fields are
forbidden, and content is never included. Legacy runtime-only components keep
the shared global status contract but are not serialized through this author
status tool.

`yichen.component_instances.list` is a separate bounded discovery projection,
not a bulk status dump. It returns a light item containing only schema,
component/instance identity, lifecycle, instance revision, and optional status
revision; it never includes content or the full status projection. Results are
sorted by instance id and paged with an ASCII opaque cursor, default limit 32,
maximum limit 64, `next_cursor`, and the same 65,536-byte serialized tool-output
ceiling. Consumers fetch one full status only for the selected instance.

Public component frontend helpers have these stable shapes:

```ts
effectAttributes(effect: StandardEffect): { "data-effect": StandardEffect };
publishNotification(input: NotificationInput): string;
scheduleComponentTimeout(handler: () => void, delayMs: number): ComponentAuthorTimeoutHandle;
cancelComponentTimeout(handle: ComponentAuthorTimeoutHandle): void;
createComponentRequestId(): string;
```

CSS installation is intentionally absent from the public author API; it is the
generated host registry's responsibility described above. Author timeouts are
bounded to 60 seconds and replace ambient timer access. `StandardEffect` is
`none|fade_in|corner_pop|press_feedback`. Notifications are bounded and
actionable and never include paths, content, or media bytes; cancellation is
normally silent.

Component unit/model/controller/renderer tests live under
`apps/yichen-desktop-ui/tests/<component>.test.ts(x)` and import the package
source. A fake must satisfy the exact bound `ComponentAuthorRuntimePort` and
exercise CAS conflicts, pending patches, command redelivery/ack, and handoff;
an always-successful stub is insufficient. Browser fixtures/harnesses live under
`apps/yichen-desktop-ui/tests/browser`, with a reproducible builder and
Playwright runner under `tools/verify`. Only the OS/media boundary and scoped
runtime are mocked. Screenshots cover every window style, full page, narrow and
error states, while separate assertions prove interaction, state, revision, and
resource release.

V2 starts only after V1 formally passes. Its reproducible baseline is one
user-selected local track and no built-in folder: select/cancel/change, load,
play/pause/seek/volume/mute/end/error/unmount, autoplay rejection, codec failure,
keyboard and accessible sliders, three distinct window styles plus same-instance
full page, one media side-effect owner, bounded Beichen status, and command
admission plus success/retryable/terminal ack semantics. If the catalog lacks a
complete media tool, V2 first records that finding and builds/registers the
independent tool; it does not pre-implement one before the gate or let the tool
call the picker.

That paragraph is the historical handbook-first V2 baseline; it originally did
not require or declare a text editor. A later cross-system validation adds a
studio-only temporary note without rewriting the baseline: music declares only
`yichen.text_editor + text.plain`, uses the headless buffer behind its own
textarea, and keeps `content_persistence: none`. Preserve handoff reuses the
instance buffer; ordinary release/destroy clears it. Beichen sees only bounded
`note_present`/`note_char_count`, never the note body. New authorization,
resource, UI, and bundle evidence must prove this extension; the original V2
screenshots and counts do not prove it.

Music control commands use `projection.control_revision` as their
`expected_revision`, never the high-frequency instance or status revision.
Position telemetry may advance runtime/status revisions without changing this
stable source generation. Loading or releasing a source advances
`control_revision`; the broker rejects or clears commands from another
generation, and instance destruction clears the queue.

The in-memory picker and media source limit is 33,554,432 bytes. The performance
gate models a conservative first or replacement load as three simultaneous
full-size logical representations (picker chunks, joined bytes, and one Blob),
or 100,663,296 bytes at the limit. This is a logical upper-bound model, not a
measurement of browser heap, delayed garbage collection, IPC/JSON copies, or
object overhead; larger media requires a future streaming/file-reference tool.

Diagnostics append/read commands require an authenticated identity before
request validation and never record content, selections, paths, media bytes, or
secrets. Segment rotation is bounded and rollback-safe; storage rejects
symlink/reparse segments and unsafe ancestor directories and rechecks those
boundaries around access. A narrow same-user filesystem mutation race remains
where the OS API cannot make every check/open/rename step directory-handle
relative, so this ledger is diagnostic evidence rather than a hostile-user
tamper-proof audit log.

Startup restores catalog headers, instance metadata, then layout references;
only visible projections load renderer/CSS/media dependencies. Binding
activation, release, lifecycle reconcile, and layout cleanup use
clone/validate/commit or save-before-commit semantics so one failed revision or
persist operation cannot leave a partial binding set. Pending projection
recovery is target-desktop aware, and a desktop deletion invalidates late
activation before it can materialize a ghost window.

Instance management UI belongs to the host. Component authors provide only
catalog-safe viewport profile metadata. Opening a create dialog is a zero-side-
effect draft; the host creates the instance only after the user selects a
compatible window profile. `instance_label` is revisioned instance metadata,
while the selected profile belongs to the current logical-desktop projection.
Changing a profile performs a `continue + transfer` handoff, reuses the same
instance and binding identity, unmounts the old renderer, and mounts the new
renderer at the new binding revision. Authors must not implement their own
instance menus, rename storage, or style-switch controller.
