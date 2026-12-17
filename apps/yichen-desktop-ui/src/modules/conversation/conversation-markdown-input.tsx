import { Bold, Code2, Eye, FileCode, Heading2, Italic, List, ListOrdered, Quote, Radical, Strikethrough, Table2, Type } from "lucide-react";
import { type ChangeEvent, type CompositionEvent, type KeyboardEvent as ReactKeyboardEvent, type RefObject, useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { ConversationMarkdown } from "../../ai/conversation-markdown.js";
import { type ConversationMarkdownFormat, editConversationMarkdown } from "./conversation-markdown-edit.js";
import "./conversation-markdown-input.css";

const formats = [
  ["bold", "粗体", Bold], ["italic", "斜体", Italic], ["strike", "删除线", Strikethrough],
  ["heading", "标题", Heading2], ["list", "无序列表", List], ["ordered-list", "有序列表", ListOrdered],
  ["quote", "引用", Quote], ["inline-code", "行内代码", Code2], ["code", "代码块", FileCode],
  ["math", "公式", Radical], ["table", "表格", Table2],
] as const;

type DraftSelection = Readonly<{ input: HTMLTextAreaElement; scope: string; value: string;
  start: number; end: number; direction: "none" | "forward" | "backward" }>;

/** Keep editing and submission in the host's original controlled textarea and draft. */
export function useConversationMarkdownInput({ scopeKey, draft, setDraft, disabled }: Readonly<{
  scopeKey: string;
  draft: string;
  setDraft: (text: string) => void;
  disabled: boolean;
}>) {
  const editor = useRef<HTMLTextAreaElement>(null);
  const composition = useRef<HTMLTextAreaElement | null>(null);
  const selection = useRef<DraftSelection | null>(null);
  const [limitScope, setLimitScope] = useState<string | null>(null);
  const composing = useCallback(() => editor.current !== null && composition.current === editor.current, []);

  useLayoutEffect(() => {
    const pending = selection.current;
    selection.current = null;
    if (pending?.scope === scopeKey && pending.input === editor.current && pending.value === draft) {
      pending.input.setSelectionRange(pending.start, pending.end, pending.direction);
    }
  }, [draft, scopeKey]);

  function apply(format: ConversationMarkdownFormat) {
    const input = editor.current;
    if (disabled || !input || input.disabled || input.readOnly || composing()) return;
    const value = input.value;
    const { selectionStart: start, selectionEnd: end, selectionDirection: direction } = input;
    const edit = editConversationMarkdown(value, start, end, format);
    const next = value.slice(0, edit.start) + edit.replacement + value.slice(edit.end);
    if (input.maxLength >= 0 && next.length > input.maxLength) {
      setLimitScope(scopeKey);
      return;
    }
    setLimitScope(null);
    input.focus({ preventScroll: true });
    if (input.ownerDocument.activeElement !== input) return;
    if (next !== value) {
      input.setSelectionRange(edit.start, edit.end);
      // Chromium's editing command records an ordinary textarea undo step and fires its input event.
      try {
        input.ownerDocument.execCommand(edit.replacement === "" ? "delete" : "insertText", false, edit.replacement);
      } catch { /* The original controlled change path also handles engines without the editing API. */ }
    }
    if (input.value === next) {
      input.setSelectionRange(edit.selectionStart, edit.selectionEnd, direction);
    } else {
      selection.current = { input, scope: scopeKey, value: next, start: edit.selectionStart, end: edit.selectionEnd, direction };
      setDraft(next);
    }
  }

  return {
    scopeKey,
    textarea: {
      ref: editor,
      onChange(event: ChangeEvent<HTMLTextAreaElement>) {
        setLimitScope(null);
        setDraft(event.currentTarget.value);
      },
      onCompositionStart(event: CompositionEvent<HTMLTextAreaElement>) { composition.current = event.currentTarget; },
      onCompositionEnd(event: CompositionEvent<HTMLTextAreaElement>) {
        if (composition.current === event.currentTarget) composition.current = null;
      },
    },
    handleKeyDown(event: ReactKeyboardEvent<HTMLTextAreaElement>): boolean {
      if (event.defaultPrevented || event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229 || composing()) return true;
      if (disabled || !(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return false;
      const key = event.key.toLowerCase();
      if (key !== "b" && key !== "i") return false;
      event.preventDefault();
      if (!event.repeat) apply(key === "b" ? "bold" : "italic");
      return true;
    },
    tools: { disabled, draft, editor, composing, apply, overLimit: limitScope === scopeKey },
  };
}

export function ConversationMarkdownTools({ disabled, draft, editor, composing, apply, overLimit }: Readonly<{
  disabled: boolean;
  draft: string;
  editor: RefObject<HTMLTextAreaElement | null>;
  composing: () => boolean;
  apply: (format: ConversationMarkdownFormat) => void;
  overLimit: boolean;
}>) {
  const panelId = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [preview, setPreview] = useState(false);
  const visible = open && !disabled;
  const popover = typeof HTMLElement !== "undefined" && typeof HTMLElement.prototype.showPopover === "function";

  useEffect(() => { if (disabled) setOpen(false); }, [disabled]);

  useLayoutEffect(() => {
    const element = panel.current;
    const anchor = trigger.current;
    const view = element?.ownerDocument.defaultView;
    if (!visible || !element || !anchor || !view) return;
    const doc = element.ownerDocument;
    const dismissOutside = (event: Event) => {
      const target = event.target;
      if (target instanceof Node && !element.contains(target) && !anchor.contains(target) && editor.current !== target) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || event.keyCode === 229 || composing()) return;
      event.preventDefault();
      if (element.contains(doc.activeElement)) anchor.focus({ preventScroll: true });
      setOpen(false);
    };
    const position = () => {
      const rect = anchor.getBoundingClientRect();
      const input = editor.current?.getBoundingClientRect();
      const top = Math.min(rect.top, input?.top ?? rect.top);
      const bottom = Math.max(rect.bottom, input?.bottom ?? rect.bottom);
      const width = Math.max(0, Math.min(408, view.innerWidth - 16));
      const above = top - 16;
      const below = view.innerHeight - bottom - 16;
      const up = above >= below;
      Object.assign(element.style, {
        width: `${width}px`, left: `${Math.max(8, Math.min(rect.left, view.innerWidth - width - 8))}px`,
        top: up ? "auto" : `${bottom + 8}px`, bottom: up ? `${view.innerHeight - top + 8}px` : "auto",
        maxHeight: `${Math.max(0, up ? above : below)}px`,
      });
    };
    position();
    if (popover) element.showPopover();
    element.querySelector("button")?.focus({ preventScroll: true });
    doc.addEventListener("pointerdown", dismissOutside, true);
    doc.addEventListener("focusin", dismissOutside);
    doc.addEventListener("keydown", closeOnEscape);
    doc.addEventListener("scroll", position, true);
    view.addEventListener("resize", position);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(position);
    if (anchor.form) observer?.observe(anchor.form);
    return () => {
      observer?.disconnect();
      doc.removeEventListener("pointerdown", dismissOutside, true);
      doc.removeEventListener("focusin", dismissOutside);
      doc.removeEventListener("keydown", closeOnEscape);
      doc.removeEventListener("scroll", position, true);
      view.removeEventListener("resize", position);
      if (popover && element.matches(":popover-open")) element.hidePopover();
    };
  }, [visible, popover, editor, composing]);

  return <>
    <button type="button" ref={trigger} className="conversation-module__composer-button conversation-markdown-trigger" disabled={disabled}
      title="文字格式" aria-label="文字格式" aria-expanded={visible} aria-controls={visible ? panelId : undefined}
      onMouseDown={(event) => { if (composing()) event.preventDefault(); }}
      onClick={() => { if (!composing()) { setPreview(false); setOpen(!visible); } }}>
      <Type size={16} aria-hidden="true" />
    </button>
    {overLimit && !visible ? <span className="visually-hidden" role="status">超过消息长度上限</span> : null}
    {visible ? <div ref={panel} id={panelId} popover={popover ? "manual" : undefined} data-native-surface-overlay="true"
      className="conversation-markdown-tools" role="region" aria-label="文字格式">
      <div className="conversation-markdown-tools__buttons" role="group" aria-label="Markdown">
        {formats.map(([format, label, Icon]) => <button key={format} type="button" className="conversation-module__composer-button"
          aria-label={label} title={label} onMouseDown={(event) => { if (composing()) event.preventDefault(); }} onClick={() => apply(format)}>
          <Icon size={15} aria-hidden="true" />
        </button>)}
        <button type="button" className="conversation-module__composer-button" aria-label="预览正文" title="预览正文"
          aria-pressed={preview} onMouseDown={(event) => { if (composing()) event.preventDefault(); }}
          onClick={() => { if (!composing()) setPreview(!preview); }}>
          <Eye size={15} aria-hidden="true" />
        </button>
      </div>
      {overLimit ? <div className="conversation-markdown-tools__limit" role="status">超过消息长度上限</div> : null}
      {preview ? <div className="conversation-markdown-tools__preview" role="region" aria-label="正文预览" tabIndex={0}>
        {draft.trim() === "" ? <p>暂无正文</p> : <ConversationMarkdown text={draft} shared={{ complete: true }} />}
      </div> : null}
    </div> : null}
  </>;
}
