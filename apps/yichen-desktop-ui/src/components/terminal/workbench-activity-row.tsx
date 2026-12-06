import { Bot } from "lucide-react";
import type { ReactNode } from "react";
import "./workbench-activity-row.css";

export function WorkbenchActivityRow({ title, detail, status }: Readonly<{ title: string; detail?: ReactNode; status: ReactNode }>) {
  return <div className="workbench-agents-compact__row">
    <Bot size={15} aria-hidden="true" />
    <div><strong title={title}>{title}</strong>{detail === undefined ? null : <small>{detail}</small>}</div>
    {status}
  </div>;
}
