import { ChevronDown, ChevronRight, type LucideIcon } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";

export type SettingsNavItem<Id extends string> = Readonly<{
  id: Id;
  label: string;
  icon?: LucideIcon;
  tone?: "blue" | "violet" | "amber";
}>;
export type SettingsNavGroup<Id extends string> = Readonly<{
  label: string;
  items: readonly SettingsNavItem<Id>[];
}>;
export type SettingsNavFold<Id extends string> = Readonly<{
  id: string;
  label: string;
  groups: readonly SettingsNavGroup<Id>[];
}>;

function SettingsNavDisclosure({ active, label, children }: Readonly<{
  active: boolean;
  label: string;
  children: ReactNode;
}>) {
  const [expanded, setExpanded] = useState(active);
  const userToggled = useRef(false);
  useLayoutEffect(() => {
    if (active && !userToggled.current) setExpanded(true);
  }, [active]);
  return <details className="settings-nav-fold" open={expanded}
    onToggle={(event) => {
      const next = event.currentTarget.open;
      if (next !== expanded) {
        userToggled.current = true;
        setExpanded(next);
      }
    }}>
    <summary>{label}</summary>
    {children}
  </details>;
}

export function SettingsNav<Id extends string>({ groups, selected, onSelect, label }: Readonly<{
  groups: readonly (SettingsNavGroup<Id> | SettingsNavFold<Id>)[];
  selected: Id;
  onSelect: (id: Id) => void;
  label: string;
}>) {
  const [open, setOpen] = useState(false);
  const toggle = useRef<HTMLButtonElement>(null);
  const id = useId();
  const current = groups.flatMap((group) => "items" in group ? group.items : group.groups.flatMap((part) => part.items))
    .find((item) => item.id === selected);
  const navGroup = (group: SettingsNavGroup<Id>, label = group.label) => (
    <div className="settings-nav-group" key={group.items[0]?.id ?? group.label}>
      {label ? <p className="settings-nav-label">{label}</p> : null}
      {group.items.map((item) => {
        const Icon = item.icon;
        return (
          <button key={item.id} type="button" className="settings-nav-item" data-tone={item.tone}
            aria-current={selected === item.id ? "page" : undefined}
            onClick={() => {
              if (open) toggle.current?.focus({ preventScroll: true });
              setOpen(false);
              onSelect(item.id);
            }}>
            {Icon === undefined ? null : <Icon size={17} aria-hidden="true" />}
            <span>{item.label}</span>
            <ChevronRight className="settings-nav-marker" size={13} aria-hidden="true" />
          </button>
        );
      })}
    </div>
  );
  return (
    <aside className={`settings-sidebar${open ? " open" : ""}`} onKeyDown={(event) => {
      if (!open || event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      toggle.current?.focus({ preventScroll: true });
      setOpen(false);
    }}>
      <button ref={toggle} type="button" className="settings-directory-toggle" aria-expanded={open} aria-controls={id}
        onClick={() => setOpen((value) => !value)}>
        <span>{current?.label ?? "设置目录"}</span><ChevronDown size={16} aria-hidden="true" />
      </button>
      <nav id={id} className="settings-nav" aria-label={label}>
        {groups.map((group) => "items" in group ? navGroup(group) : (
          <SettingsNavDisclosure key={group.id} label={group.label}
            active={group.groups.some((part) => part.items.some((item) => item.id === selected))}>
            {group.groups.map((part) => navGroup(part, part.label === group.label ? "" : part.label))}
          </SettingsNavDisclosure>
        ))}
      </nav>
    </aside>
  );
}

export function SettingsGroup({ title, actions, children, className = "" }: Readonly<{
  title: string;
  actions?: ReactNode;
  children: ReactNode;
  className?: string;
}>) {
  const id = useId();
  return (
    <section className={`settings-group ${className}`} aria-labelledby={id}>
      <div className="settings-group-head"><h3 id={id}>{title}</h3>{actions}</div>
      <div className="settings-group-body">{children}</div>
    </section>
  );
}

export function SettingsPageActions({ children }: Readonly<{ children: ReactNode }>) {
  return <div className="settings-page-actions">{children}</div>;
}

export function SettingsField({ label, children, wide = false }: Readonly<{
  label: string;
  children: ReactNode;
  wide?: boolean;
}>) {
  return <label className="settings-field" data-wide={wide}><span>{label}</span>{children}</label>;
}

export function SettingsSaveStatus({ message, children, tone }: Readonly<{
  message: ReactNode;
  children?: ReactNode;
  tone?: "error" | "success";
}>) {
  return <footer className="settings-savebar"><span role="status" className="settings-status" data-tone={tone}>{message}</span>
    <div className="settings-actions">{children}</div></footer>;
}
