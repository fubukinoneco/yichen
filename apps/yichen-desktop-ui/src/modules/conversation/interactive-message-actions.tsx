import { Check, Copy, GitBranchPlus, LoaderCircle, Square, Volume2 } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import type { InteractiveConversationRef } from "../../platform/interactive-conversation-runtime.js";
import type { InteractiveVoiceRuntime } from "../../platform/interactive-voice-runtime.js";
import { voiceErrorCode } from "../../speech/automatic-voice-controller.js";
import { InteractiveVoiceClient, interactiveSpeechChunks, voiceAbort, voiceCall } from "../../speech/interactive-voice-client.js";
import { playInteractiveVoiceAudio } from "../../speech/use-interactive-voice.js";
import { voiceOwnership } from "../../speech/voice-ownership.js";
import { workbenchVoiceError } from "../../speech/workbench-voice-status-text.js";
import "./interactive-message-actions.css";

export type InteractiveReadAloudAction = Readonly<{
  active: boolean;
  toggle: () => void;
  disabledReason?: string;
  error?: string;
}>;
export type InteractiveBranchAction = Readonly<{
  pending: boolean;
  create: () => void;
  disabledReason?: string;
}>;

export function InteractiveMessageActions({ text, readAloud, branch, children }: Readonly<{
  text: string; readAloud?: InteractiveReadAloudAction | undefined; branch?: InteractiveBranchAction | undefined; children?: ReactNode;
}>) {
  const [copyResult, setCopyResult] = useState<"copied" | "failed" | null>(null);
  useEffect(() => {
    if (copyResult !== "copied") return;
    const timeout = window.setTimeout(() => setCopyResult(null), 1_600);
    return () => window.clearTimeout(timeout);
  }, [copyResult]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setCopyResult("copied");
    } catch {
      setCopyResult("failed");
    }
  }

  const copyLabel = readAloud === undefined && branch === undefined ? "复制消息" : "复制总结";
  const copyDisabled = text.length === 0;
  const voiceLabel = readAloud?.active ? "停止朗读总结" : "朗读总结";
  const branchLabel = branch?.pending ? "正在创建分支" : "从这里创建分支";
  return <div className="interactive-message__actions" role="group" aria-label="消息操作">
    <button type="button" aria-label={copyLabel} disabled={copyDisabled} onClick={() => { void copy(); }}
      title={copyDisabled ? "这条消息没有可复制的文本" : copyResult === "copied" ? "已复制" : copyLabel}>
      {copyResult === "copied" ? <Check size={15} aria-hidden="true" /> : <Copy size={15} aria-hidden="true" />}
    </button>
    {readAloud === undefined ? null : <button type="button" aria-label={voiceLabel}
      aria-disabled={readAloud.disabledReason !== undefined} data-active={readAloud.active} title={readAloud.disabledReason ?? voiceLabel}
      onClick={readAloud.disabledReason === undefined ? readAloud.toggle : undefined}>
      {readAloud.active ? <Square size={15} aria-hidden="true" /> : <Volume2 size={15} aria-hidden="true" />}
    </button>}
    {branch === undefined ? null : <button type="button" aria-label={branchLabel}
      aria-busy={branch.pending} aria-disabled={branch.pending || branch.disabledReason !== undefined}
      title={branch.disabledReason ?? branchLabel} onClick={branch.pending || branch.disabledReason !== undefined ? undefined : branch.create}>
      {branch.pending ? <LoaderCircle size={15} className="spin" aria-hidden="true" /> : <GitBranchPlus size={15} aria-hidden="true" />}
    </button>}
    {children}
    <span className="visually-hidden" role="status">{copyResult === "copied" ? "已复制" : ""}</span>
    {copyResult === "failed" ? <span className="interactive-message__action-error" role="alert">无法写入剪贴板。</span> : null}
    {readAloud?.error === undefined ? null : <span className="interactive-message__action-error" role="alert">{readAloud.error}</span>}
  </div>;
}

type VoiceOptions = Readonly<{
  runtime?: InteractiveVoiceRuntime | undefined;
  scope: InteractiveConversationRef;
  ownerEpoch: number;
  active: boolean;
  blocked?: boolean;
}>;
type Reading = { key: string; controller: AbortController; done: Promise<void> };

export function useInteractiveSummaryVoice({ runtime, scope, ownerEpoch, active, blocked }: VoiceOptions) {
  const { project_id, conversation_id } = scope;
  const [reading, setReading] = useState<Reading | null>(null);
  const [failure, setFailure] = useState<Readonly<{ key: string; error: string }> | null>(null);
  const current = useRef<Reading | null>(null);

  useEffect(() => {
    setReading(null);
    setFailure(null);
    return () => { current.current?.controller.abort(); current.current = null; };
  }, [runtime, project_id, conversation_id, ownerEpoch, active, blocked]);

  const disabledReason = runtime === undefined ? "当前视图不支持语音合成。"
    : !active ? "当前会话不可朗读。" : blocked ? "请先结束当前语音操作。" : undefined;

  function toggle(key: string, text: string) {
    if (runtime === undefined || disabledReason !== undefined) return;
    const before = current.current;
    if (before !== null) {
      before.controller.abort();
      current.current = null;
      setReading(null);
      if (before.key === key) return;
    }
    const run: Reading = { key, controller: new AbortController(), done: Promise.resolve() };
    current.current = run;
    setReading(run);
    setFailure(null);
    run.done = (async () => {
      const { signal } = run.controller;
      const target = { project_id, conversation_id };
      const client = new InteractiveVoiceClient(runtime, target);
      function requireIdlePlayback() {
        const ownership = voiceOwnership.getSnapshot();
        if (ownership.owner !== null || ownership.playback) throw new Error("speech.playback_active");
      }
      try {
        // Cancellation settles promptly, but the old clip still needs to release playback ownership.
        await before?.done;
        voiceAbort(signal);
        requireIdlePlayback();
        const status = await voiceCall(signal, () => runtime.status(target));
        if (!status.tts_enabled) throw new Error("speech.workbench_tts_disabled");
        if (!status.tts_available) throw new Error("speech.workbench_tts_unavailable");
        for (const chunk of interactiveSpeechChunks(text)) {
          requireIdlePlayback();
          const { bytes, mime } = await client.speak(chunk, signal);
          voiceAbort(signal);
          requireIdlePlayback();
          await playInteractiveVoiceAudio(bytes, mime, signal);
        }
      } catch (cause) {
        if (current.current === run && !signal.aborted) {
          const code = voiceErrorCode(cause);
          setFailure({ key, error: code === "speech.playback_active" ? "请先结束当前语音操作。" : workbenchVoiceError(code) });
        }
      } finally {
        void client.discard();
        if (current.current === run) { current.current = null; setReading(null); }
      }
    })();
  }

  return {
    forMessage(key: string, text: string): InteractiveReadAloudAction {
      return { active: reading?.key === key, toggle: () => toggle(key, text),
        ...(disabledReason === undefined ? {} : { disabledReason }),
        ...(failure?.key === key ? { error: failure.error } : {}) };
    },
  };
}
