import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const source = await readFile(new URL("../src-tauri/src/shell/component_view/macos.rs", import.meta.url), "utf8");
const policy = await readFile(new URL("../src-tauri/src/shell/component_view/macos_policy.rs", import.meta.url), "utf8");

test("Mac raw view uses a fresh nonpersistent Wry store rather than the main profile or configuration", () => {
  assert.match(source, /context: Some\(WebContext::new\(None\)\)/u);
  assert.match(source, /WebViewBuilder::new_with_web_context\(context\)/u);
  assert.match(source, /\.with_incognito\(true\)/u);
  assert.match(source, /\.build_as_child\(parent\)/u);
  assert.doesNotMatch(source, /with_webview_configuration|with_data_store_identifier|profile_root\(|create_dir|WebviewWindowBuilder|generate_handler!/u);
  assert.match(policy, /const URL: &str = "component:\/\/localhost\/view"/u);
});

test("native callbacks keep captured finite admission and actual teardown instead of a dispose marker", () => {
  assert.match(source, /match captured\.admit\(request\.body\(\)\)/u);
  assert.match(source, /let result = super::execute_admitted\(&app, &mut admitted\)\.map_err\(super::public_error\)/u);
  assert.doesNotMatch(source, /admitted\.execute\(/u);
  assert.match(source, /send\(&admitted\.port, envelope\);\s*\/\/[^\n]+\s*drop\(admitted\)/u);
  assert.match(source, /self\.port\.retire\(\);\s*\/\/[^\n]+\s*drop_native_resources\(&mut self\.view, &mut self\.context\)/u);
  for (const entry of ["create", "layout", "drop_one", "drop_all"]) {
    assert.match(source, new RegExp(`pub\\(super\\) fn ${entry}\\([^]*?super::check_ui_thread\\(\\)\\?;`, "u"));
  }
  assert.doesNotMatch(source, /__TAURI|\.invoke\(|component\.close|session\.close|\.disconnect\(|complete_drop\(/u);
});

test("Mac response CSP and WK callbacks retain independent navigation, popup and download guards", () => {
  assert.match(source, /\.header\("Content-Security-Policy", CSP\)/u);
  assert.match(source, /\.with_allow_link_preview\(false\)/u);
  assert.match(source, /\.with_new_window_req_handler\(\|_, _\| wry::NewWindowResponse::Deny\)/u);
  assert.match(source, /\.with_download_started_handler\(\|_, _\| false\)/u);
  assert.match(source, /\.with_on_web_content_process_terminate_handler\(move \|\| process_port\.retire\(\)\)/u);
  assert.match(policy, /sandbox allow-scripts allow-same-origin/u);
});
