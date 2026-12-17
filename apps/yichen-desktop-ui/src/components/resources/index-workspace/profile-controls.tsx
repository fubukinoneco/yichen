import {
  Check,
  ChevronLeft,
  ChevronRight,
  Clock3,
  LockKeyhole,
  Pencil,
  Plus,
  Search,
  Trash2,
} from "lucide-react";
import { useEffect, useId, useState } from "react";

import { ResourceWorkspaceDialog } from "./dialog.js";
import { ResourceTable, resourceTableColumns } from "../resource-table.js";
import {
  guardUnsavedProfile,
  type IndexField,
  newProfileId,
  profileLimits,
  validProfileNumber,
  validProfileText,
} from "./profile-data.js";

export function ProfileText({
  label,
  value,
  limit,
  required = false,
  rows,
  disabled,
  autoFocus,
  onChange,
}: Readonly<{
  label: string;
  value: string;
  limit: number;
  required?: boolean;
  rows?: number;
  disabled: boolean;
  autoFocus?: boolean;
  onChange: (text: string) => void;
}>) {
  const id = useId();
  const valid = validProfileText(value, limit, required);
  const missing = required && !value.trim();
  const control = {
    id,
    value,
    disabled,
    required,
    autoFocus,
    "aria-invalid": !valid || undefined,
    "aria-describedby": valid ? undefined : `${id}-error`,
  };
  return (
    <div className="resource-index-profile__control">
      <label htmlFor={id}>{label}</label>
      {rows === undefined ? (
        <input
          {...control}
          type="text"
          onChange={(event) => onChange(event.currentTarget.value)}
        />
      ) : (
        <textarea
          {...control}
          rows={rows}
          onChange={(event) => onChange(event.currentTarget.value)}
        />
      )}
      {!valid && (
        <small id={`${id}-error`} data-invalid>
          {missing ? "不能为空" : `需为有效文本，最多 ${limit} 字节`}
        </small>
      )}
    </div>
  );
}

export function ProfileNumber({
  label,
  value,
  min,
  max,
  blank,
  note,
  disabled,
  onChange,
}: Readonly<{
  label: string;
  value: string;
  min: number;
  max: number;
  blank?: boolean;
  note?: string;
  disabled: boolean;
  onChange: (text: string) => void;
}>) {
  const id = useId();
  const valid = validProfileNumber(value, min, max, blank);
  return (
    <div className="resource-index-profile__control resource-index-profile__number">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type="text"
        inputMode="numeric"
        autoComplete="off"
        spellCheck={false}
        placeholder={blank ? "不限" : `${min}–${max}`}
        disabled={disabled}
        value={value}
        aria-invalid={!valid || undefined}
        aria-describedby={
          !valid ? `${id}-error` : note ? `${id}-note` : undefined
        }
        onChange={(event) => onChange(event.currentTarget.value)}
      />
      {note && <small id={`${id}-note`}>{note}</small>}
      {!valid && (
        <small id={`${id}-error`} data-invalid>
          {max === Number.MAX_SAFE_INTEGER && min === 1
            ? "请输入有效的正整数"
            : `请输入 ${min}–${max} 的整数`}
        </small>
      )}
    </div>
  );
}

export function useProfileList<T>(
  items: readonly T[],
  parts: (item: T) => readonly string[],
  size: number,
) {
  const [query, setQuery] = useState("");
  const [requestedPage, setPage] = useState(0);
  const needle = query.trim().toLocaleLowerCase();
  const matches = needle
    ? items.filter((item) =>
        parts(item).some((part) => part.toLocaleLowerCase().includes(needle)),
      )
    : items;
  const pages = Math.max(1, Math.ceil(matches.length / size));
  const page = Math.min(pages - 1, requestedPage);
  return {
    query,
    page,
    pages,
    setPage,
    total: matches.length,
    rows: matches.slice(page * size, (page + 1) * size),
    search: (value: string) => {
      setQuery(value);
      setPage(0);
    },
    reveal: (index: number) => {
      setQuery("");
      setPage(Math.floor(index / size));
    },
  };
}

export function ProfileSearch({
  label,
  value,
  onChange,
}: Readonly<{
  label: string;
  value: string;
  onChange: (text: string) => void;
}>) {
  return (
    <label className="resource-index-profile__search">
      <Search size={15} aria-hidden="true" />
      <input
        type="search"
        aria-label={label}
        placeholder={label}
        value={value}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </label>
  );
}

export function ProfilePagination({
  title,
  page,
  pages,
  setPage,
}: Readonly<{
  title: string;
  page: number;
  pages: number;
  setPage: (value: number) => void;
}>) {
  if (pages < 2) return null;
  const previous = `${title}上一页`;
  const next = `${title}下一页`;
  return (
    <nav
      className="resource-index-profile__pagination"
      aria-label={`${title}分页`}
    >
      <button
        type="button"
        className="resource-index-profile__icon"
        aria-label={previous}
        title={previous}
        disabled={page === 0}
        onClick={() => setPage(page - 1)}
      >
        <ChevronLeft size={16} aria-hidden="true" />
      </button>
      <span aria-live="polite">
        第 {page + 1} / {pages} 页
      </span>
      <button
        type="button"
        className="resource-index-profile__icon"
        aria-label={next}
        title={next}
        disabled={page + 1 === pages}
        onClick={() => setPage(page + 1)}
      >
        <ChevronRight size={16} aria-hidden="true" />
      </button>
    </nav>
  );
}

export function RemoveProfileItem({
  title,
  name,
  message,
  onDismiss,
  onRemove,
}: Readonly<{
  title: string;
  name: string;
  message: string;
  onDismiss: () => void;
  onRemove: () => void;
}>) {
  return (
    <ResourceWorkspaceDialog
      title={title}
      testId="index-profile-remove"
      className="resource-index-profile-dialog"
      onDismiss={onDismiss}
      showClose={false}
    >
      <p>
        <strong>{name}</strong>
      </p>
      <p>{message}</p>
      <div className="resource-index-profile__actions">
        <button type="button" onClick={onDismiss}>
          取消
        </button>
        <button
          type="button"
          className="resource-index-profile__danger"
          onClick={onRemove}
        >
          <Trash2 size={15} aria-hidden="true" />
          {title}
        </button>
      </div>
    </ResourceWorkspaceDialog>
  );
}

function FieldEditor({
  field,
  onDismiss,
  onApply,
}: Readonly<{
  field: IndexField | null;
  onDismiss: () => void;
  onApply: (field: IndexField) => void;
}>) {
  const [draft, setDraft] = useState<IndexField>(
    () =>
      field ?? {
        key: newProfileId("field"),
        label: "",
        description: "",
        kind: "text",
        count: "",
      },
  );
  const modeId = useId();
  const valid =
    validProfileText(draft.label, profileLimits.name, true) &&
    validProfileText(draft.description, profileLimits.description) &&
    validProfileNumber(draft.count, 1, profileLimits.count, true);
  const changed = field
    ? draft !== field
    : !!(
        draft.label ||
        draft.description ||
        draft.count ||
        draft.kind === "tags"
      );
  useEffect(() => (changed ? guardUnsavedProfile() : undefined), [changed]);

  return (
    <ResourceWorkspaceDialog
      title={field ? "编辑字段" : "新增字段"}
      testId="index-profile-field"
      className="resource-index-profile-dialog"
      onDismiss={onDismiss}
      showClose={false}
    >
      <form
        className="resource-index-profile__editor"
        onSubmit={(event) => {
          event.preventDefault();
          if (valid) onApply(draft);
        }}
      >
        <ProfileText
          label="字段名称"
          value={draft.label}
          limit={profileLimits.name}
          required
          disabled={false}
          autoFocus
          onChange={(label) => setDraft({ ...draft, label })}
        />
        <ProfileText
          label="字段解释"
          value={draft.description}
          limit={profileLimits.description}
          rows={3}
          disabled={false}
          onChange={(description) => setDraft({ ...draft, description })}
        />
        <div className="resource-index-profile__parameters">
          <fieldset className="resource-index-profile__mode">
            <legend>字段类型</legend>
            <div>
              {(
                [
                  ["text", "自由填写"],
                  ["tags", "标签"],
                ] as const
              ).map(([kind, label]) => (
                <label key={kind}>
                  <input
                    type="radio"
                    name={modeId}
                    value={kind}
                    checked={draft.kind === kind}
                    onChange={() => setDraft({ ...draft, kind })}
                  />
                  <span>{label}</span>
                </label>
              ))}
            </div>
          </fieldset>
          <ProfileNumber
            label="填写条数"
            value={draft.count}
            min={1}
            max={profileLimits.count}
            blank
            disabled={false}
            onChange={(count) => setDraft({ ...draft, count })}
          />
        </div>
        {field && (
          <small className="resource-index-profile__muted">
            字段标识 <code>{field.key}</code>
          </small>
        )}
        <div className="resource-index-profile__actions">
          <button type="button" onClick={onDismiss}>
            取消
          </button>
          <button
            type="submit"
            className="resource-index-profile__primary"
            disabled={!valid}
          >
            <Check size={15} aria-hidden="true" />
            应用到草稿
          </button>
        </div>
      </form>
    </ResourceWorkspaceDialog>
  );
}

export function ProfileFieldTable({
  fields,
  limit,
  disabled,
  shared = false,
  managedHistory = false,
  onChange,
}: Readonly<{
  fields: readonly IndexField[];
  limit: number;
  disabled: boolean;
  shared?: boolean;
  managedHistory?: boolean;
  onChange: (fields: readonly IndexField[]) => void;
}>) {
  const titleId = useId();
  const Heading = shared ? "h3" : "h4";
  const list = useProfileList(
    fields,
    (field) => [field.label, field.description, field.key],
    8,
  );
  const [editing, setEditing] = useState<{ field: IndexField | null } | null>(
    null,
  );
  const [removing, setRemoving] = useState<IndexField | null>(null);
  return (
    <section
      className="resource-index-profile__fields"
      aria-labelledby={titleId}
    >
      <div className="resource-index-profile__list-header">
        <Heading id={titleId}>字段规则</Heading>
        {shared && (
          <span className="resource-index-profile__muted">两阶段共用</span>
        )}
        <span className="resource-index-profile__muted">
          {list.total} 个{shared ? "扩展" : ""}字段
        </span>
        <button
          type="button"
          className="resource-index-profile__add"
          disabled={disabled || fields.length >= limit}
          title={fields.length >= limit ? `最多 ${limit} 个字段` : undefined}
          onClick={() => setEditing({ field: null })}
        >
          <Plus size={15} aria-hidden="true" />
          新增字段
        </button>
      </div>
      {shared && (
        <div className="resource-index-profile__fixed-fields">
          <span className="resource-index-profile__muted">
            <LockKeyhole size={14} aria-hidden="true" />
            固定字段
          </span>
          <strong>标题</strong>
          <strong>内容</strong>
        </div>
      )}
      {!!fields.length && (
        <ProfileSearch
          label="搜索字段"
          value={list.query}
          onChange={list.search}
        />
      )}
      {list.rows.length > 0 ? (
        <ResourceTable
          className="resource-index-profile__field-table"
          label="字段规则表格"
          aria-labelledby={titleId}
          columns={resourceTableColumns([["名称 / 解释", 266, 108], ["类型", 74, 54], ["条数", 68, 54], ["操作", 86, 72]])}
          scrollKey={JSON.stringify([list.query, list.page])}
          pager={<ProfilePagination title="字段" {...list} />}
        >
          <tbody>
            {list.rows.map((field) => (
              <tr key={field.key} data-field-key={field.key}>
                <th scope="row">
                  <span>{field.label}</span>
                  {field.description && <small>{field.description}</small>}
                  {managedHistory &&
                    field.key === "change_log" &&
                    field.kind === "text" &&
                    !field.count && (
                      <small className="resource-index-profile__managed-field">
                        <Clock3 size={12} aria-hidden="true" /> 宿主记录时间
                      </small>
                    )}
                </th>
                <td>{field.kind === "tags" ? "标签" : "文本"}</td>
                <td>{field.count || "不限"}</td>
                <td>
                  <div className="resource-index-profile__row-actions">
                    <button
                      type="button"
                      className="resource-index-profile__icon"
                      aria-label={`编辑 ${field.label}`}
                      title={`编辑 ${field.label}`}
                      disabled={disabled}
                      onClick={() => setEditing({ field })}
                    >
                      <Pencil size={15} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      className="resource-index-profile__icon resource-index-profile__danger"
                      aria-label={`移除 ${field.label}`}
                      title={`移除 ${field.label}`}
                      disabled={disabled}
                      onClick={() => setRemoving(field)}
                    >
                      <Trash2 size={15} aria-hidden="true" />
                    </button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </ResourceTable>
      ) : (
        <p className="resource-index-profile__empty">
          {fields.length ? "没有匹配的字段。" : "暂无自定义字段。"}
        </p>
      )}
      {editing && (
        <FieldEditor
          field={editing.field}
          onDismiss={() => setEditing(null)}
          onApply={(field) => {
            const index = fields.findIndex(({ key }) => field.key === key);
            onChange(
              index < 0
                ? [...fields, field]
                : fields.map((item) => (item.key === field.key ? field : item)),
            );
            list.reveal(index < 0 ? fields.length : index);
            setEditing(null);
          }}
        />
      )}
      {removing && (
        <RemoveProfileItem
          title="移除字段"
          name={removing.label}
          message="保存后不再要求填写此字段，已写入的字段值保留。"
          onDismiss={() => setRemoving(null)}
          onRemove={() => {
            onChange(fields.filter(({ key }) => key !== removing.key));
            setRemoving(null);
          }}
        />
      )}
    </section>
  );
}
