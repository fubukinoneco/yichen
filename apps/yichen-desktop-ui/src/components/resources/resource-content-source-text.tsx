import { ExternalLink } from "lucide-react";
import { marked } from "marked";
import { useMemo, type ReactNode } from "react";
import type { ContentIndexValue } from "./resource-content-index-model.js";

export const INFORMATION_SOURCES_FIELD = "infoSources";
export const LEGACY_WIKI_PAGES_FIELD = "wikiPages";
export type SnapshotKind = "wiki" | "official";

type SourceLink = Readonly<{ url: string; kind?: SnapshotKind }>;
const sourceRecord = (value: unknown) =>
  value !== null &&
  typeof value === "object" &&
  "url" in value &&
  "kind" in value
    ? value
    : null;

export function webUrl(value: unknown) {
  if (typeof value !== "string") return null;
  const text = value.trim();
  const authority = /^https?:\/\/([^/?#]+)/iu.exec(text)?.[1];
  if (
    !authority ||
    authority.includes("@") ||
    /[\\\s\u0000-\u001f\u007f]/u.test(text)
  )
    return null;
  try {
    const parsed = new URL(text);
    return parsed.hostname &&
      (parsed.protocol === "https:" || parsed.protocol === "http:")
      ? parsed
      : null;
  } catch {
    return null;
  }
}

function linkKey(text: string) {
  const url = webUrl(text);
  if (!url) return text;
  url.hash = "";
  return url.href;
}

function sourceLinks(value: unknown, legacy?: unknown): SourceLink[] {
  const entries = new Map<string, SourceLink>();
  const add = (row: unknown, label?: SnapshotKind) => {
    const record = sourceRecord(row);
    const text = typeof row === "string" ? row : record?.url;
    if (typeof text !== "string") return;
    const kind =
      record?.kind === "official" || record?.kind === "wiki"
        ? record.kind
        : label;
    for (const line of text.split(/\r\n?|\n/u)) {
      const url = line.trim();
      if (!url) continue;
      const key = linkKey(url);
      if (!entries.has(key) || (kind && !entries.get(key)?.kind)) {
        entries.set(key, kind ? { url, kind } : { url });
      }
    }
  };
  for (const row of Array.isArray(value) ? value : [value]) add(row);
  for (const row of Array.isArray(legacy) ? legacy : [legacy]) add(row, "wiki");
  return [...entries.values()];
}

export function informationSourcesText(
  value: unknown,
  legacy?: unknown,
): string | undefined {
  if (legacy == null) {
    if (typeof value === "string") return value;
    if (Array.isArray(value)) {
      const lines = value.map((row: unknown) =>
        typeof row === "string" ? row : sourceRecord(row)?.url,
      );
      if (lines.every((line) => typeof line === "string"))
        return lines.join("\n");
      return undefined;
    }
  }
  const lines = sourceLinks(value, legacy);
  if (lines.length) return lines.map(({ url }) => url).join("\n");
}

export function editedInformationSources(
  text: string,
  value: unknown,
  legacy?: unknown,
): ContentIndexValue {
  const typed = new Map(
    sourceLinks(value, legacy)
      .filter(({ kind }) => kind)
      .map(({ url, kind }) => [linkKey(url), kind]),
  );
  if (!typed.size) return text;
  return text.split(/\r\n?|\n/u).map((url) => {
    const kind = typed.get(linkKey(url.trim()));
    return kind ? { url, kind } : url;
  });
}

export function InformationSourceLinks({
  value,
  legacy,
  fallback,
}: {
  value: unknown;
  legacy?: unknown;
  fallback: ReactNode;
}) {
  const lines = sourceLinks(value, legacy).filter(({ url }) => url !== "暂无");
  if (!lines.length) return fallback;
  return (
    <span className="resource-content-source-links" role="list">
      {lines.map(({ url, kind }) => {
        const link = webUrl(url);
        return (
          <span key={linkKey(url)} role="listitem">
            {kind ? <small>{kind === "wiki" ? "百科" : "官网"} </small> : null}
            {link ? (
              <a href={link.href} target="_blank" rel="noopener noreferrer">
                {url}
              </a>
            ) : (
              url
            )}
          </span>
        );
      })}
    </span>
  );
}

export function SourceDocumentText({
  text,
  url,
  coverage,
  scope,
}: {
  text: string;
  url?: unknown;
  coverage?: unknown;
  scope?: unknown;
}) {
  const hasBody = /\S/u.test(text);
  const readingContext = [
    typeof coverage === "string" && coverage.trim()
      ? `收录：${coverage.trim()}`
      : null,
    typeof scope === "string" && scope.trim() ? `范围：${scope.trim()}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  const links = useMemo(() => {
    const entries = new Map<string, string>();
    const primary = webUrl(url);
    if (primary) entries.set(primary.href, "查看原网页 · " + primary.hostname);
    // Loose .md / .txt sources may have no sidecar metadata. Read their links
    // as data; never render arbitrary stored HTML or load embedded resources.
    if (hasBody)
      marked.walkTokens(marked.lexer(text), (token) => {
        if (token.type !== "link") return;
        const link = webUrl(token.href);
        if (link && !entries.has(link.href))
          entries.set(link.href, token.text || link.hostname);
      });
    return Array.from(entries);
  }, [hasBody, text, url]);
  return (
    <>
      {hasBody && readingContext && (
        <p className="resource-content__muted">{readingContext}</p>
      )}
      {links.length > 0 && (
        <nav className="resource-content-source-links" aria-label="原网页">
          {links.map(([href, label]) => (
            <a
              key={href}
              href={href}
              title={href}
              target="_blank"
              rel="noopener noreferrer"
            >
              <ExternalLink size={14} aria-hidden="true" />
              {label}
            </a>
          ))}
        </nav>
      )}
      {hasBody ? (
        <pre className="resource-content__document">{text}</pre>
      ) : (
        <p role="status">
          {links.length ? "仅有旧来源链接，未收录正文。" : "未收录正文。"}
        </p>
      )}
    </>
  );
}
