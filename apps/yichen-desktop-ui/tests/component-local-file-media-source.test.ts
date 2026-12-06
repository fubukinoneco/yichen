import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import type {
  LocalFileMediaSourceOpenRequest,
  MediaSourceOpenResult,
} from "../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimePort, LocalFileMediaSeed } from "../src/components/component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import {
  bindComponentMediaSourceProvider,
  componentMediaSourceProvider,
} from "../src/components/component-standard-tool-media-source-provider.js";
import { requireStandardMusicTool } from "../src/components/component-standard-tools/music.js";
import { requireStandardVideoTool } from "../src/components/component-standard-tools/video.js";
import { requireStandardMediaPlayerTool } from "../src/components/component-standard-tools/media-player.js";

const seed = {
  view: { view_ref: "a".repeat(64), page_generation: 2 },
  entry_ref: "b".repeat(64), expected_revision: "c".repeat(64), kind: "video" as const,
};
const cases = [
  { packageId: "yichen.music", componentId: "yichen.music_player", require: requireStandardMusicTool,
    kind: "audio", slices: ["music.playback", "music.source.local", "music.source.network"], restricted: "music.playback" },
  { packageId: "yichen.video", componentId: "yichen.video_player", require: requireStandardVideoTool,
    kind: "video", slices: ["video.playback", "video.source.local", "video.source.network"], restricted: "video.playback" },
  { packageId: "yichen.media_player", componentId: "yichen.media_test", require: requireStandardMediaPlayerTool,
    kind: "video", slices: ["media.audio", "media.lifecycle", "media.source.network", "media.source.reference", "media.video"], restricted: "media.video" },
] as const;

function runtime(entry: typeof cases[number], slices: ReadonlyArray<string> = entry.slices): ComponentAuthorRuntimePort {
  const port = { componentId: entry.componentId, instanceId: "current-instance" } as ComponentAuthorRuntimePort;
  return bindComponentStandardToolRequirements(port, port.componentId,
    [{ packageId: entry.packageId, featureSlices: [...slices].sort() }]);
}

function source(kind: "audio" | "video"): MediaSourceOpenResult {
  return { source_id: "lfm-fixture", url: "http://yichen-media.localhost/lfm-fixture",
    content_fingerprint: null, display_name: "fixture.mp4", mime_type: `${kind}/mp4`,
    size_bytes: 5_000_000_000, expires_at_unix_ms: Date.now() + 60_000 };
}

const unused = async (): Promise<never> => { throw new Error("unexpected source route"); };

test("local-file seed capture stays in the formal SDK, copies only opaque fields and never opens a source", () => {
  for (const entry of cases) {
    const port = runtime(entry);
    bindComponentMediaSourceProvider(port, {
      networkReferenceAvailable: false, openReference: unused, releaseReference: unused, openNetworkReference: unused,
    });
    const facade = entry.require(port);
    const original = { ...seed, kind: entry.kind, view: { ...seed.view, path: "not a browse proof" },
      component_id: "not forwarded", instance_id: "not forwarded", entry_path: "not forwarded" };
    const captured = facade.captureLocalFileMediaSeed(original);
    assert.deepEqual(captured, { ...seed, kind: entry.kind });
    assert.notEqual(captured, original);
    assert.notEqual(captured?.view, original.view);
    assert.equal(Object.isFrozen(captured), true);
    assert.equal(Object.isFrozen(captured?.view), true);
    assert.equal(facade.openLocalFileMediaSourceReference, undefined);
    original.view.page_generation = 8;
    original.entry_ref = "e".repeat(64);
    assert.deepEqual(captured, { ...seed, kind: entry.kind });
    const valid: LocalFileMediaSeed = { ...seed, kind: entry.kind };
    for (const invalid of [
      { ...valid, view: { ...valid.view, page_generation: 0 } },
      { ...valid, view: { ...valid.view, page_generation: Number.MAX_SAFE_INTEGER + 1 } },
      { ...valid, view: { ...valid.view, view_ref: "a local path is not a reference" } },
      { ...valid, entry_ref: "invalid" }, { ...valid, expected_revision: "invalid" },
    ]) assert.equal(facade.captureLocalFileMediaSeed(invalid), null);
    if (entry.packageId !== "yichen.media_player") {
      assert.equal(facade.captureLocalFileMediaSeed({ ...valid, kind: entry.kind === "audio" ? "video" : "audio" }), null);
    }
  }
});

test("the unbound Desktop author SDK uses its original host IPC route with captured scope and nullable fingerprints", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", { value: globalThis, configurable: true });
  const seen: Array<{ command: string; operation: string; payload: LocalFileMediaSourceOpenRequest }> = [];
  mockIPC((command, input) => {
    const envelope = (input as { request: Record<string, unknown> }).request;
    const payload = envelope.payload as LocalFileMediaSourceOpenRequest;
    seen.push({ command, operation: String(envelope.command), payload });
    return { protocol_version: envelope.protocol_version, trace: envelope.trace,
      command_id: envelope.command_id, outcome: { status: "succeeded", data: source(payload.kind) } };
  });
  try {
    for (const entry of cases) {
      const port = runtime(entry);
      const facade = entry.require(port);
      assert.equal(componentMediaSourceProvider(port), undefined);
      assert.equal(typeof facade.openLocalFileMediaSourceReference, "function");
      const request = { ...seed, component_id: "other.component", instance_id: "other-instance" };
      const result = await facade.openLocalFileMediaSourceReference!(request);
      assert.equal(result.content_fingerprint, null);
      assert.equal("resources_draining" in result, false);
      assert.deepEqual(seen.at(-1), { command: "media_source_open_local_file", operation: "media_source.open_local_file",
        payload: { ...seed, kind: entry.kind, component_id: port.componentId, instance_id: port.instanceId } });
      assert.notEqual(seen.at(-1)?.payload.view, seed.view);
    }
    assert.equal(seen.length, cases.length);
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", { value: previousWindow, configurable: true });
    }
  }
});

test("a bound local-file provider keeps the original scope and late-completion retirement gates", async () => {
  for (const entry of cases) {
    const port = runtime(entry);
    const seen: LocalFileMediaSourceOpenRequest[] = [];
    let finish!: (value: MediaSourceOpenResult) => void;
    const retire = bindComponentMediaSourceProvider(port, {
      networkReferenceAvailable: false, openReference: unused, releaseReference: unused, openNetworkReference: unused,
      openLocalFileReference: request => { seen.push(request); return new Promise(resolve => { finish = resolve; }); },
    });
    const bound = componentMediaSourceProvider(port)!;
    await assert.rejects(bound.openLocalFileReference!({ ...seed, component_id: port.componentId,
      instance_id: "other-instance" }), /component.tool_scope_invalid/u);
    assert.equal(seen.length, 0);
    const facade = entry.require(port);
    const pending = facade.openLocalFileMediaSourceReference!(seed);
    assert.deepEqual(seen, [{ ...seed, kind: entry.kind, component_id: port.componentId, instance_id: port.instanceId }]);
    retire();
    finish(source(entry.kind));
    await assert.rejects(pending, /component.tool_port_retired/u);
    await assert.rejects(facade.openLocalFileMediaSourceReference!(seed), /component.tool_port_retired/u);
    assert.equal(seen.length, 1);
  }
});

test("a remote provider without the local-only callback still initializes and uses its original permitted source route", async () => {
  for (const entry of cases) {
    const port = runtime(entry);
    let opens = 0;
    bindComponentMediaSourceProvider(port, {
      networkReferenceAvailable: false, releaseReference: unused, openNetworkReference: unused,
      openReference: async request => { opens++; return source(request.kind); },
      openCanonicalFileReference: async request => ({ source: {
        ...source(request.kind), content_fingerprint: "d".repeat(64),
      }, resources_draining: false }),
    });
    const facade = entry.require(port);
    assert.equal(facade.openLocalFileMediaSourceReference, undefined);
    assert.equal(typeof facade.openCanonicalFileReference, "function");
    assert.deepEqual(facade.availableFeatureSlices, [...entry.slices]
      .filter(slice => !slice.endsWith(".source.network")).sort());
    const picker = { component_id: port.componentId, instance_id: port.instanceId, reference_id: "original-picker-ref",
      kind: entry.kind, display_name: "fixture.mp4", mime_type: `${entry.kind}/mp4` };
    const result = "openReference" in facade
      ? await facade.openReference(picker) : await facade.openLocalReference(picker);
    assert.equal(result.content_fingerprint, null);
    assert.equal(opens, 1);
  }
});

test("local-file opens require the existing playback and source features and never bypass a newly bound unavailable provider", () => {
  for (const entry of cases) {
    const restricted = runtime(entry, [entry.restricted]);
    let calls = 0;
    bindComponentMediaSourceProvider(restricted, {
      networkReferenceAvailable: false, openReference: unused, releaseReference: unused, openNetworkReference: unused,
      openLocalFileReference: async request => { calls++; return source(request.kind); },
    });
    assert.throws(() => entry.require(restricted).openLocalFileMediaSourceReference!(seed),
      /component.standard_tool_feature_not_authorized/u);
    assert.equal(calls, 0);

    const initiallyDesktop = runtime(entry);
    const facade = entry.require(initiallyDesktop);
    bindComponentMediaSourceProvider(initiallyDesktop, {
      networkReferenceAvailable: false, openReference: unused, releaseReference: unused, openNetworkReference: unused,
    });
    assert.throws(() => facade.openLocalFileMediaSourceReference!(seed),
      (error: unknown) => typeof error === "object" && error !== null
        && Reflect.get(error, "code") === "component.standard_tool_feature_unavailable");
  }
});
