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
      aria-label="查看易辰提示词"
      aria-busy={loading}
    >
      {loading ? <p role="status">正在读取易辰提示词…</p> : null}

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
            <span>第 {preview.generation} 版清单</span>
            <span>约 {preview.estimated_tokens.toLocaleString()} Token</span>
            {preview.refreshed_at_unix_ms === null ? null : (
              <span>
                刷新于 {new Date(preview.refreshed_at_unix_ms).toLocaleString()}
              </span>
            )}
            {error !== null || loading ? <span>以下为上次读取结果</span> : null}
          </div>
          <textarea
            aria-label="易辰框架通信提示词预览"
            readOnly
            spellCheck={false}
            value={preview.content}
          />
        </>
      )}
    </section>
  );
}
