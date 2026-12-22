import { ChevronRight, Plus, Trash2 } from "lucide-react";
import { useId, useState } from "react";

import {
  ProfileFieldTable,
  ProfileNumber,
  ProfilePagination,
  ProfileSearch,
  ProfileText,
  RemoveProfileItem,
  useProfileList,
} from "../index-workspace/profile-controls.js";
import {
  newProfileId,
  profileLimits,
  validProfileNumber,
} from "../index-workspace/profile-data.js";
import {
  FixedFramework,
  ProfileFrame,
} from "../index-workspace/profile-frame.js";
import type { SliceCategory, useDatabaseProfile } from "./profile.js";

function SliceCategories({
  methods,
  globalWidth,
  disabled,
  onChange,
}: Readonly<{
  methods: readonly SliceCategory[];
  globalWidth: string;
  disabled: boolean;
  onChange: (methods: readonly SliceCategory[]) => void;
}>) {
  const titleId = useId();
  const [selected, setSelected] = useState<string | null>(null);
  const [section, setSection] = useState<"strategy" | "fields">("strategy");
  const [autofocus, setAutofocus] = useState<string | null>(null);
  const [removing, setRemoving] = useState<SliceCategory | null>(null);
  const list = useProfileList(
    methods,
    (method) => [method.label, method.description, method.id],
    7,
  );
  const current = methods.find(({ id }) => id === selected) ?? methods[0];
  const width = (value: string) =>
    !value
      ? Infinity
      : validProfileNumber(value, 1, Number.MAX_SAFE_INTEGER)
        ? Number(value)
        : NaN;
  const effective = current
    ? Math.min(width(globalWidth), width(current.max_slice_chars))
    : NaN;
  const changeCurrent = (patch: Partial<SliceCategory>) => {
    if (current)
      onChange(
        methods.map((method) =>
          method.id === current.id ? { ...method, ...patch } : method,
        ),
      );
  };

  function add() {
    const next: SliceCategory = {
      id: newProfileId("method"),
      label: "",
      description: "",
      reading: "",
      requirements: "",
      max_slice_chars: "",
      fields: [],
    };
    onChange([...methods, next]);
    setSelected(next.id);
    setAutofocus(next.id);
    setSection("strategy");
    list.reveal(methods.length);
  }

  return (
    <section
      className="resource-index-profile__block"
      aria-labelledby={titleId}
    >
      <div className="resource-index-profile__list-header">
        <h3 id={titleId}>内容片段分类</h3>
        <span className="resource-index-profile__muted">
          {list.total} 个分类
        </span>
        <button
          type="button"
          className="resource-index-profile__add"
          disabled={disabled}
          onClick={add}
        >
          <Plus size={15} aria-hidden="true" />
          新增分类
        </button>
      </div>
      {!current ? (
        <p className="resource-index-profile__empty">暂无可用分类。</p>
      ) : (
        <div className="resource-index-profile__categories">
          <div className="resource-index-profile__category-list">
            <ProfileSearch
              label="搜索分类"
              value={list.query}
              onChange={list.search}
            />
            {list.rows.length > 0 ? (
              <ul aria-label="分类列表">
                {list.rows.map((method) => (
                  <li key={method.id}>
                    <button
                      type="button"
                      aria-pressed={method.id === current.id}
                      data-method-id={method.id}
                      onClick={() => {
                        setSelected(method.id);
                        setAutofocus(null);
                      }}
                    >
                      <span>{method.label || "未命名分类"}</span>
                      <small aria-hidden="true">{method.fields.length}</small>
                      <ChevronRight size={15} aria-hidden="true" />
                    </button>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="resource-index-profile__empty">没有匹配的分类。</p>
            )}
            <ProfilePagination title="分类" {...list} />
          </div>
          <div
            className="resource-index-profile__category-detail"
            key={current.id}
          >
            <header className="resource-index-profile__category-header">
              <div>
                <h4>{current.label || "未命名分类"}</h4>
                <code>{current.id}</code>
              </div>
              <button
                type="button"
                className="resource-index-profile__icon resource-index-profile__danger"
                disabled={disabled}
                aria-label="移除当前分类"
                title="移除当前分类"
                onClick={() => setRemoving(current)}
              >
                <Trash2 size={16} aria-hidden="true" />
              </button>
            </header>
            <fieldset
              className="resource-index-profile__switch"
              aria-label="当前分类设置"
            >
              <button
                type="button"
                aria-pressed={section === "strategy"}
                onClick={() => setSection("strategy")}
              >
                分类策略
              </button>
              <button
                type="button"
                aria-pressed={section === "fields"}
                onClick={() => {
                  setSection("fields");
                  setAutofocus(null);
                }}
              >
                索引字段
              </button>
            </fieldset>
            {section === "strategy" ? (
              <div className="resource-index-profile__editor">
                <div className="resource-index-profile__parameters resource-index-profile__category-parameters">
                  <ProfileText
                    label="分类名称"
                    value={current.label}
                    limit={profileLimits.name}
                    required
                    disabled={disabled}
                    autoFocus={autofocus === current.id}
                    onChange={(label) => changeCurrent({ label })}
                  />
                  <ProfileNumber
                    label="本分类每段最多字符数"
                    value={current.max_slice_chars}
                    min={1}
                    max={Number.MAX_SAFE_INTEGER}
                    blank
                    disabled={disabled}
                    onChange={(max_slice_chars) =>
                      changeCurrent({ max_slice_chars })
                    }
                  />
                </div>
                {!Number.isNaN(effective) && (
                  <span className="resource-index-profile__muted">
                    合并上限：
                    {effective === Infinity ? "不限" : `${effective} 字符`}
                  </span>
                )}
                <ProfileText
                  label="分类说明"
                  value={current.description}
                  limit={profileLimits.description}
                  rows={2}
                  disabled={disabled}
                  onChange={(description) => changeCurrent({ description })}
                />
                <ProfileText
                  label="阅读与分段"
                  value={current.reading}
                  limit={profileLimits.guidance}
                  rows={4}
                  disabled={disabled}
                  onChange={(reading) => changeCurrent({ reading })}
                />
                <ProfileText
                  label="索引要求"
                  value={current.requirements}
                  limit={profileLimits.guidance}
                  rows={4}
                  disabled={disabled}
                  onChange={(requirements) => changeCurrent({ requirements })}
                />
              </div>
            ) : (
              <ProfileFieldTable
                fields={current.fields}
                limit={profileLimits.databaseFields}
                disabled={disabled}
                onChange={(fields) => changeCurrent({ fields })}
              />
            )}
          </div>
        </div>
      )}
      {removing && (
        <RemoveProfileItem
          title="移除分类"
          name={removing.label || "未命名分类"}
          message="保存后，新片段不能再使用此分类，已发布的片段仍会保留。"
          onDismiss={() => setRemoving(null)}
          onRemove={() => {
            const remaining = methods.filter(({ id }) => id !== removing.id);
            const next = Math.min(
              methods.findIndex(({ id }) => id === removing.id),
              remaining.length - 1,
            );
            onChange(remaining);
            setSelected(remaining[next]?.id ?? null);
            list.reveal(Math.max(0, next));
            setRemoving(null);
          }}
        />
      )}
    </section>
  );
}

export function DatabaseSettingsPage({
  profile,
}: Readonly<{ profile: ReturnType<typeof useDatabaseProfile> }>) {
  const { value, busy, pending, readError, change } = profile;
  const disabled = busy !== null || pending !== null || readError !== null;
  return (
    <ProfileFrame domain="database" state={profile} pending={pending !== null}>
      {value && (
        <>
          <section
            className="resource-index-profile__block"
            aria-label="任务参数"
          >
            <h3>任务参数</h3>
            <div className="resource-index-profile__parameters">
              <ProfileNumber
                label="全局每段最多字符数"
                value={value.max_slice_chars}
                min={1}
                max={Number.MAX_SAFE_INTEGER}
                blank
                disabled={disabled}
                onChange={(max_slice_chars) =>
                  change({ ...value, max_slice_chars })
                }
              />
            </div>
          </section>
          <FixedFramework domain="database" />
          <SliceCategories
            methods={value.methods}
            globalWidth={value.max_slice_chars}
            disabled={disabled}
            onChange={(methods) => change({ ...value, methods })}
          />
        </>
      )}
    </ProfileFrame>
  );
}
