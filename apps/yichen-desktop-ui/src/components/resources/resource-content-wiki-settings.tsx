import { Plus, RotateCcw, Save, Trash2 } from "lucide-react";
import { useEffect, useId, useState } from "react";

import {
  isContentObject as isRecord,
  type WikiSite,
} from "./resource-content-index-model.js";
import { contentIndexErrorText } from "./resource-content-index-state.js";

export type WikiAllowlist = Readonly<{
  revision: number;
  sites: readonly WikiSite[];
  defaults: readonly WikiSite[];
  maxSites: number;
}>;

const isSite = (value: unknown): value is WikiSite =>
  isRecord(value) &&
  typeof value.name === "string" &&
  value.name.trim() !== "" &&
  typeof value.domain === "string" &&
  value.domain.trim() !== "";

export function decodeWikiAllowlist(value: unknown): WikiAllowlist {
  if (!isRecord(value))
    throw new Error("resource.content_index.wiki_allowlist_unconfirmed");
  const { revision, sites, defaults, max_sites: maxSites } = value;
  if (
    typeof revision !== "number" ||
    !Number.isSafeInteger(revision) ||
    revision < 0 ||
    typeof maxSites !== "number" ||
    !Number.isSafeInteger(maxSites) ||
    maxSites < 1 ||
    !Array.isArray(sites) ||
    sites.length > maxSites ||
    !sites.every(isSite) ||
    !Array.isArray(defaults) ||
    defaults.length > maxSites ||
    !defaults.every(isSite)
  ) {
    throw new Error("resource.content_index.wiki_allowlist_unconfirmed");
  }
  return { revision, sites, defaults, maxSites };
}

const sameSites = (left: readonly WikiSite[], right: readonly WikiSite[]) =>
  left.length === right.length &&
  left.every(
    (site, index) =>
      site.name === right[index]?.name && site.domain === right[index]?.domain,
  );

export function WikiAllowlistSettings({
  current,
  readError,
  disabled,
  onSave,
  onDirtyChange,
}: Readonly<{
  current?: WikiAllowlist | undefined;
  readError?: string | undefined;
  disabled: boolean;
  onSave: (
    expectedRevision: number,
    sites: readonly WikiSite[],
  ) => Promise<void>;
  onDirtyChange: (dirty: boolean) => void;
}>) {
  const id = useId();
  const [draft, setDraft] = useState<Pick<
    WikiAllowlist,
    "revision" | "sites"
  > | null>(null);
  const [result, setResult] = useState<
    { saved: true } | { error: string } | null
  >(null);
  const active = draft ?? current;
  const sites = active?.sites ?? [];
  const stale = draft !== null && draft.revision !== current?.revision;
  const changed = current !== undefined && !sameSites(sites, current.sites);
  const keys = sites.map(({ domain }) =>
    domain.trim().toLowerCase().replace(/\.$/u, ""),
  );
  const valid =
    sites.every(
      ({ name, domain }) =>
        name.trim() && domain.trim() && !/[\s/:@\\]/u.test(domain.trim()),
    ) && new Set(keys).size === sites.length;
  const locked = disabled || !current || Boolean(readError) || stale;
  useEffect(
    () => onDirtyChange(changed || stale),
    [changed, stale, onDirtyChange],
  );
  if (!current && !readError) return null;

  function update(next: readonly WikiSite[]) {
    if (!active) return;
    setDraft({ revision: active.revision, sites: next });
    setResult(null);
  }

  function edit(index: number, key: keyof WikiSite, value: string) {
    update(
      sites.map((site, row) =>
        row === index ? { ...site, [key]: value } : site,
      ),
    );
  }

  async function save() {
    if (locked || !active || !changed || !valid) return;
    setResult(null);
    try {
      await onSave(
        active.revision,
        sites.map(({ name, domain }) => ({
          name: name.trim(),
          domain: domain.trim(),
        })),
      );
      setDraft(null);
      setResult({ saved: true });
    } catch (cause) {
      setResult({ error: contentIndexErrorText(cause) });
    }
  }

  const error = result && "error" in result ? result.error : null;
  return (
    <section className="resource-content-settings__wiki" aria-labelledby={id}>
      <h2 id={id}>百科白名单</h2>
      {readError ? (
        <p role="alert">
          无法读取百科白名单（<code>{readError}</code>）。
        </p>
      ) : null}
      {current ? (
        <>
          {sites.length > 0 ? (
            <div
              className="resource-content-settings__wiki-list"
              role="group"
              aria-label="允许的百科"
            >
              {sites.map(({ name, domain }, index) => (
                <div
                  className="resource-content-settings__wiki-site"
                  key={index}
                >
                  <label>
                    <span>名称</span>
                    <input
                      value={name}
                      maxLength={64}
                      disabled={locked}
                      aria-label={`百科 ${index + 1} 名称`}
                      onChange={(event) =>
                        edit(index, "name", event.currentTarget.value)
                      }
                    />
                  </label>
                  <label>
                    <span>域名</span>
                    <input
                      value={domain}
                      maxLength={254}
                      disabled={locked}
                      autoCapitalize="none"
                      spellCheck={false}
                      aria-label={`百科 ${index + 1} 域名`}
                      onChange={(event) =>
                        edit(index, "domain", event.currentTarget.value)
                      }
                    />
                  </label>
                  <button
                    type="button"
                    className="resource-content-settings__wiki-remove"
                    title={`移除 ${name || "此百科"}`}
                    aria-label={`移除百科 ${index + 1}`}
                    disabled={locked}
                    onClick={() =>
                      update(sites.filter((_, row) => row !== index))
                    }
                  >
                    <Trash2 size={15} aria-hidden="true" />
                  </button>
                </div>
              ))}
            </div>
          ) : (
            <p>未启用百科补充。</p>
          )}
          <div className="resource-content-settings__commands">
            <button
              type="button"
              disabled={locked || sites.length >= current.maxSites}
              onClick={() => update([...sites, { name: "", domain: "" }])}
            >
              <Plus size={15} aria-hidden="true" />
              添加百科
            </button>
            <button
              type="button"
              disabled={locked || sameSites(sites, current.defaults)}
              onClick={() => update(current.defaults)}
            >
              <RotateCcw size={15} aria-hidden="true" />
              恢复默认
            </button>
            <button
              type="button"
              disabled={locked || !changed || !valid}
              onClick={() => void save()}
            >
              <Save size={15} aria-hidden="true" />
              保存百科白名单
            </button>
            {changed || stale ? (
              <button
                type="button"
                disabled={disabled}
                onClick={() => {
                  setDraft(null);
                  setResult(null);
                }}
              >
                放弃百科草稿
              </button>
            ) : null}
          </div>
          {!valid && (
            <p role="status">
              名称与域名不能为空；域名不得重复或包含完整网址。
            </p>
          )}
          {stale || error === "resource.content_index.wiki_allowlist_stale" ? (
            <p role="alert">白名单已更新，当前草稿未保存。</p>
          ) : error ? (
            <p role="alert">
              未确认白名单保存（<code>{error}</code>）。
            </p>
          ) : null}
          {result && "saved" in result ? (
            <p role="status">百科白名单已保存。</p>
          ) : null}
        </>
      ) : null}
    </section>
  );
}
