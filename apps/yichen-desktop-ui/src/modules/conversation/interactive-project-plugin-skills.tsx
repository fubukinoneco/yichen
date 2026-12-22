import { BookOpen, FileText, Plus, RefreshCw, Unlink } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { ProjectPluginSkillCurrentReason, ProjectPluginView } from "../../platform/interactive-project-plugin-runtime.js";
import type { ArchivedProjectSkill } from "../../platform/project-plugin-archive-runtime.js";
import type {
  ProjectPluginBoundSkill, ProjectPluginSkillOperation, ProjectPluginSkillRuntime,
} from "../../platform/project-plugin-skill-runtime.js";
import { interactiveErrorCode } from "./interactive-session-state.js";
import { projectPluginCleanupNotice } from "./project-plugin-cleanup-notice.js";
import "./interactive-project-plugin-skills.css";

const legacyStatus: Record<ProjectPluginSkillCurrentReason, string> = {
  skill_replaced_or_withdrawn: "原导航 Skill 已被替换或撤销。",
  workbench_use_disabled: "导航 Skill 已登记，尚未允许工作台使用。",
  skill_not_loaded: "导航技能（Skill）已登记，工具与技能（序轨协议）尚未加载这项技能。",
  sequence_owner_unavailable: "暂时无法核对工具与技能（序轨协议）中的导航技能。",
  skill_access_revision_changed: "导航 Skill 的登记待重新核对。",
};
const registrationStatus = {
  current: "已核验",
  not_current: "非当前登记",
  unavailable: "暂无法核对",
} as const;
const knownRefusals = new Map([
  ["project_plugin_archive_skill_limit_exceeded", "已达项目 Skill 绑定上限。可在全局设置中调整上限，或先解除一项。"],
  ["project_plugin_archive_skill_not_applied", "Skill 绑定未变更。请核对 ZIP 格式、登记状态或项目绑定。"],
  ["project_plugin_skill_kind_conflict", "已登记旧导航 Skill，不能在同一项目混用完整 Skill 包。"],
  ["project_plugin_operation_pending", "项目已有待核对的操作。本次未修改。"],
  ["project_plugin_binding_conflict", "项目插件状态已变更。本次未修改。"],
  ["project_plugin_archive_dialog_busy", "上一个系统对话框还未关闭。本次未修改。"],
  ["project_plugin_archive_dialog_timed_out", "系统对话框等待超时。本次未修改。"],
]);
type Feedback = Readonly<{ operation?: ProjectPluginSkillOperation; message: string; error?: true; reload?: object }>;

export function useProjectPluginSkillChanges(runtime: ProjectPluginSkillRuntime | undefined, active: boolean,
  owner: object, refresh: () => Promise<void>, allowed: () => boolean) {
  const scope = useMemo(() => ({ owner, runtime }), [owner, runtime]);
  const current = useRef<typeof scope | null>(scope);
  current.current = scope;
  const gate = useRef<typeof scope | null>(null);
  const latest = useRef({ refresh, allowed });
  latest.current = { refresh, allowed };
  const [running, setRunning] = useState<Readonly<{ scope: typeof scope; projectId: string; label: string }> | null>(null);
  const [feedback, setFeedback] = useState<Readonly<{ scope: typeof scope; rows: ReadonlyMap<string, Feedback> }> | null>(null);
  const forProject = (projectId: string) => feedback?.scope === scope ? feedback.rows.get(projectId) : undefined;

  useEffect(() => {
    current.current = scope;
    return () => { if (current.current === scope) current.current = null; };
  }, [scope]);

  async function execute(operation: ProjectPluginSkillOperation, receiptOnly: boolean) {
    const id = operation.request.project_id;
    if (!active || !runtime || current.current !== scope || gate.current === scope || !latest.current.allowed() ||
      (!receiptOnly && forProject(id)?.operation !== undefined)) return;
    gate.current = scope;
    const label = operation.action === "add" ? "添加" : "解除绑定";
    setRunning({ scope, projectId: id, label: receiptOnly ? "正在核对原 Skill 操作" : `正在处理 Skill ${label}` });
    const report = (value: Feedback) => {
      if (current.current !== scope) return;
      setFeedback((before) => ({ scope, rows: new Map(before?.scope === scope ? before.rows : []).set(id, value) }));
    };
    try {
      const result = await (receiptOnly ? runtime.receipt(operation) : runtime.mutate(operation));
      if (current.current !== scope) return;
      if (result.status === "unknown" || result.status === "pending") {
        report({ operation, error: true, message: result.status === "pending" ? `原${label}操作尚未完成。` : "未找到原回执，不能确认变更结果。" });
      } else {
        report({ reload: {}, message: result.status === "committed" ? (operation.action === "add" ? "已添加项目 Skill。" :
          "已解除这份项目 Skill 的绑定。" + projectPluginCleanupNotice(result.privateMaterialCleanup)) :
          result.status === "cancelled" ? "操作已取消，绑定未变更。" : "操作未生效，原绑定已保留。" });
        if (result.status === "committed") {
          // The mutation is settled even if the surrounding project directory cannot refresh.
          try { await latest.current.refresh(); } catch { /* The page also reloads its own authoritative view. */ }
        }
      }
    } catch (cause) {
      const code = interactiveErrorCode(cause);
      const reason = code.slice(code.lastIndexOf(".") + 1);
      const known = !receiptOnly && knownRefusals.get(reason);
      if (known) report({ error: true, message: known, ...(reason === "project_plugin_operation_pending" ||
        reason === "project_plugin_binding_conflict" ? { reload: {} } : {}) });
      else report({ operation, error: true, message: receiptOnly ? "无法核对原 Skill 操作。" : `未能确认${label}结果。请核对原操作，不要重复提交。` });
    } finally {
      if (gate.current === scope) gate.current = null;
      if (current.current === scope) setRunning(null);
    }
  }

  return { available: runtime !== undefined, busy: running?.scope === scope, inFlight: () => gate.current === scope, forProject,
    progress: (projectId: string) => running?.scope === scope && running.projectId === projectId ? running.label : undefined,
    mutate: (operation: ProjectPluginSkillOperation) => execute(operation, false),
    receipt: (operation: ProjectPluginSkillOperation) => execute(operation, true) };
}

type SkillChanges = ReturnType<typeof useProjectPluginSkillChanges>;
type Binding = NonNullable<ProjectPluginView["binding"]>;

export function ProjectPluginSkills({ view, binding, changes, canManage, disabled, inspectLegacyDraft }: Readonly<{
  view: ProjectPluginView; binding: Binding; changes: SkillChanges; canManage: boolean; disabled: boolean;
  inspectLegacyDraft?: () => Promise<ArchivedProjectSkill>;
}>) {
  const headingId = useId();
  const rows = binding.archive_skills ?? [];
  const feedback = changes.forProject(view.project_id);
  const progress = changes.progress(view.project_id);
  const pending = feedback?.operation ?? view.skill_change_pending;
  const mayWrite = canManage && changes.available;
  const locked = disabled || view.pending !== undefined || pending !== undefined;
  const legacyRegistration = binding.skill_current !== undefined;
  const legacy = binding.skill_current === true && binding.state === "active" && binding.grants_complete ? "导航 Skill 已就绪" :
    binding.skill_current_reason !== undefined ? legacyStatus[binding.skill_current_reason] :
    binding.skill_current !== undefined ? "导航 Skill 的登记或目录权限待核对。" : null;
  function change(row?: ProjectPluginBoundSkill) {
    if (!mayWrite || locked || (!row && legacyRegistration)) return;
    const request = { project_id: view.project_id, plugin_id: binding.plugin_id, expected_revision: view.revision,
      mutation_id: conversationSessionMutationId() };
    void changes.mutate(row ? { action: "remove", request: { ...request, slot: row.slot } } : { action: "add", request });
  }
  return <section className="project-plugin-skills" aria-labelledby={headingId}>
    <header className="interactive-plugins__toolbar project-plugin-skills__header">
      <h3 id={headingId}><BookOpen size={16} aria-hidden="true" />项目技能（Skill）</h3>
      {mayWrite ? <button type="button" className="interactive-session__control" title="选择单份 Agent Skills ZIP"
        disabled={locked || legacyRegistration} onClick={() => change()}><Plus size={15} aria-hidden="true" />添加 Skill</button> : null}
    </header>
    {progress ? <p role="status">{progress}</p> : feedback ? <p role={feedback.error ? "alert" : "status"}>{feedback.message}</p> : null}
    {pending !== undefined ? <div className="interactive-plugins__actions">
      {feedback?.error !== true ? <span>有一项 Skill 操作待核对。</span> : null}
      {mayWrite ? <button type="button" className="interactive-session__control" disabled={disabled || view.pending !== undefined}
        onClick={() => void changes.receipt(pending)}><RefreshCw size={15} aria-hidden="true" />核对原 Skill 操作</button> : null}
    </div> : null}
    {rows.length === 0 ? <p className="project-plugin-skills__muted">尚未绑定完整 Skill。</p> :
      <ul className="project-plugin-skills__list" aria-label="已绑定的完整 Skill">
        {rows.map((row) => <li key={row.slot} className="project-plugin-skills__row">
          <div>
            <strong>{row.name}</strong>
            <dl className="project-plugin-skills__status">
              <div><dt>技能登记（序轨协议）</dt><dd>{registrationStatus[row.registration_status]}</dd></div>
              <div><dt>项目绑定</dt><dd>{row.bound ? "已绑定" : "已保存，待核对"}</dd></div>
              <div><dt>北辰中枢（AI）</dt><dd>{row.beichen_available ? "可发现" : "未确认可发现"}</dd></div>
              <div><dt>工作台</dt><dd>{row.workbench_available ? "可借用" : row.current ? "不可借用" : "未确认可借用"}</dd></div>
            </dl>
          </div>
          {mayWrite ? <button type="button" className="interactive-session__control" title="解除这份 Skill 的项目绑定"
            aria-label={`解除 ${row.name} 的绑定`} disabled={locked} onClick={() => change(row)}>
            <Unlink size={15} aria-hidden="true" />解除</button> : null}
        </li>)}
      </ul>}
    {legacy ? <p role="status">{legacy}</p> : null}
    {legacyRegistration && mayWrite ? <p className="project-plugin-skills__muted">已登记旧导航 Skill，此项目不能同时绑定完整 Skill 包。</p> : null}
    {inspectLegacyDraft && binding.archive_draft_present !== false ? <LegacyProjectSkillDraft
      key={`${view.project_id}/${binding.plugin_id}/${view.revision}`} inspect={inspectLegacyDraft} disabled={disabled}
      known={binding.archive_draft_present === true} /> : null}
  </section>;
}

function LegacyProjectSkillDraft({ inspect, disabled, known }: Readonly<{
  inspect: () => Promise<ArchivedProjectSkill>; disabled: boolean; known: boolean;
}>) {
  const [draft, setDraft] = useState<ArchivedProjectSkill | "loading" | "failed" | null>(null);
  const contentId = useId();
  return <div className="project-plugin-skills__draft">
    {known ? <p className="project-plugin-skills__muted">旧包导航原稿：未验证、未登记。</p> : null}
    <button type="button" className="interactive-session__control" aria-expanded={draft !== null} aria-controls={contentId}
      disabled={disabled || draft === "loading"} onClick={() => {
        if (draft !== null) { setDraft(null); return; }
        setDraft("loading");
        void inspect().then(setDraft, () => setDraft("failed"));
      }}><FileText size={15} aria-hidden="true" />{draft === null ? "查看旧包导航原稿" : "收起旧包导航原稿"}</button>
    <div id={contentId} hidden={draft === null}>
      {draft === "loading" ? <p role="status">正在读取导航原稿</p> : draft === "failed" ?
        <p role="alert">无法读取旧包导航原稿。</p> : draft?.status === "absent" ?
          <p role="status">没有旧包导航原稿。</p> : draft?.status === "unverified" ?
            <label className="interactive-dialog-field project-plugin-skills__original">
              <strong>{draft.summary}</strong><span>旧包原稿 · 未验证、未登记</span>
              <textarea aria-label="旧包导航原稿正文" readOnly rows={9} value={draft.navigation} />
            </label> : null}
    </div>
  </div>;
}
