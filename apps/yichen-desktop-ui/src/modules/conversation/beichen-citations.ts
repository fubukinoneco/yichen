import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { AiConversationMessage, AiFloatingState } from "../../ai/ai-floating-state.js";
import {
  conversationCitationMarkerPrefix,
  conversationMarkdownCitationRefs,
  type ConversationCitationProjection,
} from "../../ai/conversation-markdown.js";
import {
  beichenCitationTextDigest,
  isNativeBeichenCitationRequestId,
  readNativeBeichenCitations,
  type BeichenCitationRequest,
} from "../../platform/beichen-citation-runtime.js";

type ConversationScope = Pick<BeichenCitationRequest, "workspace_id" | "session_id">;
export type BeichenCitationTarget = Readonly<{
  scope: ConversationScope;
  requestId: string;
  blockIndex: number;
}>;
type Anchor = BeichenCitationTarget & Readonly<{ text: string }>;
type Source = Readonly<{ url: string; ordinal: number }>;
type Projection = Readonly<{
  anchor: Anchor;
  request: BeichenCitationRequest;
  sources: ReadonlyMap<string, Source>;
}>;
type OpenLink = (url: string) => Promise<void>;

function subscribeVisibility(notify: () => void) {
  document.addEventListener("visibilitychange", notify);
  return () => document.removeEventListener("visibilitychange", notify);
}
const noVisibilitySubscription = () => () => undefined;
const hidden = () => false;
const visible = () => !document.hidden;

export function useBeichenCitationViewVisible(enabled: boolean): boolean {
  return useSyncExternalStore(enabled ? subscribeVisibility : noVisibilitySubscription, enabled ? visible : hidden, hidden);
}

export function beichenAssistantBlockText(text: string): string {
  // Tool-turn separators belong to the transcript, not the top of a new bubble.
  return text.replace(/^(?:[ \t]*\r?\n)+/u, "");
}

export function beichenCitationBlocks(messages: readonly AiConversationMessage[],
  activeRequestId: string | null, pendingRequests: AiFloatingState["pendingRequestIds"],
  interactions: AiFloatingState["requestInteractions"], errorRequestId: string | null): ReadonlyMap<AiConversationMessage, number> {
  const excluded = new Set<string>(pendingRequests);
  if (activeRequestId !== null) excluded.add(activeRequestId);
  if (errorRequestId !== null) excluded.add(errorRequestId);
  for (const { requestId } of interactions) excluded.add(requestId);
  const last = new Map<string, Readonly<{ message: AiConversationMessage; index: number; text: string }>>();
  for (const message of messages) {
    if (message.role !== "assistant" || !isNativeBeichenCitationRequestId(message.requestId)) continue;
    if (message.errorCode != null || message.blocks.some((block) => block.kind === "progress" &&
        (block.progress.cancelled === true || (block.progress.kind === "thinking" && block.progress.state !== "completed")))) {
      excluded.add(message.requestId);
    }
    for (let index = message.blocks.length - 1; index >= 0; index--) {
      const block = message.blocks[index];
      if (block?.kind !== "text" || block.text.trim() === "") continue;
      last.set(message.requestId, { message, index, text: block.text });
      break;
    }
  }
  const blocks = new Map<AiConversationMessage, number>();
  for (const { message, index, text } of last.values()) {
    // Earlier text may be a draft even when the same request ultimately finished.
    if (message.nativePublicBody === true && !excluded.has(message.requestId) && text.includes(conversationCitationMarkerPrefix)) {
      blocks.set(message, index);
    }
  }
  return blocks;
}

export function useBeichenMessageCitations(target: BeichenCitationTarget | undefined, text: string | undefined,
  openLink: OpenLink | undefined): ConversationCitationProjection | undefined {
  const scope = target?.scope;
  const requestId = target?.requestId;
  const blockIndex = target?.blockIndex;
  const enabled = openLink !== undefined;
  const anchor = useMemo<Anchor | null>(() => enabled && scope !== undefined && requestId !== undefined &&
    blockIndex !== undefined && text !== undefined ? { scope, requestId, blockIndex, text } : null,
  [enabled, scope, requestId, blockIndex, text]);
  const [found, setFound] = useState<Projection | null>(null);
  const displayed = found?.anchor === anchor ? found : null;
  const current = useRef<Readonly<{ anchor: Anchor | null; displayed: Projection | null; openLink: OpenLink | undefined }> | null>(null);
  const opening = useRef<Projection | null>(null);
  useLayoutEffect(() => {
    current.current = { anchor, displayed, openLink };
    return () => { current.current = null; };
  }, [anchor, displayed, openLink]);

  useEffect(() => {
    setFound(null);
    if (anchor === null) return;
    let cancelled = false;
    const stillCurrent = () => !cancelled && current.current?.anchor === anchor && !document.hidden;
    async function read(selection: Anchor) {
      try {
        const refs = conversationMarkdownCitationRefs(selection.text);
        if (refs.length === 0 || !stillCurrent()) return;
        const request: BeichenCitationRequest = {
          ...selection.scope, request_id: selection.requestId, text_sha256: await beichenCitationTextDigest(selection.text),
        };
        if (!stillCurrent()) return;
        const urls = await readNativeBeichenCitations(request, stillCurrent);
        if (urls === null || !stillCurrent()) return;
        const sources = new Map<string, Source>();
        for (const ref of refs) {
          const url = urls.get(ref);
          if (url !== undefined) sources.set(ref, { url, ordinal: sources.size + 1 });
        }
        if (sources.size > 0) setFound({ anchor: selection, request, sources });
      } catch {
        // A missing or invalid owner receipt leaves the original text untouched.
      }
    }
    void read(anchor);
    return () => { cancelled = true; };
  }, [anchor]);

  return useMemo(() => displayed === null ? undefined : {
    references: new Map([...displayed.sources].map(([ref, { ordinal }]) => [ref, ordinal])),
    async open(sourceRef: string) {
      const expected = displayed.sources.get(sourceRef);
      const stillCurrent = () => current.current?.displayed === displayed && !document.hidden;
      if (expected === undefined || !stillCurrent() || opening.current?.anchor === displayed.anchor) return;
      opening.current = displayed;
      try {
        const fresh = await readNativeBeichenCitations(displayed.request, stillCurrent).catch(() => new Map<string, string>());
        const live = current.current;
        if (fresh === null || live?.displayed !== displayed || live.openLink === undefined || document.hidden) return;
        const retained = new Map([...displayed.sources].filter(([ref, { url }]) => fresh.get(ref) === url));
        if (retained.size !== displayed.sources.size) setFound((previous) => previous !== displayed ? previous :
          retained.size === 0 ? null : { ...displayed, sources: retained });
        if (retained.has(sourceRef)) await live.openLink(expected.url);
      } finally {
        if (opening.current === displayed) opening.current = null;
      }
    },
  }, [displayed]);
}
