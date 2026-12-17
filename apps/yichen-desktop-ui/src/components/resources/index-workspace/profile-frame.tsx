import {
  AlertCircle,
  Check,
  ChevronRight,
  LockKeyhole,
  RefreshCw,
  Save,
} from "lucide-react";
import { type ReactNode, useId, useRef, useState } from "react";

import {
  failureCode,
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
  requestIndexWorkspace,
} from "../../../platform/resource-index-workspace-runtime.js";
import "./profile-settings.css";

type Domain = "database" | "knowledge";
type ProfileFrameState = Readonly<{
  busy: "read" | "save" | null;
  dirty: boolean;
  valid: boolean;
  readError: string | null;
  saveError: string | null;
  notice: "saved" | "not_saved" | "changed" | null;
  read: () => Promise<void>;
  save: () => Promise<void>;
  cancel: () => void;
}>;
const titles = { database: "切片索引设置", knowledge: "学习设置" } as const;
export function ProfileFrame({
  domain,
  state,
  pending,
  children,
}: Readonly<{
  domain: Domain;
  state: ProfileFrameState;
  pending: boolean;
  children?: ReactNode;
}>) {
  const id = useId();
  const disabled = state.busy !== null;
  return (
    <section
      className="resource-index-profile"
      data-testid={`${domain}-index-settings`}
      aria-labelledby={id}
    >
      <header className="resource-index-profile__toolbar">
        <h2 id={id}>{titles[domain]}</h2>
        <span
          className="resource-index-profile__state"
          data-status={
            pending
              ? "unknown"
              : state.dirty
                ? "draft"
                : (state.notice ?? undefined)
          }
          role="status"
        >
          {state.busy === "save" ? (
            "正在保存"
          ) : state.busy === "read" ? (
            "正在读取设置"
          ) : pending ? (
            "保存结果未确认"
          ) : state.notice === "saved" ? (
            <>
              <Check size={15} aria-hidden="true" />
              设置已保存。
            </>
          ) : state.dirty ? (
            "有未保存的修改"
          ) : null}
        </span>
        <div className="resource-index-profile__actions">
          {pending || state.readError ? (
            <button
              type="button"
              disabled={disabled}
              onClick={() => void state.read()}
            >
              <RefreshCw size={15} aria-hidden="true" />
              {pending ? "核对保存结果" : "重读设置"}
            </button>
          ) : null}
          {state.dirty && !pending && (
            <button type="button" disabled={disabled} onClick={state.cancel}>
              放弃草稿
            </button>
          )}
          <button
            type="button"
            className="resource-index-profile__primary"
            disabled={
              disabled ||
              !state.dirty ||
              !state.valid ||
              pending ||
              state.readError !== null
            }
            onClick={() => void state.save()}
          >
            <Save size={15} aria-hidden="true" />
            保存设置
          </button>
        </div>
      </header>
      {state.readError && (
        <p className="resource-index-profile__notice" data-error role="alert">
          <AlertCircle size={15} aria-hidden="true" />
          <span>
            无法读取已保存的设置（<code>{state.readError}</code>）。
          </span>
        </p>
      )}
      {state.saveError && (
        <p className="resource-index-profile__notice" data-error role="alert">
          <AlertCircle size={15} aria-hidden="true" />
          <span>
            {pending ? "未确认设置是否保存。" : "设置未保存。"}草稿已保留（
            <code>{state.saveError}</code>）。
          </span>
        </p>
      )}
      {state.notice === "not_saved" && (
        <p className="resource-index-profile__notice" role="status">
          已核对，草稿尚未保存。
        </p>
      )}
      {state.notice === "changed" && (
        <p className="resource-index-profile__notice" data-error role="alert">
          已保存的设置与本次提交不同。再次保存将覆盖已保存的设置。
        </p>
      )}
      {state.dirty && !state.valid && (
        <p className="resource-index-profile__notice" data-error role="status">
          有未填写或无效的设置。
        </p>
      )}
      {children}
    </section>
  );
}

const frameworkSections = {
  database: [["slice", "切片任务"]],
  knowledge: [
    ["learn", "学习任务"],
    ["internalize", "内化任务"],
  ],
} as const;

export function FixedFramework({ domain }: Readonly<{ domain: Domain }>) {
  const [parts, setParts] = useState<
    readonly (readonly [string, string])[] | null
  >(null);
  const [error, setError] = useState<string | null>(null);
  const [reading, setReading] = useState(false);
  const inflight = useRef(false);
  async function read() {
    if (inflight.current || parts !== null) return;
    inflight.current = true;
    setReading(true);
    setError(null);
    try {
      const reply = await requestIndexWorkspace(`${domain}_settings_framework`);
      if (
        !isRecord(reply) ||
        !Array.isArray(reply.sections) ||
        reply.sections.length !== frameworkSections[domain].length
      ) {
        throw new IndexWorkspaceError(invalidWorkspaceResponse);
      }
      const sections: unknown[] = reply.sections;
      setParts(
        frameworkSections[domain].map(([id, title]) => {
          const section = sections.find(
            (value) => isRecord(value) && value.id === id,
          );
          if (
            !isRecord(section) ||
            typeof section.text !== "string" ||
            !section.text.trim()
          )
            throw new IndexWorkspaceError(invalidWorkspaceResponse);
          return [title, section.text] as const;
        }),
      );
    } catch (cause) {
      setError(failureCode(cause));
    } finally {
      inflight.current = false;
      setReading(false);
    }
  }
  return (
    <details
      className="resource-index-profile__framework"
      onToggle={(event) => {
        if (event.currentTarget.open && error === null) void read();
      }}
    >
      <summary>
        <ChevronRight
          className="resource-index-profile__chevron"
          size={16}
          aria-hidden="true"
        />
        固定任务框架
        <span>
          <LockKeyhole size={13} aria-hidden="true" />
          只读
        </span>
      </summary>
      {reading && <p role="status">正在读取任务框架</p>}
      {error && (
        <p role="alert">
          无法读取任务框架（<code>{error}</code>）。
          <button type="button" onClick={() => void read()}>
            <RefreshCw size={14} aria-hidden="true" />
            重读
          </button>
        </p>
      )}
      {parts?.map(([title, content]) => (
        <div className="resource-index-profile__framework-part" key={title}>
          <h4>{title}</h4>
          <pre>{content}</pre>
        </div>
      ))}
    </details>
  );
}
