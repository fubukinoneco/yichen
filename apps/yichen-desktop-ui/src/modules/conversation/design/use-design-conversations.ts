import { useLayoutEffect, useMemo, useRef, useSyncExternalStore } from "react";
import { validInteractiveTitle, type InteractiveSession } from "../../../platform/interactive-conversation-runtime.js";
import { conversationSessionMutationId } from "../../../platform/conversation-session-runtime.js";
import { type DesignRuntime } from "../../../platform/interactive-design-runtime.js";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";

type State = Readonly<{
  open: boolean;
  session: InteractiveSession | null;
  sessions: readonly InteractiveSession[] | null;
  surfaceRevision: number;
  operation: "listing" | "opening" | "creating" | null;
  pendingTitle: string | null;
  error: string | null;
}>;

function conversationDirectory(runtime: DesignRuntime, anchor: InteractiveSession | null) {
  let state: State = { open: false, session: anchor, sessions: null, surfaceRevision: 0,
    operation: null, pendingTitle: null, error: null };
  let pending: { title: string; id: string } | null = null;
  const listeners = new Set<() => void>();

  const update = (change: Partial<State>) => {
    state = { ...state, ...change };
    for (const listener of listeners) listener();
  };
  function showSession(session: InteractiveSession) {
    update({ session, open: false, surfaceRevision: state.surfaceRevision + 1, error: null });
  }

  async function read() {
    if (anchor === null || !state.open || state.operation !== null) return;
    update({ operation: "listing", error: null });
    try {
      update({ sessions: await runtime.listConversations(anchor) });
    } catch (cause) {
      const denied = cause instanceof DesktopRuntimeError && (cause.code === "conversation.framework.session_denied" ||
        cause.code === "conversation.framework.actor_denied");
      update({ ...(denied ? { sessions: null } : {}), error: "暂时无法读取这份课件的对话。" });
    } finally {
      update({ operation: null });
    }
  }

  return {
    current: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    show() {
      if (anchor === null || state.open || state.operation !== null) return false;
      update({ open: true, surfaceRevision: state.surfaceRevision + 1 });
      void read();
      return true;
    },
    read,
    async select(conversation: InteractiveSession) {
      if (anchor === null || !state.open || state.operation !== null) return false;
      update({ operation: "opening", error: null });
      try {
        showSession(await runtime.openConversation(anchor, conversation));
        return true;
      } catch {
        update({ error: "暂时无法打开这段对话，课件未切换。" });
        return false;
      } finally {
        update({ operation: null });
      }
    },
    async create(name: string) {
      const title = name.trim();
      if (anchor === null || !state.open || state.operation !== null || !validInteractiveTitle(title) ||
          (pending !== null && pending.title !== title)) return false;
      // Only an explicit retry reuses the original mutation ID; a title-only list match is not a receipt.
      const request = pending ?? { title, id: conversationSessionMutationId() };
      pending = request;
      update({ operation: "creating", error: null });
      try {
        const session = await runtime.createConversation(anchor, title, request.id);
        const existing = state.sessions ?? [anchor];
        const sessions = [existing[0] ?? anchor, session,
          ...existing.slice(1).filter((item) => item.session.conversation_id !== session.session.conversation_id)];
        pending = null;
        update({ pendingTitle: null, sessions });
        showSession(session);
        return true;
      } catch (cause) {
        const code = cause instanceof DesktopRuntimeError ? cause.code : null;
        const limit = code === "conversation.framework.design_session_limit";
        const denied = code === "conversation.framework.session_denied" || code === "conversation.framework.actor_denied" ||
          code === "conversation.framework.request_invalid" || code === "conversation.framework.mutation_conflict";
        if (limit || denied) pending = null;
        update({ pendingTitle: pending?.title ?? null, error: limit ? "这份课件的对话数量已达上限。"
          : denied ? "这次新建对话未被接纳。" : "新建结果尚未确认，请核对原请求。" });
        return false;
      } finally {
        update({ operation: null });
      }
    },
  };
}

export function useDesignConversations(runtime: DesignRuntime, anchor: InteractiveSession | null, visible: boolean, refreshDocument: () => Promise<void>) {
  const key = anchor === null ? null : JSON.stringify([anchor.session.source_workspace_id, anchor.project_id,
    anchor.session.conversation_id, anchor.owner_epoch]);
  const stores = useMemo(() => new Map<string | null, ReturnType<typeof conversationDirectory>>(), [runtime]);
  let bound = stores.get(key);
  if (bound === undefined) {
    // Keep a course's selected conversation and any unknown creation when opening another file or course.
    bound = conversationDirectory(runtime, anchor);
    stores.set(key, bound);
  }
  const store = bound;
  const state = useSyncExternalStore(store.subscribe, store.current, store.current);
  const live = useRef<typeof store | null>(null);
  useLayoutEffect(() => {
    live.current = visible ? store : null;
    if (visible && store.current().open) void store.read();
    return () => { live.current = null; };
  }, [store, visible]);
  const session = state.session?.session.conversation_id === anchor?.session.conversation_id ? anchor : state.session;
  return {
    ...state, session,
    show: () => { if (live.current === store && store.show()) void refreshDocument(); },
    refresh: () => { if (live.current === store) { void store.read(); void refreshDocument(); } },
    async select(conversation: InteractiveSession) {
      if (live.current === store && await store.select(conversation) && live.current === store) void refreshDocument();
    },
    async create(title: string) {
      if (live.current === store && await store.create(title) && live.current === store) void refreshDocument();
    },
  };
}

export type DesignConversationDirectory = ReturnType<typeof useDesignConversations>;
