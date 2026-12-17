import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { conversationCitationMarkerPrefix, conversationMarkdownCitationRefs, type ConversationCitationProjection } from "../../ai/conversation-markdown.js";
import { interactiveCitationAnchorLimit, interactiveCitationTextDigest, type InteractiveCitation,
  type InteractiveCitationAnchor, type InteractiveCitationRuntime } from "../../platform/interactive-citation-runtime.js";
import type { InteractiveConversationRef, InteractiveTurn } from "../../platform/interactive-conversation-runtime.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "./interactive-transcript.js";

type Candidate = Readonly<{ key: string; text: string; anchor: Omit<InteractiveCitationAnchor, "text_sha256"> }>;
type Source = Readonly<{ url: string; ordinal: number }>;
type ProjectedItem = Readonly<{
  anchor: InteractiveCitationAnchor; text: string; sources: ReadonlyMap<string, Source>;
}>;
type Selection = Readonly<{ scope: InteractiveConversationRef; runtime: InteractiveCitationRuntime; candidates: readonly Candidate[] }>;
type Found = Readonly<{ selection: Selection; items: ReadonlyMap<string, ProjectedItem> }>;
type OpenLink = (verifiedUrl: string) => Promise<void>;

function citationCandidates(rows: readonly InteractiveTranscriptRow[], turns: ReadonlyMap<string, InteractiveTurn>,
  terminalEventIds: WeakMap<InteractiveTurn, string>): Candidate[] {
  const candidates: Candidate[] = [];
  for (const row of rows) {
    if (row.kind !== "message") continue;
    const { message } = row;
    if (message.role !== "assistant" || !message.complete || message.missingStart || message.item_id === undefined ||
        (message.channel !== undefined && message.channel !== "final_answer") || !message.text.includes(conversationCitationMarkerPrefix)) continue;
    const turn = turns.get(interactiveTurnKey(message));
    if (turn?.state !== "completed" || turn.code !== null || turn.workbench_question !== undefined || turn.final_item_id !== message.item_id) continue;
    const terminal_event_id = terminalEventIds.get(turn);
    if (terminal_event_id === undefined) continue;
    const { turn_id, turn_epoch } = turn;
    candidates.push({ key: row.key, text: message.text, anchor: { turn_id, turn_epoch, item_id: message.item_id, terminal_event_id } });
  }
  return candidates.slice(-interactiveCitationAnchorLimit);
}

function projectSources(refs: readonly string[], rows: readonly InteractiveCitation[], anchorIndex: number): ReadonlyMap<string, Source> {
  const urls = new Map(rows.filter((row) => row.anchor === anchorIndex).map((row) => [row.source_ref, row.url]));
  const projected = new Map<string, Source>();
  for (const ref of refs) {
    const url = urls.get(ref);
    if (url !== undefined) projected.set(ref, { url, ordinal: projected.size + 1 });
  }
  return projected;
}

export function useInteractiveCitations(runtime: InteractiveCitationRuntime | undefined, scope: InteractiveConversationRef,
  rows: readonly InteractiveTranscriptRow[], turns: ReadonlyMap<string, InteractiveTurn>, terminalEventIds: WeakMap<InteractiveTurn, string>,
  revision: string, openLink: OpenLink | undefined) {
  const enabled = runtime !== undefined && openLink !== undefined;
  // Live transcript updates do not invalidate a read unless a displayed final anchor or its raw text actually changed.
  const encoded = useMemo(() => enabled ? JSON.stringify(citationCandidates(rows, turns, terminalEventIds)) : "[]",
    [enabled, rows, turns, terminalEventIds]);
  const selection = useMemo<Selection | null>(() => runtime === undefined || encoded === "[]" ? null :
    { scope, runtime, candidates: JSON.parse(encoded) as Candidate[] }, [encoded, runtime, scope, revision]);
  const [found, setFound] = useState<Found | null>(null);
  const displayed = found?.selection === selection ? found : null;
  const committed = useRef<Readonly<{ selection: Selection | null; displayed: Found | null; openLink: OpenLink | undefined }> | null>(null);
  const opening = useRef<Readonly<{ selection: Selection }> | null>(null);
  useLayoutEffect(() => {
    committed.current = { selection, displayed, openLink };
    return () => { committed.current = null; };
  }, [selection, displayed, openLink]);

  useEffect(() => {
    if (selection === null) {
      setFound(null);
      return;
    }
    let cancelled = false;
    async function read(request: Selection) {
      try {
        const marked = request.candidates.flatMap((candidate) => {
          const refs = conversationMarkdownCitationRefs(candidate.text);
          return refs.length === 0 ? [] : [{ ...candidate, refs }];
        });
        if (marked.length === 0) return;
        const anchors = await Promise.all(marked.map(async ({ anchor, text }) =>
          ({ ...anchor, text_sha256: await interactiveCitationTextDigest(text) })));
        if (cancelled || committed.current?.selection !== request) return;
        const response = await request.runtime.list(request.scope, anchors);
        if (cancelled || committed.current?.selection !== request) return;
        const items = new Map<string, ProjectedItem>();
        marked.forEach(({ key, text, refs }, index) => {
          const sources = projectSources(refs, response, index);
          if (sources.size !== 0) items.set(key, { text, anchor: anchors[index]!, sources });
        });
        setFound({ selection: request, items });
      } catch {
        if (!cancelled && committed.current?.selection === request) setFound(null);
      }
    }
    void read(selection);
    return () => { cancelled = true; };
  }, [selection]);

  return useCallback((key: string, rawText: string): ConversationCitationProjection | undefined => {
    const item = displayed?.items.get(key);
    if (selection === null || item?.text !== rawText) return undefined;
    return {
      references: new Map([...item.sources].map(([ref, { ordinal }]) => [ref, ordinal])),
      async open(sourceRef) {
        const expected = item.sources.get(sourceRef);
        if (expected === undefined || committed.current?.selection !== selection || committed.current.displayed?.items.get(key) !== item ||
            opening.current?.selection === selection || document.hidden) return;
        const attempt = { selection };
        opening.current = attempt;
        try {
          let fresh: readonly InteractiveCitation[];
          try { fresh = await selection.runtime.list(selection.scope, [item.anchor]); }
          catch { fresh = []; }
          const current = committed.current;
          if (current?.selection !== selection || current.displayed?.items.get(key) !== item || current.openLink === undefined || document.hidden) return;
          const live = new Map(fresh.filter(({ anchor }) => anchor === 0).map(({ source_ref, url }) => [source_ref, url]));
          const retained = new Map([...item.sources].filter(([ref, { url }]) => live.get(ref) === url));
          if (retained.size !== item.sources.size) setFound((previous) => {
            if (previous?.selection !== selection || previous.items.get(key) !== item) return previous;
            const items = new Map(previous.items);
            if (retained.size === 0) items.delete(key);
            else items.set(key, { ...item, sources: retained });
            return { selection, items };
          });
          if (retained.has(sourceRef)) await current.openLink(expected.url);
        } finally {
          if (opening.current === attempt) opening.current = null;
        }
      },
    };
  }, [displayed, selection]);
}
