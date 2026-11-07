import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { activeLyricIds, lyricLineId, lyricLines, type LyricPresentation } from "../src/modules/multimedia/adapters/lyric-presentation.js";
import { LyricScroller } from "../src/modules/multimedia/ui/lyrics.js";
import { createTimedTrackTimeline } from "../src/tools/timed-text/timed-track-timeline.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("lyric row projection preserves shared timing and excludes empty, disabled and non-lyric cues", () => {
  const timeline = createTimedTrackTimeline();
  try {
    timeline.setTrack({ id: "original", kind: "lyric", offsetMs: -500, document: { format: "lrc", metadata: {}, cues: [
      { id: "first", text: "First", start_ms: 0, end_ms: null },
      { id: "blank", text: "  ", start_ms: 1000, end_ms: null },
      { id: "second", text: "Second", start_ms: 2000, end_ms: null },
    ] } });
    timeline.setTrack({ id: "disabled", kind: "lyric", enabled: false, document: { format: "lrc", metadata: {},
      cues: [{ id: "hidden", text: "Hidden", start_ms: 0, end_ms: null }] } });
    timeline.setTrack({ id: "subtitle", kind: "subtitle", document: { format: "srt", metadata: {},
      cues: [{ id: "subtitle", text: "Subtitle", start_ms: 0, end_ms: 2000 }] } });
    assert.deepEqual(lyricLines(timeline.snapshot()).map(line => [line.text, line.positionMs]), [["First", 0], ["Second", 1500]]);
    assert.deepEqual(activeLyricIds(timeline.at(1000).lyrics), [], "a blank active cue must not move the list to another line");
    assert.deepEqual(activeLyricIds(timeline.at(1700).lyrics), [lyricLineId("original", "second")]);
    assert.notEqual(lyricLineId("track:a", "cue"), lyricLineId("track", "a:cue"));
  } finally { timeline.dispose(); }
});

test("scrolling lyrics center the shared active cue, bound DOM rows and keep empty or hidden frames still", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, ResizeObserver: undefined, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  Object.defineProperty(dom.window.HTMLElement.prototype, "clientHeight", { configurable: true, get: () => 180 });
  const doc = dom.window.document as Document;
  const root = createRoot(doc.getElementById("root")!);
  const lines = Object.freeze(Array.from({ length: 10_000 }, (_, index) => Object.freeze({
    id: lyricLineId("track", `cue-${index}`), trackId: "track", cueId: `cue-${index}`, text: `Line ${index}`, positionMs: index * 1000,
  })));
  const seeks: Array<{ id: string; resource: string }> = [];
  const render = async (active: number | null, visible = true, resource = "resource:r1") => {
    const lyrics: LyricPresentation = { resource, lines, activeIds: active === null ? [] : [lines[active]!.id] };
    await act(async () => { root.render(<LyricScroller key={resource} lyrics={lyrics} visible={visible}
      onSeek={(line, owner) => { seeks.push({ id: line.id, resource: owner }); }} />); });
  };
  try {
    await render(5000);
    const scroll = doc.querySelector<HTMLDivElement>(".mm-lyrics-scroll")!;
    assert.equal(scroll.scrollTop, 5000 * 60 - 60);
    assert.ok(doc.querySelectorAll('[role="listitem"]').length <= 10, "ten thousand cues cannot create ten thousand DOM rows");
    const current = doc.querySelector<HTMLButtonElement>('button[aria-current="true"]')!;
    assert.equal(current.textContent, "Line 5000");
    await act(async () => { current.click(); });
    assert.deepEqual(seeks, [{ id: lines[5000]!.id, resource: "resource:r1" }]);
    const top = scroll.scrollTop;
    await render(null);
    assert.equal(scroll.scrollTop, top, "empty or invalid active frames do not jump the lyric sheet");
    await render(9000, false);
    assert.equal(scroll.scrollTop, top, "an undisplayed projection does not keep scrolling");
    await render(9000);
    assert.equal(scroll.scrollTop, 9000 * 60 - 60);
    await render(null, true, "resource:r2");
    assert.equal(doc.querySelector<HTMLDivElement>(".mm-lyrics-scroll")!.scrollTop, 0, "a new resource starts a new presentation, not an old active line");
  } finally {
    await act(async () => { root.unmount(); });
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
