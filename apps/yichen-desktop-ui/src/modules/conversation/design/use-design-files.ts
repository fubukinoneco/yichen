import { useCallback, useEffect, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../../platform/conversation-session-runtime.js";
import { validInteractiveTitle } from "../../../platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";
import { type DesignEntry, type DesignFile, type DesignRuntime, type DesignView } from "../../../platform/interactive-design-runtime.js";
import { useDesignConversations } from "./use-design-conversations.js";

type Current = Readonly<{ entry: DesignEntry; file: DesignFile | null }>;
export const designId = (entry: DesignEntry) => entry.session.session.conversation_id;

function entriesById(entries: readonly DesignEntry[]) {
  return [...new Map(entries.map(entry => [designId(entry), entry])).values()];
}

function fileError(cause: unknown, fallback: string) {
  return cause instanceof DesktopRuntimeError && cause.code === "conversation.framework.storage_unavailable"
    ? "无法打开本机设计存储，未能核对稿件。"
    : fallback;
}

export function useDesignFiles(runtime: DesignRuntime, visible: boolean) {
  const [entries, setEntries] = useState<readonly DesignEntry[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [current, setCurrent] = useState<Current | null>(null);
  const [operation, setOperation] = useState<"list" | "create" | "open" | null>(null);
  const [error, setError] = useState("");
  const latest = useRef<Current | null>(null);
  const pending = useRef<{ title: string; mutation: string } | null>(null);
  const lock = useRef(false);
  const reading = useRef(false);
  const selection = useRef(0);
  const active = useRef(false);
  const finished = useRef(false);
  const wantRefresh = useRef(false);
  const pages = useRef(new Map<string, number>());
  const [page, setPage] = useState(0);

  const turnPage = useCallback((number: number) => {
    const file = latest.current?.file;
    if (!file) return;
    const next = Math.max(0, Math.min(file.page_count - 1, number));
    pages.current.set(file.file_id, next);
    setPage(next);
  }, []);

  const apply = useCallback((view: DesignView) => {
    const last = latest.current;
    const file = view.unchanged ? last?.file ?? null : view.file;
    if (file && last?.file?.file_id === file.file_id && file.revision < last.file.revision) {
      throw new Error("stale document");
    }
    const entry = view.entry;
    latest.current = { entry, file };
    setCurrent(latest.current);
    setEntries(old => entriesById([entry, ...old.filter(item => designId(item) !== designId(entry))]));
    if (file !== last?.file) turnPage(file ? pages.current.get(file.file_id) ?? 0 : 0);
    setError("");
  }, [turnPage]);

  // Serialize selection and conditional reads. Batch tool notifications behind the in-flight read.
  const refresh = useCallback(async () => {
    wantRefresh.current = true;
    if (lock.current || reading.current || !active.current || !latest.current) return;
    reading.current = true;
    try {
      while (wantRefresh.current && active.current && !lock.current && latest.current) {
        wantRefresh.current = false;
        const before = selection.current;
        const { entry, file } = latest.current;
        try {
          const view = await runtime.view(entry.session, file ?? undefined);
          if (!finished.current && before === selection.current) apply(view);
        } catch (cause) {
          if (!finished.current && before === selection.current) {
            setError(fileError(cause, "未能刷新稿件，请重试。"));
          }
        }
      }
    } finally {
      reading.current = false;
    }
  }, [apply, runtime]);

  const perform = useCallback(async (kind: NonNullable<typeof operation>, action: () => Promise<void>, failure: string) => {
    if (lock.current) return false;
    lock.current = true;
    selection.current += 1;
    if (reading.current) wantRefresh.current = true;
    setOperation(kind);
    try {
      await action();
      return true;
    } catch (cause) {
      if (!finished.current) setError(fileError(cause, failure));
      return false;
    } finally {
      setOperation(null);
      lock.current = false;
      if (wantRefresh.current && active.current) void refresh();
    }
  }, [refresh]);

  const list = useCallback((more = false) => perform("list", async () => {
    const result = await runtime.list(more ? cursor ?? undefined : undefined);
    if (finished.current) return;
    setCursor(result.next_cursor);
    setEntries(old => more ? entriesById([...old, ...result.entries]) : result.entries);
    const first = result.entries[0];
    if (!latest.current && first) {
      const view = await runtime.view(first.session);
      if (!finished.current) apply(view);
    } else if (!latest.current) setError("");
  }, "暂时无法读取设计列表，请重试。"), [apply, cursor, perform, runtime]);

  const open = useCallback((entry: DesignEntry, fileId?: string) => perform("open", async () => {
    const view = fileId ? await runtime.select(entry.session, fileId) : await runtime.view(entry.session);
    if (!finished.current) apply(view);
  }, "未确认打开结果，请刷新后再继续。"), [apply, perform, runtime]);

  const create = useCallback((name: string) => perform("create", async () => {
    const title = name.trim();
    if (!validInteractiveTitle(title)) throw new Error("invalid title");
    // If the native reply was lost, an explicit retry must reuse the same creation receipt.
    if (pending.current?.title !== title) pending.current = { title, mutation: conversationSessionMutationId() };
    const entry = await runtime.create(title, pending.current.mutation);
    if (finished.current) return;
    if (entry.active_file_id) apply(await runtime.view(entry.session));
    else apply({ entry, file: null, unchanged: false });
    pending.current = null;
  }, "未确认新建结果，请查看文件列表或按原名称重试。"), [apply, perform, runtime]);

  const latestList = useRef(list);
  latestList.current = list;
  useEffect(() => {
    finished.current = false;
    return () => { finished.current = true; };
  }, []);
  useEffect(() => {
    active.current = visible;
    if (visible) {
      if (latest.current) void refresh();
      else void latestList.current();
    }
    return () => { active.current = false; };
  }, [refresh, visible]);

  const chat = useDesignConversations(runtime, current?.entry.session ?? null, visible, refresh);
  return { entries, cursor, current, busy: operation !== null, operation, error, open, list, create, refresh, page, turnPage, chat };
}
