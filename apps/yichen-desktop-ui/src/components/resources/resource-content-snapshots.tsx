import { BookOpen } from "lucide-react";
import type { ReactNode } from "react";

import type {
  ContentSourceDocument,
  ContentSourceReference,
} from "./resource-content-index-model.js";
import {
  informationSourcesText,
  InformationSourceLinks,
  SourceDocumentText,
  webUrl,
} from "./resource-content-source-text.js";

const WIKI_IMAGE_MARKER = "\n\n<!-- yichen-wiki-images:v1 -->\n";
const WIKI_RASTER =
  /^!\[([^\r\n]*)\]\(<(data:image\/(?:png|jpeg);base64,[A-Za-z0-9+/]+={0,2})>\)$/u;

export const isIndexSnapshotReference = (reference: ContentSourceReference) =>
  reference.kind === "wiki" || reference.kind === "official";
export const indexSnapshotLabel = (reference: ContentSourceReference) =>
  reference.kind === "official" ? "官网" : "百科";
export const indexMaterialCount = (
  references: readonly ContentSourceReference[],
) =>
  references.reduce(
    (count, reference) => count + Number(!isIndexSnapshotReference(reference)),
    0,
  );

export function IndexSourcesFieldValue({
  value,
  legacy,
  references,
  onRead,
  fallback,
}: Readonly<{
  value: unknown;
  legacy?: unknown;
  references: readonly ContentSourceReference[];
  onRead: (reference: ContentSourceReference) => void;
  fallback: ReactNode;
}>) {
  const archives = references.filter(isIndexSnapshotReference);
  const urls = informationSourcesText(value, legacy)
    ?.split("\n")
    .filter((url) => url !== "暂无" && url !== "");
  if (!archives.length && !urls?.length) return fallback;
  return (
    <div className="resource-content-wiki-field">
      {archives.length ? (
        <div>
          <small>已保存 {archives.length} 份本地快照</small>
          <ul className="resource-content-wiki-field__snapshots">
            {archives.map((ref) => (
              <li key={ref.relative_ref}>
                <button
                  type="button"
                  className="resource-content__inline-action"
                  title={`阅读${indexSnapshotLabel(ref)}快照`}
                  aria-label={`阅读${indexSnapshotLabel(ref)}快照 ${ref.relative_ref}`}
                  onClick={() => onRead(ref)}
                >
                  <BookOpen size={15} aria-hidden="true" />
                  {indexSnapshotLabel(ref)}
                </button>
                <code>{ref.relative_ref}</code>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {urls?.length ? (
        <div>
          <small>
            {archives.length ? "来源链接" : "仅有链接，未保存本地快照。"}
          </small>
          <InformationSourceLinks
            value={value}
            legacy={legacy}
            fallback={null}
          />
        </div>
      ) : null}
    </div>
  );
}

function snapshotOrigin(url: unknown, reference: ContentSourceReference) {
  const fragment =
    "source_fragment" in reference ? reference.source_fragment : undefined;
  if (typeof fragment !== "string" || !fragment || fragment.startsWith("#"))
    return url;
  const origin = webUrl(url);
  if (!origin) return url;
  origin.hash = fragment;
  return origin.href;
}

export function IndexSnapshotText({
  document,
  reference,
}: Readonly<{
  document: ContentSourceDocument;
  reference: ContentSourceReference;
}>) {
  const divider =
    document.metadata.wiki_format === "markdown-inline-images-v1"
      ? document.text.lastIndexOf(WIKI_IMAGE_MARKER)
      : -1;
  const text = divider < 0 ? document.text : document.text.slice(0, divider);
  const images =
    divider < 0
      ? []
      : document.text
          .slice(divider + WIKI_IMAGE_MARKER.length)
          .split(/\r\n?|\n/u)
          .flatMap((line) => {
            const match = WIKI_RASTER.exec(line);
            return match && match[2]
              ? [{ alt: match[1] ?? "", src: match[2] }]
              : [];
          });
  return (
    <>
      <SourceDocumentText
        text={text}
        url={snapshotOrigin(document.metadata.url, reference)}
      />
      {images.length ? (
        <div
          className="resource-content-wiki-images"
          aria-label="已保存的百科图片"
        >
          {images.map(({ alt, src }, index) => (
            <figure key={index}>
              <img alt={alt} src={src} loading="lazy" decoding="async" />
              {alt ? <figcaption>{alt}</figcaption> : null}
            </figure>
          ))}
        </div>
      ) : null}
      {document.metadata.wiki_partial === "images" ? (
        <p role="status">部分图片未保存。</p>
      ) : null}
    </>
  );
}
