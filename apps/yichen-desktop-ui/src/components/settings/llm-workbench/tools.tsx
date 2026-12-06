import { LoaderCircle, Wrench } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { llmWorkbenchErrorText, runtimeErrorText } from "../../../core/runtime-error-text.js";
import type { LlmWorkbenchManagedCatalogSnapshot, LlmWorkbenchRuntimePort, LlmWorkbenchToolDescriptor } from "../../../platform/llm-workbench-runtime.js";
import type { WorkbenchCommandStatusRuntime } from "../../../platform/workbench-command-status.js";
import { CommandIsolationStatus } from "./command-isolation-status.js";
import { LlmSettingsNotice } from "./shared.js";

const toolSourceLabels = {
  common: "内置工具",
  skill: "技能",
  mcp: "MCP 服务",
  tool_package: "工具包",
} as const;

const toolEffectLabels = {
  read_only: "只读",
  workbench_state: "修改工作台状态",
  external_effect: "外部操作",
} as const;

export type ToolDirectoryPage = "tools" | "skills" | "mcp";

const directoryLabels: Record<ToolDirectoryPage, string> = {
  tools: "工具目录",
  skills: "技能目录",
  mcp: "MCP 服务",
};

function entryInDirectory(kind: LlmWorkbenchToolDescriptor["origin"]["source_kind"], page: ToolDirectoryPage): boolean {
  if (page === "skills") return kind === "skill";
  if (page === "mcp") return kind === "mcp";
  return kind === "common" || kind === "tool_package";
}

export function ToolsSection({
  runtime,
  refreshToken,
  page,
  visible = true,
  commandStatus,
}: Readonly<{
  runtime: LlmWorkbenchRuntimePort;
  refreshToken: number;
  page: ToolDirectoryPage;
  visible?: boolean;
  commandStatus?: WorkbenchCommandStatusRuntime | undefined;
}>) {
  const [snapshot, setSnapshot] =
    useState<LlmWorkbenchManagedCatalogSnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    void refreshToken;
    let active = true;
    setLoading(true);
    setError(null);
    void runtime
      .managedCatalogSnapshot()
      .then((next) => {
        if (active) setSnapshot(next);
      })
      .catch((cause: unknown) => {
        if (active) {
          setError(runtimeErrorText(cause, "工具目录读取失败"));
        }
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [refreshToken, runtime]);

  const { runtimeByEntry, descriptorByRef, managedDescriptors } = useMemo(() => {
    const runtimeEntries = snapshot?.effective_runtime.entries ?? [];
    return {
      runtimeByEntry: new Map(runtimeEntries.map((entry) => [entry.entry_ref, entry])),
      descriptorByRef: new Map(snapshot?.descriptors.map((descriptor) => [descriptor.descriptor_ref, descriptor]) ?? []),
      managedDescriptors: new Set(runtimeEntries.flatMap((entry) => entry.descriptor_refs)),
    };
  }, [snapshot]);
  const entries = snapshot?.catalog.entries.filter((entry) => entryInDirectory(entry.entry_kind, page)) ?? [];
  const descriptors = snapshot?.descriptors.filter((descriptor) =>
    !managedDescriptors.has(descriptor.descriptor_ref) && entryInDirectory(descriptor.origin.source_kind, page),
  ) ?? [];
  const label = directoryLabels[page];
  return (
    <div className="llm-settings__sections llm-settings__simple-page">
      {page === "tools" && visible ? <CommandIsolationStatus runtime={commandStatus} refreshToken={refreshToken} /> : null}
      <section className="settings-group llm-settings__section">
        <header>
          <div>
            <h3>{label}</h3>
          </div>
          <Wrench size={19} aria-hidden="true" />
        </header>
        {error === null ? null : (
          <LlmSettingsNotice kind="error">{error}</LlmSettingsNotice>
        )}
        {loading && snapshot === null ? (
          <div className="llm-settings__placeholder" role="status">
            <LoaderCircle size={17} className="spin" aria-hidden="true" />
            正在读取{label}
          </div>
        ) : snapshot === null ? null : (
          <>
            <div className="llm-settings__catalog-summary">
              <span>目录 r{snapshot.catalog.catalog_revision}</span>
              <span>{entries.length + descriptors.length} 项</span>
            </div>
            <div className="llm-settings__catalog-list">
              {entries.length === 0 && descriptors.length === 0 ? (
                <p className="llm-settings__muted">暂无条目</p>
              ) : null}
              {entries.map((entry) => {
                const runtimeEntry = runtimeByEntry.get(entry.entry_ref);
                const descriptors = (runtimeEntry?.descriptor_refs ?? [])
                  .map((ref) => descriptorByRef.get(ref))
                  .filter(
                    (item): item is LlmWorkbenchToolDescriptor =>
                      item !== undefined,
                  );
                return (
                  <article
                    key={entry.entry_ref}
                    className="llm-settings__catalog-row"
                  >
                    <div>
                      <strong>
                        {entry.display_name ??
                          entry.package_id ??
                          entry.server_ref ??
                          entry.entry_ref}
                      </strong>
                      <small>{toolSourceLabels[entry.entry_kind]}</small>
                    </div>
                    <span data-state={runtimeEntry?.runtime_state ?? "dormant"}>
                      {runtimeEntry?.runtime_state === "available"
                        ? entry.entry_kind === "skill"
                          ? "材料已就绪"
                          : "可用"
                        : runtimeEntry?.runtime_state === "degraded"
                          ? "降级"
                          : runtimeEntry?.runtime_state === "unavailable"
                            ? "不可用"
                            : "未激活"}
                    </span>
                    <div className="llm-settings__catalog-descriptors">
                      {descriptors.length === 0 ? (
                        <small>
                          {llmWorkbenchErrorText(
                            runtimeEntry?.reason_code,
                            entry.description ?? "无执行描述符",
                          )}
                        </small>
                      ) : (
                        descriptors.map((descriptor) => (
                          <div key={descriptor.descriptor_ref}>
                            <strong>{descriptor.display_name}</strong>
                            <span>{descriptor.description}</span>
                            <small>
                              {toolSourceLabels[descriptor.origin.source_kind]}{" "}
                              · {toolEffectLabels[descriptor.effect_class]} ·{" "}
                              {descriptor.timeout_ms.toLocaleString()} ms
                            </small>
                            <small>
                              受沙箱约束 ·{" "}
                              {descriptor.security.permission_refs.length}{" "}
                              项权限
                            </small>
                          </div>
                        ))
                      )}
                    </div>
                  </article>
                );
              })}
              {descriptors.map((descriptor) => (
                  <article
                    key={descriptor.descriptor_ref}
                    className="llm-settings__catalog-row"
                  >
                    <div>
                      <strong>{descriptor.display_name}</strong>
                      <small>运行时内置</small>
                    </div>
                    <span data-state={descriptor.health.state ?? "available"}>
                      {descriptor.health.state === "unavailable"
                        ? "不可用"
                        : descriptor.health.state === "degraded"
                          ? "降级"
                          : descriptor.health.state === "dormant"
                            ? "未激活"
                            : "可用"}
                    </span>
                    <div className="llm-settings__catalog-descriptors">
                      <span>{descriptor.description}</span>
                      <small>
                        {toolSourceLabels[descriptor.origin.source_kind]} ·{" "}
                        {toolEffectLabels[descriptor.effect_class]} ·{" "}
                        {descriptor.timeout_ms.toLocaleString()} ms
                      </small>
                      <small>
                        受沙箱约束 ·{" "}
                        {descriptor.security.permission_refs.length} 项权限
                      </small>
                    </div>
                  </article>
                ))}
            </div>
          </>
        )}
      </section>
    </div>
  );
}
