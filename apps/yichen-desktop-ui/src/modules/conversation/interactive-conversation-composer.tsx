import { ArrowUp, AudioLines, Check, ChevronUp, Clock3, CornerUpRight, LoaderCircle, Mic, Plus, RefreshCw, ShieldCheck, Square, X } from "lucide-react";
import { type ReactNode, type RefObject, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { permissionModeLabels } from "../../components/settings/llm-workbench/shared.js";
import { clipboardImageFromPaste, listenForConversationFileDrops, type ConversationNativeDrop } from "../../platform/conversation-attachment-ingress.js";
import { INTERACTIVE_ATTACHMENT_LIMIT, type InteractiveAttachmentSelectionSource } from "../../platform/interactive-attachment-runtime.js";
import type { PermissionMode } from "../../platform/workbench-permissions.js";
import { ConversationDraftFiles, type ConversationDraftFile } from "./conversation-file-drafts.js";
import { ConversationMarkdownTools, useConversationMarkdownInput } from "./conversation-markdown-input.js";
import {
  ConversationModelPicker,
  resolveWorkbenchModel,
  type ConversationModelCatalog,
  type ConversationModelChoice,
} from "./conversation-model-picker.js";
import { interactiveMessageTextError } from "./interactive-message-input.js";
import "./conversation-surface.css";
import "./interactive-conversation.css";

export type InteractiveComposerFiles = Readonly<{
  items: readonly ConversationDraftFile[];
  choosing: boolean;
  canChoose?: boolean;
  onChoose: () => void;
  onRemove: (id: string) => void;
  onShortcut?: (source: InteractiveAttachmentSelectionSource) => void;
}>;

export type InteractiveComposerVoice = Readonly<{
  active: boolean; busy: boolean; disabled?: boolean; mode?: "cancel" | "reconcile"; toggle: () => void; discard?: () => void;
}>;
type PermissionControl = Readonly<{ mode: PermissionMode; onChange?: () => void }>;
type FollowupMode = "queue" | "steer";
type FollowupControl = Readonly<{
  canSteer: boolean;
  steerUnavailable?: string;
  queueMode?: "queue" | "start" | "continue";
  canStop: boolean;
  onSelect?: (mode: FollowupMode) => void;
  onStop: () => void;
}>;

const followupModes = [
  { value: "queue", label: "排队", icon: Clock3 },
  { value: "steer", label: "插话", icon: CornerUpRight },
] as const;

export type InteractiveConversationInput = Readonly<{
  text: string;
  modelRef: string | null;
  attachmentIds: readonly string[];
}>;

export function InteractiveConversationComposer({
  value,
  onChange,
  catalog,
  displayOnlyCatalog = null,
  choice,
  onSelectModel,
  contextIndicator,
  modelOptions,
  files,
  filesUnavailableText = "当前会话暂不能添加附件。",
  permission,
  dictation,
  liveVoice,
  sending = false,
  submission = "start",
  continuing = false,
  followup,
  unavailableText,
  onSend,
  autoFocus = false,
  readOnly = false,
  dropTarget,
  shortcutActive = true,
}: Readonly<{
  value: string;
  onChange: (value: string) => void;
  catalog: ConversationModelCatalog | null;
  displayOnlyCatalog?: ConversationModelCatalog | null;
  choice: ConversationModelChoice;
  onSelectModel: (choice: ConversationModelChoice) => void;
  contextIndicator?: ReactNode;
  modelOptions?: ReactNode;
  files?: InteractiveComposerFiles;
  filesUnavailableText?: string;
  permission?: PermissionControl;
  dictation?: InteractiveComposerVoice;
  liveVoice?: InteractiveComposerVoice;
  sending?: boolean;
  submission?: "start" | FollowupMode;
  continuing?: boolean;
  followup?: FollowupControl;
  unavailableText?: string | null;
  onSend?: (input: InteractiveConversationInput) => void;
  autoFocus?: boolean;
  readOnly?: boolean;
  dropTarget?: RefObject<HTMLElement | null>;
  shortcutActive?: boolean;
}>) {
  const statusId = useId();
  const textErrorId = `${statusId}-text-error`;
  const target = resolveWorkbenchModel(choice, catalog);
  const permissionLabel = permission ? permissionModeLabels[permission.mode] : "创建后确认审批模式";
  const steer = submission === "steer";
  const fileCount = files?.items.length ?? 0;
  const actionLabel = steer ? "插话到本轮" : submission === "queue" ? "排队发送" : continuing ? "插话接续本轮" : "发送消息";
  const note = steer && fileCount > 0 ? "附件只能随新一轮发送"
    : onSend === undefined ? unavailableText === undefined ? "工作台对话暂未接入" : unavailableText
      : steer || target !== null ? null
        : choice.kind === "default" ? "没有可用的默认模型" : "所选模型不可用";
  const text = value.trim();
  const textError = interactiveMessageTextError(text);
  const hasDraft = text !== "" || fileCount > 0;
  const voiceBusy = dictation?.active === true || dictation?.busy === true || liveVoice?.active === true || liveVoice?.busy === true;
  const markdownInput = useConversationMarkdownInput({ scopeKey: statusId, draft: value,
    setDraft: (text) => { if (!readOnly) onChange(text); }, disabled: !shortcutActive || readOnly || sending || voiceBusy });
  const attachmentUnavailable = files === undefined || files.canChoose === false || fileCount >= INTERACTIVE_ATTACHMENT_LIMIT ||
    sending || files.choosing || voiceBusy || steer;
  const [shortcutError, setShortcutError] = useState<string | null>(null);
  const composer = useRef<HTMLFormElement>(null);
  function ingestShortcut(source: InteractiveAttachmentSelectionSource) {
    if (!shortcutActive) return;
    if (attachmentUnavailable || files?.onShortcut === undefined) {
      setShortcutError(files === undefined ? filesUnavailableText
        : fileCount >= INTERACTIVE_ATTACHMENT_LIMIT ? `每条消息最多添加 ${INTERACTIVE_ATTACHMENT_LIMIT} 个附件。`
          : "当前会话暂不能添加附件。");
      return;
    }
    setShortcutError(null);
    files.onShortcut(source);
  }
  const acceptDrop = useRef<(event: ConversationNativeDrop) => void>(() => undefined);
  acceptDrop.current = ({ drop_ref, x, y }) => {
    const area = dropTarget?.current ?? composer.current;
    if (document.visibilityState === "hidden" || area === null || !area.contains(document.elementFromPoint(x, y))) return;
    ingestShortcut({ kind: "drop", drop_ref });
  };
  useEffect(() => {
    if (!shortcutActive) return;
    let stopped = false;
    let unlisten: (() => void) | undefined;
    void listenForConversationFileDrops((event) => {
      if (!stopped) acceptDrop.current(event);
    }).then((stop) => { if (stopped) stop(); else unlisten = stop; }).catch(() => undefined);
    return () => { stopped = true; unlisten?.(); };
  }, [shortcutActive]);
  const dictationCancels = dictation?.mode === "cancel";
  const dictationStops = dictation?.active || dictationCancels;
  const dictationLabel = dictationCancels ? "取消语音输入" : dictation?.active ? "停止录音"
    : dictation?.mode === "reconcile" ? "核对语音输入" : "语音输入";
  const blocked = readOnly || onSend === undefined || (!steer && target === null) || sending ||
    files?.choosing === true || steer && fileCount > 0 || !hasDraft || textError !== null || voiceBusy;
  const activeMode = followup === undefined ? undefined : followupModes.find((mode) => mode.value === submission);
  const SendIcon = activeMode?.icon ?? ArrowUp;
  const sendButton = <button type="submit" className={activeMode === undefined
    ? "conversation-module__composer-button conversation-module__send"
    : "conversation-module__composer-button conversation-module__send conversation-interactive-compose__followup-submit"}
    aria-label={actionLabel} title={actionLabel} aria-describedby={textError !== null ? textErrorId : note === null ? undefined : statusId}
    disabled={blocked} aria-busy={sending}>
    {sending ? <LoaderCircle className="spin" size={17} aria-hidden="true" /> : <SendIcon size={17} aria-hidden="true" />}
    {activeMode === undefined ? null : <span>{activeMode.label}</span>}
  </button>;

  return <>
    {note === null ? null : <p id={statusId} role="status"
      className="conversation-interactive-compose__note">{note}</p>}
    {shortcutError === null ? null : <p role="alert" className="conversation-interactive-compose__note">{shortcutError}</p>}
    {textError === null ? null : <p id={textErrorId} role="alert" className="conversation-interactive-compose__note">{textError}</p>}
    <form ref={composer} className="conversation-module__composer conversation-interactive-compose" aria-label="新对话输入"
      data-model-options={modelOptions == null ? undefined : ""}
      onSubmit={(event) => {
        event.preventDefault();
        if (blocked || onSend === undefined) return;
        onSend({ text, modelRef: steer ? null : target?.modelRef ?? null, attachmentIds: files?.items.map((file) => file.id) ?? [] });
      }}>
      {files === undefined || files.items.length === 0 ? null : <ConversationDraftFiles files={files.items}
        disabled={sending || files.choosing || voiceBusy} onRemove={files.onRemove} />}
      <label className="conversation-module__composer-input">
        <span className="visually-hidden">消息内容</span>
        <textarea rows={3} value={value} placeholder="输入消息" autoFocus={autoFocus}
          {...markdownInput.textarea}
          aria-invalid={textError !== null || undefined} aria-describedby={textError === null ? undefined : textErrorId}
          disabled={sending || liveVoice?.active === true} readOnly={readOnly}
          onPaste={(event) => {
            const image = clipboardImageFromPaste(event.nativeEvent);
            if (image === null || !shortcutActive || readOnly) return;
            event.preventDefault();
            ingestShortcut({ kind: "clipboard", image });
          }}
          onKeyDown={(event) => {
            if (markdownInput.handleKeyDown(event) || event.key !== "Enter" || event.shiftKey) return;
            event.preventDefault();
            if (!blocked) event.currentTarget.form?.requestSubmit();
          }} />
      </label>
      <div className="conversation-module__composer-footer">
        <div className="conversation-interactive-compose__controls">
          <ConversationMarkdownTools {...markdownInput.tools} />
          <button type="button" className="conversation-module__composer-button"
            aria-label="添加附件" title={files === undefined ? filesUnavailableText : "添加附件"}
            onClick={() => { setShortcutError(null); files?.onChoose(); }} disabled={attachmentUnavailable}>
            <Plus size={18} aria-hidden="true" />
          </button>
          <button type="button" className="conversation-interactive-compose__permission" aria-label={permission ? `审批模式：${permissionLabel}` : permissionLabel}
            title={permission ? `审批模式：${permissionLabel}` : "新建或选择会话后设置审批模式"}
            disabled={permission?.onChange === undefined || sending} onClick={permission?.onChange}>
            <ShieldCheck size={16} aria-hidden="true" /><span>{permissionLabel}</span>
          </button>
        </div>
        <div className="conversation-module__composer-actions">
          <div className="conversation-interactive-compose__model">
            {contextIndicator == null ? null : <div className="conversation-interactive-compose__context-slot">{contextIndicator}</div>}
            <ConversationModelPicker catalog={catalog ?? displayOnlyCatalog} choice={choice}
              onChange={onSelectModel} disabled={catalog === null || sending || voiceBusy || steer} />
            {modelOptions}
          </div>
          <button type="button" className="conversation-module__composer-button" aria-label={dictationLabel}
            title={dictation === undefined ? "语音输入暂不可用" : dictationLabel} onClick={dictation?.toggle}
            disabled={dictation === undefined || (!dictationStops &&
              (dictation.disabled || dictation.busy || sending || liveVoice?.active === true))}
            aria-pressed={dictation?.active ?? false} aria-busy={dictation?.busy ?? false}>
            {dictationStops ? <Square size={16} aria-hidden="true" /> : dictation?.mode === "reconcile"
              ? <RefreshCw size={16} aria-hidden="true" /> : <Mic size={17} aria-hidden="true" />}
          </button>
          {dictation?.discard === undefined ? null : <button type="button" className="conversation-module__composer-button"
            aria-label="丢弃本次录音" title="丢弃本次录音" onClick={dictation.discard}><X size={16} aria-hidden="true" /></button>}
          {(hasDraft || sending) && !liveVoice?.active ? (
            activeMode === undefined || followup?.onSelect === undefined ? sendButton :
              <FollowupSendGroup mode={activeMode.value} canSteer={followup.canSteer} disabled={sending} onSelect={followup.onSelect}
                queueMode={followup.queueMode ?? "queue"} steerUnavailable={followup.steerUnavailable ?? null}>
                {sendButton}
              </FollowupSendGroup>
          ) : followup !== undefined && !liveVoice?.active ? <button type="button"
            className="conversation-module__composer-button conversation-module__send conversation-interactive-compose__stop"
            aria-label="停止本轮" title="停止本轮" disabled={!followup.canStop} onClick={followup.onStop}>
            <Square size={14} fill="currentColor" aria-hidden="true" />
          </button> : <button type="button" className="conversation-module__composer-button conversation-module__send"
            aria-label={liveVoice?.active ? "结束实时语音" : "实时语音"}
            title={liveVoice === undefined ? "实时语音暂不可用" : liveVoice.active ? "结束实时语音" : "实时语音"}
            disabled={liveVoice === undefined || (!liveVoice.active && (liveVoice.disabled || liveVoice.busy ||
              dictation?.active === true || dictation?.busy === true))}
            aria-pressed={liveVoice?.active ?? false} aria-busy={liveVoice?.busy ?? false} onClick={liveVoice?.toggle}>
            {liveVoice?.active ? <Square size={16} aria-hidden="true" /> : <AudioLines size={18} aria-hidden="true" />}
          </button>}
        </div>
      </div>
    </form>
  </>;
}

function FollowupSendGroup({ children, mode, canSteer, steerUnavailable, queueMode, disabled, onSelect }: Readonly<{
  children: ReactNode;
  mode: FollowupMode;
  canSteer: boolean;
  steerUnavailable: string | null;
  queueMode: "queue" | "start" | "continue";
  disabled: boolean;
  onSelect: (mode: FollowupMode) => void;
}>) {
  const popupId = useId();
  const popup = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const visible = open && !disabled;

  function close(restoreFocus = false) {
    setOpen(false);
    if (restoreFocus) trigger.current?.focus({ preventScroll: true });
  }

  useLayoutEffect(() => {
    if (!visible) return;
    const selected = popup.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"][aria-checked="true"]:not(:disabled)')
      ?? popup.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"]:not(:disabled)');
    selected?.focus({ preventScroll: true });
  }, [visible]);

  useEffect(() => {
    if (!visible || popup.current === null) return;
    const element = popup.current;
    const dismiss = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!element.contains(target) && !trigger.current?.contains(target)) setOpen(false);
    };
    element.ownerDocument.addEventListener("pointerdown", dismiss);
    return () => element.ownerDocument.removeEventListener("pointerdown", dismiss);
  }, [visible]);

  useEffect(() => { if (disabled) setOpen(false); }, [disabled]);

  return <div className="conversation-interactive-compose__send-group" role="group" aria-label="本轮消息发送"
    onBlur={(event) => { if (!event.currentTarget.contains(event.relatedTarget)) close(); }}
    onKeyDown={(event) => {
      if (!visible || event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      close(true);
    }}>
    {children}
    <button type="button" className="conversation-module__composer-button conversation-interactive-compose__send-trigger"
      ref={trigger} aria-label="选择发送方式" title="选择发送方式" aria-haspopup="menu" aria-expanded={visible}
      aria-controls={visible ? popupId : undefined} disabled={disabled} onClick={() => setOpen((current) => !current)}
      onKeyDown={(event) => {
        if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
        event.preventDefault();
        setOpen(true);
      }}><ChevronUp size={14} aria-hidden="true" /></button>
    {!visible ? null : <div ref={popup} id={popupId} className="conversation-interactive-compose__send-menu" role="menu" aria-label="发送方式"
      onKeyDown={(event) => {
        if (event.key === "Tab") { close(true); return; }
        if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
        const current = items.indexOf(event.target as HTMLButtonElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
          : (current + (event.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
        items[next]?.focus();
      }}>
      {followupModes.map(({ value, label, icon }) => {
        const starts = value === "queue" && queueMode !== "queue";
        const unavailable = value === "steer" && !canSteer;
        const Icon = starts ? ArrowUp : icon;
        return <button key={value} type="button" role="menuitemradio" aria-checked={mode === value} tabIndex={-1}
          disabled={unavailable} title={unavailable ? steerUnavailable ?? undefined : undefined}
          aria-description={unavailable ? steerUnavailable ?? undefined : undefined}
          onClick={() => { onSelect(value); close(true); }}>
          <Icon size={14} aria-hidden="true" /><span>{starts ? queueMode === "continue" ? "接续" : "新一轮" : label}</span>
          {mode === value ? <Check size={14} aria-hidden="true" /> : null}
        </button>;
      })}
    </div>}
  </div>;
}
