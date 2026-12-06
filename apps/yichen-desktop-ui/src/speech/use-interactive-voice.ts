import { useEffect, useRef, useState } from "react";
import type { InteractiveVoiceRuntime } from "../platform/interactive-voice-runtime.js";
import type { InteractiveConversationRef } from "../platform/interactive-conversation-runtime.js";
import { VoiceRecorder, SeamlessVoiceRecorder } from "./audio-capture.js";
import { ConversationPlaybackQueue } from "./conversation-playback-queue.js";
import { ManualVoiceController, type ManualVoiceStatus } from "./manual-voice-controller.js";
import { voiceOwnership } from "./voice-ownership.js";
import { InteractiveVoiceClient, interactiveSpeechChunks, requireWorkbenchVoice, voiceAbort, voiceCall } from "./interactive-voice-client.js";
import type { VoiceRecording } from "./voice-buffer.js";
import { voiceErrorCode } from "./automatic-voice-controller.js";

type Options = Readonly<{
  runtime?: InteractiveVoiceRuntime; scope: InteractiveConversationRef; ownerEpoch: number;
  active: boolean; canDictate: boolean; canStartLive: boolean;
  append: (text: string) => void;
  exchange: (text: string, signal: AbortSignal) => Promise<string>;
}>;
const idle: ManualVoiceStatus = { phase: "idle", durationMs: 0, code: null };
const maxLiveUtterances = 4;
const maxReadyPartsPerReply = 2;

type LiveRun = { controller: AbortController; group: string; playback: ConversationPlaybackQueue };
type LiveReply = { sequence: number; superseded: boolean };
type AudioPart = Awaited<ReturnType<InteractiveVoiceClient["speak"]>>;
type LiveSynthesis = {
  reply: LiveReply;
  interrupt: LiveReply | null;
  client: InteractiveVoiceClient;
  audio: ReturnType<typeof replyAudio>;
  chunks: string[] | null;
  hasAudio: boolean;
  played?: Promise<void>;
  playbackFailed: boolean;
  settle: (ok: boolean) => void;
};

// There is one producer per buffer. Pause it instead of dropping admitted work
// or retaining a growing chain of waiters on a slow task.
function liveCapacity(limit: number) {
  const tasks = new Set<Promise<void>>();
  let resume: (() => void) | undefined;
  const full = () => tasks.size >= limit;
  return {
    full,
    async wait(signal: AbortSignal) {
      if (!full()) return;
      await voiceCall(signal, () => new Promise<void>((resolve) => {
        if (full()) resume = resolve;
        else resolve();
      }));
    },
    track(task: Promise<void>): Promise<void> {
      const finished = task.finally(() => {
        tasks.delete(finished);
        resume?.();
        resume = undefined;
      });
      tasks.add(finished);
      return finished;
    },
    async idle() { await Promise.all(tasks); },
  };
}

function settled(task: Promise<unknown>): Promise<void> {
  return task.then(() => undefined, () => undefined);
}

// Playback owns one complete reply. Its next chunk can arrive during playback,
// without letting a queued reply slip between chunks after a barge-in.
function replyAudio() {
  const parts: AudioPart[] = [];
  let closed = false;
  let readable: (() => void) | undefined;
  const full = () => !closed && parts.length >= maxReadyPartsPerReply;
  const empty = () => !closed && parts.length === 0;
  return {
    full,
    push(part: AudioPart) {
      if (closed) return;
      parts.push(part);
      readable?.();
      readable = undefined;
    },
    async next(signal: AbortSignal) {
      if (empty()) await voiceCall(signal, () => new Promise<void>((resolve) => {
        if (empty()) readable = resolve;
        else resolve();
      }));
      voiceAbort(signal);
      return parts.shift();
    },
    close(discard = false) {
      closed = true;
      if (discard) parts.length = 0;
      readable?.();
      readable = undefined;
    },
  };
}

export function useInteractiveVoice(options: Options) {
  const latest = useRef(options);
  latest.current = options;
  const [manual, setManual] = useState(idle);
  const [live, setLive] = useState(false);
  const [liveBusy, setLiveBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const controls = useRef<{ toggleManual: () => void; discardManual: () => void; toggleLive: () => void } | null>(null);
  const { project_id, conversation_id } = options.scope;
  const { ownerEpoch } = options;

  useEffect(() => {
    const runtime = options.runtime;
    if (runtime === undefined || !options.active) return;
    let mounted = true;
    const lifetime = new AbortController();
    const scope = { project_id, conversation_id };
    const current = () => mounted && latest.current.active && latest.current.runtime === runtime &&
      latest.current.scope.project_id === project_id && latest.current.scope.conversation_id === conversation_id &&
      latest.current.ownerEpoch === ownerEpoch;
    const readStatus = (signal: AbortSignal) => voiceCall(signal, () => runtime.status(scope));
    const createClient = () => new InteractiveVoiceClient(runtime, scope);
    let manualClient = createClient();
    let manualSend: AbortController | null = null;
    let manualStatus = idle;
    let liveRun: LiveRun | null = null;
    const controller = new ManualVoiceController({
      ownership: voiceOwnership,
      ready: async () => {
        if (!current() || !latest.current.canDictate) return false;
        requireWorkbenchVoice(await readStatus(lifetime.signal));
        return current() && latest.current.canDictate;
      },
      readyToSend: async () => current(),
      recorder: (onProgress, onLimit) => new VoiceRecorder({ onProgress, onLimit }),
      send: async (recording) => {
        const attempt = new AbortController();
        manualSend = attempt;
        try {
          const text = await manualClient.transcribe(recording, attempt.signal);
          voiceAbort(attempt.signal);
          if (current() && text.trim()) latest.current.append(text);
        } finally {
          if (manualSend === attempt) manualSend = null;
        }
      },
      status: (status) => { manualStatus = status; if (current()) setManual(status); },
    });

    function discardManual() {
      manualSend?.abort();
      const client = manualClient;
      manualClient = createClient();
      void client.discard();
      void controller.cancel().catch((cause: unknown) => { if (current()) setError(voiceErrorCode(cause)); });
    }

    function stopLive(run: LiveRun) {
      run.controller.abort();
      run.playback.clear();
    }

    async function run(voice: LiveRun) {
      const { playback, group, controller: { signal } } = voice;
      const utterances = liveCapacity(maxLiveUtterances);
      const running = () => current() && !signal.aborted;
      const check = () => { if (!running()) throw new Error("speech.capture_cancelled"); };
      const requireAvailable = async () => { requireWorkbenchVoice(await readStatus(signal), true); check(); };
      let transcription = Promise.resolve();
      let exchange = Promise.resolve();
      const synthesis: LiveSynthesis[] = [];
      let synthesizing = false;
      let sequence = 0;
      let lastStatus = 0;
      let playing: LiveReply | null = null;

      const report = (reply: LiveReply, code: string | null) => {
        if (!running()) return;
        if (code === "speech.voice_switches_off" || code === "speech.workbench_stt_disabled" ||
            code === "speech.workbench_tts_disabled" || code === "llm.interactive.voice.stt_disabled" ||
            code === "llm.interactive.voice.tts_disabled") {
          setError(code);
          stopLive(voice);
          return;
        }
        if (reply.sequence < lastStatus) return;
        lastStatus = reply.sequence;
        setError(code);
      };

      function finishSynthesis(job: LiveSynthesis, ok: boolean) {
        synthesis.splice(synthesis.indexOf(job), 1);
        job.audio.close();
        job.settle(ok);
      }

      function enqueuePlayback(job: LiveSynthesis, target: LiveReply | null) {
        const { audio, reply } = job;
        job.played = playback.enqueue(async (playSignal) => {
          try {
            while (running() && !playSignal.aborted) {
              const next = await audio.next(playSignal);
              if (next === undefined || !running()) return;
              void synthesize();
              await playInteractiveVoiceAudio(next.bytes, next.mime, playSignal, group, () => { playing = reply; });
            }
          } finally { if (playing === reply) playing = null; }
        }, { key: String(reply.sequence), ...(target === null ? {} : { interruptKey: String(target.sequence) }) })
          .catch((cause: unknown) => { job.playbackFailed = true; report(reply, voiceErrorCode(cause)); })
          .finally(() => { audio.close(true); void synthesize(); });
      }

      // Only one chunk can be in flight. A ready interruption can use the next
      // slot even when the old reply's ready buffer is full.
      async function synthesize() {
        if (synthesizing) return;
        synthesizing = true;
        try {
          while (running()) {
            const head = synthesis[0];
            if (head === undefined) break;
            if (head.hasAudio && head.played === undefined) enqueuePlayback(head, null);
            if (head.playbackFailed || head.chunks?.length === 0) {
              finishSynthesis(head, !head.playbackFailed);
              continue;
            }
            const target = playing;
            const priority = target === null || target.superseded ? undefined : synthesis.find((job) =>
              job.interrupt === target && !job.hasAudio && job.chunks?.length);
            const job = priority ?? head;
            const chunks = job.chunks;
            const next = chunks?.[0];
            if (chunks === null || next === undefined || job.audio.full()) break;
            try {
              await requireAvailable();
              if (job.playbackFailed) continue;
              const chunk = await job.client.speak(next, signal);
              check();
              if (job.playbackFailed) continue;
              chunks.shift();
              job.audio.push(chunk);
              if (!job.hasAudio && playing !== null && playing === job.interrupt && !playing.superseded) {
                // Do not preempt until the first playable chunk is ready, and
                // keep its continuations ahead of unrelated queued replies.
                const interrupted = playing;
                interrupted.superseded = true;
                enqueuePlayback(job, interrupted);
                const stopped = synthesis.find((item) => item.reply === interrupted);
                if (stopped !== undefined) finishSynthesis(stopped, false);
                synthesis.splice(synthesis.indexOf(job), 1);
                synthesis.unshift(job);
              }
              job.hasAudio = true;
            } catch (cause) {
              report(job.reply, voiceErrorCode(cause));
              finishSynthesis(job, false);
            }
          }
        } finally {
          synthesizing = false;
          if (!running()) for (const job of synthesis.slice()) finishSynthesis(job, false);
        }
      }

      function accept(recording: VoiceRecording, interrupt: LiveReply | null) {
        const reply: LiveReply = { sequence: ++sequence, superseded: false };
        const client = createClient();
        const text = transcription.then(async () => {
          check();
          await requireAvailable();
          return client.transcribe(recording, signal);
        }).catch((cause: unknown) => {
          void client.discard();
          report(reply, voiceErrorCode(cause));
          return null;
        });
        transcription = settled(text);

        const answer = exchange.then(async () => {
          const input = await text;
          check();
          if (!input?.trim()) return null;
          try {
            await requireAvailable();
            return await voiceCall(signal, () => latest.current.exchange(input, signal));
          }
          catch (cause) {
            const code = voiceErrorCode(cause);
            if (code === "speech.conversation_busy" || code === "speech.conversation_not_admitted" ||
                code === "speech.conversation_not_completed" || code === "speech.voice_text_invalid") report(reply, code);
            else if (running()) {
              // A later utterance cannot be admitted across an unresolved turn.
              setError(code);
              stopLive(voice);
            }
            return null;
          }
        });
        exchange = settled(answer);

        let settle!: LiveSynthesis["settle"];
        const spoken = new Promise<boolean>((resolve) => { settle = resolve; });
        const job: LiveSynthesis = { reply, interrupt, client, audio: replyAudio(), chunks: null,
          hasAudio: false, playbackFailed: false, settle };
        synthesis.push(job);
        const prepared = answer.then((output) => {
          check();
          if (output === null) finishSynthesis(job, false);
          else job.chunks = interactiveSpeechChunks(output);
        }).catch((cause: unknown) => {
          if (!running()) return;
          report(reply, voiceErrorCode(cause));
          finishSynthesis(job, false);
        }).finally(() => { void synthesize(); });
        utterances.track(prepared.then(() => spoken).then(async (ok) => {
          await job.played;
          if (ok && !job.playbackFailed && !reply.superseded) report(reply, null);
        }).finally(() => { void client.discard(); }));
      }

      try {
        while (running()) {
          if (utterances.full()) {
            setLiveBusy(true);
            await utterances.wait(signal);
            check();
            setLiveBusy(false);
          }
          await requireAvailable();
          let interrupt: LiveReply | null = null;
          const recording = await capture(signal, group, () => { interrupt = playing; });
          check();
          if (recording !== null) accept(recording, interrupt);
        }
      } catch (cause) {
        if (running()) setError(voiceErrorCode(cause));
      } finally {
        stopLive(voice);
        void synthesize();
        await utterances.idle();
        await playback.idle();
        if (liveRun === voice) {
          liveRun = null;
          if (current()) { setLive(false); setLiveBusy(false); }
        }
      }
    }

    controls.current = {
      toggleManual: () => {
        if (!current() || liveRun !== null || (manualStatus.phase === "idle" && !latest.current.canDictate)) return;
        setError(null);
        if (manualStatus.phase === "starting" || manualStatus.phase === "sending") discardManual();
        else void controller.toggle().catch((cause: unknown) => { if (current()) setError(voiceErrorCode(cause)); });
      },
      discardManual: () => { if (current()) { setError(null); discardManual(); } },
      toggleLive: () => {
        if (!current()) return;
        if (liveRun !== null) { stopLive(liveRun); return; }
        if (!latest.current.canStartLive || manualStatus.phase !== "idle") return;
        setManual(idle);
        liveRun = { controller: new AbortController(), group: crypto.randomUUID(), playback: new ConversationPlaybackQueue() };
        setError(null);
        setLive(true);
        void run(liveRun);
      },
    };
    setManual(idle);
    setLive(false);
    setLiveBusy(false);
    setError(null);
    return () => {
      mounted = false;
      lifetime.abort();
      if (liveRun !== null) stopLive(liveRun);
      controls.current = null;
      discardManual();
    };
  }, [options.runtime, project_id, conversation_id, ownerEpoch, options.active]);

  const available = options.runtime !== undefined && options.active;
  const sending = manual.phase === "starting" || manual.phase === "sending";
  const retained = manual.phase === "retained";
  const code = error ?? manual.code;
  return {
    error: available && code !== "speech.recording_limit_reached" ? code : null,
    limitReached: available && code === "speech.recording_limit_reached",
    dictation: !available ? undefined : {
      active: manual.phase === "recording", busy: sending, disabled: live || (manual.phase === "idle" && !options.canDictate),
      ...(sending ? { mode: "cancel" as const } : retained ? { mode: "reconcile" as const } : {}),
      ...(retained ? { discard: () => controls.current?.discardManual() } : {}),
      toggle: () => controls.current?.toggleManual(),
    },
    liveVoice: !available ? undefined : {
      active: live, busy: liveBusy, disabled: !live && (!options.canStartLive || manual.phase !== "idle"),
      toggle: () => controls.current?.toggleLive(),
    },
  };
}

async function capture(signal: AbortSignal, group: string, onSpeechStart: () => void): Promise<VoiceRecording | null> {
  voiceAbort(signal);
  let recorder: SeamlessVoiceRecorder | null = null;
  let cancelCapture: (() => void) | undefined;
  // The ownership callback never releases its own lease while the ownership queue is held.
  const pendingLease = voiceOwnership.acquire("seamless", async () => {
    cancelCapture?.();
    await recorder?.cancel();
  }, true, () => !signal.aborted, group);
  const lease = await voiceCall(signal, () => pendingLease).catch((error: unknown) => {
    void pendingLease.then((granted) => granted.release()).catch(() => undefined);
    throw error;
  });
  try {
    voiceAbort(signal);
    if (!lease.isCurrent()) throw new Error("speech.capture_cancelled");
    let finish!: (recording: VoiceRecording | null, error?: unknown) => void;
    const cancel = () => finish(null, new Error("speech.capture_cancelled"));
    const result = new Promise<VoiceRecording | null>((resolve, reject) => {
      let settled = false;
      finish = (recording, error) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener("abort", cancel);
        if (error !== undefined) reject(error);
        else resolve(recording);
      };
    });
    cancelCapture = cancel;
    recorder = new SeamlessVoiceRecorder({ onSpeechStart, onUtterance: (recording) => finish(recording), onEmpty: () => finish(null),
      onError: (error) => finish(null, error) });
    signal.addEventListener("abort", cancel, { once: true });
    if (signal.aborted) cancel();
    else void recorder.start().catch((error: unknown) => finish(null, error));
    return await result;
  } finally {
    try { await recorder?.cancel(); }
    finally { await lease.release(); }
  }
}

export async function playInteractiveVoiceAudio(bytes: Uint8Array<ArrayBuffer>, mime: string, signal: AbortSignal,
  group?: string, onStart?: () => void): Promise<void> {
  voiceAbort(signal);
  const id = crypto.randomUUID();
  const url = URL.createObjectURL(new Blob([bytes], { type: mime }));
  let audio: HTMLAudioElement | undefined;
  try {
    const element = audio = new Audio(url);
    await voiceCall(signal, () => voiceOwnership.beginPlayback(id, group));
    voiceAbort(signal);
    await new Promise<void>((resolve, reject) => {
      let finished = false;
      const finish = (error?: unknown) => {
        if (finished) return;
        finished = true;
        signal.removeEventListener("abort", cancel);
        element.onended = null;
        element.onerror = null;
        if (error === undefined) resolve(); else reject(error);
      };
      const cancel = () => { element.pause(); finish(new Error("speech.capture_cancelled")); };
      element.onended = () => finish();
      element.onerror = () => finish(new Error("speech.playback_failed"));
      signal.addEventListener("abort", cancel, { once: true });
      if (signal.aborted) cancel();
      else void element.play().then(() => { if (!finished) onStart?.(); }, () => finish(new Error("speech.playback_failed")));
    });
  } finally { audio?.pause(); URL.revokeObjectURL(url); voiceOwnership.endPlayback(id); }
}
