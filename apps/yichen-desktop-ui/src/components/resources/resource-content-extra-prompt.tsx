import { PencilLine, Save } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ResourceContentModal } from "./resource-content-modal.js";
import {
  contentPromptValid,
  type ContentPromptTarget,
  type ResourceContentIndexPort,
} from "./resource-content-index-model.js";
import { contentIndexErrorText } from "./resource-content-index-state.js";

type ExtraPromptPort = Pick<
  ResourceContentIndexPort,
  "extraPrompt" | "saveExtraPrompt"
>;

export function ExtraIndexPromptAction({
  entry_id,
  resource_id,
  item_id,
  name,
  port,
}: ContentPromptTarget & {
  name: string;
  port?: ExtraPromptPort | undefined;
}) {
  const [open, setOpen] = useState(false);
  if (!port?.extraPrompt || !port.saveExtraPrompt) return null;
  const kind = item_id === null ? "资源包" : "资源项";
  const label = `编辑${kind} ${name} 的额外提示词`;
  return (
    <>
      <button
        type="button"
        className="resource-content__icon"
        aria-label={label}
        title={label}
        aria-haspopup="dialog"
        onClick={() => setOpen(true)}
      >
        <PencilLine size={16} aria-hidden="true" />
      </button>
      {open &&
        createPortal(
          <ExtraIndexPromptDialog
            entry_id={entry_id}
            resource_id={resource_id}
            item_id={item_id}
            name={name}
            kind={kind}
            read={port.extraPrompt}
            savePrompt={port.saveExtraPrompt}
            onDismiss={() => setOpen(false)}
          />,
          document.body,
        )}
    </>
  );
}

function ExtraIndexPromptDialog({
  entry_id,
  resource_id,
  item_id,
  name,
  kind,
  read,
  savePrompt,
  onDismiss,
}: ContentPromptTarget & {
  name: string;
  kind: string;
  onDismiss: () => void;
  read: NonNullable<ExtraPromptPort["extraPrompt"]>;
  savePrompt: NonNullable<ExtraPromptPort["saveExtraPrompt"]>;
}) {
  const [initial, setInitial] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const busy = useRef(false);
  const invalid = !contentPromptValid(draft);

  useEffect(() => {
    let live = true;
    void read({ entry_id, resource_id, item_id }).then(
      (text) => {
        if (!live) return;
        setInitial(text);
        setDraft(text);
      },
      (cause) => {
        if (live)
          setError(`无法读取额外提示词（${contentIndexErrorText(cause)}）`);
      },
    );
    return () => {
      live = false;
    };
  }, [entry_id, resource_id, item_id, read]);

  async function save() {
    if (initial === null || initial === draft || invalid || busy.current)
      return;
    busy.current = true;
    setSaving(true);
    setError(null);
    try {
      const saved = await savePrompt(
        { entry_id, resource_id, item_id },
        initial,
        draft,
      );
      if (saved !== draft)
        throw new Error("保存后的提示词未匹配，请重新读取确认");
      onDismiss();
    } catch (cause) {
      setError(`未确认额外提示词保存（${contentIndexErrorText(cause)}）`);
    } finally {
      busy.current = false;
      setSaving(false);
    }
  }

  return (
    <ResourceContentModal
      title="信息索引用额外提示词"
      testId="resource-content-extra-index-prompt"
      className="resource-content-extra-index-prompt"
      locked={saving}
      onDismiss={onDismiss}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <dl className="resource-content-fields">
          <div>
            <dt>{kind}</dt>
            <dd>{name}</dd>
          </div>
          {item_id === null && (
            <div>
              <dt>适用范围</dt>
              <dd>包内全部资源项</dd>
            </div>
          )}
        </dl>
        <label className="resource-content-extra-index-prompt__field">
          <span>额外提示词</span>
          <textarea
            value={draft}
            rows={5}
            aria-invalid={invalid || undefined}
            disabled={initial === null || saving}
            onChange={(event) => setDraft(event.currentTarget.value)}
          />
        </label>
        {invalid && <p role="alert">额外提示词含无效字符或超过 8 KB。</p>}
        {error !== null ? (
          <p role="alert">{error}</p>
        ) : initial === null ? (
          <p role="status">正在读取…</p>
        ) : null}
        <footer className="resource-content-actions">
          <button type="button" disabled={saving} onClick={onDismiss}>
            取消
          </button>
          <button
            type="submit"
            className="resource-content-confirm"
            disabled={
              initial === null || draft === initial || invalid || saving
            }
          >
            <Save size={15} aria-hidden="true" />
            {saving ? "正在保存…" : "保存"}
          </button>
        </footer>
      </form>
    </ResourceContentModal>
  );
}
