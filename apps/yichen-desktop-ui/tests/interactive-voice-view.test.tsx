import assert from "node:assert/strict";
import { resolveObjectURL } from "node:buffer";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { InteractiveConversationComposer } from "../src/modules/conversation/interactive-conversation-composer.js";
import { InteractiveMessageActions, useInteractiveSummaryVoice } from "../src/modules/conversation/interactive-message-actions.js";
import { InteractiveSession } from "../src/modules/conversation/interactive-session.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import type { InteractiveConversationRuntime, InteractiveSession as Session } from "../src/platform/interactive-conversation-runtime.js";
import { VOICE_SPEAK_TEXT_BYTES, type InteractiveVoiceRequest, type InteractiveVoiceRuntime } from "../src/platform/interactive-voice-runtime.js";
import { useInteractiveVoice } from "../src/speech/use-interactive-voice.js";
import { encodePcmWave } from "../src/speech/voice-buffer.js";
import { voiceOwnership } from "../src/speech/voice-ownership.js";
import { workbenchVoiceError } from "../src/speech/workbench-voice-status-text.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

function events<T>() {
  const values: T[] = [];
  const waiting = new Map<number, ReturnType<typeof deferred<T>>>();
  return {
    values,
    push(value: T) {
      const index = values.push(value) - 1;
      waiting.get(index)?.resolve(value);
      waiting.delete(index);
    },
    at(index: number) {
      if (index < values.length) return Promise.resolve(values[index]!);
      const wait = waiting.get(index) ?? deferred<T>();
      waiting.set(index, wait);
      return wait.promise;
    },
  };
}

const scope = { project_id: "a".repeat(32), conversation_id: "b".repeat(32) };
const status = { stt_enabled: true, tts_enabled: true, stt_available: true, tts_available: true,
  max_chunk_bytes: 262144, max_part_bytes: 2097152, max_duration_ms: 60_000 };
type Processor = { onaudioprocess?: (event: { inputBuffer: { getChannelData: () => Float32Array } }) => void };

function frame(processor: Processor, amplitude: number, count = 1, samples = 4096) {
  const process = processor.onaudioprocess;
  assert.ok(process);
  for (let index = 0; index < count; index += 1)
    process({ inputBuffer: { getChannelData: () => new Float32Array(samples).fill(amplitude) } });
}

function speechAudio(text: string) {
  const firstCharacter = text.charCodeAt(0) / 32768;
  return Buffer.from(encodePcmWave([new Float32Array(100).fill(-firstCharacter)], 16_000)).toString("base64");
}

async function voiceBrowser(deferPermission: boolean) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const document = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  const prompts: ReturnType<typeof deferred<MediaStream>>[] = [];
  const playback = events<TestAudio>();
  let stopped = 0;
  const stream = () => ({ getTracks: () => [{ stop: () => { stopped += 1; } }] }) as unknown as MediaStream;
  class TestAudio {
    onended: (() => void) | null = null;
    onerror: (() => void) | null = null;
    playing = false;
    paused = false;
    label = "";
    constructor(private readonly url: string) { assert.match(url, /^blob:/u); }
    async play() {
      const blob = resolveObjectURL(this.url);
      assert.ok(blob);
      const bytes = await blob.arrayBuffer();
      if (this.paused) return;
      this.label = String.fromCharCode(-new DataView(bytes).getInt16(44, true));
      this.playing = true;
      playback.push(this);
    }
    end() { this.playing = false; this.onended?.(); }
    pause() { this.playing = false; this.paused = true; }
  }
  const processors = events<Processor>();
  const node = () => ({ connect: () => {}, disconnect: () => {} });
  class TestAudioContext {
    sampleRate = 16_000;
    destination = node();
    state = "running";
    createMediaStreamSource() { return node(); }
    createGain() { return { ...node(), gain: { value: 1 } }; }
    createScriptProcessor() { const processor: Processor & ReturnType<typeof node> = node(); processors.push(processor); return processor; }
    async close() { this.state = "closed"; }
  }
  const navigator = dom.window.navigator;
  Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia: (constraints: MediaStreamConstraints) => {
    assert.equal(typeof constraints.audio === "object" ? constraints.audio.echoCancellation : null, true);
    const request = deferred<MediaStream>();
    prompts.push(request);
    if (!deferPermission) request.resolve(stream());
    return request.promise;
  } } });
  for (const [key, value] of Object.entries({ window: dom.window, document, navigator, Audio: TestAudio,
    AudioContext: TestAudioContext, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, writable: true, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const element = document.getElementById("root");
  assert.ok(element);
  const root = createRoot(element);
  return { root, document, prompts, processors, playback, stream, get stopped() { return stopped; }, async close() {
    await act(async () => root.unmount());
    await voiceOwnership.reset();
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  } };
}

test("message actions copy just their text and read a confirmed summary through TTS without STT", { timeout: 5000 }, async () => {
  const browser = await voiceBrowser(false);
  const { root, document } = browser;
  const copied: string[] = [], spoken: string[] = [], branches: string[] = [];
  let ttsEnabled = false;
  Object.defineProperty(navigator, "clipboard", { value: { writeText: async (text: string) => { copied.push(text); } } });
  const runtime: InteractiveVoiceRuntime = {
    status: async (target) => {
      assert.deepEqual(target, scope);
      return { ...status, stt_enabled: false, stt_available: false, tts_enabled: ttsEnabled, tts_available: ttsEnabled };
    },
    stage: async () => assert.fail("read aloud must not record audio"),
    transcribe: async () => assert.fail("read aloud must not transcribe"),
    discard: async ({ request_id, operation }) => ({ request_id, operation, state: "discarded" }),
    speak: async ({ request_id, text }) => {
      spoken.push(text);
      return { request_id, operation: "text_to_speech", state: "completed", mime_type: "audio/wav", audio_base64: speechAudio(text) };
    },
  };
  function Fixture({ ownerEpoch, pending, connected = true }: Readonly<{ ownerEpoch: number; pending: boolean; connected?: boolean }>) {
    const voice = useInteractiveSummaryVoice({ runtime: connected ? runtime : undefined, scope, ownerEpoch, active: true });
    return <><article id="user"><InteractiveMessageActions text="Original user message" /></article>
      <article id="final"><p>Work duration and tool records are separate.</p>
        <InteractiveMessageActions text="Summary only." readAloud={voice.forMessage("summary", "Summary only.")}
          branch={{ pending, create: () => branches.push("summary") }} /></article>
      <article id="other"><InteractiveMessageActions text="Another summary." readAloud={voice.forMessage("other", "Another summary.")} /></article></>;
  }
  function button(label: string, region = ""): HTMLButtonElement {
    const result = Array.from(document.querySelectorAll<HTMLButtonElement>(`${region} button`)).find((item) => item.getAttribute("aria-label") === label);
    assert.ok(result, label);
    return result;
  }
  const click = (label: string) => act(async () => button(label).click());
  try {
    await act(async () => root.render(<Fixture ownerEpoch={1} pending={false} />));
    assert.equal(document.querySelectorAll("#user button").length, 1);
    assert.equal(document.querySelectorAll("#final button").length, 3);
    await click("复制消息");
    await click("复制总结");
    assert.deepEqual(copied, ["Original user message", "Summary only."]);
    await click("从这里创建分支");
    assert.deepEqual(branches, ["summary"]);
    await act(async () => root.render(<Fixture ownerEpoch={1} pending />));
    assert.equal(button("正在创建分支").getAttribute("aria-disabled"), "true");
    await click("正在创建分支");
    assert.equal(branches.length, 1);

    await act(async () => button("朗读总结", "#final").click());
    assert.match(document.querySelector("#final [role=alert]")?.textContent ?? "", /语音合成（TTS）开关未开启/u);
    assert.deepEqual(spoken, []);
    ttsEnabled = true;
    await act(async () => button("朗读总结", "#final").click());
    const audio = await browser.playback.at(0);
    assert.equal(audio.playing, true);
    assert.deepEqual(spoken, ["Summary only."]);
    await act(async () => button("朗读总结", "#other").click());
    const another = await browser.playback.at(1);
    assert.equal(audio.paused, true);
    assert.equal(another.playing, true);
    assert.deepEqual(spoken, ["Summary only.", "Another summary."]);
    assert.equal(browser.prompts.length, 0);
    await act(async () => root.render(<Fixture ownerEpoch={2} pending={false} connected={false} />));
    assert.equal(another.paused, true);
    const unavailable = button("朗读总结", "#other");
    assert.equal(unavailable.getAttribute("aria-disabled"), "true");
    assert.equal(unavailable.title, "当前视图不支持语音合成。");
  } finally { await browser.close(); }
});

test("voice UI does not block text when unavailable, releases a cancelled prompt and never appends late STT to a new owner", { timeout: 5000 }, async () => {
  const browser = await voiceBrowser(true);
  const { root, document, prompts, playback, stream } = browser;
  const processors = browser.processors.values;
  const admission = deferred<Parameters<InteractiveVoiceRuntime["transcribe"]>[0]>();
  const result = deferred<InteractiveVoiceRequest>();
  const discards: Parameters<InteractiveVoiceRuntime["discard"]>[0][] = [];
  const sent: string[] = [], appended: string[] = [];
  const exchanges: string[] = [], spoken: string[] = [];
  let liveFixture = false;
  let availability = { ...status, stt_enabled: false, tts_enabled: false, stt_available: false, tts_available: false };
  const runtime: InteractiveVoiceRuntime = {
    status: async () => availability,
    stage: async ({ request_id, total_bytes }) => ({ request_id, received_bytes: total_bytes, total_bytes, complete: true }),
    transcribe: async (request) => {
      if (liveFixture) return { request_id: request.request_id, operation: "speech_to_text", state: "completed", text: "utterance" };
      admission.resolve(request);
      return result.promise;
    },
    discard: async (request) => {
      discards.push(request);
      return { request_id: request.request_id, operation: request.operation, state: "discarded" };
    },
    speak: async ({ request_id, text }) => {
      assert.ok(liveFixture, "voice cancellation started TTS");
      spoken.push(text);
      return { request_id, operation: "text_to_speech", state: "completed", mime_type: "audio/wav", audio_base64: speechAudio(text) };
    },
  };
  function Fixture({ enabled, ownerEpoch, draft }: Readonly<{ enabled: boolean; ownerEpoch: number; draft: string }>) {
    const voice = useInteractiveVoice({ runtime, scope, ownerEpoch, active: true, canDictate: enabled, canStartLive: enabled && !draft,
      append: (text) => appended.push(text), exchange: async (text) => {
        assert.ok(liveFixture, "voice cancellation started a chat turn");
        exchanges.push(text);
        return "reply";
      } });
    return <><output>{voice.error === null ? "" : workbenchVoiceError(voice.error)}</output>
      <InteractiveConversationComposer value={draft} onChange={() => {}} choice={{ kind: "default" }} onSelectModel={() => {}}
      catalog={{ defaultModelRef: "fixture:default", models: [{ modelRef: "fixture:default", displayName: "Fixture", channelName: "" }] }}
      onSend={(input) => sent.push(input.text)}
      {...(voice.dictation === undefined ? {} : { dictation: voice.dictation })}
      {...(voice.liveVoice === undefined ? {} : { liveVoice: voice.liveVoice })} /></>;
  }
  function button(label: string) {
    const found = Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find((item) => item.getAttribute("aria-label") === label);
    assert.ok(found, label);
    return found;
  }
  const click = (label: string) => act(async () => button(label).click());
  try {
    await act(async () => root.render(<Fixture enabled={false} ownerEpoch={1} draft="typed message" />));
    assert.equal(button("语音输入").disabled, true);
    assert.equal(button("发送消息").disabled, false);
    await click("发送消息");
    assert.deepEqual(sent, ["typed message"]);
    assert.equal(prompts.length, 0);

    await act(async () => root.render(<Fixture enabled ownerEpoch={1} draft="" />));
    await click("语音输入");
    assert.match(document.querySelector("output")?.textContent ?? "", /语音识别（STT）开关未开启.*默认模型设置/u);
    await click("实时语音");
    assert.match(document.querySelector("output")?.textContent ?? "", /语音识别（STT）和语音合成（TTS）开关未开启/u);
    availability = { ...status, tts_enabled: false, tts_available: false };
    await click("实时语音");
    assert.match(document.querySelector("output")?.textContent ?? "", /语音合成（TTS）开关未开启/u);
    assert.equal(prompts.length, 0, "missing switches do not prompt for mic permission");

    await click("语音输入");
    assert.equal(voiceOwnership.getSnapshot().owner, "manual");
    assert.equal(button("取消语音输入").disabled, false);
    await click("取消语音输入");
    assert.equal(voiceOwnership.getSnapshot().owner, null);

    await click("语音输入");
    assert.equal(prompts.length, 2);
    await act(async () => prompts[0]?.resolve(stream()));
    assert.equal(browser.stopped, 1);
    assert.equal(processors.length, 0, "a stale permission grant never opens an AudioContext");
    await act(async () => prompts[1]?.resolve(stream()));
    await act(async () => processors[0]?.onaudioprocess?.({ inputBuffer: { getChannelData: () => new Float32Array(4096).fill(0.2) } }));
    await act(async () => { button("停止录音").click(); await admission.promise; });
    const original = await admission.promise;
    assert.deepEqual({ project_id: original.project_id, conversation_id: original.conversation_id }, scope);
    assert.equal(browser.stopped, 2);

    await act(async () => root.render(<Fixture enabled ownerEpoch={2} draft="" />));
    assert.deepEqual(discards, [{ ...original, operation: "speech_to_text" }]);
    await act(async () => result.resolve({ request_id: original.request_id, operation: "speech_to_text", state: "completed", text: "stale text" }));
    assert.deepEqual(appended, []);
    assert.deepEqual(spoken, [], "dictation does not use TTS when only STT is enabled");

    availability = status;
    await click("实时语音");
    assert.equal(voiceOwnership.getSnapshot().owner, "seamless");
    assert.equal(button("结束实时语音").disabled, false);
    await click("结束实时语音");
    assert.equal(voiceOwnership.getSnapshot().owner, null);
    await act(async () => prompts[2]?.resolve(stream()));
    assert.equal(browser.stopped, 3);
    assert.equal(processors.length, 1);

    liveFixture = true;
    await click("实时语音");
    await act(async () => prompts[3]?.resolve(stream()));
    await act(async () => {
      const processor = processors[1];
      assert.ok(processor);
      frame(processor, 0.2);
      frame(processor, 0, 20);
      await playback.at(0);
    });
    assert.deepEqual(voiceOwnership.getSnapshot(), { owner: "seamless", playback: true });
    assert.deepEqual(exchanges, ["utterance"]);
    assert.deepEqual(spoken, ["reply"]);
    await click("结束实时语音");
    assert.deepEqual(voiceOwnership.getSnapshot(), { owner: null, playback: false });
    assert.equal(playback.values[0]?.paused, true);
    assert.equal(prompts.length, 5, "the next capture rearmed during playback and stopping does not open another one");
    await act(async () => prompts[4]?.resolve(stream()));
    assert.equal(browser.stopped, 5, "stopping disposes a late permission grant for the rearmed capture");
  } finally { await browser.close(); }
});

async function pipelineFixture() {
  const browser = await voiceBrowser(false);
  type Operation = { id: string; complete: (text: string) => void; fail: (code: string) => void };
  const stt = events<Operation>();
  const turns = events<{ text: string; ready: ReturnType<typeof deferred<string>>; signal: AbortSignal }>();
  const tts = events<Operation & { text: string }>();
  let availability = status;
  const runtime: InteractiveVoiceRuntime = {
    status: async () => availability,
    stage: async ({ request_id, total_bytes }) => ({ request_id, received_bytes: total_bytes, total_bytes, complete: true }),
    transcribe: async ({ request_id }) => {
      const result = deferred<InteractiveVoiceRequest>();
      stt.push({ id: request_id,
        complete: (text) => result.resolve({ request_id, operation: "speech_to_text", state: "completed", text }),
        fail: (code) => result.resolve({ request_id, operation: "speech_to_text", state: "failed", code }),
      });
      return result.promise;
    },
    speak: async ({ request_id, text }) => {
      const result = deferred<InteractiveVoiceRequest>();
      tts.push({ id: request_id, text,
        complete: (label) => result.resolve({ request_id, operation: "text_to_speech", state: "completed", mime_type: "audio/wav", audio_base64: speechAudio(label) }),
        fail: (code) => result.resolve({ request_id, operation: "text_to_speech", state: "failed", code }),
      });
      return result.promise;
    },
    discard: async ({ request_id, operation }) => ({ request_id, operation, state: "discarded" }),
  };
  function Fixture({ ownerEpoch }: Readonly<{ ownerEpoch: number }>) {
    const voice = useInteractiveVoice({ runtime, scope, ownerEpoch, active: true, canDictate: true, canStartLive: true,
      append: () => assert.fail("live voice must not input a draft"),
      exchange: (text, signal) => {
        const ready = deferred<string>();
        turns.push({ text, ready, signal });
        return ready.promise;
      } });
    return <button data-active={voice.liveVoice?.active} data-busy={voice.liveVoice?.busy}
      data-error={voice.error ?? ""} onClick={voice.liveVoice?.toggle}>Voice</button>;
  }
  const render = (ownerEpoch: number) => act(async () => browser.root.render(<Fixture ownerEpoch={ownerEpoch} />));
  await render(1);
  const button = browser.document.querySelector("button")!;
  const toggle = () => act(async () => button.click());
  const say = (index: number) => act(async () => {
    const processor = await browser.processors.at(index);
    frame(processor, 0.2);
    frame(processor, 0, 20);
  });
  return { ...browser, stt, turns, tts, button, toggle, say, render,
    disableTts: () => { availability = { ...status, tts_enabled: false, tts_available: false }; } };
}

test("live voice does not dispatch a transcript above the workbench UTF-8 text limit", { timeout: 5000 }, async () => {
  const browser = await voiceBrowser(false);
  try {
    Object.defineProperties(browser.document, { visibilityState: { value: "visible" }, hidden: { value: false } });
    const recognized = deferred<void>();
    const text = "\u5b57".repeat(8193);
    let commands = 0;
    const unexpected = () => assert.fail("unexpected conversation operation");
    const voice: InteractiveVoiceRuntime = {
      status: async () => status,
      stage: async ({ request_id, total_bytes }) => ({ request_id, received_bytes: total_bytes, total_bytes, complete: true }),
      transcribe: async ({ request_id }) => {
        recognized.resolve();
        return { request_id, operation: "speech_to_text", state: "completed", text };
      },
      speak: unexpected,
      discard: async ({ request_id, operation }) => ({ request_id, operation, state: "discarded" }),
    };
    const runtime: InteractiveConversationRuntime = {
      modelOptions: async () => ({ default_model_option_ref: "main", settings_revision: 1, catalog_revision: 1, options: [
        { model_option_ref: "main", display_name: "Model", operations: ["chat"], capabilities: [], health: "healthy", selectable: true, enabled: true },
      ] }),
      readEvents: async (_scope, cursor) => ({ events: [], nextSequence: cursor, hasMore: false, tailIncomplete: false, retryAfterMs: null }),
      turn: async () => { commands++; return unexpected(); },
      listProjects: unexpected, listSessions: unexpected, selectProjectDirectory: unexpected, mutateProject: unexpected,
      mutateSession: unexpected, resolveApproval: unexpected, readAgents: unexpected,
    };
    const { project_id, conversation_id } = scope;
    const session: Session = { project_id, logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
      session: { authority: "workbench", source_workspace_id: "fixture", conversation_id }, target: { kind: "workbench" },
      title: "Voice demo", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
      capabilities: { send: true, rename: true, close: true } };
    const state = createInteractiveSessionState();
    await act(async () => browser.root.render(<InteractiveSession active session={session} state={state} runtime={runtime} voiceRuntime={voice} />));
    const button = browser.document.querySelector<HTMLButtonElement>('button[aria-label="实时语音"]');
    assert.ok(button && !button.disabled);
    await act(async () => button.click());
    await act(async () => {
      const processor = await browser.processors.at(0);
      frame(processor, 0.2);
      frame(processor, 0, 20);
      await recognized.promise;
    });
    assert.equal(browser.document.querySelector('[role="alert"]')?.textContent, workbenchVoiceError("speech.voice_text_invalid"));
    assert.equal(commands, 0);
    assert.equal(state.read().pending, null);
    assert.equal(state.read().text, "");
  } finally { await browser.close(); }
});

test("workbench capture, STT, exact turns and TTS advance independently while normal audio remains FIFO", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  const { stt, turns, tts, playback } = voice;
  try {
    await voice.toggle();
    await voice.say(0);
    const firstSTT = await stt.at(0);
    await voice.say(1);
    await voice.processors.at(2);
    assert.equal(stt.values.length, 1, "capture rearmed twice while the first STT is blocked, without overlapping STT");
    assert.equal(turns.values.length, 0);

    await act(async () => { firstSTT.complete("prompt A"); await stt.at(1); await turns.at(0); });
    assert.notEqual(firstSTT.id, stt.values[1]?.id);
    await act(async () => stt.values[1]?.complete("prompt B"));
    assert.deepEqual(turns.values.map(({ text }) => text), ["prompt A"], "B cannot start a second authority turn while A is unresolved");

    await act(async () => { turns.values[0]?.ready.resolve("Reply A"); await tts.at(0); await turns.at(1); });
    await act(async () => turns.values[1]?.ready.resolve("Reply B"));
    assert.deepEqual(turns.values.map(({ text }) => text), ["prompt A", "prompt B"]);
    assert.deepEqual(tts.values.map(({ text }) => text), ["Reply A"], "B's resolved dialogue waits behind A's synthesis");

    await act(async () => { tts.values[0]?.complete("A"); await playback.at(0); await tts.at(1); });
    await act(async () => tts.values[1]?.complete("B"));
    assert.deepEqual(voiceOwnership.getSnapshot(), { owner: "seamless", playback: true });
    assert.deepEqual(playback.values.map(({ label }) => label), ["A"]);
    assert.equal(playback.values[0]?.playing, true, "B began before A played, so B's ready audio cannot barge in");
    await act(async () => { playback.values[0]?.end(); await playback.at(1); });
    assert.deepEqual(playback.values.map(({ label }) => label), ["A", "B"]);
  } finally { await voice.close(); }
});

test("workbench barge-in waits for ready audio, replaces only its target, and keeps the new reply together", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  const { stt, turns, tts, playback } = voice;
  try {
    await voice.toggle();
    await voice.say(0);
    await voice.say(1);
    await act(async () => { (await stt.at(0)).complete("prompt A"); (await turns.at(0)).ready.resolve("A".repeat(4000) + "old"); });
    await act(async () => { (await stt.at(1)).complete("unrelated prompt B"); (await turns.at(1)).ready.resolve("Reply B"); });
    await act(async () => { (await tts.at(0)).complete("A"); await playback.at(0); });
    await act(async () => (await tts.at(1)).complete("X"));
    await act(async () => (await tts.at(2)).complete("B"));

    await voice.say(2);
    await act(async () => {
      (await stt.at(2)).complete("interrupt A");
      (await turns.at(2)).ready.resolve("C".repeat(4000) + "continued");
      await tts.at(3);
    });
    assert.equal(playback.values[0]?.playing, true, "A continues through capture, STT, the new turn and a pending TTS receipt");
    assert.equal(voiceOwnership.getSnapshot().owner, "seamless");
    await act(async () => { tts.values[3]?.complete("C"); await playback.at(1); });
    assert.equal(playback.values[0]?.paused, true);
    assert.deepEqual(playback.values.map(({ label }) => label), ["A", "C"], "new audio replaces A immediately instead of dropping B");
    await act(async () => playback.values[1]?.end());
    assert.equal(playback.values.length, 2, "B cannot play between parts of C");
    await act(async () => { (await tts.at(4)).complete("D"); await playback.at(2); });
    await act(async () => { playback.values[2]?.end(); await playback.at(3); });
    assert.deepEqual(playback.values.map(({ label }) => label), ["A", "C", "D", "B"], "B survives; only the superseded second chunk of A is lost");
  } finally { await voice.close(); }
});

test("workbench barge-in synthesizes at the next chunk boundary of a long reply", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  const { stt, turns, tts, playback } = voice;
  const longReply = (labels: string) => Array.from(labels, (label) => label.repeat(VOICE_SPEAK_TEXT_BYTES)).join("");
  try {
    await voice.toggle();
    await voice.say(0);
    await voice.say(1);
    await act(async () => { (await stt.at(0)).complete("long reply"); (await turns.at(0)).ready.resolve(longReply("AXYZ")); });
    await act(async () => { (await stt.at(1)).complete("unrelated reply"); (await turns.at(1)).ready.resolve("B is queued"); });
    await act(async () => { (await tts.at(0)).complete("A"); await playback.at(0); });
    await act(async () => { (await tts.at(1)).complete("X"); await tts.at(2); });

    await voice.say(2);
    await act(async () => { (await stt.at(2)).complete("interrupt A"); (await turns.at(2)).ready.resolve(longReply("CD")); });
    assert.deepEqual(tts.values.map(({ text }) => text[0]), ["A", "X", "Y"], "the in-flight old chunk still owns synthesis");
    await act(async () => tts.values[2]?.complete("Y"));
    assert.deepEqual(tts.values.map(({ text }) => text[0]), ["A", "X", "Y", "C"], "the new first chunk bypasses the full old buffer");
    assert.equal(playback.values[0]?.playing, true, "requesting the new audio does not stop the old reply");

    await act(async () => { playback.values[0]?.end(); await playback.at(1); });
    assert.equal(playback.values[1]?.label, "X", "the old reply keeps speaking until replacement audio is ready");
    await act(async () => { tts.values[3]?.complete("C"); await playback.at(2); });
    assert.equal(playback.values[1]?.paused, true, "the same target can be interrupted in its next playing chunk");
    await act(async () => (await tts.at(4)).complete("D"));
    await act(async () => (await tts.at(5)).complete("B"));
    await act(async () => { playback.values[2]?.end(); await playback.at(3); });
    await act(async () => { playback.values[3]?.end(); await playback.at(4); });
    assert.deepEqual(tts.values.map(({ text }) => text[0]), ["A", "X", "Y", "C", "D", "B"]);
    assert.deepEqual(playback.values.map(({ label }) => label), ["A", "X", "C", "D", "B"], "only the interrupted reply's remaining audio is dropped");
  } finally { await voice.close(); }
});

test("workbench late barge-in cannot stop a different playing reply and transient failures clear after success", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  const { stt, turns, tts, playback } = voice;
  try {
    await voice.toggle();
    await voice.say(0);
    await voice.say(1);
    await act(async () => { (await stt.at(0)).complete("prompt A"); (await turns.at(0)).ready.resolve("Reply A"); });
    await act(async () => { (await stt.at(1)).complete("prompt B"); (await turns.at(1)).ready.resolve("Reply B"); });
    await act(async () => { (await tts.at(0)).complete("A"); await playback.at(0); });
    await act(async () => (await tts.at(1)).complete("B"));

    await voice.say(2);
    await act(async () => {
      (await stt.at(2)).complete("first interruption of A");
      (await turns.at(2)).ready.resolve("Audio generation will fail");
      (await tts.at(2)).fail("llm.interactive.voice.model_unavailable");
    });
    assert.equal(playback.values[0]?.playing, true, "failed TTS does not interrupt the already playing audio");
    assert.equal(voice.button.dataset.error, "llm.interactive.voice.model_unavailable");
    assert.equal(voice.button.dataset.active, "true");

    await voice.say(3);
    await act(async () => {
      (await stt.at(3)).complete("second interruption of A");
      (await turns.at(3)).ready.resolve("Reply C");
      await tts.at(3);
    });
    await act(async () => { playback.values[0]?.end(); await playback.at(1); });
    await act(async () => tts.values[3]?.complete("C"));
    assert.equal(playback.values[1]?.playing, true, "late synthesis for A's interruption cannot preempt B");
    assert.deepEqual(playback.values.map(({ label }) => label), ["A", "B"]);
    await act(async () => { playback.values[1]?.end(); await playback.at(2); });
    await act(async () => playback.values[2]?.end());
    assert.equal(voice.button.dataset.error, "");
  } finally { await voice.close(); }
});

test("workbench live voice bounds pending utterances and never starts a later turn across an unknown outcome", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  const { stt, turns, tts } = voice;
  try {
    await voice.toggle();
    for (let index = 0; index < 4; index += 1) await voice.say(index);
    assert.equal(voice.processors.values.length, 4, "the slow STT does not cause unbounded capture");
    assert.equal(voice.button.dataset.busy, "true");
    await act(async () => (await stt.at(0)).fail("llm.interactive.voice.model_unavailable"));
    await voice.processors.at(4);
    assert.equal(voice.button.dataset.busy, "false", "capture rearms when a queued slot retires");

    await act(async () => {
      (await stt.at(1)).complete("outcome may be unknown");
      (await stt.at(2)).complete("cannot admit across unknown");
      await turns.at(0);
    });
    await act(async () => turns.values[0]?.ready.reject(new Error("speech.voice_response_unconfirmed")));
    assert.deepEqual(turns.values.map(({ text }) => text), ["outcome may be unknown"]);
    assert.equal(tts.values.length, 0);
    assert.equal(voice.button.dataset.active, "false");
    assert.equal(voice.button.dataset.error, "speech.voice_response_unconfirmed");
    assert.deepEqual(voiceOwnership.getSnapshot(), { owner: null, playback: false });
  } finally { await voice.close(); }
});

test("changing the workbench owner clears playback and queued input without accepting a late turn result", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  const { stt, turns, tts, playback } = voice;
  try {
    await voice.toggle();
    await voice.say(0);
    await voice.say(1);
    await voice.say(2);
    await act(async () => { (await stt.at(0)).complete("old reply"); (await turns.at(0)).ready.resolve("Reply A"); });
    await act(async () => { (await stt.at(1)).complete("late reply"); await turns.at(1); });
    await act(async () => { (await stt.at(2)).complete("pending old input"); (await tts.at(0)).complete("A"); await playback.at(0); });

    await voice.render(2);
    assert.equal(turns.values[1]?.signal.aborted, true);
    assert.equal(playback.values[0]?.paused, true);
    assert.equal(voice.button.dataset.active, "false");
    assert.deepEqual(voiceOwnership.getSnapshot(), { owner: null, playback: false });
    await act(async () => turns.values[1]?.ready.resolve("Do not speak under the new owner"));
    assert.deepEqual(turns.values.map(({ text }) => text), ["old reply", "late reply"]);
    assert.equal(tts.values.length, 1);
    assert.equal(voice.button.dataset.error, "");
  } finally { await voice.close(); }
});

test("switching off TTS during a live reply retains the text turn and dispatches no synthesis", { timeout: 5000 }, async () => {
  const voice = await pipelineFixture();
  try {
    await voice.toggle();
    await voice.say(0);
    await act(async () => { (await voice.stt.at(0)).complete("keep my text"); await voice.turns.at(0); });
    voice.disableTts();
    await act(async () => voice.turns.values[0]?.ready.resolve("text still succeeds"));
    assert.deepEqual(voice.turns.values.map(({ text }) => text), ["keep my text"]);
    assert.deepEqual(voice.tts.values, []);
    assert.equal(voice.button.dataset.error, "speech.workbench_tts_disabled");
    assert.equal(voice.button.dataset.active, "false");
    assert.deepEqual(voiceOwnership.getSnapshot(), { owner: null, playback: false });
  } finally { await voice.close(); }
});
