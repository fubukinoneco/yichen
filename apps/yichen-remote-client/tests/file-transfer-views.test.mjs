import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";
import { readFile } from "node:fs/promises";

const built = await build({ stdin: { contents: `
  export * from "./file-transfer-view-model.ts";
  export * from "./files-canonical-media.ts";
  export { FilesView, FileEntries } from "./files-view.tsx";
  export { TransfersView, TransferRows } from "./transfers-view.tsx";
  export { createElement } from "react";
  export { renderToStaticMarkup } from "react-dom/server.edge";
  export { SessionMutationIntents } from "./session-mutations.ts";
`, loader: "tsx", resolveDir: fileURLToPath(new URL("../frontend/src/", import.meta.url)) },
  bundle: true, write: false, format: "esm", platform: "browser", target: "es2022", jsx: "automatic", loader: { ".css": "empty" } });
const { FilesView, FileEntries, TransfersView, TransferRows, createElement, renderToStaticMarkup, SessionMutationIntents,
  appendDirectoryPage, appendTransferRows, publishedEntryKey, transferRowKey,
  canonicalMediaCandidates, canonicalMediaLaunch, recordFilePageLocators } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`,
);
const selection = { scope_epoch: "synthetic-epoch", workspace_id: "3".repeat(32), source_revision: "1".repeat(32) };
const directory = (id = "a") => ({ entry_ref: id.repeat(64), display_name: "测试目录", kind: "directory", revision: "b".repeat(64), byte_length: null, allowed_actions: ["list"] });
const task = (id = "7", changes = {}) => ({ identity: { protocol_version: 1, source_id: selection.workspace_id,
  transfer_id: id.repeat(32), idempotency_key: "8".repeat(64) }, category: "file", direction: "download", state: "paused",
  total_bytes: 20, verified_bytes: 10, sent_bytes: 10, accepted_sequence: 1, revision: 2, display_name: "测试文件",
  owner: null, can_cancel: true, error: null, ...changes });
const render = (Component, props) => renderToStaticMarkup(createElement(Component, props));

const mediaSlots = ["music", "video"].map(kind => ({ component_id: `yichen.${kind}_player`, required_version: "0.1.0",
  default_view_id: "player", availability: "available", service_mode: "workspace_service", display_name: kind }));
const mediaEntry = (changes = {}) => ({ ...directory("f"), display_name: "original.MP4", kind: "file", byte_length: 25,
  allowed_actions: ["download"], ...changes });

test("canonical media actions require real download, nonempty supported file and available workspace-service player", () => {
  assert.deepEqual(canonicalMediaCandidates(mediaEntry(), mediaSlots, true).map(item => item.kind), ["video", "audio"]);
  for (const entry of [mediaEntry({ allowed_actions: ["preview"] }), mediaEntry({ byte_length: 0 }),
    mediaEntry({ byte_length: null }), mediaEntry({ kind: "directory" }), mediaEntry({ display_name: "clip.exe" })])
    assert.deepEqual(canonicalMediaCandidates(entry, mediaSlots, true), []);
  assert.deepEqual(canonicalMediaCandidates(mediaEntry(), mediaSlots, false), []);
  for (const changes of [{ availability: "unavailable" }, { service_mode: "local_only" }])
    assert.deepEqual(canonicalMediaCandidates(mediaEntry(), mediaSlots.map(slot => ({ ...slot, ...changes })), true), []);
  const html = render(FileEntries, { entries: [mediaEntry(), mediaEntry({ allowed_actions: ["preview"] })], busy: false,
    open() {}, download() {}, canonicalCandidates: entry => canonicalMediaCandidates(entry, mediaSlots, true), openCanonical() {} });
  assert.equal((html.match(/title="下载后打开音乐"/g) ?? []).length, 1);
  assert.equal((html.match(/title="下载后打开视频"/g) ?? []).length, 1);
  assert.doesNotMatch(html, /original-media-call|entry_ref|provider_ref|yichen-media/);
});

test("each file preserves its actual listing page cursor and produces only the six local canonical seed fields", () => {
  const first = { directory_ref: "a".repeat(64), entries: [mediaEntry({ entry_ref: "b".repeat(64) })] };
  const next = { ...first, entries: [mediaEntry()] };
  const cursors = recordFilePageLocators(recordFilePageLocators({}, first, null), next, "c".repeat(64));
  assert.equal(cursors[first.entries[0].entry_ref].cursor, null);
  assert.equal(cursors[next.entries[0].entry_ref].cursor, "c".repeat(64));
  const candidate = canonicalMediaCandidates(next.entries[0], mediaSlots, true)[0];
  const launch = canonicalMediaLaunch(next.entries[0], cursors[next.entries[0].entry_ref], candidate);
  const another = canonicalMediaLaunch(next.entries[0], cursors[next.entries[0].entry_ref], candidate);
  assert.equal(launch.seed.cursor, "c".repeat(64));
  assert.equal(launch.seed.expected_revision, next.entries[0].revision);
  assert.notEqual(launch.seed.call_id, another.seed.call_id);
  assert.equal(Object.isFrozen(launch.seed), true);
  assert.deepEqual(Object.keys(launch.seed).sort(), ["call_id", "cursor", "directory_ref", "entry_ref", "expected_revision", "kind"]);
});

test("one-level directory append rejects a changed directory or revision instead of mixing sources", () => {
  const first = { directory_ref: "c".repeat(64), revision: "d".repeat(64), entries: [directory()], next_cursor: "e".repeat(64) };
  const next = { ...first, entries: [directory(), directory("f")], next_cursor: null };
  assert.equal(appendDirectoryPage(first, next).entries.length, 2);
  assert.equal(appendDirectoryPage(first, next).next_cursor, null);
  for (const changed of [{ ...next, directory_ref: "f".repeat(64) }, { ...next, revision: "f".repeat(64) }])
    assert.throws(() => appendDirectoryPage(first, changed), error => error === "local_files.conflict");
  assert.notEqual(publishedEntryKey({ selector: { kind: "root", root_id: "root", security_generation: 1 } }),
    publishedEntryKey({ selector: { kind: "root", root_id: "root", security_generation: 2 } }));
});

test("shared queue presentation retains following tasks behind a stalled task and binds full identity", () => {
  const paused = task(), following = task("9", { state: "transferring", accepted_sequence: 2 });
  const rows = appendTransferRows([paused], [following, { ...paused, revision: 1, state: "queued" }]);
  assert.deepEqual(rows, [paused, following]);
  assert.notEqual(transferRowKey(paused.identity), transferRowKey({ ...paused.identity, idempotency_key: "new-original-op" }));
  assert.equal(appendTransferRows(rows, [{ ...paused, revision: 3, state: "cancelled" }])[0].state, "cancelled");
});

test("file DOM contains real names and sizes but no unsupported byte actions or local This PC choices", () => {
  const denied = { ...directory(), allowed_actions: [] };
  const file = { ...directory("f"), display_name: "A<&.txt", kind: "file", byte_length: 0, allowed_actions: ["download"] };
  const html = render(FileEntries, { entries: [denied, file], busy: false, open() { assert.fail("SSR must not call open"); } });
  assert.match(html, /<table/); assert.match(html, /<th scope="col">名称/);
  assert.match(html, /<button[^>]+disabled/); assert.match(html, /A&lt;&amp;\.txt/); assert.match(html, /0 B/);
  assert.doesNotMatch(html, /This PC|此电脑|C:\\|上传|下载|entry_ref|a{64}|f{64}/);
});

test("supported file DOM offers download only for a real permitted file with known size", () => {
  const permitted = { ...directory("f"), kind: "file", byte_length: 20, allowed_actions: ["download"] };
  const denied = { ...permitted, entry_ref: "c".repeat(64), allowed_actions: [] };
  const unknown = { ...permitted, entry_ref: "d".repeat(64), byte_length: null };
  const html = render(FileEntries, { entries: [directory(), permitted, denied, unknown], busy: false, open() {}, download() {} });
  assert.equal((html.match(/title="下载 /g) ?? []).length, 1);
  assert.doesNotMatch(html, /picker_item_ref|destination_item_ref|C:\\|data-path/);
});

test("task DOM only exposes backend-returned names and cancel permission; completion requires exact receipt", () => {
  const done = task("9", { state: "completed", can_cancel: false, owner: { member_id: "private-id-canary", display_name: null } });
  const following = task("4", { state: "transferring", direction: "upload", can_cancel: true });
  const props = { tasks: [task(), done, following], details: {}, busyRows: new Set([transferRowKey(task().identity)]),
    rowErrors: {}, query() {}, cancel() {} };
  const html = render(TransferRows, props);
  assert.equal((html.match(/title="取消本人下载"/g) ?? []).length, 1);
  assert.match(html, /已暂停/); assert.match(html, /传输中/); assert.match(html, /回执待读取/);
  assert.doesNotMatch(html, /已完成|private-id-canary|"7{32}"|"8{64}"/);
  assert.match(html, /<progress[^>]+value="10"/);
  const key = transferRowKey(done.identity);
  const receipt = { size_bytes: 20, sha256: "a".repeat(64) };
  const completed = render(TransferRows, { ...props, details: { [key]: { workspace_id: selection.workspace_id, task: done, receipt } } });
  assert.match(completed, /已完成/); assert.match(completed, /回执：20 B/);
  const stale = render(TransferRows, { ...props, details: { [key]: { workspace_id: selection.workspace_id, task: { ...done, revision: 1 }, receipt } } });
  assert.doesNotMatch(stale, /已完成/);
});

test("offline views clear content and offer connection recovery without invoking any broker", () => {
  const runtime = new Proxy({}, { get(_target, name) { if (name === "dispose") return () => {}; return () => assert.fail(`unexpected offline broker ${String(name)}`); } });
  for (const View of [FilesView, TransfersView]) {
    const html = render(View, { selection, connected: false, runtime, owner: new SessionMutationIntents() });
    assert.match(html, /来源未连接/); assert.match(html, /重新连接/);
    assert.doesNotMatch(html, /测试文件|测试目录|取消本人下载/);
  }
});

test("shell exposes both routes and pages only consume the original finite broker", async () => {
  const shell = await readFile(new URL("../frontend/src/shell.tsx", import.meta.url), "utf8");
  for (const route of ["files", "transfers"]) assert.match(shell, new RegExp(`setModule\\("${route}"\\)`));
  for (const name of ["files-view.tsx", "transfers-view.tsx"]) {
    const source = await readFile(new URL(`../frontend/src/${name}`, import.meta.url), "utf8");
    assert.doesNotMatch(source, /@tauri-apps\/api\/core|invoke\(|localStorage|\.filePick\(|transferEnqueue|AbortController/);
    assert.match(source, /port\.dispose\(\)/);
  }
});
