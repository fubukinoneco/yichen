import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({
  entryPoints: [fileURLToPath(new URL("../frontend/src/component-native-media-provider.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true,
});
const { createComponentNativeMediaProvider } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`,
);
const captured = { componentId: "yichen.video_player", instanceId: "instance-1" };
const scope = { component_id: captured.componentId, instance_id: captured.instanceId };
const request = { ...scope, reference_id: "selected-1", kind: "video", display_name: "owned.mp4", mime_type: "video/mp4" };
const source = () => ({ source_id: "local-owned-1", url: "http://yichen-media.localhost/local-owned-1",
  content_fingerprint: null, display_name: "owned.mp4", mime_type: "video/mp4", size_bytes: 5_000_000_000,
  expires_at_unix_ms: Date.now() + 86_400_000 });
const port = (overrides = {}) => ({
  async open() { return source(); },
  async release({ source_id }) { return { source_id, released: true }; },
  async fingerprint({ source_id }) { return { source_id, content_fingerprint: "a".repeat(64) }; },
  ...overrides,
});
const canonicalRequest = { ...scope, call_id: "original-canonical-call", directory_ref: "a".repeat(64),
  cursor: "B".repeat(64), entry_ref: "c".repeat(64), expected_revision: "original-revision/v1:2", kind: "video" };
const canonicalResult = (changes = {}) => ({ source: { ...source(), content_fingerprint: "b".repeat(64),
  display_name: "Host-completed.mp4" }, resources_draining: true, ...changes });

test("local native sources are playable while SHA is pending without invoking upload or Host IPC", async () => {
  let scans = 0;
  const provider = createComponentNativeMediaProvider(captured, port({
    async fingerprint({ source_id }) { scans++; return { source_id, content_fingerprint: "a".repeat(64) }; },
  }), () => true);
  const opened = await provider.openReference(request);
  assert.equal(opened.content_fingerprint, null);
  assert.equal(opened.size_bytes, 5_000_000_000);
  assert.equal(scans, 0);
  const result = await provider.resolveFingerprint({ ...scope, source_id: opened.source_id });
  assert.equal(result.content_fingerprint, "a".repeat(64));
  await provider.resolveFingerprint({ ...scope, source_id: opened.source_id });
  assert.equal(scans, 1);
  for (const input of Object.keys(built.metafile.inputs)) assert.doesNotMatch(input, /(?:native\.ts|@tauri|ipc-client|upload)/u);
});

test("local provider rejects Host URLs, path references, malformed hashes and unbound network sources", async () => {
  for (const override of [
    { url: "https://host.invalid/private.mp4" },
    { url: "http://yichen-media.localhost/other-source" },
    { content_fingerprint: "local" },
    { mime_type: "audio/mp4" },
  ]) {
    const provider = createComponentNativeMediaProvider(captured, port({ async open() { return { ...source(), ...override }; } }), () => true);
    await assert.rejects(provider.openReference(request), error => error.code === "media_source.response_binding_invalid");
  }
  const provider = createComponentNativeMediaProvider(captured, port(), () => true);
  await assert.rejects(provider.openReference({ ...request, reference_id: "C:\\private\\file.mp4" }),
    error => error.code === "media_source.request_invalid");
  await assert.rejects(provider.openNetworkReference({ ...scope, provider_id: "owned", provider_ref: "stream-1",
    kind: "video", display_name: "owned", mime_type: "video/mp4" }),
    error => error.code === "remote.component_network_media_unsupported");
  await assert.rejects(provider.openReference({ ...request, instance_id: "other-view" }),
    error => error.code === "component.tool_scope_invalid");
});

test("released and retired sources cannot apply late fingerprint replies", async () => {
  let complete;
  const provider = createComponentNativeMediaProvider(captured, port({
    fingerprint() { return new Promise(resolve => { complete = resolve; }); },
  }), () => true);
  const opened = await provider.openReference(request);
  const pending = provider.resolveFingerprint({ ...scope, source_id: opened.source_id });
  await provider.releaseReference({ ...scope, source_id: opened.source_id });
  complete({ source_id: opened.source_id, content_fingerprint: "a".repeat(64) });
  await assert.rejects(pending, error => error.code === "media_source.response_binding_invalid");

  let current = true;
  const retired = createComponentNativeMediaProvider(captured, port({
    open() { return new Promise(resolve => { complete = resolve; }); },
  }), () => current);
  const opening = retired.openReference(request);
  current = false;
  complete(source());
  await assert.rejects(opening, error => error.code === "component.tool_port_retired");
});

test("canonical completion is an optional third source and uses its original receipt SHA without a scan", async () => {
  const seen = [], released = [];
  const provider = createComponentNativeMediaProvider(captured, port({
    async open() { assert.fail("canonical must not impersonate the local picker"); },
    async openCanonicalFile(input) { seen.push(input); return canonicalResult(); },
    async fingerprint() { assert.fail("completed canonical SHA must not be rescanned"); },
    async release(input) { released.push(input); return { source_id: input.source_id, released: true }; },
  }), () => true);
  const result = await provider.openCanonicalFileReference(canonicalRequest);
  assert.deepEqual(seen, [canonicalRequest]);
  assert.equal(result.resources_draining, true);
  assert.equal(provider.networkReferenceAvailable, false);
  assert.equal((await provider.resolveFingerprint({ ...scope, source_id: result.source.source_id })).content_fingerprint,
    result.source.content_fingerprint);
  await provider.releaseReference({ ...scope, source_id: result.source.source_id });
  assert.deepEqual(released, [{ ...scope, source_id: result.source.source_id }]);
  await assert.rejects(provider.resolveFingerprint({ ...scope, source_id: result.source.source_id }),
    error => error.code === "media_source.reference_invalid");
  assert.equal(createComponentNativeMediaProvider(captured, port(), () => true).openCanonicalFileReference, undefined);
});

test("canonical scope and exact locators are captured and non-locator renderer fields dispatch nothing", async () => {
  let calls = 0;
  const capturedInput = { ...captured };
  const native = port({ async openCanonicalFile(input) {
    calls++;
    assert.deepEqual(input, canonicalRequest);
    return canonicalResult();
  } });
  const provider = createComponentNativeMediaProvider(capturedInput, native, () => true);
  capturedInput.instanceId = "other-view";
  native.openCanonicalFile = () => assert.fail("callback must be captured");
  await provider.openCanonicalFileReference(canonicalRequest);
  for (const change of [
    { call_id: "" }, { call_id: "a".repeat(97) }, { call_id: "not/a/call" },
    { directory_ref: "C:\\private" }, { cursor: "foreign-page" }, { entry_ref: "short-ref" },
    { expected_revision: "changed revision" }, { kind: "image" },
    { path: "C:\\Host.mp4" }, { url: "https://host/private.mp4" }, { display_name: "forged" },
    { size_bytes: 1 }, { mime_type: "video/mp4" }, { provider_id: "borrowed" }, { actor: "owner" },
  ]) await assert.rejects(provider.openCanonicalFileReference({ ...canonicalRequest, ...change }),
    error => error.code === "media_source.request_invalid");
  await assert.rejects(provider.openCanonicalFileReference({ ...canonicalRequest, instance_id: "owner-normal" }),
    error => error.code === "component.tool_scope_invalid");
  assert.equal(calls, 1);
});

test("canonical results require exact managed URLs, kind, completed SHA and a real drain boolean", async () => {
  const original = canonicalResult();
  for (const change of [
    { content_fingerprint: null }, { content_fingerprint: "pending" }, { content_fingerprint: "A".repeat(64) },
    { url: "https://host/private.mp4" }, { url: original.source.url + "?escape=1" },
    { url: "yichen-media://foreign/" + original.source.source_id },
    { url: "http://yichen-media.localhost/other-source" }, { mime_type: "audio/mp4" },
    { display_name: "" }, { size_bytes: 0 }, { size_bytes: Number.MAX_SAFE_INTEGER + 1 },
    { expires_at_unix_ms: 1 }, { path: "C:\\private" },
  ]) {
    const provider = createComponentNativeMediaProvider(captured, port({
      async openCanonicalFile() { return { ...original, source: { ...original.source, ...change } }; },
    }), () => true);
    await assert.rejects(provider.openCanonicalFileReference(canonicalRequest),
      error => error.code === "media_source.response_binding_invalid");
    await assert.rejects(provider.resolveFingerprint({ ...scope, source_id: original.source.source_id }),
      error => error.code === "media_source.reference_invalid");
  }
  for (const result of [canonicalResult({ resources_draining: null }), canonicalResult({ resources_draining: "true" }),
    { source: original.source }, canonicalResult({ completed: true })]) {
    const provider = createComponentNativeMediaProvider(captured, port({ async openCanonicalFile() { return result; } }), () => true);
    await assert.rejects(provider.openCanonicalFileReference(canonicalRequest),
      error => error.code === "media_source.response_binding_invalid");
  }
});

test("a late canonical completion after view retirement does not publish or cancel the accepted download", async () => {
  let complete, current = true, releases = 0, opens = 0;
  const provider = createComponentNativeMediaProvider(captured, port({
    openCanonicalFile() { opens++; return new Promise(resolve => { complete = resolve; }); },
    async release() { releases++; assert.fail("presentation retirement must not cancel an accepted download"); },
  }), () => current);
  const pending = provider.openCanonicalFileReference(canonicalRequest);
  current = false;
  complete(canonicalResult());
  await assert.rejects(pending, error => error.code === "component.tool_port_retired");
  assert.equal(opens, 1);
  assert.equal(releases, 0);
});

test("unknown canonical delivery is not retried automatically and explicit recovery keeps the same original call", async () => {
  const seen = [];
  const provider = createComponentNativeMediaProvider(captured, port({ async openCanonicalFile(input) {
    seen.push(input);
    if (seen.length === 1) throw Object.assign(new Error("remote.mutation_effect_uncertain"), { code: "remote.mutation_effect_uncertain" });
    return canonicalResult();
  } }), () => true);
  await assert.rejects(provider.openCanonicalFileReference(canonicalRequest), /remote.mutation_effect_uncertain/u);
  assert.deepEqual(seen, [canonicalRequest]);
  await provider.openCanonicalFileReference(canonicalRequest);
  assert.deepEqual(seen, [canonicalRequest, canonicalRequest]);
});

test("local and canonical sources accept only the two actual managed platform URL shapes", async () => {
  for (const prefix of ["http://yichen-media.localhost/", "yichen-media://localhost/"]) {
    const provider = createComponentNativeMediaProvider(captured, port({
      async open() { return { ...source(), url: prefix + source().source_id }; },
      async openCanonicalFile() {
        const result = canonicalResult({ resources_draining: false });
        return { ...result, source: { ...result.source, url: prefix + result.source.source_id } };
      },
    }), () => true);
    assert.equal((await provider.openReference(request)).content_fingerprint, null);
    assert.equal((await provider.openCanonicalFileReference(canonicalRequest)).resources_draining, false);
  }
});
