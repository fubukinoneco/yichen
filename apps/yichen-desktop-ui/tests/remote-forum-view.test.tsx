import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  messageForError,
  RemoteForumView,
  remoteForumScopeKey,
} from "../src/components/forum/remote-forum-view.js";

const refreshProjection = async () => {};

test("forum TLS failures keep the observed stage rather than alleging a certificate mismatch", () => {
  for (const code of ["remote.tls_rejected", "remote.tls_handshake_failed"]) {
    assert.match(messageForError(new Error(code)), /握手失败/);
    assert.doesNotMatch(messageForError(new Error(code)), /证书校验失败/);
  }
  assert.match(
    messageForError(new Error("remote.tls_handshake_timed_out")),
    /握手超时/,
  );
  assert.match(
    messageForError(new Error("remote.tls_configuration_failed")),
    /本机.*配置/,
  );
  assert.match(
    messageForError(new Error("remote.protocol_mismatch")),
    /不支持易辰互联协议/,
  );
});

test("forum full page and window share the real forum surface", () => {
  const fullPage = renderToStaticMarkup(
    <RemoteForumView
      personId="person-a"
      workspaceId={"a".repeat(32)}
      presentation="full_page"
      onProjectionRefresh={refreshProjection}
    />,
  );
  const window = renderToStaticMarkup(
    <RemoteForumView
      personId="person-a"
      workspaceId={"a".repeat(32)}
      presentation="window"
      onProjectionRefresh={refreshProjection}
    />,
  );

  for (const html of [fullPage, window]) {
    assert.match(html, /服务器论坛/);
    assert.match(html, /论坛设置/);
    assert.match(html, /发布主题/);
    assert.match(html, /搜索与排序仅作用于当前已加载的 0 个主题/);
    assert.doesNotMatch(html, /browser-window|网页浏览器/);
  }
  assert.match(fullPage, /data-presentation="full_page"/);
  assert.match(window, /data-presentation="window"/);
});

test("person or workspace changes force a new forum session scope", () => {
  const original = remoteForumScopeKey("person-a", "workspace-a");
  assert.notEqual(original, remoteForumScopeKey("person-a", "workspace-b"));
  assert.notEqual(original, remoteForumScopeKey("person-b", "workspace-a"));
});
