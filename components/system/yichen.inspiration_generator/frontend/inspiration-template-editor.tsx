import {
  ArrowDown,
  ArrowUp,
  Braces,
  Check,
  Columns3,
  ImagePlus,
  ListOrdered,
  ListStart,
  NotebookPen,
  Play,
  Plus,
  Save,
  Table2,
  Trash2,
  X,
} from "lucide-react";
import {
  type ReactNode,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";
import { compileTemplateCombination } from "./combination-parser.js";
import {
  type ComponentHostPorts,
  type PromptImageAttachment,
  releasePromptImagePreviews,
} from "./host-ports.js";
import { EntryDisclosure } from "./inspiration-view-parts.js";
import {
  cloneRichDocument,
  cloneTemplate,
  emptyRichDocument,
  type GenerationField,
  localIdFactory,
  type RichDocument,
  type RowEntry,
  sortFields,
  sortRowEntries,
  type TemplateDefinition,
} from "./model.js";
import { TEMPLATE_LIMITS } from "./template-model.js";

const SECTIONS = [
  { id: "task", label: "任务设定", icon: NotebookPen },
  { id: "rows", label: "行条目", icon: ListOrdered },
  { id: "fields", label: "列字段", icon: Columns3 },
  { id: "rules", label: "组合规则", icon: Braces },
  { id: "table", label: "表格形式展示", icon: Table2 },
] as const;

export type InspirationSetupSection = (typeof SECTIONS)[number]["id"];

type SelectedPromptImage = PromptImageAttachment;

function FileImageButton({
  host,
  onAdd,
  label = "插入图片",
}: {
  host: ComponentHostPorts;
  onAdd: (images: SelectedPromptImage[]) => void;
  label?: string;
}) {
  const [selecting, setSelecting] = useState(false);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  const selectImages = async () => {
    if (selecting) return;
    setSelecting(true);
    try {
      const images = await host.selectPromptImages();
      if (!mountedRef.current) {
        releasePromptImagePreviews(images);
        return;
      }
      if (images.length) onAdd(images);
    } catch (error) {
      if (mountedRef.current) {
        host.notify(
          error instanceof Error ? error.message : "图片选择失败。",
          "error",
        );
      }
    } finally {
      if (mountedRef.current) setSelecting(false);
    }
  };
  return (
    <button
      aria-busy={selecting}
      aria-label={label}
      className="ig-icon-button"
      disabled={selecting}
      type="button"
      title={label}
      onClick={() => void selectImages()}
    >
      <ImagePlus aria-hidden="true" size={15} />
    </button>
  );
}

function RichDocumentEditor({
  host,
  value,
  onChange,
  label,
  promptImagePreviews,
  rememberPromptImagePreviews,
  reattachRequiredAssetIds,
  compact = false,
}: {
  host: ComponentHostPorts;
  value: RichDocument;
  onChange: (value: RichDocument) => void;
  label: string;
  promptImagePreviews: ReadonlyMap<string, PromptImageAttachment>;
  rememberPromptImagePreviews: (
    images: readonly PromptImageAttachment[],
  ) => void;
  reattachRequiredAssetIds: ReadonlySet<string>;
  compact?: boolean;
}) {
  const editorId = useId();
  const ImagePreview = host.ImagePreview;
  const text = value.parts
    .filter((part) => part.kind === "text")
    .map((part) => part.text ?? "")
    .join("");
  const images = value.parts.filter((part) => part.kind === "image");
  const updateText = (nextText: string) => {
    onChange({
      parts: [
        { kind: "text", text: nextText },
        ...images.map((part) => ({ ...part })),
      ],
    });
  };
  const addImages = (selected: SelectedPromptImage[]) => {
    rememberPromptImagePreviews(selected);
    onChange({
      parts: [
        { kind: "text", text },
        ...images.map((part) => ({ ...part })),
        ...selected.map((image) => ({
          kind: "image" as const,
          asset_ref: image.binding.asset_id,
          binding: image.binding,
          alt: image.binding.handle.display_name,
        })),
      ],
    });
  };
  const replaceImage = (
    imageIndex: number,
    selected: SelectedPromptImage[],
  ) => {
    const replacement = selected.at(0);
    if (!replacement) return;
    rememberPromptImagePreviews(selected);
    onChange({
      parts: [
        { kind: "text", text },
        ...images.flatMap((part, index) => {
          if (index !== imageIndex) return [{ ...part }];
          return [
            {
              kind: "image" as const,
              asset_ref: replacement.binding.asset_id,
              binding: replacement.binding,
              alt: replacement.binding.handle.display_name,
            },
            ...selected.slice(1).map((image) => ({
              kind: "image" as const,
              asset_ref: image.binding.asset_id,
              binding: image.binding,
              alt: image.binding.handle.display_name,
            })),
          ];
        }),
      ],
    });
  };
  return (
    <div className={`ig-rich-editor${compact ? " is-compact" : ""}`}>
      <label className="ig-editor-label" htmlFor={editorId}>
        {label}
      </label>
      <textarea
        id={editorId}
        value={text}
        onChange={(event) => updateText(event.target.value)}
        placeholder="输入文字说明"
      />
      <div className="ig-media-strip">
        {images.map((part, index) => {
          const preview =
            "binding" in part
              ? promptImagePreviews.get(part.asset_ref)
              : undefined;
          const reattachRequired =
            "binding" in part && reattachRequiredAssetIds.has(part.asset_ref);
          const expired =
            "binding" in part &&
            part.binding.handle.expires_at_unix_ms <= Date.now();
          return (
            <span
              className="ig-media-chip"
              key={`${part.alt ?? "image"}-${index}`}
              data-state={
                "dataUrl" in part
                  ? "legacy"
                  : reattachRequired
                    ? "reattach"
                    : expired
                      ? "expired"
                      : "ready"
              }
            >
              {preview?.previewBytes !== null &&
              preview?.previewBytes !== undefined ? (
                <ImagePreview
                  alt=""
                  bytes={preview.previewBytes}
                  mimeType={
                    "binding" in part
                      ? part.binding.handle.mime_type
                      : "image/unknown"
                  }
                />
              ) : (
                <ImagePlus aria-hidden="true" size={14} />
              )}
              {part.alt || `图片 ${index + 1}`}
              {"dataUrl" in part ? (
                <small>旧图片需重新附加后才能提交</small>
              ) : reattachRequired ? (
                <small>图片授权已失效，请重新附加</small>
              ) : expired ? (
                <small>图片已过期，请重新附加</small>
              ) : null}
              <FileImageButton
                host={host}
                label="重新附加图片"
                onAdd={(selected) => replaceImage(index, selected)}
              />
              <button
                aria-label={`移除${part.alt || `图片 ${index + 1}`}`}
                type="button"
                title="移除图片"
                onClick={() =>
                  onChange({
                    parts: [
                      { kind: "text", text },
                      ...images
                        .filter((_, imageIndex) => imageIndex !== index)
                        .map((item) => ({ ...item })),
                    ],
                  })
                }
              >
                <X aria-hidden="true" size={12} />
              </button>
            </span>
          );
        })}
        <FileImageButton host={host} onAdd={addImages} />
        <span className="ig-media-hint">可附加一张或多张参考图片</span>
      </div>
    </div>
  );
}

function TemplateTable({
  axisLabel,
  rows,
  fields,
}: {
  axisLabel: string;
  rows: RowEntry[];
  fields: GenerationField[];
}) {
  if (!rows.length || !fields.length) {
    return (
      <p className="ig-empty-hint">
        {!rows.length && !fields.length
          ? "还没有行条目和列字段。"
          : !rows.length
            ? "还没有行条目。"
            : "还没有列字段。"}
      </p>
    );
  }
  return (
    <div
      aria-label="模板结构表"
      className="ig-template-table-scroll"
      role="region"
      tabIndex={0}
    >
      <table className="ig-template-table">
        <caption className="ig-sr-only">
          当前模板的行条目与列字段，内容待生成
        </caption>
        <thead>
          <tr>
            <th className="ig-template-row-label" scope="col">
              {axisLabel || "未命名行轴"}
            </th>
            {fields.map((field) => (
              <th key={field.field_id} scope="col">
                {field.label || "未命名字段"}
                <small>
                  {field.required ? "优先填写" : "按需填写"} · 建议 {field.max_length} 字以内
                </small>
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.row_entry_id}>
              <th className="ig-template-row-label" scope="row">
                {row.label || "未命名条目"}
              </th>
              {fields.map((field) => (
                <td key={field.field_id}>待生成</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function sequentialOrder<T extends { order: number }>(items: T[]): T[] {
  return items.map((item, order) => ({ ...item, order }));
}

function moveItem<T extends { order: number }>(
  items: T[],
  index: number,
  direction: -1 | 1,
): T[] {
  const target = index + direction;
  if (target < 0 || target >= items.length) return items;
  const [item] = items.splice(index, 1);
  if (item) items.splice(target, 0, item);
  return sequentialOrder(items);
}

function ItemCommands({
  kind,
  label,
  index,
  count,
  move,
  onRemove,
}: {
  kind: string;
  label: string;
  index: number;
  count: number;
  move: (direction: -1 | 1) => void;
  onRemove: () => void;
}) {
  return (
    <div className="ig-action-row">
      <button
        aria-label={`上移${kind} ${label}`}
        className="ig-icon-button"
        disabled={index === 0}
        type="button"
        title="上移"
        onClick={() => move(-1)}
      >
        <ArrowUp aria-hidden="true" size={15} />
      </button>
      <button
        aria-label={`下移${kind} ${label}`}
        className="ig-icon-button"
        disabled={index === count - 1}
        type="button"
        title="下移"
        onClick={() => move(1)}
      >
        <ArrowDown aria-hidden="true" size={15} />
      </button>
      <button
        aria-label={`删除${kind} ${label}`}
        className="ig-icon-button danger"
        type="button"
        title="删除"
        onClick={onRemove}
      >
        <Trash2 aria-hidden="true" size={15} />
      </button>
    </div>
  );
}

export function InspirationTemplateEditor({
  host,
  panelId,
  labelledBy,
  toolbar,
  section,
  setSection,
  draft,
  setDraft,
  extraPrompt,
  setExtraPrompt,
  rounds,
  setRounds,
  onGenerate,
  onGenerateBatch,
  onSaveTemplate,
  busy,
  errors,
  promptImagePreviews,
  rememberPromptImagePreviews,
  reattachRequiredAssetIds,
}: {
  host: ComponentHostPorts;
  panelId: string;
  labelledBy: string;
  toolbar: ReactNode;
  section: InspirationSetupSection;
  setSection: (section: InspirationSetupSection) => void;
  draft: TemplateDefinition;
  setDraft: (next: TemplateDefinition) => void;
  extraPrompt: RichDocument;
  setExtraPrompt: (next: RichDocument) => void;
  rounds: number;
  setRounds: (next: number) => void;
  onGenerate: () => void;
  onGenerateBatch: () => void;
  onSaveTemplate: () => void;
  busy: boolean;
  errors: string[];
  promptImagePreviews: ReadonlyMap<string, PromptImageAttachment>;
  rememberPromptImagePreviews: (
    images: readonly PromptImageAttachment[],
  ) => void;
  reattachRequiredAssetIds: ReadonlySet<string>;
}) {
  const sectionHeadingId = useId();
  const roundInputId = useId();
  const [openRow, setOpenRow] = useState<string | null>(null);
  const [openField, setOpenField] = useState<string | null>(null);
  const ruleSelection = useRef<{ start: number; end: number } | null>(null);
  const rows = sortRowEntries(draft.row_axis);
  const fields = sortFields(draft.fields);
  const combination = compileTemplateCombination(draft);
  const roundsValid = Number.isSafeInteger(rounds) && rounds > 0;

  const updateDraft = (mutate: (next: TemplateDefinition) => void) => {
    const next = cloneTemplate(draft);
    mutate(next);
    setDraft(next);
  };
  const updateRow = (id: string, mutate: (entry: RowEntry) => void) => {
    updateDraft((next) => {
      const item = next.row_axis.entries.find(
        (entry) => entry.row_entry_id === id,
      );
      if (item) mutate(item);
    });
  };
  const updateField = (
    id: string,
    mutate: (field: GenerationField) => void,
  ) => {
    updateDraft((next) => {
      const item = next.fields.find((field) => field.field_id === id);
      if (item) mutate(item);
    });
  };
  const addRow = () => {
    const id = localIdFactory.next("row");
    updateDraft((next) => {
      next.row_axis.entries = sequentialOrder([
        ...sortRowEntries(next.row_axis),
        { row_entry_id: id, label: "", description: "", order: rows.length },
      ]);
    });
    setOpenRow(id);
  };
  const addField = () => {
    const id = localIdFactory.next("field");
    updateDraft((next) => {
      next.fields = sequentialOrder([
        ...sortFields(next.fields),
        {
          field_id: id,
          label: "",
          explanation: emptyRichDocument(),
          required: true,
          max_length: 240,
          order: fields.length,
        },
      ]);
    });
    setOpenField(id);
  };
  const rememberRuleSelection = (input: HTMLTextAreaElement) => {
    ruleSelection.current = { start: input.selectionStart, end: input.selectionEnd };
  };
  const insertPlaceholder = (label: string) => {
    const length = draft.combination_pattern.length;
    const start = Math.min(ruleSelection.current?.start ?? length, length);
    const end = Math.min(ruleSelection.current?.end ?? start, length);
    const placeholder = `{${label}}`;
    const caret = start + placeholder.length;
    ruleSelection.current = { start: caret, end: caret };
    updateDraft((next) => {
      const source = next.combination_pattern;
      next.combination_pattern =
        source.slice(0, start) + placeholder + source.slice(end);
    });
  };

  const imageProps = {
    host,
    promptImagePreviews,
    rememberPromptImagePreviews,
    reattachRequiredAssetIds,
  };
  const dimensions = `${rows.length} 行 × ${fields.length} 字段`;
  return (
    <section
      aria-labelledby={labelledBy}
      className="ig-main ig-setup-view"
      id={panelId}
    >
      {toolbar}
      <div className="ig-setup-layout">
        <aside className="ig-setup-aside">
          <h2>编排目录</h2>
          <nav aria-label="模板编排目录" className="ig-setup-nav">
            {SECTIONS.map(({ id, label, icon: Icon }) => (
              <button
                aria-current={section === id ? "page" : undefined}
                key={id}
                type="button"
                onClick={() => setSection(id)}
              >
                <Icon aria-hidden="true" size={16} />
                <span>{label}</span>
                {id === "rows" || id === "fields" ? (
                  <small aria-hidden="true">
                    {id === "rows" ? rows.length : fields.length}
                  </small>
                ) : null}
              </button>
            ))}
          </nav>
          <p className="ig-setup-dimensions">{dimensions}</p>
        </aside>
        <section aria-labelledby={sectionHeadingId} className="ig-setup-work">
          <header className="ig-work-heading">
            <div>
              <h2 id={sectionHeadingId}>
                {SECTIONS.find((item) => item.id === section)?.label}
              </h2>
              {section === "table" ? (
                <p>{dimensions} · 模板结构，内容待生成</p>
              ) : null}
              {section === "rows" ? <p>{rows.length} 个条目</p> : null}
              {section === "fields" ? <p>{fields.length} 个字段</p> : null}
            </div>
            {section === "rows" || section === "fields" ? (
              <button
                className="ig-secondary-button"
                disabled={
                  busy ||
                  (section === "rows"
                    ? rows.length >= TEMPLATE_LIMITS.rows
                    : fields.length >= TEMPLATE_LIMITS.fields)
                }
                type="button"
                onClick={section === "rows" ? addRow : addField}
              >
                <Plus aria-hidden="true" size={15} />
                {section === "rows" ? "新增条目" : "新增字段"}
              </button>
            ) : null}
          </header>
          {busy ? (
            <p className="ig-info-box" role="status">
              正在生成，模板暂时不可修改。
            </p>
          ) : null}
          {errors.length ? (
            <div className="ig-error-box" role="alert">
              {[...new Set(errors)].map((error) => (
                <div key={error}>{error}</div>
              ))}
            </div>
          ) : null}
          {section === "task" ? (
            <fieldset className="ig-control-group" disabled={busy}>
              <label className="ig-label">
                模板名称
                <input
                  value={draft.name}
                  onChange={(event) =>
                    updateDraft((next) => {
                      next.name = event.target.value;
                    })
                  }
                />
              </label>
              <label className="ig-label">
                任务说明
                <textarea
                  value={draft.task_instruction}
                  onChange={(event) =>
                    updateDraft((next) => {
                      next.task_instruction = event.target.value;
                    })
                  }
                />
              </label>
              <RichDocumentEditor
                {...imageProps}
                label="额外提示词（可选）"
                value={extraPrompt}
                onChange={setExtraPrompt}
              />
            </fieldset>
          ) : null}
          {section === "rows" ? (
            <>
              <fieldset className="ig-control-group" disabled={busy}>
                <label className="ig-label ig-axis-label">
                  行轴名称
                  <input
                    value={draft.row_axis.label}
                    onChange={(event) =>
                      updateDraft((next) => {
                        next.row_axis.label = event.target.value;
                      })
                    }
                  />
                </label>
              </fieldset>
              {rows.length ? (
                <div className="ig-entry-list">
                  {rows.map((entry, index) => (
                    <EntryDisclosure
                      key={entry.row_entry_id}
                      ordinal={index + 1}
                      title={entry.label || "未命名条目"}
                      summary={entry.description || undefined}
                      expanded={openRow === entry.row_entry_id}
                      onToggle={() =>
                        setOpenRow(
                          openRow === entry.row_entry_id
                            ? null
                            : entry.row_entry_id,
                        )
                      }
                    >
                      <fieldset className="ig-control-group" disabled={busy}>
                        <div className="ig-edit-pair">
                          <label className="ig-label">
                            条目名称
                            <input
                              value={entry.label}
                              onChange={(event) =>
                                updateRow(entry.row_entry_id, (item) => {
                                  item.label = event.target.value;
                                })
                              }
                            />
                          </label>
                          <ItemCommands
                            kind="条目"
                            label={entry.label}
                            index={index}
                            count={rows.length}
                            move={(direction) =>
                              updateDraft((next) => {
                                next.row_axis.entries = moveItem(
                                  sortRowEntries(next.row_axis),
                                  index,
                                  direction,
                                );
                              })
                            }
                            onRemove={() =>
                              updateDraft((next) => {
                                next.row_axis.entries = sequentialOrder(
                                  sortRowEntries(next.row_axis).filter(
                                    (item) =>
                                      item.row_entry_id !== entry.row_entry_id,
                                  ),
                                );
                              })
                            }
                          />
                        </div>
                        <label className="ig-label">
                          条目说明
                          <textarea
                            value={entry.description}
                            onChange={(event) =>
                              updateRow(entry.row_entry_id, (item) => {
                                item.description = event.target.value;
                              })
                            }
                          />
                        </label>
                      </fieldset>
                    </EntryDisclosure>
                  ))}
                </div>
              ) : (
                <p className="ig-empty-hint">还没有行条目。</p>
              )}
            </>
          ) : null}
          {section === "fields" ? (
            fields.length ? (
              <div className="ig-entry-list">
                {fields.map((field, index) => (
                  <EntryDisclosure
                    key={field.field_id}
                    ordinal={index + 1}
                    title={field.label || "未命名字段"}
                    summary={`${field.required ? "优先填写" : "按需填写"} · 建议 ${field.max_length} 字以内`}
                    expanded={openField === field.field_id}
                    onToggle={() =>
                      setOpenField(
                        openField === field.field_id ? null : field.field_id,
                      )
                    }
                  >
                    <fieldset className="ig-control-group" disabled={busy}>
                      <div className="ig-edit-pair">
                        <label className="ig-label">
                          字段名称
                          <input
                            value={field.label}
                            onChange={(event) =>
                              updateField(field.field_id, (item) => {
                                item.label = event.target.value;
                              })
                            }
                          />
                        </label>
                        <ItemCommands
                          kind="字段"
                          label={field.label}
                          index={index}
                          count={fields.length}
                          move={(direction) =>
                            updateDraft((next) => {
                              next.fields = moveItem(
                                sortFields(next.fields),
                                index,
                                direction,
                              );
                            })
                          }
                          onRemove={() =>
                            updateDraft((next) => {
                              next.fields = sequentialOrder(
                                sortFields(next.fields).filter(
                                  (item) => item.field_id !== field.field_id,
                                ),
                              );
                            })
                          }
                        />
                      </div>
                      <div className="ig-field-options">
                        <label>
                          建议字数
                          <input
                            type="number"
                            min={1}
                            max={TEMPLATE_LIMITS.fieldValueLength}
                            value={field.max_length}
                            onChange={(event) =>
                              updateField(field.field_id, (item) => {
                                item.max_length = Number(event.target.value);
                              })
                            }
                          />
                        </label>
                        <label>
                          <input
                            type="checkbox"
                            checked={field.required}
                            onChange={(event) =>
                              updateField(field.field_id, (item) => {
                                item.required = event.target.checked;
                              })
                            }
                          />
                          优先填写
                        </label>
                      </div>
                      <RichDocumentEditor
                        {...imageProps}
                        compact
                        label="字段说明"
                        value={field.explanation}
                        onChange={(value) =>
                          updateField(field.field_id, (item) => {
                            item.explanation = cloneRichDocument(value);
                          })
                        }
                      />
                    </fieldset>
                  </EntryDisclosure>
                ))}
              </div>
            ) : (
              <p className="ig-empty-hint">还没有列字段。</p>
            )
          ) : null}
          {section === "rules" ? (
            <fieldset className="ig-control-group" disabled={busy}>
              <label className="ig-label">
                文本与占位符
                <textarea
                  aria-invalid={!combination.ok}
                  className="ig-combination-input"
                  value={draft.combination_pattern}
                  onSelect={(event) => rememberRuleSelection(event.currentTarget)}
                  onChange={(event) => {
                    rememberRuleSelection(event.currentTarget);
                    updateDraft((next) => {
                      next.combination_pattern = event.target.value;
                    });
                  }}
                />
              </label>
              <div aria-label="占位符" className="ig-action-row" role="group">
                {[
                  {
                    id: `axis:${draft.row_axis.axis_id}`,
                    label: draft.row_axis.label,
                  },
                  ...fields.map((field) => ({
                    id: `field:${field.field_id}`,
                    label: field.label,
                  })),
                ]
                  .filter(({ label }) => label.trim())
                  .map(({ id, label }) => (
                    <button
                      aria-label={`插入 {${label}}`}
                      className="ig-placeholder-button"
                      key={id}
                      type="button"
                      onClick={() => insertPlaceholder(label)}
                    >{`{${label}}`}</button>
                  ))}
              </div>
              {combination.ok ? (
                draft.combination_pattern.trim() ? (
                  <p className="ig-valid-note">
                    <Check aria-hidden="true" size={14} /> 组合规则有效
                  </p>
                ) : null
              ) : !errors.length ? (
                <div className="ig-error-box" role="alert">
                  {combination.errors.map((error) => (
                    <div key={`${error.code}-${error.offset}`}>
                      {error.message}
                    </div>
                  ))}
                </div>
              ) : null}
            </fieldset>
          ) : null}
          {section === "table" ? (
            <TemplateTable
              axisLabel={draft.row_axis.label}
              rows={rows}
              fields={fields}
            />
          ) : null}
        </section>
      </div>
      <fieldset className="ig-control-group ig-setup-footer" disabled={busy}>
        <div className="ig-action-row">
          <button
            className="ig-secondary-button"
            type="button"
            onClick={onSaveTemplate}
          >
            <Save aria-hidden="true" size={15} />
            保存模板
          </button>
          <span className="ig-note">
            {draft.built_in ? "内置模板" : "当前实例模板"}
          </span>
        </div>
        <div className="ig-action-row">
          <button
            className="ig-primary-button"
            type="button"
            onClick={onGenerate}
          >
            <Play aria-hidden="true" size={15} />
            生成 1 轮
          </button>
          <label className="ig-round-controls" htmlFor={roundInputId}>
            连续轮数
            <input
              aria-invalid={!roundsValid}
              id={roundInputId}
              min={1}
              step={1}
              type="number"
              value={rounds}
              onChange={(event) => setRounds(Number(event.target.value))}
            />
          </label>
          <button
            className="ig-secondary-button"
            disabled={!roundsValid}
            type="button"
            onClick={onGenerateBatch}
          >
            <ListStart aria-hidden="true" size={15} />
            生成 {roundsValid ? rounds : "x"} 轮
          </button>
        </div>
      </fieldset>
    </section>
  );
}
