import { Copy } from "lucide-react";
import { useState } from "react";

export function ServerConversationIdentity({
  businessAccountId,
}: Readonly<{ businessAccountId: string }>) {
  const [copyResult, setCopyResult] = useState<string | null>(null);
  const copyAccountId = async (): Promise<void> => {
    try {
      if (!globalThis.navigator?.clipboard) throw new Error("clipboard unavailable");
      await globalThis.navigator.clipboard.writeText(businessAccountId);
      setCopyResult("虚拟 ID 已复制");
    } catch {
      setCopyResult("无法复制虚拟 ID，请手动选择复制");
    }
  };

  return (
    <div className="conversation-module__current-identity">
      <span>当前工作区虚拟 ID：</span>
      <code>{businessAccountId}</code>
      <button
        type="button"
        aria-label="复制当前工作区虚拟 ID"
        title="复制当前工作区虚拟 ID"
        onClick={() => void copyAccountId()}
      >
        <Copy size={16} aria-hidden="true" />
      </button>
      <p>请将此 ID 告诉你的北辰中枢（AI），由它判断并登记身份。</p>
      {copyResult === null ? null : <p role="status">{copyResult}</p>}
    </div>
  );
}
