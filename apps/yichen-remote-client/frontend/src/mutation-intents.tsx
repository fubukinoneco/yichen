import { useCallback, useSyncExternalStore } from "react";
import { RefreshCw, X } from "lucide-react";
import { errorText } from "./native.js";
import type { MutationCategory, SessionMutationIntents } from "./session-mutations.js";

export function useMutationSnapshot(owner: SessionMutationIntents, scope: string) {
  return useSyncExternalStore(useCallback((listener) => owner.subscribe(scope, listener), [owner, scope]),
    useCallback(() => owner.snapshot(scope), [owner, scope]), useCallback(() => owner.snapshot(scope), [owner, scope]));
}

export function MutationIntents({ owner, scope, category, restoreDraft }: {
  owner: SessionMutationIntents; scope: string; category: MutationCategory; restoreDraft?: (id: number) => void;
}) {
  const snapshot = useMutationSnapshot(owner, scope);
  return <section className="mutation-intents" aria-label="当前操作状态">
    {snapshot.items.filter((item) => item.category === category).map((item) => <div className="mutation-item" key={item.id}>
      <p>{item.label}</p>
      <span role={item.status === "sending" ? "status" : undefined}>{item.status === "sending" ? "正在确认" : item.status === "unknown" ? "状态待确认。可查看服务器历史，或重试原操作。" : errorText(item.error)}</span>
      {item.status !== "sending" && <div className="command-row">
        {item.status !== "conflict" && <button type="button" onClick={() => owner.retry(scope, item.id)}><RefreshCw size={15} />重试原操作</button>}
        {restoreDraft && item.status === "failed" && <button type="button" onClick={() => restoreDraft(item.id)}>还原草稿</button>}
        {!(restoreDraft && item.status === "unknown") &&
          <button type="button" title="只移除本地待办，不撤回服务器内容" onClick={() => owner.dismiss(scope, item.id)}><X size={15} />移除待办</button>}
      </div>}
    </div>)}
  </section>;
}
