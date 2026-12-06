import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import {
  ConnectionDebugExport,
  connectionDebugError,
} from "../src/components/workspaces/connection-debug-export.js";

test("connection debug export is available without initiating network traffic", () => {
  let calls = 0;
  const html = renderToStaticMarkup(
    <ConnectionDebugExport
      exportDebug={async () => {
        calls += 1;
        return "{}";
      }}
    />,
  );
  assert.match(html, /复制连接诊断/);
  assert.match(html, /包含网络地址和端口/);
  assert.equal(calls, 0);
});

test("connection debug export failures distinguish busy, login, timeout, and clipboard", () => {
  assert.match(
    connectionDebugError("identity.authentication_required"),
    /登录/,
  );
  assert.match(connectionDebugError("interconnect.debug_busy"), /写入/);
  assert.match(
    connectionDebugError("interconnect.debug_export_timeout"),
    /超时/,
  );
  assert.match(
    connectionDebugError("interconnect.debug_clipboard_unavailable"),
    /connection-debug-v1.jsonl/,
  );
  assert.doesNotMatch(
    connectionDebugError("unexpected secret content"),
    /unexpected secret content/,
  );
});
