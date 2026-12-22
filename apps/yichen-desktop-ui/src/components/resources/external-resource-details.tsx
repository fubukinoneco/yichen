import { ExternalLink, Eye, Maximize2, RotateCcw, Save, X } from "lucide-react";
import {
  createContext,
  type ReactNode,
  useContext,
  useEffect,
  useRef,
  useState,
} from "react";
import type { ExternalIndexV2Entry } from "../../../../../.tmp/yichen-contracts/index.js";
import { runtimeErrorText } from "../../core/runtime-error-text.js";
import { externalCoverAssetUrl } from "../../platform/external-cover-assets.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import { ResourceFullTextDialog } from "./resource-full-text-dialog.js";
import { ResourceDetailResumeButton, useResourceDetailHandoff } from "./resource-detail-handoff.js";
import "./external-resource-details.css";

type ExternalIdentity = Pick<
  ExternalIndexV2Entry,
  "module_id" | "module_resource_id"
>;
const ExternalDetailsContext = createContext<
  Readonly<{
    open: (entry: ExternalIdentity) => void;
    revision: number;
  }>
>({ open: () => undefined, revision: 0 });

export function useExternalResourceDetails() {
  return useContext(ExternalDetailsContext);
}

export function ExternalResourceViewButton({
  entry,
}: Readonly<{ entry: ExternalIdentity }>) {
  const details = useExternalResourceDetails();
  return (
    <button
      type="button"
      title="查看资源详情"
      aria-label="查看资源详情"
      onClick={() => details.open(entry)}
    >
      <Eye size={15} aria-hidden="true" />
    </button>
  );
}

export function ExternalResourceDetailsProvider({
  runtime,
  children,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  children: ReactNode;
}>) {
  const [target, setTarget] = useState<ExternalIdentity | null>(null);
  const [revision, setRevision] = useState(0);
  return (
    <ExternalDetailsContext.Provider value={{ open: setTarget, revision }}>
      {children}
      {target === null ? null : (
        <ExternalResourceDetailsDialog
          key={`${target.module_id}:${target.module_resource_id}`}
          runtime={runtime}
          target={target}
          onClose={() => setTarget(null)}
          onSaved={() => setRevision((value) => value + 1)}
        />
      )}
    </ExternalDetailsContext.Provider>
  );
}

type EditableContent = "author" | "description" | "comments";
type DetailDraft = Readonly<{
  name: string;
  author: string;
  description: string;
  comments: string;
}>;

function draftFor(entry: ExternalIndexV2Entry): DetailDraft {
  return {
    name: entry.user_display_name ?? entry.mechanical_name,
    author: entry.effective_content.author ?? "",
    description: entry.effective_content.description ?? "",
    comments: entry.effective_content.comments ?? "",
  };
}

export function externalUserContentForSave(
  entry: ExternalIndexV2Entry,
  draft: DetailDraft,
  touched: ReadonlySet<EditableContent>,
  inherit: ReadonlySet<EditableContent> = new Set(),
) {
  return {
    author: inherit.has("author")
      ? null
      : touched.has("author")
        ? draft.author
        : entry.user_content.author,
    description: inherit.has("description")
      ? null
      : touched.has("description")
        ? draft.description
        : entry.user_content.description,
    comments: inherit.has("comments")
      ? null
      : touched.has("comments")
        ? draft.comments
        : entry.user_content.comments,
  };
}

const SOURCE_LABELS: Readonly<Record<string, string>> = {
  name: "名称",
  title: "标题",
  artist: "歌手",
  upper: "UP 主",
  album: "专辑",
  song_id: "歌曲 ID",
  song_mid: "歌曲 MID",
  duration_seconds: "时长（秒）",
  pub_time_unix_ms: "发布时间",
  folder_path: "收藏夹路径",
  description: "来源简介",
  desc: "来源简介",
  lyrics_lrc: "歌词",
  lyrics_tlrc: "翻译歌词",
  bvid: "BV 号",
  cid: "CID",
  article_id: "专栏 ID",
  opus_id: "动态 ID",
  hash: "文件指纹",
  album_id: "专辑 ID",
  audio_id: "音频 ID",
  fee: "费用标记",
  page: "分 P",
  author: "作者",
};

function sourceValue(value: unknown): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean")
    return String(value);
  if (Array.isArray(value) && value.length === 0) return "";
  return JSON.stringify(value, null, 2);
}

function ExternalResourceDetailsDialog({
  runtime,
  target,
  onClose,
  onSaved,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  target: ExternalIdentity;
  onClose: () => void;
  onSaved: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const detailBinding = `external-detail:${target.module_id}:${target.module_resource_id}`;
  const handoff = useResourceDetailHandoff(detailBinding);
  const [entry, setEntry] = useState<ExternalIndexV2Entry | null>(null);
  const [draft, setDraft] = useState<DetailDraft>({
    name: "",
    author: "",
    description: "",
    comments: "",
  });
  const [touched, setTouched] = useState<ReadonlySet<EditableContent>>(
    new Set(),
  );
  const [inherit, setInherit] = useState<ReadonlySet<EditableContent>>(
    new Set(),
  );
  const [nameTouched, setNameTouched] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [reload, setReload] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [closeRequested, setCloseRequested] = useState(false);
  const [fullText, setFullText] = useState<Readonly<{
    title: string;
    value: string;
    sourceKey: string;
  }> | null>(null);
  const dirty = nameTouched || touched.size > 0;
  useEffect(() => {
    dialog.current?.showModal();
  }, []);
  useEffect(() => {
    void reload;
    let cancelled = false;
    setLoading(true);
    setError(null);
    void runtime
      .externalV2GetDetail({
        module_id: target.module_id,
        module_resource_id: target.module_resource_id,
      })
      .then(({ entry: next }) => {
        if (cancelled) return;
        setEntry(next);
        setDraft(draftFor(next));
        setTouched(new Set());
        setInherit(new Set());
        setNameTouched(false);
      })
      .catch((cause: unknown) => {
        if (!cancelled)
          setError(runtimeErrorText(cause, "无法读取外部资源详情"));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [runtime, target.module_id, target.module_resource_id, reload]);

  function requestClose() {
    if (busy) return;
    if (dirty) setCloseRequested(true);
    else onClose();
  }

  function editContent(field: EditableContent, value: string) {
    setDraft((current) => ({ ...current, [field]: value }));
    setTouched((current) => new Set([...current, field]));
    setInherit((current) => {
      const next = new Set(current);
      next.delete(field);
      return next;
    });
    setNotice(null);
  }

  function restoreSource(field: EditableContent) {
    if (entry === null) return;
    setDraft((current) => ({
      ...current,
      [field]: field === "comments" ? "" : (entry.source_content[field] ?? ""),
    }));
    setTouched((current) => new Set([...current, field]));
    setInherit((current) => new Set([...current, field]));
    setNotice(null);
  }

  async function save() {
    if (entry === null || busy || loading) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.externalV2Update({
        module_id: entry.module_id,
        module_resource_id: entry.module_resource_id,
        expected_row_revision: entry.row_revision,
        user_display_name: nameTouched ? draft.name.trim() : null,
        user_content: externalUserContentForSave(
          entry,
          draft,
          touched,
          inherit,
        ),
      });
      setEntry(result.entry);
      setDraft(draftFor(result.entry));
      setTouched(new Set());
      setInherit(new Set());
      setNameTouched(false);
      setCloseRequested(false);
      setNotice("已保存");
      onSaved();
    } catch (cause) {
      setError(
        runtimeErrorText(
          cause,
          "保存失败，更改已保留；请核对资源是否已被其他任务更新",
        ),
      );
    } finally {
      setBusy(false);
    }
  }

  const sourceFields =
    entry === null
      ? []
      : Object.entries(entry.source_fields)
          .filter(
            ([key]) => !["cover_url", "cover_ref", "description"].includes(key),
          )
          .map(([key, value]) => ({
            key,
            label: SOURCE_LABELS[key] ?? key,
            value:
              key === "pub_time_unix_ms" && typeof value === "number"
                ? new Date(value).toLocaleString()
                : sourceValue(value),
          }))
          .filter(({ value }) => value.trim() !== "");
  if (entry?.source_content.description)
    sourceFields.unshift({
      key: "source_content.description",
      label: "平台简介",
      value: entry.source_content.description,
    });
  const sourceTitle =
    entry?.module_id === "netmusic_music"
      ? "音乐资料"
      : entry?.module_id === "bilibili"
        ? entry.resource_kind.includes("article") ||
          entry.resource_kind.includes("opus")
          ? "专栏与动态资料"
          : "视频资料"
        : "网页资料";
  const coverUrl = externalCoverAssetUrl(entry?.cover_ref ?? null);

  return (
    <>
    {handoff.suspended ? <ResourceDetailResumeButton onRestore={() => { handoff.restore(detailBinding, dialog.current); }} /> : null}
    <dialog
      ref={dialog}
      className="external-detail"
      aria-label="外部资源详情"
      onCancel={(event) => {
        if (event.target !== event.currentTarget) return;
        event.preventDefault();
        requestClose();
      }}
      onClose={(event) => {
        if (event.target !== event.currentTarget) return;
        if (!handoff.consumeCloseEvent()) requestClose();
      }}
    >
      <header className="external-detail__header">
        <div>
          <small>
            外部资源 /{" "}
            {entry?.remote_provider ?? entry?.module_id ?? target.module_id}
          </small>
          <h2>
            {entry === null
              ? "资源详情"
              : (entry.user_display_name ?? entry.mechanical_name)}
          </h2>
        </div>
        <button
          type="button"
          disabled={busy}
          title="关闭详情"
          onClick={requestClose}
        >
          <X size={18} />
        </button>
      </header>
      <div className="external-detail__body">
        {loading ? <p role="status">正在读取资源详情</p> : null}
        {error === null ? null : (
          <div role="alert" className="external-detail__error">
            {error}
            <button
              type="button"
              disabled={busy || loading || dirty}
              onClick={() => setReload((value) => value + 1)}
            >
              <RotateCcw size={14} />
              重新读取
            </button>
          </div>
        )}
        {entry === null ? null : (
          <div className="external-detail__grid">
            <section className="external-detail__card external-detail__identity">
              <h3>资源信息</h3>
              {coverUrl === null ? null : (
                <img
                  className="external-detail__cover"
                  src={coverUrl}
                  alt="资源封面"
                  onError={(event) => {
                    event.currentTarget.hidden = true;
                  }}
                />
              )}
              <label>
                资源项名称
                <input
                  value={draft.name}
                  disabled={busy || loading}
                  onChange={(event) => {
                    setDraft({ ...draft, name: event.currentTarget.value });
                    setNameTouched(true);
                    setNotice(null);
                  }}
                />
              </label>
              <div className="external-detail__card-heading">
                <label htmlFor="external-detail-author">作者</label>
                <button
                  type="button"
                  title="恢复来源作者"
                  disabled={busy || loading}
                  onClick={() => restoreSource("author")}
                >
                  <RotateCcw size={13} />
                </button>
              </div>
              <input
                id="external-detail-author"
                value={draft.author}
                disabled={busy || loading}
                onChange={(event) =>
                  editContent("author", event.currentTarget.value)
                }
              />
              <dl>
                <dt>类型</dt>
                <dd>{entry.resource_kind}</dd>
                <dt>所属包 ID</dt>
                <dd>{entry.parent_module_resource_id ?? ""}</dd>
                <dt>原始名称</dt>
                <dd>{entry.mechanical_name}</dd>
              </dl>
              {entry.canonical_url === null ? null : (
                <a href={entry.canonical_url} target="_blank" rel="noreferrer">
                  <ExternalLink size={14} />
                  打开原链接
                </a>
              )}
            </section>
            {(
              [
                ["description", "简介"],
                ["comments", "评论"],
              ] as const
            ).map(([field, label]) => (
              <section
                key={field}
                className="external-detail__card external-detail__text-card"
              >
                <div className="external-detail__card-heading">
                  <h3>{label}</h3>
                  <div>
                    <button
                      type="button"
                      title={
                        field === "comments" ? "清除人工评论" : "恢复来源简介"
                      }
                      disabled={busy || loading}
                      onClick={() => restoreSource(field)}
                    >
                      <RotateCcw size={13} />
                    </button>
                    <button
                      type="button"
                      title={`查看${label}全文`}
                      onClick={() =>
                        setFullText({ title: label, value: draft[field], sourceKey: `external:${target.module_id}:${target.module_resource_id}:draft:${field}` })
                      }
                    >
                      <Maximize2 size={14} />
                    </button>
                  </div>
                </div>
                <textarea
                  aria-label={label}
                  rows={field === "comments" ? 5 : 10}
                  value={draft[field]}
                  disabled={busy || loading}
                  onDoubleClick={() =>
                    setFullText({ title: label, value: draft[field], sourceKey: `external:${target.module_id}:${target.module_resource_id}:draft:${field}` })
                  }
                  onChange={(event) =>
                    editContent(field, event.currentTarget.value)
                  }
                />
              </section>
            ))}
            {sourceFields.length === 0 ? null : (
              <section className="external-detail__card external-detail__source">
                <h3>{sourceTitle}</h3>
                <dl>
                  {sourceFields.map(({ key, label, value }) => (
                    <div key={key} className="external-detail__source-field">
                      <dt>{label}</dt>
                      <dd
                        onDoubleClick={() =>
                          setFullText({ title: label, value, sourceKey: `external:${target.module_id}:${target.module_resource_id}:source:${key}` })
                        }
                      >
                        <span>{value}</span>
                        {value.length > 160 || value.includes("\n") ? (
                          <button
                            type="button"
                            title={`查看${label}全文`}
                            onClick={() => setFullText({ title: label, value, sourceKey: `external:${target.module_id}:${target.module_resource_id}:source:${key}` })}
                          >
                            <Maximize2 size={13} />
                          </button>
                        ) : null}
                      </dd>
                    </div>
                  ))}
                </dl>
              </section>
            )}
            <details className="external-detail__system">
              <summary>系统属性</summary>
              <dl>
                {Object.entries({
                  模块: entry.module_id,
                  "资源 ID": entry.module_resource_id,
                  "远端 ID": entry.remote_id,
                  角色: entry.role,
                  状态: entry.remote_status,
                  使用管道: sourceValue(entry.usage_pipeline),
                  版本: entry.row_revision,
                  数据库: entry.knowledge_indexed == null ? "未核对" : entry.knowledge_indexed ? "已建立" : "未建立",
                  创建时间: new Date(entry.created_at_unix_ms).toLocaleString(),
                  修改时间: new Date(entry.updated_at_unix_ms).toLocaleString(),
                }).map(([label, value]) => (
                  <div key={label}>
                    <dt>{label}</dt>
                    <dd>{value}</dd>
                  </div>
                ))}
              </dl>
            </details>
          </div>
        )}
      </div>
      <footer className="external-detail__footer">
        <span role="status">{notice ?? (dirty ? "有未保存的更改" : "")}</span>
        {closeRequested ? (
          <>
            <span>放弃未保存的更改？</span>
            <button type="button" onClick={onClose}>
              放弃并关闭
            </button>
            <button type="button" onClick={() => setCloseRequested(false)}>
              继续编辑
            </button>
          </>
        ) : null}
        {dirty ? (
          <button
            type="button"
            disabled={busy || loading}
            onClick={() => {
              if (entry !== null) {
                setDraft(draftFor(entry));
                setTouched(new Set());
                setInherit(new Set());
                setNameTouched(false);
                setCloseRequested(false);
              }
            }}
          >
            撤销更改
          </button>
        ) : null}
        <button
          type="button"
          disabled={!dirty || busy || loading}
          onClick={() => void save()}
        >
          <Save size={15} />
          {busy ? "正在保存" : "保存"}
        </button>
      </footer>
      {fullText === null ? null : (
        <ResourceFullTextDialog
          {...fullText}
          onOpened={() => { handoff.suspend(detailBinding, dialog.current); }}
          onClose={() => setFullText(null)}
        />
      )}
    </dialog>
    </>
  );
}
