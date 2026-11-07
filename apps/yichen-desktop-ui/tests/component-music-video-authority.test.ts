import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import {
  bindComponentStandardToolRequirements,
  requireComponentStandardToolAuthorization,
} from "../src/components/component-standard-tool-authority.js";
import { bindComponentMediaSourceProvider } from "../src/components/component-standard-tool-media-source-provider.js";
import { authorizeComponentVideoToolHandle } from "../src/components/component-standard-tool-media-player-handle.js";
import { requireStandardMusicTool } from "../src/components/component-standard-tools/music.js";
import { requireStandardVideoTool } from "../src/components/component-standard-tools/video.js";
import type { MediaPlayerHandle } from "../src/tools/media-player/index.js";
import type { VideoToolHandle } from "../src/tools/video-tool/index.js";

const denied = /component\.standard_tool_feature_not_authorized/u;
const encode = (text: string) => new TextEncoder().encode(text);
const srt = encode("1\n00:00:01,000 --> 00:00:02,000\nCaption");
const danmaku = encode('[[1,0,16777215,"fixture-author","Comment"]]');
const ass = encode("[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Line");

function runtime(domain: "music" | "video", slices: string[]): ComponentAuthorRuntimePort {
  const port = { componentId: "yichen.test_component", instanceId: "media-authority" } as ComponentAuthorRuntimePort;
  return bindComponentStandardToolRequirements(port, port.componentId, [{
    packageId: `yichen.${domain}`, featureSlices: [...slices].sort(),
  }]);
}

for (const domain of ["music", "video"] as const) {
  for (const source of ["local", "network"] as const) {
    test(`${domain} can release its own ${source}-only source without gaining the other source`, async () => {
      const port = runtime(domain, [`${domain}.playback`, `${domain}.source.${source}`]);
      let released = 0;
      let opened = 0;
      bindComponentMediaSourceProvider(port, {
        networkReferenceAvailable: true,
        openReference: async () => { opened++; throw new Error("unused"); },
        openNetworkReference: async () => { opened++; throw new Error("unused"); },
        releaseReference: async request => {
          assert.equal(request.component_id, port.componentId);
          assert.equal(request.instance_id, port.instanceId);
          released++;
          return { source_id: request.source_id, released: true };
        },
      });
      const tool = domain === "music" ? requireStandardMusicTool(port) : requireStandardVideoTool(port);
      const result = await tool.releaseReference({
        component_id: "forged-component", instance_id: "forged-instance", source_id: "owned-source",
      });
      assert.equal(result.released, true);
      assert.equal(released, 1);
      assert.throws(() => source === "local"
        ? tool.openNetworkReference({} as never) : tool.openLocalReference({} as never), denied);
      assert.equal(opened, 0);
      const noSource = runtime(domain, [`${domain}.playback`]);
      const noSourceTool = domain === "music" ? requireStandardMusicTool(noSource) : requireStandardVideoTool(noSource);
      assert.throws(() => noSourceTool.releaseReference({} as never), denied);
    });
  }
}

test("video parsing uses the actual format and does not require unrelated parse slices", () => {
  const subtitles = requireStandardVideoTool(runtime("video", ["video.subtitle.parse"]));
  const comments = requireStandardVideoTool(runtime("video", ["video.danmaku.parse"]));
  assert.equal(subtitles.parseTimedText(srt, "caption.srt", null).cues[0]?.text, "Caption");
  assert.equal(comments.parseTimedText(danmaku, "comments.json", null).cues[0]?.text, "Comment");
  assert.throws(() => subtitles.parseTimedText(danmaku, "comments.json", null), denied);
  assert.throws(() => comments.parseTimedText(srt, "caption.srt", null), denied);
  assert.throws(() => subtitles.danmakuToTimedCues([]), denied);
  for (const tool of [subtitles, comments]) {
    assert.equal(tool.parseTimedText(ass, "track.ass", null).format, "ass");
  }
});

test("music creation cannot bypass playback or the nested lyric method slices", () => {
  const parseOnly = requireStandardMusicTool(runtime("music", ["music.lyrics.parse"]));
  assert.throws(() => parseOnly.create(), denied);
  assert.equal(parseOnly.parseLyrics(encode("[00:01.00]Line"), "track.lrc").cues[0]?.text, "Line");
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", { configurable: true, value: {
    createElement: () => ({ currentTime: 0, duration: 0, ended: false, volume: 1, muted: false }),
  } });
  try {
    const tool = requireStandardMusicTool(runtime("music", ["music.playback"]));
    const handle = tool.create();
    assert.throws(() => handle.parseLyrics(encode("[00:01.00]Line"), "track.lrc"), denied);
    assert.throws(() => handle.syncLyrics([], 0), denied);
    assert.equal(handle.media.snapshot().status, "idle");
    handle.media.dispose();
  } finally {
    if (descriptor) Object.defineProperty(globalThis, "document", descriptor);
    else Reflect.deleteProperty(globalThis, "document");
  }
});

test("video surface requires playback before creating tool-owned elements", () => {
  const tool = requireStandardVideoTool(runtime("video", ["video.subtitle.parse"]));
  assert.throws(() => renderToStaticMarkup(createElement(tool.Surface, {
    ariaLabel: "Denied video", onHandleChange: () => assert.fail("must not create a handle"),
  })), denied);
});

test("video handles keep parse and overlay authorization even through nested methods", () => {
  const port = runtime("video", ["video.playback", "video.subtitle.overlay", "video.subtitle.parse"]);
  const tool = requireStandardVideoTool(port);
  const grant = requireComponentStandardToolAuthorization(port, "yichen.video", tool.featureSlices);
  let grantCurrent = true;
  const authorization = { ...grant, hasFeatureSlice: (slice: string) => grantCurrent && grant.hasFeatureSlice(slice) };
  let effects = 0;
  let pipEffects = 0;
  const pipListeners = new Set<(state: { supported: boolean; eligible: boolean; active: boolean; error: string | null }) => void>();
  const media: MediaPlayerHandle = {
    currentTime: 0, duration: null, ended: false, error: null,
    load: async () => undefined, play: async () => undefined, pause: () => undefined,
    seek: () => undefined, setVolume: () => undefined, setMuted: () => undefined,
    snapshot: () => ({ status: "idle", currentTime: 0, duration: null, volume: 1,
      muted: false, ended: false, error: null }),
    subscribe: () => () => undefined, dispose: () => undefined,
    presentation: {
      snapshot: () => ({ supported: true, eligible: true, active: false, error: null }),
      request: async () => { pipEffects++; }, exit: async () => { pipEffects++; },
      subscribe(listener) { pipListeners.add(listener); return () => { pipListeners.delete(listener); }; },
    },
  };
  const raw: VideoToolHandle = {
    media,
    parseTimedText: () => { throw new Error("raw parser must never be exposed"); },
    overlay: { setCues: () => { effects++; }, setSettings: () => { effects++; },
      setVisible: () => { effects++; }, clear: () => { effects++; }, dispose: () => { effects++; } },
  };
  const handle = authorizeComponentVideoToolHandle(raw, authorization, tool.parseTimedText);
  assert.notEqual(handle.media, media);
  assert.notEqual(handle.overlay, raw.overlay);
  assert.equal(handle.parseTimedText(srt, "caption.srt", null).format, "srt");
  assert.throws(() => handle.parseTimedText(danmaku, "comments.json", null), denied);
  const cue = { id: "one", start_ms: 0, end_ms: 1000, text: "Caption" };
  handle.overlay.setCues([{ ...cue, mode: "subtitle" }]);
  for (const mode of ["scroll", "top", "bottom", undefined] as const) {
    assert.throws(() => handle.overlay.setCues([{ ...cue, ...(mode ? { mode } : {}) }]), denied);
  }
  handle.overlay.setSettings({
    densityPercent: 100, regionPercent: 100, opacityPercent: 100, direction: "right_to_left",
  });
  assert.equal(effects, 2);
  handle.overlay.clear();
  assert.equal(effects, 3);
  const parsePort = runtime("video", ["video.subtitle.parse"]);
  const parseTool = requireStandardVideoTool(parsePort);
  const parseAuthorization = requireComponentStandardToolAuthorization(parsePort, "yichen.video", parseTool.featureSlices);
  const parseHandle = authorizeComponentVideoToolHandle(raw, parseAuthorization, parseTool.parseTimedText);
  assert.throws(() => parseHandle.overlay.setSettings({
    densityPercent: 100, regionPercent: 100, opacityPercent: 100, direction: "right_to_left",
  }), denied);
  assert.throws(() => parseHandle.overlay.clear(), denied);
  assert.equal(effects, 3);
  handle.media.presentation!.request(); assert.equal(pipEffects, 1);
  assert.throws(() => parseHandle.media.presentation!.request(), denied);
  let observations = 0;
  const unsubscribe = handle.media.presentation!.subscribe(() => { observations++; });
  pipListeners.forEach(listener => listener({ supported: true, eligible: true, active: true, error: null }));
  assert.equal(observations, 1);
  grantCurrent = false;
  assert.throws(() => handle.media.presentation!.request(), denied);
  assert.throws(() => handle.media.presentation!.exit(), denied);
  assert.throws(() => handle.media.presentation!.snapshot(), denied);
  pipListeners.forEach(listener => listener({ supported: true, eligible: true, active: false, error: null }));
  assert.equal(observations, 1, "revoked observers stop receiving presentation state");
  unsubscribe(); assert.equal(pipListeners.size, 0);
});
