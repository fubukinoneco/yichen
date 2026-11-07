import assert from "node:assert/strict";
import test from "node:test";

import type {
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
} from "../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import { assertComponentMediaFeatureAvailable, bindComponentMediaSourceProvider,
  componentMediaAvailableFeatureSlices, componentMediaSourceProvider } from "../src/components/component-standard-tool-media-source-provider.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import { requireStandardMusicTool } from "../src/components/component-standard-tools/music.js";
import { requireStandardVideoTool } from "../src/components/component-standard-tools/video.js";
import { requireStandardMediaPlayerTool } from "../src/components/component-standard-tools/media-player.js";

function runtime(): ComponentAuthorRuntimePort {
  return { componentId: "yichen.video_player", instanceId: "instance-1" } as ComponentAuthorRuntimePort;
}
const locator = { call_id: "original-canonical-call", directory_ref: "a".repeat(64), cursor: null,
  entry_ref: "b".repeat(64), expected_revision: "original-revision/v1:2", kind: "video" as const };
function completed(kind: "audio" | "video" = "video"): CanonicalFileMediaSourceOpenResult {
  return { source: { source_id: "completed-source", url: "http://yichen-media.localhost/completed-source",
    display_name: "Host media", mime_type: `${kind}/mp4`, content_fingerprint: "c".repeat(64),
    size_bytes: 5_000_000_000, expires_at_unix_ms: Date.now() + 60_000 }, resources_draining: true };
}
const facadeCases = [
  { packageId: "yichen.music", require: requireStandardMusicTool, kind: "audio",
    slices: ["music.playback", "music.source.local", "music.source.network"], required: "music.playback" },
  { packageId: "yichen.video", require: requireStandardVideoTool, kind: "video",
    slices: ["video.playback", "video.source.local", "video.source.network"], required: "video.playback" },
  { packageId: "yichen.media_player", require: requireStandardMediaPlayerTool, kind: "video",
    slices: ["media.video", "media.source.reference", "media.source.network"], required: "media.video" },
] as const;

test("Desktop has no source override and retains all of its original declared capabilities", () => {
  const desktop = runtime();
  const declared = ["video.playback", "video.source.local", "video.source.network", "video.danmaku.fetch"];
  assert.equal(componentMediaSourceProvider(desktop), undefined);
  assert.equal(componentMediaAvailableFeatureSlices(desktop, declared), declared);
  assert.doesNotThrow(() => assertComponentMediaFeatureAvailable(desktop, "video.source.network"));
});

test("a captured local provider exposes actual availability and never falls back to Desktop after retirement", async () => {
  const thin = runtime();
  let complete!: (value: { source_id: string; released: boolean }) => void;
  const retire = bindComponentMediaSourceProvider(thin, {
    networkReferenceAvailable: false,
    openReference: async () => { throw new Error("unused"); },
    releaseReference: () => new Promise(resolve => { complete = resolve; }),
    openNetworkReference: async () => { throw new Error("must remain unsupported"); },
  });
  assert.deepEqual(componentMediaAvailableFeatureSlices(thin,
    ["video.playback", "video.source.local", "video.source.network", "video.danmaku.fetch"]),
    ["video.playback", "video.source.local"]);
  assert.throws(() => assertComponentMediaFeatureAvailable(thin, "video.source.network"),
    /component.standard_tool_feature_unavailable/u);
  const bound = componentMediaSourceProvider(thin)!;
  const pending = bound.releaseReference({ component_id: thin.componentId, instance_id: thin.instanceId, source_id: "local-1" });
  retire();
  complete({ source_id: "local-1", released: true });
  await assert.rejects(pending, /component.tool_port_retired/u);
  assert.equal(componentMediaSourceProvider(thin), bound);
  await assert.rejects(bound.releaseReference({ component_id: thin.componentId, instance_id: thin.instanceId, source_id: "local-1" }),
    /component.tool_port_retired/u);
  assert.throws(() => bindComponentMediaSourceProvider(thin, {
    networkReferenceAvailable: false,
    openReference: async () => { throw new Error("unused"); },
    releaseReference: async () => { throw new Error("unused"); },
    openNetworkReference: async () => { throw new Error("unused"); },
  }), /component.media_provider_already_bound/u);
});

test("the optional canonical binding preserves the same scope gate and retires late completion without fallback", async () => {
  const thin = runtime();
  let finish!: (value: CanonicalFileMediaSourceOpenResult) => void;
  let calls = 0;
  const retire = bindComponentMediaSourceProvider(thin, {
    networkReferenceAvailable: false,
    openReference: async () => { throw new Error("must not call picker"); },
    releaseReference: async () => { throw new Error("must not cancel accepted canonical job"); },
    openNetworkReference: async () => { throw new Error("must not call provider"); },
    openCanonicalFileReference: () => { calls++; return new Promise(resolve => { finish = resolve; }); },
  });
  const bound = componentMediaSourceProvider(thin)!;
  const request = { ...locator, component_id: thin.componentId, instance_id: thin.instanceId };
  await assert.rejects(bound.openCanonicalFileReference!({ ...request, instance_id: "owner-normal" }), /component.tool_scope_invalid/u);
  assert.equal(calls, 0);
  const pending = bound.openCanonicalFileReference!(request);
  retire();
  finish(completed());
  await assert.rejects(pending, /component.tool_port_retired/u);
  assert.equal(calls, 1);
  await assert.rejects(bound.openCanonicalFileReference!(request), /component.tool_port_retired/u);
  assert.equal(componentMediaSourceProvider(thin), bound);
});

test("all existing media SDK facades use the distinct canonical endpoint with captured scope and unchanged features", async () => {
  for (const entry of facadeCases) {
    const thin = runtime();
    const seen: CanonicalFileMediaSourceOpenRequest[] = [];
    bindComponentStandardToolRequirements(thin, thin.componentId, [{ packageId: entry.packageId,
      featureSlices: [...entry.slices].sort() }]);
    const retire = bindComponentMediaSourceProvider(thin, {
      networkReferenceAvailable: false,
      openReference: async () => { throw new Error("canonical must not become a picker reference"); },
      releaseReference: async request => ({ source_id: request.source_id, released: true }),
      openNetworkReference: async () => { throw new Error("canonical must not become a provider launch"); },
      openCanonicalFileReference: async request => { seen.push(request); return completed(request.kind); },
    });
    const facade = entry.require(thin);
    const result = await facade.openCanonicalFileReference!(locator);
    assert.deepEqual(seen, [{ ...locator, kind: entry.kind, component_id: thin.componentId, instance_id: thin.instanceId }]);
    assert.equal(result.resources_draining, true);
    assert.deepEqual(facade.availableFeatureSlices, [...entry.slices].filter(slice => !slice.endsWith(".source.network")).sort());
    retire();
    await assert.rejects(facade.openCanonicalFileReference!(locator), /component.tool_port_retired/u);
    assert.equal(seen.length, 1);
  }
});

test("missing canonical providers remain absent and original media feature authorization still precedes native dispatch", () => {
  for (const entry of facadeCases) {
    const desktop = runtime();
    bindComponentStandardToolRequirements(desktop, desktop.componentId, [{ packageId: entry.packageId,
      featureSlices: [...entry.slices].sort() }]);
    assert.equal(entry.require(desktop).openCanonicalFileReference, undefined);
    const thin = runtime();
    bindComponentStandardToolRequirements(thin, thin.componentId, [{ packageId: entry.packageId,
      featureSlices: [entry.required] }]);
    let calls = 0;
    bindComponentMediaSourceProvider(thin, {
      networkReferenceAvailable: false,
      openReference: async () => { throw new Error("unused"); },
      releaseReference: async () => { throw new Error("unused"); },
      openNetworkReference: async () => { throw new Error("unused"); },
      openCanonicalFileReference: async () => { calls++; return completed(entry.kind); },
    });
    assert.throws(() => entry.require(thin).openCanonicalFileReference!(locator), /component.standard_tool_feature_not_authorized/u);
    assert.equal(calls, 0);
  }
});
