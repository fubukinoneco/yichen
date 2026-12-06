# Windows local-document paste fixture

Run only on an explicitly verified disposable Windows desktop whose clipboard is not shared, redirected, synchronized, or recorded in clipboard history. A separate WebView profile is not a separate Windows clipboard. Do not run this on the normal desktop. Use only synthetic content in the isolated clipboard; prime it once with a throwaway synthetic value before starting if it is brand new.

From the workspace root, use the exact staged program and a new scratch output. The example uses its bundled engine and two new profiles, not the installed app or its data.

```powershell
python -B tools/dev/workspace_artifacts.py clean
python -B tools/dev/workspace_artifacts.py run -- cargo run -p yichen-webview-native --locked --offline --features local-document-native-fixture --example local_document_fixture -- --program-root .\.validation\w22t01\e\tree\build\p --output-root .\.tmp\t19-native-paste-owner-01 --local-document-paste --confirm-isolated-clipboard
```

Follow the stderr instructions and window title. Copy the generated text once via a plain-text editor, then the indicated one file once via Explorer when requested. For each input, click the fixture text box and press `Ctrl+V` and `Shift+Insert` once each in the ordinary view and then in the guarded view, in the prompted order. Do not recopy between those four attempts or hold the keys. Do not drag or use the menu Paste action. The fixture does not seed, restore, or log the contents of the OS clipboard. It observes presence and equality of the Windows clipboard sequence across each four-attempt set; browser-side evidence records counts and exact synthetic marker matches, not arbitrary data.

`local-document-paste.json` must show both ordinary controls actually receiving each input under both shortcuts, and all four guarded attempts reaching the focused controller with no trusted paste, input, file, or text effect on the same live document. Both controllers and browser processes must close. An unrouted key, missing positive (including a file format not passed by the engine), clipboard sequence change, missing evidence, or `fixture_error` is inconclusive or failed, not a denial pass. A passing result is still a subset, not engine qualification or either formal sidebar's lifecycle evidence.
