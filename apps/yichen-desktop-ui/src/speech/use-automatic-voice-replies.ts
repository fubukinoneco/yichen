import { useEffect, useRef } from "react";
import type { AiConversationAttachment } from "../ai/ai-floating-state.js";
import { validAttachmentPreview } from "../ai/ai-attachment-preview.js";
import { beichenRuntime } from "../platform/beichen-runtime.js";
import { AutomaticVoiceReplyPlayer, voiceReplyClaims } from "./automatic-voice-replies.js";
import { voiceOwnership } from "./voice-ownership.js";
import { playAudioToEnd } from "./wake-cues.js";

export function useAutomaticVoiceReplies(options: Readonly<{
  identityScope: string; enabled: boolean; attachment?: AiConversationAttachment | null;
  attachments?: readonly Readonly<{ attachment: AiConversationAttachment; interruptPlaybackId?: string }>[];
  duplexGroup?: string;
  consume: (attachmentId: string) => void; failure: () => void;
  success?: () => void;
}>): void {
  const latest = useRef(options);
  latest.current = options;
  const player = useRef<AutomaticVoiceReplyPlayer<AiConversationAttachment, Awaited<ReturnType<typeof beichenRuntime.openAttachmentPreview>>> | null>(null);
  useEffect(() => {
    const runtime = new AutomaticVoiceReplyPlayer({ ownership: voiceOwnership, claims: voiceReplyClaims,
      open: async (attachment: AiConversationAttachment) => {
        const preview = await beichenRuntime.openAttachmentPreview(attachment.attachmentId);
        if (attachment.mediaKind !== "audio" || !validAttachmentPreview(preview, attachment)) {
          await beichenRuntime.releaseAttachmentPreview(preview.preview_id).catch(() => undefined);
          throw new Error("speech.reply_playback_failed");
        }
        return preview;
      },
      release: (preview) => beichenRuntime.releaseAttachmentPreview(preview.preview_id).then(() => undefined),
      play: (preview, signal) => playAudioToEnd(new Audio(preview.url), signal),
      consume: (scope, id) => { if (latest.current.identityScope === scope) latest.current.consume(id); },
      failure: (scope) => { if (latest.current.identityScope === scope) latest.current.failure(); },
      success: (scope) => { if (latest.current.identityScope === scope) latest.current.success?.(); },
    });
    player.current = runtime;
    return () => { if (player.current === runtime) player.current = null; void runtime.dispose(); };
  }, [options.identityScope]);
  useEffect(() => {
    const runtime = player.current;
    if (runtime === null) return;
    if (options.attachments === undefined) {
      runtime.configure(options.identityScope, options.enabled, options.attachment ?? null, { duplexGroup: options.duplexGroup });
      return;
    }
    runtime.configure(options.identityScope, options.enabled, null);
    for (const reply of options.attachments) runtime.configure(options.identityScope, options.enabled, reply.attachment,
      { duplexGroup: options.duplexGroup, interruptPlaybackId: reply.interruptPlaybackId });
  }, [options.identityScope, options.enabled, options.attachment, options.attachments, options.duplexGroup]);
}
