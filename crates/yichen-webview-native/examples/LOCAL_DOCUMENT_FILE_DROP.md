# Windows local-document file-drop fixture

This opt-in fixture measures one input path: an external Windows OLE file drop onto a local HTML preview. It uses the exact staged WebView2 engine, a disposable ordinary profile for the positive control, and a separate disposable guarded profile. It does not open the installed app, connect to a server, read the clipboard, or change the production engine allowlist.

From the workspace root, on an unlocked desktop, use a new scratch path for each run:

```powershell
python -B tools/dev/workspace_artifacts.py clean
python -B tools/dev/workspace_artifacts.py run -- cargo run -p yichen-webview-native --locked --offline --features local-document-native-fixture --example local_document_fixture -- --program-root .\build\r6q04\program --output-root .\.tmp\r6q04-native-file-drop-owner-01 --local-document-file-drop
```

The fixture creates its own marker file. Wait for its window title to show `1/2 ordinary browser`. From the button above the browser, hold the left mouse button, drag into the white page, and release there. The ordinary page should show `Fixture file received`. Wait for the same fixture window to show `2/2 guarded HTML preview`, then repeat the same drag. Do not drag files from Explorer or use the clipboard. `Esc` cancels an active drag; a cancelled or missed attempt does not pass.

Read `local-document-file-drop.json` in the new output root. A passing subset requires all of the following:

- Both attempts began on the fixture's native source and recorded a release over the exact WebView container. DOM events alone do not prove an attempt.
- The ordinary controller allowed external drop; Windows reported a copy and the unchanged control document received one trusted drop and read the exact marker bytes.
- The guarded controller disallowed external drop; Windows reported no effect, and the same live document observed no trusted file drag event, drop, or file.
- Both controllers used the same exact engine, closed, and their profile browser processes exited.

`subset_passed: false`, a missing receipt, or any `fixture_error` means the drop subset was not established. `qualification` remains `not_established_by_this_subset` even on success. This run does not cover paste, formal conversation lifetime and revocation, or Workbench/Beichen delivery to their actual sidebars.
