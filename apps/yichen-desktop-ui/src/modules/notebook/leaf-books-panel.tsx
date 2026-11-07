import { useState } from "react";
import {
  BookOpen,
  Check,
  FileText,
  Link2,
  LocateFixed,
  Plus,
  Shapes,
  Unlink,
  Undo2,
} from "lucide-react";
import type {
  LabDocument,
  LeafDocument,
  LeafReferenceLocation,
} from "../../tools/document-core/contracts.js";
import {
  leafAnchorState,
  leafReferences,
  surfaceOf,
} from "../../tools/document-core/leaf-annotations.js";

export function LeafBooksPanel({
  document,
  flowId,
  canEdit,
  onNew,
  onReference,
  onOpen,
  onLocate,
  onUnlink,
  onResolve,
  onConvert,
}: {
  document: LabDocument;
  flowId: string;
  canEdit: boolean;
  onNew: () => void;
  onReference: () => void;
  onOpen: (id: string) => void;
  onLocate: (leaf: LeafDocument, reference: LeafReferenceLocation) => void;
  onUnlink: (leafId: string, referenceId: string) => void;
  onResolve: (leafId: string, resolved: boolean) => void;
  onConvert: (noteId: string) => void;
}) {
  const [scope, setScope] = useState<"all" | "current">("all");
  const [confirm, setConfirm] = useState<string | null>(null);
  const books = document.leaves.filter(
    (leaf) =>
      scope === "all" ||
      leaf.id === flowId ||
      leafReferences(leaf).some((ref) => ref.sourceFlowId === flowId),
  );
  return (
    <section className="leaf-books-panel" aria-label="活页本引用">
      <div className="leaf-panel-actions">
        <button
          type="button"
          disabled={!canEdit}
          onMouseDown={(e) => e.preventDefault()}
          onClick={onNew}
        >
          <Plus size={14} />
          新建活页本
        </button>
        <button
          type="button"
          disabled={!canEdit || !document.leaves.length}
          onMouseDown={(e) => e.preventDefault()}
          onClick={onReference}
        >
          <Link2 size={14} />
          引用已有
        </button>
      </div>
      <label className="leaf-panel-scope">
        <span>范围</span>
        <select
          aria-label="活页本显示范围"
          value={scope}
          onChange={(e) => setScope(e.target.value as "all" | "current")}
        >
          <option value="all">全部活页本</option>
          <option value="current">当前页面相关</option>
        </select>
      </label>
      {!books.length && (
        <div className="leaf-panel-empty">
          <BookOpen size={24} />
          <p>暂无活页本</p>
        </div>
      )}
      {books.map((leaf) => {
        const refs = leafReferences(leaf);
        return (
          <article
            key={leaf.id}
            className={`leaf-book-entry${leaf.id === flowId ? " is-current" : ""}${leaf.resolved ? " is-resolved" : ""}`}
          >
            <header>
              <button
                type="button"
                className="leaf-book-open"
                title={`打开活页本 ${leaf.title}`}
                onClick={() => onOpen(leaf.id)}
              >
                {leaf.kind === "canvas" ? (
                  <Shapes size={16} />
                ) : (
                  <FileText size={16} />
                )}
                <strong>{leaf.title}</strong>
              </button>
              <button
                type="button"
                title={leaf.resolved ? "重新打开注释" : "标记注释已解决"}
                aria-label={leaf.resolved ? "重新打开注释" : "标记注释已解决"}
                disabled={!canEdit}
                onClick={() => onResolve(leaf.id, !leaf.resolved)}
              >
                {leaf.resolved ? <Undo2 size={14} /> : <Check size={14} />}
              </button>
            </header>
            <div className="leaf-book-meta">
              <span>{leaf.kind === "canvas" ? "独立画布" : "标准页"}</span>
              <span>
                {refs.length ? `${refs.length} 处引用` : "未被引用，内容保留"}
              </span>
              {leaf.resolved && <span>已解决</span>}
            </div>
            {refs.length > 0 && (
              <details open={leaf.id === flowId}>
                <summary>
                  引用位置 <span>{refs.length}</span>
                </summary>
                <ul>
                  {refs.map((ref) => {
                    const state = leafAnchorState(document, leaf, ref),
                      source = surfaceOf(document, ref.sourceFlowId);
                    const quote =
                      ref.anchor.kind === "text"
                        ? ref.anchor.quote
                        : ref.anchor.kind === "object"
                          ? "对象位置"
                          : "引用标记";
                    return (
                      <li key={ref.id}>
                        <button
                          type="button"
                          className="leaf-reference-location"
                          title={`定位 ${source?.title || "来源不可用"}：${quote}`}
                          disabled={state !== "located"}
                          onClick={() => onLocate(leaf, ref)}
                        >
                          <LocateFixed size={13} />
                          <span>
                            <strong>{source?.title || "来源不可用"}</strong>
                            <small>{quote}</small>
                          </span>
                        </button>
                        <button
                          type="button"
                          title="移除此引用"
                          aria-label={`移除此引用 ${ref.id}`}
                          disabled={!canEdit}
                          onClick={() =>
                            setConfirm(confirm === ref.id ? null : ref.id)
                          }
                        >
                          <Unlink size={13} />
                        </button>
                        {state !== "located" && (
                          <small className="leaf-reference-warning">
                            {state === "missing"
                              ? "位置已失效，活页本仍保留"
                              : "位置不唯一，不猜测定位"}
                          </small>
                        )}
                        {confirm === ref.id && (
                          <div className="leaf-unlink-confirm">
                            <span>只解除此处引用，保留活页本。</span>
                            <button
                              type="button"
                              onClick={() => setConfirm(null)}
                            >
                              取消
                            </button>
                            <button
                              type="button"
                              disabled={!canEdit}
                              onClick={() => {
                                onUnlink(leaf.id, ref.id);
                                setConfirm(null);
                              }}
                            >
                              解除
                            </button>
                          </div>
                        )}
                      </li>
                    );
                  })}
                </ul>
              </details>
            )}
          </article>
        );
      })}
      {(document.notes || [])
        .filter((note) => note.kind === "annotation")
        .map((note) => (
          <article key={note.id} className="leaf-legacy-note">
            <strong>旧注释</strong>
            <p>{note.text}</p>
            <button
              type="button"
              disabled={!canEdit}
              onClick={() => onConvert(note.id)}
            >
              <BookOpen size={14} />
              转换为活页本
            </button>
          </article>
        ))}
    </section>
  );
}
