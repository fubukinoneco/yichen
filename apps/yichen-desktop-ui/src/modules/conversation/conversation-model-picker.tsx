import { Check, ChevronUp } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { InteractiveContextCapacity } from "../../platform/interactive-context.js";

export type ConversationModelOption = Readonly<{
  modelRef: string;
  displayName: string;
  channelName: string;
  officialCli?: true;
  capacity?: InteractiveContextCapacity;
}>;

export type ConversationModelCatalog = Readonly<{
  defaultModelRef: string | null;
  models: readonly ConversationModelOption[];
}>;

export type ConversationModelChoice =
  | Readonly<{ kind: "default" }>
  | Readonly<{ kind: "workbench"; modelRef: string }>;

type ModelSelection = Readonly<{ modelRef: string | null; model: ConversationModelOption }>;

export function resolveWorkbenchModel(
  choice: ConversationModelChoice,
  catalog: ConversationModelCatalog | null,
): ModelSelection | null {
  if (catalog === null) return null;
  const ref = choice.kind === "default" ? catalog.defaultModelRef : choice.modelRef;
  const model = catalog.models.find((option) => option.modelRef === ref);
  return model === undefined ? null : { modelRef: choice.kind === "default" ? null : model.modelRef, model };
}

function modelChoiceKey(choice: ConversationModelChoice) {
  return choice.kind === "workbench" ? `model:${choice.modelRef}` : choice.kind;
}

export function ConversationModelPicker({
  catalog,
  choice,
  onChange,
  disabled = false,
}: Readonly<{
  catalog: ConversationModelCatalog | null;
  choice: ConversationModelChoice;
  onChange: (choice: ConversationModelChoice) => void;
  disabled?: boolean;
}>) {
  const popupId = useId();
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const defaultModel = resolveWorkbenchModel({ kind: "default" }, catalog)?.model;
  const selectedModel = choice.kind === "workbench" ? resolveWorkbenchModel(choice, catalog)?.model : undefined;
  const defaultLabel = defaultModel?.displayName ?? (catalog === null ? "模型目录未就绪" : "无可用默认模型");
  const label = choice.kind === "default" ? defaultLabel
    : selectedModel?.displayName ?? "所选模型不可用";
  const options: ReadonlyArray<Readonly<{ choice: ConversationModelChoice; name: string; detail?: string }>> = [
    ...(defaultModel ? [{ choice: { kind: "default" as const }, name: defaultModel.displayName, detail: "工作台默认" }] : []),
    ...(catalog?.models ?? []).filter((model) => model.modelRef !== defaultModel?.modelRef).map((model) => ({
      choice: { kind: "workbench" as const, modelRef: model.modelRef },
      name: model.displayName,
      detail: model.channelName,
    })),
  ];
  const blocked = disabled || options.length === 0;
  const visible = open && !blocked;

  function close(restoreFocus = false) {
    setOpen(false);
    if (restoreFocus) trigger.current?.focus({ preventScroll: true });
  }

  useLayoutEffect(() => {
    if (!visible) return;
    const selected = root.current?.querySelector<HTMLButtonElement>('[role="option"][aria-selected="true"]')
      ?? root.current?.querySelector<HTMLButtonElement>('[role="option"]');
    selected?.focus({ preventScroll: true });
    selected?.scrollIntoView?.({ block: "nearest" });
  }, [visible]);

  useEffect(() => {
    if (!visible || root.current === null) return;
    const element = root.current;
    const document = element.ownerDocument;
    const dismiss = (event: PointerEvent) => {
      if (!element.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [visible]);

  useEffect(() => {
    if (blocked) setOpen(false);
  }, [blocked]);

  const selectedKey = choice.kind === "workbench" && choice.modelRef === defaultModel?.modelRef ? "default" : modelChoiceKey(choice);
  return (
    <div className="conversation-model-picker" ref={root} onBlur={(event) => {
      if (event.relatedTarget !== null && !event.currentTarget.contains(event.relatedTarget)) close();
    }}>
      <button ref={trigger} type="button" className="conversation-model-picker__trigger"
        aria-label={`选择模型：${label}`} title={label} aria-haspopup="listbox"
        aria-expanded={visible} aria-controls={visible ? popupId : undefined} disabled={blocked}
        onClick={() => setOpen((value) => !value)} onKeyDown={(event) => {
          if (event.key === "ArrowUp" || event.key === "ArrowDown") {
            event.preventDefault();
            setOpen(true);
          } else if (event.key === "Escape" && visible) {
            event.stopPropagation();
            close();
          }
        }}>
        <span>{label}</span>
        <ChevronUp size={14} aria-hidden="true" />
      </button>
      {visible ? (
        <div id={popupId} role="listbox" aria-label="可选模型" className="conversation-model-picker__list"
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              close(true);
              return;
            }
            if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) return;
            event.preventDefault();
            const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="option"]'));
            const current = items.indexOf(event.target as HTMLButtonElement);
            const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
              : Math.max(0, Math.min(items.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)));
            items[next]?.focus();
          }}>
          {options.map((option) => {
            const key = modelChoiceKey(option.choice);
            const selected = selectedKey === key;
            return (
              <button key={key} type="button" role="option" aria-selected={selected} tabIndex={-1}
                onClick={() => { onChange(option.choice); close(true); }}>
                <span><strong>{option.name}</strong>{option.detail ? <small>{option.detail}</small> : null}</span>
                {selected ? <Check size={15} aria-hidden="true" /> : null}
              </button>
            );
          })}
        </div>
      ) : null}
    </div>
  );
}
