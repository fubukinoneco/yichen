import { type CSSProperties, useMemo, useState } from "react";
import { profileInitials } from "../../components/profile/profile-model.js";

const messageTime = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

function avatarPalette(identityKey: string): CSSProperties {
  let hash = 0x811c9dc5;
  for (let index = 0; index < identityKey.length; index += 1) {
    hash = Math.imul(hash ^ identityKey.charCodeAt(index), 0x01000193);
  }
  return {
    "--message-author-tone": `hsl(${(hash >>> 0) % 360} 52% 55%)`,
    "--message-author-edge": `hsl(${(hash >>> 12) % 360} 60% 55%)`,
  } as CSSProperties;
}

export function ConversationMessageAuthor({
  identityKey, displayName, avatarDataUrl, detail, detailTitle, createdAtMs,
}: Readonly<{
  identityKey: string;
  displayName: string;
  avatarDataUrl?: string | null | undefined;
  detail?: string | undefined;
  detailTitle?: string | undefined;
  createdAtMs: number;
}>) {
  const avatar = useMemo(() => {
    return typeof avatarDataUrl === "string" && avatarDataUrl.length <= 43_720 &&
      /^data:image\/(?:png|jpeg|webp);base64,[A-Za-z0-9+/]+={0,2}$/.test(avatarDataUrl)
      ? avatarDataUrl
      : null;
  }, [avatarDataUrl]);
  const [failedAvatar, setFailedAvatar] = useState<string | null>(null);
  const date = new Date(createdAtMs);
  return (
    <header className="conversation-module__message-author">
      <span className="conversation-module__message-author-avatar" style={avatarPalette(identityKey)} aria-hidden="true">
        {profileInitials(displayName)}
        {avatar !== null && avatar !== failedAvatar ? (
          <img src={avatar} alt="" width={32} height={32} loading="lazy" decoding="async"
            onError={() => setFailedAvatar(avatar)} />
        ) : null}
      </span>
      <span className="conversation-module__message-author-identity">
        <strong>{displayName}</strong>
        {detail ? <span title={detailTitle}>{detail}</span> : null}
      </span>
      {Number.isFinite(date.getTime()) ? <time dateTime={date.toISOString()}>{messageTime.format(date)}</time> : null}
    </header>
  );
}
