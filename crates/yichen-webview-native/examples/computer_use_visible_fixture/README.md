# Windows visible Computer Use fixture

This opt-in native probe is not a desktop installation, Beichen acceptance,
or a release qualification. The host's `windows_dispatch_qualified()` stays
false. Do not run it using an unattended daily desktop, RDP, screen sharing,
or any target other than the two owned synthetic windows.

From repository root, after confirming the approved interactive desktop:

```powershell
python -B tools/dev/workspace_artifacts.py run -- cargo build -p yichen-webview-native --offline --features computer-use-interactive-fixture --example computer_use_visible_fixture
python -B tools/dev/workspace_artifacts.py run -- target/debug/examples/computer_use_visible_fixture.exe --approved-synthetic-windows
python -B tools/dev/workspace_artifacts.py run -- target/debug/examples/computer_use_visible_fixture.exe --approved-hotkey-and-fences
```

The first interactive mode checks pointer move, three mouse buttons, wheel
directions, short Unicode, and frame invalidation/replay refusal. The second
checks Shift+Left on a separate entry, then same-process/other-window occlusion,
revocation, geometry change, and focus loss on fresh entries. Returning focus
to the original sink cannot revive the stopped entry. The latter modes can be
split as `--approved-hotkey-only` or `--approved-input-fences`. No mode sends a
destructive action or uses screenshots, a real app, the clipboard, or real data.
The fixture's phase changes may activate **only** its own windows; the production
driver never activates a window. Untargeted input is not an alternative when
any preflight fails, including when the synthetic target is not foreground.

Two independently authorized Shift+A diagnostics differ only in the owned sink's
input method. The driver attempts one chord per new sink; neither test is a
retry of an unknown action in the original target.

```powershell
python -B tools/dev/workspace_artifacts.py run -- target/debug/examples/computer_use_visible_fixture.exe --approved-letter-hotkey
python -B tools/dev/workspace_artifacts.py run -- target/debug/examples/computer_use_visible_fixture.exe --approved-letter-hotkey-no-ime
```

The first records whether the tagged A key-down arrived directly or as
`VK_PROCESSKEY`. [`ImmGetVirtualKey`](https://learn.microsoft.com/en-us/windows/win32/api/imm/nf-imm-immgetvirtualkey)
reads the original key in the owned sink before `TranslateMessage`. The control
disables IME only in its own disposable UI thread. No system layout, user IME
settings or production input path is changed. An IME receipt explains a missing
direct event; it does not certify shortcut delivery. Do not qualify Shift+A as a
general shortcut on this evidence. Use the separate text action only when the
intended effect is text, not as a fallback after an attempted chord.

For an independently authorized physical take-over test:

```powershell
python -B tools/dev/workspace_artifacts.py run -- target/debug/examples/computer_use_visible_fixture.exe --approved-manual-escape
```

After `PHYSICAL ESC READY`, check that `YiChen CU synthetic target` shows a blue
border, then press physical Esc once within 120 seconds without changing focus.
Do not press Esc in another window if the fixture is not visible to you. The
probe sends no input in this mode. The caller does not pump UI messages; an
independent native listener must remove the frame, report `TakenOver` and reject
stale input and fresh captures. Confirm seeing the border and its removal and
pressing the physical key. The machine does not attest key origin or display
pixels; time since `READY` includes human reaction and is not stop latency.
Timeout, focus change, or missing operator confirmation does not pass that gate.

The managed run stores `evidence/computer-use-visible-probe.json`. Only the
exact child `PID/HWND` can be targeted. Tagged messages on that inert child,
not an event count from `SendInput`, support the fixture's effect claims.
The tag is not authentication. The provenance-aware host screenshot path,
ordinary apps, alternate layouts or DPI, UAC/IL boundaries, and long-running
recovery are separate acceptance concerns. The fixture closes its child and
does not remove managed evidence or any user data.

Windows queues synthetic input globally. The route can change between the
last synchronous guard and Windows delivery. A partly accepted gesture may
leave an OS key/button state requiring human recovery; the driver never tries
to release keys in a different target or replay a gesture with an unknown
result. This is why these successful controlled fixtures alone cannot enable
general production input.
