import { CircleUserRound, Copy } from "lucide-react";
import { useState } from "react";

import { profileInitials } from "./profile-model.js";
import { useProfileStyleSheet } from "./profile-style.js";

export type ServerMemberPresence =
  | "available"
  | "focusing"
  | "busy"
  | "away"
  | null;

export type ServerMemberPublicCardProps = Readonly<{
  displayName: string;
  roleLabel: string;
  presence: ServerMemberPresence;
  statusText: string;
  businessAccountId?: string | undefined;
  className?: string;
}>;

const presenceLabels: Readonly<
  Record<Exclude<ServerMemberPresence, null>, string>
> = {
  available: "在线",
  focusing: "专注",
  busy: "忙碌",
  away: "暂离",
};

/**
 * A server-owned member projection. It deliberately has no person id or local
 * profile-store port, so another member can never be resolved through this
 * device's private ProfileStore.
 */
export function ServerMemberPublicCard({
  displayName,
  roleLabel,
  presence,
  statusText,
  businessAccountId,
  className = "",
}: ServerMemberPublicCardProps) {
  useProfileStyleSheet();
  const [copyResult, setCopyResult] = useState<Readonly<{
    accountId: string;
    message: string;
  }> | null>(null);
  const copyAccountId = async (): Promise<void> => {
    if (businessAccountId === undefined) return;
    const accountId = businessAccountId;
    try {
      if (!globalThis.navigator?.clipboard) throw new Error("clipboard unavailable");
      await globalThis.navigator.clipboard.writeText(accountId);
      setCopyResult({ accountId, message: "身份 ID 已复制" });
    } catch {
      setCopyResult({ accountId, message: "无法复制身份 ID，请手动选择复制" });
    }
  };
  const presenceLabel = presence === null ? "离线" : presenceLabels[presence];
  return (
    <article
      className={`server-member-public-card ${className}`.trim()}
      aria-label={`${displayName}的服务器资料`}
    >
      <div className="server-member-public-card__avatar" aria-hidden="true">
        <span>{profileInitials(displayName)}</span>
      </div>
      <div className="server-member-public-card__identity">
        <h2>{displayName}</h2>
        <p>{roleLabel}</p>
      </div>
      <div className="server-member-public-card__presence">
        <span
          className={`server-member-public-card__presence-dot server-member-public-card__presence-dot--${presence ?? "offline"}`}
          aria-hidden="true"
        />
        <strong>{presenceLabel}</strong>
      </div>
      <p className="server-member-public-card__status">
        <CircleUserRound size={14} aria-hidden="true" />
        {statusText.trim() || `${presenceLabel}，暂未设置状态文字`}
      </p>
      {businessAccountId === undefined ? null : (
        <div className="server-member-public-card__account">
          <span>身份 ID</span>
          <code>{businessAccountId}</code>
          <button
            type="button"
            className="icon-command"
            aria-label="复制身份 ID"
            title="复制身份 ID"
            onClick={() => void copyAccountId()}
          >
            <Copy size={16} aria-hidden="true" />
          </button>
          <span role="status" className="server-member-public-card__copy-status">
            {copyResult?.accountId === businessAccountId ? copyResult.message : ""}
          </span>
        </div>
      )}
    </article>
  );
}
