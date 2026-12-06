import { ChevronRight } from "lucide-react";
import type { ReactNode } from "react";

export type ConversationProgressEntry = Readonly<{
  id: string;
  state: "running" | "completed" | "failed";
}>;

export function ConversationProgress<T extends ConversationProgressEntry>({
  items,
  renderRow,
}: Readonly<{
  items: readonly T[];
  renderRow: (item: T, disclosure: ReactNode) => ReactNode;
}>) {
  const first = items[0];
  if (first === undefined) return null;
  if (items.length === 1) {
    return <div className="ai-progress-block">{renderRow(first, null)}</div>;
  }
  return (
    <details className="ai-progress-block" open={items.some((item) => item.state === "running")}>
      <summary>
        {renderRow(first, <ChevronRight className="ai-progress-disclosure" size={14} aria-hidden="true" />)}
      </summary>
      <ol>
        {items.slice(1).map((item) => <li key={item.id}>{renderRow(item, null)}</li>)}
      </ol>
    </details>
  );
}
