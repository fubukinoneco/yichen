import type { YichenCapabilityPromptPreview } from "../../../../../.tmp/yichen-contracts/index.js";

export function YichenPromptPreview({
  preview,
  loading = false,
  error = null,
}: Readonly<{
  preview: YichenCapabilityPromptPreview | null;
  loading?: boolean;
  error?: string | null;
}>) {
  return (
    <section
      className="yichen-prompt-preview"
      aria-label="易辰框架提示词展示"
      aria-busy={loading}
    >
      {loading ? <p role="status">正在读取框架提示词...</p> : null}

      {error === null ? null : (
        <p className="surface-error" role="alert">
          {error}
        </p>
      )}
      {preview === null ? (
        loading || error !== null ? null : (
          <p className="yichen-prompt-preview__empty">尚未取得提示词。</p>
        )
      ) : (
        <>
          <div className="yichen-prompt-preview__meta" role="status">
            <span>第 {preview.generation} 代能力</span>
            <span>约 {preview.estimated_tokens.toLocaleString()} tokens</span>
            {preview.refreshed_at_unix_ms === null ? null : (
              <span>
                刷新于 {new Date(preview.refreshed_at_unix_ms).toLocaleString()}
              </span>
            )}
            {error !== null || loading ? <span>以下为上次读取结果</span> : null}
          </div>
          <textarea
            aria-label="易辰框架实际发送的完整提示词"
            readOnly
            spellCheck={false}
            value={preview.content}
          />
        </>
      )}
    </section>
  );
}
