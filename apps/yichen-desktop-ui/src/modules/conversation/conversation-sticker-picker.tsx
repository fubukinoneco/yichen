import {
  Check,
  ChevronLeft,
  ChevronRight,
  FileImage,
  ImagePlus,
  LoaderCircle,
  Pencil,
  RefreshCw,
  Search,
  Settings2,
  Smile,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { validAttachmentPreview } from "../../ai/ai-attachment-preview.js";
import {
  conversationStickerRuntime,
  normalizeConversationStickerTags,
  type ConversationStickerItem,
  type ConversationStickerPreview,
  type ConversationStickerRuntimePort,
  type ConversationStickerStage,
} from "../../platform/conversation-sticker-runtime.js";
import "./conversation-sticker-picker.css";

const PAGE_SIZE = 30;
type TagEditor = Readonly<{ id: string | null; text: string; initialText: string }>;

type ConversationStickerPickerProps = Readonly<{
  scopeKey: string;
  disabled?: boolean;
  onSelect: (
    selection: ConversationStickerStage,
  ) => Promise<boolean | void> | void;
  runtime?: ConversationStickerRuntimePort;
  triggerClassName?: string;
  disabledTitle?: string;
}>;
type ConversationStickerManagerProps = Readonly<{
  scopeKey: string;
  runtime?: Omit<ConversationStickerRuntimePort, "stage">;
}>;

export function ConversationStickerPicker(
  props: ConversationStickerPickerProps,
) {
  return <ConversationStickerLibrary {...props} mode="picker" />;
}

export function ConversationStickerManager(
  props: ConversationStickerManagerProps,
) {
  return <ConversationStickerLibrary {...props} mode="manage" />;
}

function ConversationStickerLibrary(
  props:
    | (ConversationStickerPickerProps & Readonly<{ mode: "picker" }>)
    | (ConversationStickerManagerProps & Readonly<{ mode: "manage" }>),
) {
  const { scopeKey, runtime = conversationStickerRuntime } = props;
  const embedded = props.mode === "manage";
  const disabled = props.mode === "picker" && (props.disabled ?? false);
  const disabledTitle =
    props.mode === "picker"
      ? (props.disabledTitle ?? "当前对话暂不能发送表情包")
      : "";
  const panelId = useId();
  const [open, setOpen] = useState(embedded);
  const [query, setQuery] = useState("");
  const [offset, setOffset] = useState(0);
  const [items, setItems] = useState<readonly ConversationStickerItem[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(embedded);
  const [busy, setBusy] = useState(false);
  const [managing, setManaging] = useState(embedded);
  const [editor, setEditor] = useState<TagEditor | null>(null);
  const editing = editor !== null;
  const [deleteId, setDeleteId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [position, setPosition] = useState({
    left: 8,
    top: 8,
    width: 344,
    maxHeight: 420,
  });
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const tagsInput = useRef<HTMLTextAreaElement>(null);
  const mounted = useRef(false);
  const busyRef = useRef(false);
  const current = useRef({ scopeKey, disabled, open });
  current.current = { scopeKey, disabled, open };

  const close = useCallback(() => {
    if (busyRef.current) return;
    current.current.open = false;
    setOpen(false);
    setEditor(null);
    setDeleteId(null);
    trigger.current?.focus();
  }, []);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  useEffect(() => {
    if (current.current.scopeKey !== scopeKey) return;
    setOpen(embedded);
    setEditor(null);
    setDeleteId(null);
    setError(null);
  }, [scopeKey, embedded]);
  useEffect(() => {
    if (!open || embedded) return;
    search.current?.focus();
    const reposition = () => {
      const rect = trigger.current?.getBoundingClientRect();
      const width = Math.max(0, Math.min(344, window.innerWidth - 16));
      const height = Math.max(0, Math.min(420, window.innerHeight - 16));
      setPosition({
        left: Math.max(
          8,
          Math.min(rect?.left ?? 8, window.innerWidth - width - 8),
        ),
        top: Math.max(8, (rect?.top ?? height + 8) - height - 8),
        width,
        maxHeight: height,
      });
    };
    const dismiss = (event: PointerEvent) => {
      if (
        event.target instanceof Node &&
        !panel.current?.contains(event.target) &&
        !trigger.current?.contains(event.target)
      )
        close();
    };
    reposition();
    window.addEventListener("resize", reposition);
    document.addEventListener("pointerdown", dismiss);
    return () => {
      window.removeEventListener("resize", reposition);
      document.removeEventListener("pointerdown", dismiss);
    };
  }, [open, close, embedded]);
  useEffect(() => {
    if (editing) tagsInput.current?.focus();
  }, [editing]);

  useEffect(() => {
    if (!open) return;
    let disposed = false;
    setLoading(true);
    setError(null);
    const timer = globalThis.setTimeout(() => {
      void runtime
        .query(query.trim(), offset)
        .then((result) => {
          if (disposed) return;
          if (offset > 0 && result.items.length === 0) {
            setOffset(0);
            return;
          }
          setItems(result.items);
          setTotal(result.total);
        })
        .catch(() => {
          if (!disposed) {
            setItems([]);
            setError("表情库暂不可用，请重试。");
          }
        })
        .finally(() => {
          if (!disposed) setLoading(false);
        });
    }, 180);
    return () => {
      disposed = true;
      globalThis.clearTimeout(timer);
    };
  }, [open, query, offset, runtime, attempt]);

  async function perform(operation: () => Promise<void>, failure: string) {
    if (busyRef.current) return;
    const selectedScope = scopeKey;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      await operation();
    } catch {
      if (mounted.current && current.current.scopeKey === selectedScope)
        setError(failure);
    } finally {
      busyRef.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  function select(item: ConversationStickerItem) {
    if (props.mode !== "picker" || disabled || item.small === null) return;
    const selectedScope = scopeKey;
    const pickerRuntime = props.runtime ?? conversationStickerRuntime;
    const onSelect = props.onSelect;
    void perform(async () => {
      const staged = await pickerRuntime.stage(item.id);
      if (
        !mounted.current ||
        !current.current.open ||
        current.current.disabled ||
        current.current.scopeKey !== selectedScope
      )
        return;
      const accepted = await onSelect(staged);
      if (accepted === false) throw new Error("Sticker was not accepted");
      if (mounted.current && current.current.scopeKey === selectedScope) {
        setOpen(false);
        trigger.current?.focus();
      }
    }, "表情未能发送，请检查当前会话。");
  }

  function saveTags() {
    if (editor === null) return;
    let tags: string[];
    try {
      tags = normalizeConversationStickerTags(
        editor.text.split(/\r?\n/u).filter((tag) => tag.trim() !== ""),
      );
    } catch {
      setError("请填写 1 至 64 个含义标签，每项不超过 32 个字符。");
      return;
    }
    const selectedScope = scopeKey;
    void perform(
      async () => {
        const result =
          editor.id === null
            ? await runtime.import(tags)
            : await runtime.update(editor.id, tags);
        if (
          result === null ||
          !mounted.current ||
          current.current.scopeKey !== selectedScope
        )
          return;
        setEditor(null);
        setOffset(0);
        setAttempt((value) => value + 1);
      },
      editor.id === null
        ? "导入失败，标签已保留，请重试。"
        : "标签未保存，请重试。",
    );
  }

  function editItem(item: ConversationStickerItem) {
    const text = item.tags.join("\n");
    setEditor({ id: item.id, text, initialText: text });
    setError(null);
  }

  const panelContent = (
    <div
      ref={panel}
      id={panelId}
      className={`conversation-sticker-picker${embedded ? " conversation-sticker-picker--manager settings-group" : ""}`}
      role={embedded ? "region" : "dialog"}
      aria-label={embedded ? "对话用表情库" : "表情包"}
      data-settings-dirty={embedded ? editor !== null && editor.text !== editor.initialText : undefined}
      data-settings-pending={embedded ? busy : undefined}
      style={embedded ? undefined : position}
      onPointerDown={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        if (!embedded && event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          close();
        }
        if (event.key === "Enter") {
          event.stopPropagation();
          if (event.target === search.current) event.preventDefault();
        }
      }}
    >
      <header className={embedded ? "settings-group-head" : undefined}>
        {embedded ? <h3>普通对话表情</h3> : <strong>表情包</strong>}
        <button
          type="button"
          aria-label="导入表情包"
          title="导入表情包"
          disabled={busy || embedded && editing}
          className={embedded ? "settings-icon-button" : undefined}
          onClick={() => {
            setEditor({ id: null, text: "", initialText: "" });
            setDeleteId(null);
            setError(null);
          }}
        >
          <ImagePlus size={17} aria-hidden="true" />
        </button>
        {embedded ? null : (
          <button
            type="button"
            aria-label="管理表情包"
            title="管理表情包"
            aria-pressed={managing}
            disabled={busy}
            onClick={() => {
              setManaging((value) => !value);
              setEditor(null);
              setDeleteId(null);
            }}
          >
            <Settings2 size={17} aria-hidden="true" />
          </button>
        )}
        {embedded ? null : (
          <button
            type="button"
            aria-label="关闭表情包"
            title="关闭"
            disabled={busy}
            onClick={close}
          >
            <X size={17} aria-hidden="true" />
          </button>
        )}
      </header>
      {editor === null ? (
        <>
          <label className="conversation-sticker-picker__search">
            <Search size={15} aria-hidden="true" />
            <input
              ref={search}
              type="search"
              aria-label="搜索含义标签"
              placeholder="搜索含义标签"
              maxLength={128}
              value={query}
              disabled={busy}
              onChange={(event) => {
                setQuery(event.currentTarget.value);
                setOffset(0);
              }}
            />
          </label>
          {loading ? (
            <div className="conversation-sticker-picker__state" role="status">
              <LoaderCircle size={18} aria-hidden="true" />
              <span>正在读取</span>
            </div>
          ) : (
            <ul className="conversation-sticker-picker__items">
              {items.map((item) => (
                <li className="conversation-sticker-picker__item" key={item.id}>
                  <button
                    type="button"
                    className="conversation-sticker-picker__send"
                    title={
                      item.small === null
                        ? (item.small_error ?? "小图不可用")
                        : disabled
                          ? disabledTitle
                          : item.tags.join("；")
                    }
                    aria-label={`${managing ? "编辑标签" : "发送表情包"}：${item.tags.join("；")}`}
                    disabled={
                      busy || (!managing && (disabled || item.small === null))
                    }
                    onClick={() => managing ? editItem(item) : select(item)}
                  >
                    <StickerThumbnail item={item} runtime={runtime} />
                    <span className="conversation-sticker-picker__tags">
                      {item.tags.join("；")}
                    </span>
                  </button>
                  {item.small === null ? (
                    <span className="conversation-sticker-picker__small-error">
                      {item.small_error ?? "小图不可用"}
                    </span>
                  ) : null}
                  {managing ? (
                    <div className="conversation-sticker-picker__item-actions">
                      {deleteId === item.id ? (
                        <>
                          <span>删除？</span>
                          <button
                            type="button"
                            title="确认删除表情包"
                            aria-label={`确认删除：${item.tags.join("；")}`}
                            disabled={busy}
                            onClick={() =>
                              void perform(async () => {
                                await runtime.delete(item.id);
                                if (!mounted.current) return;
                                setDeleteId(null);
                                setAttempt((value) => value + 1);
                              }, "删除失败，请重试。")
                            }
                          >
                            <Check size={15} aria-hidden="true" />
                          </button>
                          <button
                            type="button"
                            title="取消删除"
                            aria-label="取消删除"
                            disabled={busy}
                            onClick={() => setDeleteId(null)}
                          >
                            <X size={15} aria-hidden="true" />
                          </button>
                        </>
                      ) : (
                        <>
                          {embedded ? null : <button
                            type="button"
                            title="编辑含义标签"
                            aria-label={`编辑标签：${item.tags.join("；")}`}
                            disabled={busy}
                            onClick={() => editItem(item)}
                          >
                            <Pencil size={15} aria-hidden="true" />
                          </button>}
                          <button
                            type="button"
                            title="删除表情包"
                            aria-label={`删除：${item.tags.join("；")}`}
                            disabled={busy}
                            onClick={() => setDeleteId(item.id)}
                          >
                            <Trash2 size={15} aria-hidden="true" />
                          </button>
                        </>
                      )}
                    </div>
                  ) : null}
                </li>
              ))}
            </ul>
          )}
          {!loading && items.length === 0 && error === null ? (
            <p className="conversation-sticker-picker__state">
              {query.trim() === "" ? "暂无表情包" : "暂无匹配表情包"}
            </p>
          ) : null}
          {total > PAGE_SIZE ? (
            <footer>
              <button
                type="button"
                title="上一页"
                aria-label="上一页表情包"
                disabled={busy || loading || offset === 0}
                onClick={() => setOffset(Math.max(0, offset - PAGE_SIZE))}
              >
                <ChevronLeft size={17} aria-hidden="true" />
              </button>
              <span>
                {Math.floor(offset / PAGE_SIZE) + 1} /{" "}
                {Math.ceil(total / PAGE_SIZE)}
              </span>
              <button
                type="button"
                title="下一页"
                aria-label="下一页表情包"
                disabled={busy || loading || offset + PAGE_SIZE >= total}
                onClick={() => setOffset(offset + PAGE_SIZE)}
              >
                <ChevronRight size={17} aria-hidden="true" />
              </button>
            </footer>
          ) : null}
        </>
      ) : (
        <div className="conversation-sticker-picker__editor">
          <label htmlFor={`${panelId}-tags`}>含义标签</label>
          <textarea
            ref={tagsInput}
            id={`${panelId}-tags`}
            aria-label="含义标签，每行一项"
            rows={6}
            maxLength={8192}
            value={editor.text}
            disabled={busy}
            onChange={(event) =>
              setEditor({ ...editor, text: event.currentTarget.value })
            }
          />
          <div className="conversation-sticker-picker__editor-actions">
            <button
              type="button"
              title={editor.id === null ? "选择图片并导入" : "保存标签"}
              aria-label={editor.id === null ? "选择图片并导入" : "保存标签"}
              disabled={busy}
              onClick={saveTags}
            >
              {busy ? (
                <LoaderCircle size={17} aria-hidden="true" />
              ) : (
                <Check size={17} aria-hidden="true" />
              )}
            </button>
            <button
              type="button"
              title="取消编辑"
              aria-label="取消编辑标签"
              disabled={busy}
              onClick={() => {
                setEditor(null);
                setError(null);
              }}
            >
              <X size={17} aria-hidden="true" />
            </button>
          </div>
        </div>
      )}
      {busy ? (
        <div className="conversation-sticker-picker__state" role="status">
          <LoaderCircle size={16} aria-hidden="true" />
          <span>正在处理</span>
        </div>
      ) : null}
      {error === null ? null : (
        <div className="conversation-sticker-picker__state" role="alert">
          <span>{error}</span>
          <button
            type="button"
            aria-label="重试读取表情库"
            title="重试"
            disabled={busy || loading}
            onClick={() => setAttempt((value) => value + 1)}
          >
            <RefreshCw size={16} aria-hidden="true" />
          </button>
        </div>
      )}
    </div>
  );

  if (props.mode === "manage") return panelContent;
  return (
    <>
      <button
        ref={trigger}
        className={props.triggerClassName}
        type="button"
        aria-label="表情包"
        title="表情包"
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? panelId : undefined}
        disabled={busy}
        onClick={() => {
          if (open) close();
          else {
            setManaging(false);
            setOpen(true);
          }
        }}
      >
        <Smile size={17} aria-hidden="true" />
      </button>
      {open ? createPortal(panelContent, document.body) : null}
    </>
  );
}

function StickerThumbnail({
  item,
  runtime,
}: Readonly<{
  item: ConversationStickerItem;
  runtime: Omit<ConversationStickerRuntimePort, "stage">;
}>) {
  const [preview, setPreview] = useState<ConversationStickerPreview | null>(
    null,
  );
  const lease = useRef<ConversationStickerPreview | null>(null);
  useEffect(() => {
    setPreview(null);
    if (item.small === null) return;
    let disposed = false;
    void runtime
      .preview(item.id)
      .then((result) => {
        if (
          disposed ||
          !validAttachmentPreview(result, {
            mediaKind: "image",
            sizeBytes: item.small!.size_bytes,
          }) ||
          result.mime_type !== item.small!.mime_type
        ) {
          void runtime.release(result).catch(() => undefined);
          return;
        }
        lease.current = result;
        setPreview(result);
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      const opened = lease.current;
      lease.current = null;
      if (opened !== null) void runtime.release(opened).catch(() => undefined);
    };
  }, [item, runtime]);
  return (
    <span className="conversation-sticker-picker__thumbnail">
      {preview === null ? (
        <FileImage size={24} aria-hidden="true" />
      ) : (
        <img
          src={preview.url}
          alt=""
          draggable={false}
          onError={() => {
            const opened = lease.current;
            lease.current = null;
            setPreview(null);
            if (opened !== null)
              void runtime.release(opened).catch(() => undefined);
          }}
        />
      )}
    </span>
  );
}
