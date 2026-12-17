import { ArrowLeft, ChevronRight } from "lucide-react";
import type { ReactNode } from "react";

export type ConversationSidebarParent = Readonly<{ label: string; onBack: () => void }>;

export function ConversationSidebarHeader({ title, subtitle, parent, children }: Readonly<{
  title: string;
  subtitle?: string | undefined;
  parent?: ConversationSidebarParent | undefined;
  children?: ReactNode;
}>) {
  return <header className="conversation-sidebar__header">
    {parent && <button type="button" className="conversation-sidebar__back" title={parent.label}
      aria-label={parent.label} onClick={parent.onBack} autoFocus>
      <ArrowLeft size={17} aria-hidden="true" />
    </button>}
    <h2 className="conversation-sidebar__title" title={subtitle ? `${title} · ${subtitle}` : title}>
      <strong>{title}</strong>
      {subtitle && <small>{subtitle}</small>}
    </h2>
    {children}
  </header>;
}

export function ConversationSidebarLink({ label, icon, onClick }: Readonly<{
  label: string;
  icon: ReactNode;
  onClick: () => void;
}>) {
  return <button type="button" className="conversation-sidebar__link" title={label} onClick={onClick}>
    {icon}
    <span>{label}</span>
    <ChevronRight className="conversation-sidebar__link-arrow" size={15} aria-hidden="true" />
  </button>;
}
