import { ArrowLeft, RefreshCw, Save } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";

import {
  contentPromptValid,
  isContentObject as isRecord,
  type ResourceContentIndexPort,
  type WikiSite,
} from "./resource-content-index-model.js";
import { contentIndexErrorText } from "./resource-content-index-state.js";
import {
  decodeWikiAllowlist,
  WikiAllowlistSettings,
  type WikiAllowlist,
} from "./resource-content-wiki-settings.js";

type Preference = Readonly<{ revision: number; text: string }>;
type Prompt = Readonly<{
  goal: string;
  summary: string;
  criteria: readonly string[];
  forbidden: readonly string[];
  delivery?: string;
  shape?: Record<string, unknown>;
}>;
type Snapshot = Readonly<{
  structure: Readonly<{ initial: Prompt; reindex: Prompt }>;
  information: Readonly<{ grouped: Prompt; single: Prompt }>;
  preference: Preference;
  wikiAllowlist?: WikiAllowlist;
  wikiAllowlistError?: string;
}>;

const nonempty = (value: unknown): value is string =>
  typeof value === "string" && value.trim() !== "";
const textRows = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every(nonempty);
const invalidSnapshot = () =>
  new Error("resource.content_index.settings_unconfirmed");

function decodePrompt(
  value: unknown,
  mode: "structure" | "single" | "grouped",
): Prompt {
  if (
    !isRecord(value) ||
    !nonempty(value.goal) ||
    !isRecord(value.acceptance_contract)
  )
    throw invalidSnapshot();
  const {
    summary,
    criteria,
    forbidden_outcomes: forbidden,
  } = value.acceptance_contract;
  if (
    !nonempty(summary) ||
    !textRows(criteria) ||
    criteria.length === 0 ||
    (mode === "structure"
      ? !textRows(forbidden) || forbidden.length === 0
      : forbidden !== undefined && !textRows(forbidden)) ||
    (mode !== "structure" && !nonempty(value.delivery)) ||
    (mode === "grouped" && !isRecord(value.return_shape))
  ) {
    throw invalidSnapshot();
  }
  return {
    goal: value.goal,
    summary,
    criteria,
    forbidden: textRows(forbidden) ? forbidden : [],
    ...(nonempty(value.delivery) ? { delivery: value.delivery } : {}),
    ...(isRecord(value.return_shape) ? { shape: value.return_shape } : {}),
  };
}

function decodeSnapshot(value: unknown): Snapshot {
  if (
    !isRecord(value) ||
    value.schema !== 1 ||
    !isRecord(value.structure) ||
    !isRecord(value.information) ||
    !isRecord(value.information_preference)
  )
    throw invalidSnapshot();
  const { revision, text } = value.information_preference;
  if (
    typeof revision !== "number" ||
    !Number.isSafeInteger(revision) ||
    revision < 0 ||
    typeof text !== "string"
  ) {
    throw invalidSnapshot();
  }
  return {
    structure: {
      initial: decodePrompt(value.structure.initial, "structure"),
      reindex: decodePrompt(value.structure.reindex, "structure"),
    },
    information: {
      grouped: decodePrompt(value.information.grouped, "grouped"),
      single: decodePrompt(value.information.single, "single"),
    },
    preference: { revision, text },
    ...(value.wiki_allowlist !== undefined
      ? { wikiAllowlist: decodeWikiAllowlist(value.wiki_allowlist) }
      : {}),
    ...(nonempty(value.wiki_allowlist_error)
      ? { wikiAllowlistError: value.wiki_allowlist_error }
      : {}),
  };
}

export function ResourceContentIndexSettings({
  port,
  busy,
  error,
  notice,
  structurePreference,
  disabledReason,
  onBack,
  validateStructure,
  onSaveStructure,
  onDirtyChange,
}: Readonly<{
  port: ResourceContentIndexPort;
  busy: boolean;
  error: string | null;
  notice: string | null;
  structurePreference?: Preference | undefined;
  disabledReason?: string | undefined;
  onBack: () => void;
  validateStructure: (draft: Preference) => boolean;
  onSaveStructure: (draft: Preference) => void;
  onDirtyChange?: ((dirty: boolean) => void) | undefined;
}>) {
  const titleId = useId();
  const previewId = useId();
  const [section, setSection] = useState<"structure" | "information">(
    "structure",
  );
  const [structureMode, setStructureMode] = useState<"initial" | "reindex">(
    "initial",
  );
  const [informationMode, setInformationMode] = useState<"grouped" | "single">(
    "grouped",
  );
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [reading, setReading] = useState(false);
  const [readError, setReadError] = useState<string | null>(null);
  const [readVersion, setReadVersion] = useState(0);
  const [structureDraft, setStructureDraft] = useState<Preference | null>(null);
  const [informationDraft, setInformationDraft] = useState<Preference | null>(
    null,
  );
  const [wikiDirty, setWikiDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const savingRef = useRef(false);

  useEffect(() => {
    if (!port.settings) return;
    let live = true;
    setReading(true);
    setReadError(null);
    void port
      .settings()
      .then(decodeSnapshot)
      .then((value) => {
        if (live) setSnapshot(value);
      })
      .catch((cause) => {
        if (live) setReadError(contentIndexErrorText(cause));
      })
      .finally(() => {
        if (live) setReading(false);
      });
    return () => {
      live = false;
    };
  }, [port, readVersion, structurePreference?.revision]);

  const information = section === "information";
  const preference = information ? snapshot?.preference : structurePreference;
  const draft = (information ? informationDraft : structureDraft) ?? preference;
  const prompt = snapshot
    ? information
      ? snapshot.information[informationMode]
      : snapshot.structure[structureMode]
    : null;
  const stale = draft !== undefined && draft.revision !== preference?.revision;
  const valid =
    draft !== undefined &&
    (information ? contentPromptValid(draft.text) : validateStructure(draft));
  const locked =
    Boolean(disabledReason) ||
    busy ||
    saving ||
    (information &&
      (!port.saveInformationPreference || reading || readError !== null));
  const maySave =
    !locked && valid && !stale && draft?.text !== preference?.text;
  const label = information ? "索引偏好" : "结构划分偏好";
  const dirty =
    wikiDirty ||
    (structureDraft !== null &&
      structureDraft.text !== structurePreference?.text) ||
    (informationDraft !== null &&
      informationDraft.text !== snapshot?.preference.text);
  useEffect(() => {
    if (
      structureDraft !== null &&
      structureDraft.text === structurePreference?.text &&
      structureDraft.revision !== structurePreference.revision
    ) {
      setStructureDraft(null);
    }
  }, [
    structurePreference?.revision,
    structurePreference?.text,
    structureDraft,
  ]);
  useEffect(() => onDirtyChange?.(dirty), [dirty, onDirtyChange]);
  useEffect(() => () => onDirtyChange?.(false), [onDirtyChange]);

  async function saveDraft() {
    if (!maySave || !draft || savingRef.current) return;
    if (!information) {
      onSaveStructure(draft);
      return;
    }
    if (!port.saveInformationPreference) return;
    savingRef.current = true;
    setSaving(true);
    setSaveError(null);
    setSaved(false);
    try {
      const value = decodeSnapshot(
        await port.saveInformationPreference(draft.revision, draft.text),
      );
      if (
        value.preference.text !== draft.text ||
        value.preference.revision !== draft.revision + 1
      )
        throw invalidSnapshot();
      setSnapshot(value);
      setInformationDraft(null);
      setSaved(true);
    } catch (cause) {
      setSaveError(contentIndexErrorText(cause));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }

  async function saveWikiAllowlist(
    revision: number,
    sites: readonly WikiSite[],
  ) {
    if (
      !port.saveWikiAllowlist ||
      savingRef.current ||
      disabledReason ||
      busy ||
      reading ||
      readError
    )
      throw invalidSnapshot();
    savingRef.current = true;
    setSaving(true);
    try {
      const value = decodeSnapshot(
        await port.saveWikiAllowlist(revision, sites),
      );
      if (
        !value.wikiAllowlist ||
        value.wikiAllowlist.revision < revision ||
        value.wikiAllowlist.revision > revision + 1
      ) {
        throw invalidSnapshot();
      }
      setSnapshot(value);
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }

  return (
    <section
      className="system-surface resource-index-settings resource-content-settings"
      aria-labelledby={titleId}
    >
      <header className="resource-index-subpage__header">
        <button
          type="button"
          aria-label="返回资源管理器"
          title="返回资源管理器"
          onClick={() => {
            if (
              !dirty ||
              window.confirm("索引设置有未保存的修改，确认离开当前页面吗？")
            )
              onBack();
          }}
        >
          <ArrowLeft size={17} aria-hidden="true" />
        </button>
        <h1 id={titleId}>索引设置</h1>
      </header>
      <div className="resource-content-settings__body">
        <div
          className="resource-content-settings__switch"
          role="group"
          aria-label="索引配置"
        >
          <button
            type="button"
            aria-pressed={!information}
            onClick={() => setSection("structure")}
          >
            结构判断
          </button>
          <button
            type="button"
            aria-pressed={information}
            onClick={() => setSection("information")}
          >
            信息索引
          </button>
        </div>
        <section
          className="resource-content-settings__preference"
          aria-label={label}
        >
          {draft ? (
            <>
              <label className="resource-index-settings__task-template">
                <span>{label}</span>
                <textarea
                  value={draft.text}
                  disabled={locked}
                  rows={4}
                  aria-invalid={!valid || stale || undefined}
                  onChange={(event) => {
                    const next = { ...draft, text: event.currentTarget.value };
                    if (information) {
                      setInformationDraft(next);
                      setSaved(false);
                      setSaveError(null);
                    } else setStructureDraft(next);
                  }}
                />
              </label>
              <div className="resource-content-settings__commands">
                <button
                  type="button"
                  disabled={!maySave}
                  onClick={() => void saveDraft()}
                >
                  <Save size={15} aria-hidden="true" />
                  {information ? "保存信息索引偏好" : "保存结构判断偏好"}
                </button>
                {draft.text !== preference?.text || stale ? (
                  <button
                    type="button"
                    disabled={saving}
                    onClick={() =>
                      information
                        ? setInformationDraft(null)
                        : setStructureDraft(null)
                    }
                  >
                    放弃草稿
                  </button>
                ) : null}
              </div>
              {!valid ? <p role="alert">偏好内容无效或超过长度上限。</p> : null}
              {stale ? (
                <p role="alert">已保存的版本发生变化；当前草稿未应用。</p>
              ) : null}
            </>
          ) : null}
          {!information && notice ? <p role="status">{notice}</p> : null}
          {!information && error ? <p role="alert">{error}</p> : null}
          {information && saved ? (
            <p role="status">信息索引偏好已保存。</p>
          ) : null}
          {information && saveError ? (
            <p role="alert">
              还不能确定偏好是否已保存，请先查看当前设置。（<code>{saveError}</code>）
            </p>
          ) : null}
          {disabledReason ? <p role="status">{disabledReason}</p> : null}
        </section>

        <div hidden={!information}>
          <WikiAllowlistSettings
            current={snapshot?.wikiAllowlist}
            readError={snapshot?.wikiAllowlistError}
            disabled={
              !port.saveWikiAllowlist ||
              Boolean(disabledReason) ||
              busy ||
              saving ||
              reading ||
              readError !== null
            }
            onSave={saveWikiAllowlist}
            onDirtyChange={setWikiDirty}
          />
        </div>

        <section
          className="resource-content-settings__preview"
          aria-labelledby={previewId}
        >
          <div className="resource-content-settings__preview-heading">
            <h2 id={previewId}>
              {readError || reading
                ? "上次确认的业务提示"
                : "当前生效的业务提示"}
            </h2>
            {port.settings ? (
              <button
                type="button"
                title="重新读取预览"
                aria-label="重新读取预览"
                disabled={reading || saving}
                onClick={() => setReadVersion((value) => value + 1)}
              >
                <RefreshCw size={15} aria-hidden="true" />
              </button>
            ) : null}
          </div>
          {!port.settings ? (
            <p role="status">当前环境无法预览这项任务的提示词。</p>
          ) : null}
          {reading ? <p role="status">正在读取索引提示</p> : null}
          {readError ? (
            <p role="alert">
              无法确认当前提示（<code>{readError}</code>）
            </p>
          ) : null}
          {prompt ? (
            <>
              {information ? (
                <div
                  className="resource-content-settings__switch"
                  role="group"
                  aria-label="信息交表模式"
                >
                  <button
                    type="button"
                    aria-pressed={informationMode === "grouped"}
                    onClick={() => setInformationMode("grouped")}
                  >
                    按包组表
                  </button>
                  <button
                    type="button"
                    aria-pressed={informationMode === "single"}
                    onClick={() => setInformationMode("single")}
                  >
                    单项
                  </button>
                </div>
              ) : (
                <div
                  className="resource-content-settings__switch"
                  role="group"
                  aria-label="结构判断模式"
                >
                  <button
                    type="button"
                    aria-pressed={structureMode === "initial"}
                    onClick={() => setStructureMode("initial")}
                  >
                    初次判断
                  </button>
                  <button
                    type="button"
                    aria-pressed={structureMode === "reindex"}
                    onClick={() => setStructureMode("reindex")}
                  >
                    重新索引
                  </button>
                </div>
              )}
              <dl>
                <dt>任务目标</dt>
                <dd>
                  <pre>{prompt.goal}</pre>
                </dd>
                {prompt.delivery ? (
                  <>
                    <dt>交表说明</dt>
                    <dd>
                      <pre>{prompt.delivery}</pre>
                    </dd>
                  </>
                ) : null}
                {prompt.shape ? (
                  <>
                    <dt>返回格式</dt>
                    <dd>
                      <pre>{JSON.stringify(prompt.shape, null, 2)}</pre>
                    </dd>
                  </>
                ) : null}
                <dt>验收标准</dt>
                <dd>
                  <p>{prompt.summary}</p>
                  <ul>
                    {prompt.criteria.map((line, index) => (
                      <li key={index}>{line}</li>
                    ))}
                  </ul>
                </dd>
                {prompt.forbidden.length > 0 ? (
                  <>
                    <dt>禁止结果</dt>
                    <dd>
                      <ul>
                        {prompt.forbidden.map((line, index) => (
                          <li key={index}>{line}</li>
                        ))}
                      </ul>
                    </dd>
                  </>
                ) : null}
              </dl>
            </>
          ) : null}
        </section>
      </div>
    </section>
  );
}
