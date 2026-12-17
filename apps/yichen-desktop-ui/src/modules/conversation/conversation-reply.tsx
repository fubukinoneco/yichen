import { Quote, X } from "lucide-react";
import { effectAttributes } from "../../design/effects.js";
import type { ConversationReplyTarget } from "./conversation-authority.js";

function replyLabel(target: ConversationReplyTarget): string {
  const singleLine = target.body_text.replace(/\s+/gu, " ").trim();
  return `回复 ${target.author_display_name}：${Array.from(singleLine).slice(0, 72).join("")}`;
}

export function ConversationReplyContext({ target }: Readonly<{ target: ConversationReplyTarget | null }>) {
  return <div className="conversation-module__reply-context">
    <Quote size={12} aria-hidden="true" />
    <span>{target === null ? "回复较早消息" : replyLabel(target)}</span>
  </div>;
}

export function ConversationReplyDraft({ target, disabled, onCancel }: Readonly<{
  target: ConversationReplyTarget;
  disabled: boolean;
  onCancel: () => void;
}>) {
  return <div className="conversation-module__reply-draft">
    <Quote size={14} aria-hidden="true" />
    <span>{replyLabel(target)}</span>
    <button type="button" aria-label="取消回复" title="取消回复" disabled={disabled} onClick={onCancel}
      {...effectAttributes("press_feedback")}>
      <X size={14} aria-hidden="true" />
    </button>
  </div>;
}
