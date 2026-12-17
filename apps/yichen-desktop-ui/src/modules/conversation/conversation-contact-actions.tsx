import { Settings } from "lucide-react";
import { type ComponentPropsWithoutRef, type ReactNode, useEffect, useId, useRef, useState } from "react";

type ActionProps = Omit<ComponentPropsWithoutRef<"button">, "type"> & Readonly<{ label: string }>;

export function ConversationContactAction({ label, children, ...props }: ActionProps) {
  return <button type="button" title={label} aria-label={label} {...props}>
    {children}<span className="conversation-contact-action__label">{label}</span>
  </button>;
}

export function ConversationContactActions({ children }: Readonly<{
  children: (close: () => void) => ReactNode;
}>) {
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const items = useRef<HTMLDivElement>(null);
  const id = useId();
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!open) return;
    const dismiss = (event: PointerEvent) => {
      if (!items.current?.querySelector("dialog[open]") && !root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [open]);

  function close() {
    setOpen(false);
    trigger.current?.focus({ preventScroll: true });
  }

  return <div ref={root} className="conversation-module__contact-actions"
    onBlur={(event) => {
      if (open && event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget) &&
        !items.current?.querySelector("dialog[open]")) setOpen(false);
    }}
    onKeyDown={(event) => {
      if (event.key !== "Escape" || !open || items.current?.querySelector("dialog[open]")) return;
      if (event.target instanceof Element &&
        event.target.closest(".conversation-members-menu")?.querySelector('button[aria-expanded="true"]')) return;
      event.preventDefault();
      event.stopPropagation();
      close();
    }}>
    <button ref={trigger} type="button" className="conversation-module__settings-trigger"
      title="对话设置" aria-label="对话设置" aria-controls={id} aria-expanded={open}
      onClick={() => setOpen((current) => !current)}>
      <Settings size={16} aria-hidden="true" />
    </button>
    <div ref={items} id={id} className="conversation-module__contact-action-items"
      role="group" aria-label="对话操作" hidden={!open}>
      {children(close)}
    </div>
  </div>;
}
