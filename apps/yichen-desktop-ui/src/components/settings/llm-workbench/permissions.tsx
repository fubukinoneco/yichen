import { FolderOpen, LoaderCircle, RefreshCw, Save } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  customDecisions, defaultReviewRisk, permissionMatches, permissionModes, reviewRiskLevels, reviewRiskModes,
  sameCustomRules, samePermissionCeiling, samePermissionList, sameReviewRisk, unknownRiskModes,
  type CustomDecision, type PermissionCeiling, type PermissionMode, type PermissionRead, type PermissionSnapshot,
  type PermissionTarget, type PermissionUpdate, type ReviewRiskRules, type ScopedDirectories, type WorkbenchPermissionRuntime,
} from "../../../platform/workbench-permissions.js";
import { interactiveConversationRuntime, type InteractiveProject, type InteractiveSession } from "../../../platform/interactive-conversation-runtime.js";
import { conversationSessionMutationId } from "../../../platform/conversation-session-runtime.js";
import { SettingsField, SettingsGroup, SettingsSaveStatus } from "../shared/settings-primitives.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "../settings-diagnostic.js";
import { fullApprovalHostCommandNotice, permissionModeLabels } from "./shared.js";

const decisionLabels: Readonly<Record<CustomDecision, string>> = {
  deny: "拒绝", allow: "允许", user_approval: permissionModeLabels.user_approval, auto_review: permissionModeLabels.auto_review,
};
const riskLabels = { low: "低风险", medium: "中风险", high: "高风险", unknown: "未知风险" } as const;
const riskDecisions = { allow: "直接允许", auto_review: "自动审查", user_approval: "每次问我" } as const;
const kindLabels = { local_owner: "本机身份", member: "注册成员", guest_ai: "访客的北辰中枢（AI）", native_software: "个人设备软件", host_framework: "本机北辰中枢（AI）" };
const featureLabels: Readonly<Record<string, string>> = {
  "project.read": "查看项目", "project.create": "新建项目", "project.create_session": "在项目中新建会话",
  "project.manage": "管理项目", "session.read": "查看会话", "session.create": "新建会话", "session.send": "发送及控制对话",
  "session.manage": "管理会话", "session.approve": "确认审批", "attachment.read": "查看附件",
  "attachment.attach": "管理附件", "agent.read": "查看智能体", "tool.execute": "调用工具",
  "plugin.read": "查看插件", "plugin.use": "在会话中使用插件", "voice.use": "使用语音",
};
const projectRights = ["read", "create_session", "manage"];
const sessionRights = ["read", "send", "manage", "approve"];
const rightLabels: Readonly<Record<string, string>> = {
  read: "查看", create_session: "新建会话", manage: "管理", send: "发送及控制对话", approve: "审批",
};
const rejected = new Set([
  "conversation.framework.permission_request_invalid", "conversation.framework.permission_revision_conflict",
  "conversation.framework.permission_subject_denied", "conversation.framework.permission_subject_unavailable",
  "conversation.framework.permission_option_unavailable", "conversation.framework.permission_capacity",
  "conversation.framework.grant_denied", "conversation.framework.permission_settings_denied",
  "conversation.framework.project_denied", "conversation.framework.session_denied",
  "conversation.framework.directory_access_conflict", "conversation.framework.directory_access_denied",
  "conversation.framework.directory_selection_busy", "conversation.framework.directory_selection_denied",
  "conversation.framework.directory_selection_invalid", "conversation.framework.directory_access_request_invalid",
]);

function toggled<T>(items: readonly T[], value: T, checked: boolean): readonly T[] {
  return checked ? [...new Set([...items, value])] : items.filter((item) => item !== value);
}
function requestFor(subject: string, target: PermissionTarget | null): PermissionRead {
  return { ...(subject ? { subject_id: subject } : {}), ...(subject && target ? { target } : {}) };
}
type DirectoryRuntime = Pick<typeof interactiveConversationRuntime, "listProjects" | "listSessions">;
type UnknownChange = PermissionUpdate | Readonly<{ kind: "revoke"; target: PermissionTarget; ref: string }> |
  Readonly<{ kind: "grant-directory"; target: PermissionTarget }>;

export function PermissionSettings({
  runtime, refreshToken, directoryRuntime = interactiveConversationRuntime,
}: Readonly<{
  runtime: WorkbenchPermissionRuntime; refreshToken: number; directoryRuntime?: DirectoryRuntime;
}>) {
  const [snapshot, setSnapshot] = useState<PermissionSnapshot | null>(null);
  const [mode, setMode] = useState<PermissionMode>("user_approval");
  const [rules, setRules] = useState<Readonly<Record<string, CustomDecision>>>({});
  const [risk, setRisk] = useState<ReviewRiskRules>(defaultReviewRisk);
  const [ceiling, setCeiling] = useState<PermissionCeiling | null>(null);
  const [grantRights, setGrantRights] = useState<readonly string[]>([]);
  const [subject, setSubject] = useState("");
  const [target, setTarget] = useState<PermissionTarget | null>(null);
  const [projects, setProjects] = useState<readonly InteractiveProject[]>([]);
  const [sessions, setSessions] = useState<readonly InteractiveSession[]>([]);
  const [nextProjects, setNextProjects] = useState<string | null>(null);
  const [nextSessions, setNextSessions] = useState<string | null>(null);
  const [directories, setDirectories] = useState<ScopedDirectories | null>(null);
  const [loading, setLoading] = useState(true);
  const [targetLoading, setTargetLoading] = useState(false);
  const [targetError, setTargetError] = useState(false);
  const [directoryError, setDirectoryError] = useState(false);
  const [saving, setSaving] = useState(false);
  const [unknown, setUnknown] = useState<UnknownChange | null>(null);
  const [notice, setNotice] = useState<{ text: string; code?: string | null; error?: boolean } | null>(null);
  const [readVersion, setReadVersion] = useState(0);
  const writing = useRef(false);
  const alive = useRef(false);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const defaultDirty = snapshot !== null && (mode !== snapshot.default_mode || !sameCustomRules(rules, snapshot.custom_rules)
    || !sameReviewRisk(risk, snapshot.review_risk_rules ?? defaultReviewRisk));
  const subjectDirty = ceiling !== null && snapshot?.subject != null && !samePermissionCeiling(ceiling, snapshot.subject.ceiling);
  const grantDirty = snapshot?.grant != null && !samePermissionList(grantRights, snapshot.grant.rights);
  const dirty = defaultDirty || subjectDirty || grantDirty;

  useEffect(() => {
    let live = true;
    if (writing.current || unknown !== null) return;
    setLoading(true);
    const promise = runtime.read(requestFor(subject, target));
    void promise.then((next) => {
      if (!live) return;
      setSnapshot(next);
      setMode(next.default_mode);
      setRules(next.custom_rules);
      setRisk(next.review_risk_rules ?? defaultReviewRisk);
      setCeiling(next.subject?.ceiling ?? null);
      setGrantRights(next.grant?.rights ?? []);
      setNotice(null);
    }, (error: unknown) => {
      if (live) {
        setSnapshot(null);
        setNotice({ text: "未能读取权限设置", code: settingsDiagnosticCode(error), error: true });
      }
    }).finally(() => { if (live) setLoading(false); });
    return () => { live = false; };
    // The parent never refreshes this view with a draft. Explicit reload follows discard.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runtime, subject, target, refreshToken, readVersion]);

  useEffect(() => {
    let live = true;
    setTargetLoading(true);
    void Promise.all([directoryRuntime.listProjects(), directoryRuntime.listSessions()]).then(([projectPage, sessionPage]) => {
      if (!live) return;
      setProjects(projectPage.projects); setNextProjects(projectPage.nextCursor);
      setSessions(sessionPage.sessions); setNextSessions(sessionPage.nextCursor);
      setTargetError(false);
    }, () => { if (live) setTargetError(true); }).finally(() => { if (live) setTargetLoading(false); });
    return () => { live = false; };
  }, [directoryRuntime, refreshToken, readVersion]);

  useEffect(() => {
    let live = true;
    setDirectories(null);
    setDirectoryError(false);
    if (target === null) return;
    void runtime.directories(target).then(
      (next) => { if (live) setDirectories(next); },
      () => { if (live) setDirectoryError(true); },
    );
    return () => { live = false; };
  }, [runtime, target, refreshToken, readVersion]);

  const selected = snapshot?.subjects.find((row) => row.subject_id === subject);
  const editable = selected?.core_admin === false && selected.status === "active";
  const locked = loading || saving || unknown !== null;
  const currentDirectories = directories !== null && target !== null && directories.project_id === target.project_id &&
    directories.conversation_id === target.conversation_id ? directories : null;
  const targetValue = target === null ? "" : target.conversation_id ? `session:${target.conversation_id}` : `project:${target.project_id}`;
  const setTargetValue = (value: string) => {
    if (!value) { setTarget(null); return; }
    const session = sessions.find((row) => value === `session:${row.session.conversation_id}`);
    const project = projects.find((row) => value === `project:${row.project_id}`);
    if (session) setTarget({ project_id: session.project_id, conversation_id: session.session.conversation_id });
    else if (project) setTarget({ project_id: project.project_id, conversation_id: null });
  };

  async function more() {
    if (targetLoading || (!nextProjects && !nextSessions)) return;
    setTargetLoading(true);
    try {
      const [projectPage, sessionPage] = await Promise.all([
        nextProjects ? directoryRuntime.listProjects(nextProjects) : null,
        nextSessions ? directoryRuntime.listSessions(nextSessions) : null,
      ]);
      if (!alive.current) return;
      if (projectPage) { setProjects((previous) => [...previous, ...projectPage.projects]); setNextProjects(projectPage.nextCursor); }
      if (sessionPage) { setSessions((previous) => [...previous, ...sessionPage.sessions]); setNextSessions(sessionPage.nextCursor); }
      setTargetError(false);
    } catch {
      if (alive.current) setTargetError(true);
    } finally {
      if (alive.current) setTargetLoading(false);
    }
  }

  async function mutate(change: UnknownChange, effect: () => Promise<void | false>) {
    if (writing.current || locked) return;
    writing.current = true;
    setSaving(true);
    setNotice(null);
    try {
      const result = await effect();
      if (alive.current && result !== false) setNotice({ text: change.kind === "revoke" ? "文件夹授权已撤销"
        : change.kind === "grant-directory" ? "已添加只读文件夹" : "权限设置已保存" });
    } catch (cause) {
      if (!alive.current) return;
      const code = settingsDiagnosticCode(cause);
      const known = code !== null && rejected.has(code);
      if (!known) setUnknown(change);
      setNotice({ text: known ? "未保存，请核对当前设置或保留草稿" : "保存结果待核对，未重复提交", code, error: true });
    } finally {
      writing.current = false;
      if (alive.current) setSaving(false);
    }
  }

  function save(change: PermissionUpdate) {
    void mutate(change, async () => {
      const result = await runtime.write(change);
      if (!alive.current) return;
      setSnapshot((current) => current === null ? null :
        result.kind === "defaults" ? { ...current, ...result } :
          result.kind === "subject" ? { ...current, subject: result } : { ...current, grant: result });
      if (result.kind === "subject") setCeiling(result.ceiling);
      if (result.kind === "grant") setGrantRights(result.rights);
      if (result.kind === "defaults") setRisk(result.review_risk_rules ?? defaultReviewRisk);
    });
  }

  function updateDirectories(next: ScopedDirectories, expectedRevision: number) {
    setDirectories(next);
    setSnapshot((current) => {
      const grant = current?.grant;
      if (!current || grant == null || grant.revision !== expectedRevision ||
        grant.target.project_id !== next.project_id || grant.target.conversation_id !== next.conversation_id) return current;
      return { ...current, grant: { ...grant, revision: next.revision } };
    });
  }

  function grantDirectory(scope: PermissionTarget, expectedRevision: number) {
    void mutate({ kind: "grant-directory", target: scope }, async () => {
      const next = await runtime.grantReadDirectory(scope, expectedRevision, conversationSessionMutationId());
      if (next === null) return false;
      if (alive.current) updateDirectories(next, expectedRevision);
    });
  }

  async function reconcile() {
    if (unknown === null || writing.current) return;
    writing.current = true;
    setSaving(true);
    try {
      if (unknown.kind === "revoke" || unknown.kind === "grant-directory") {
        const next = await runtime.directories(unknown.target);
        if (!alive.current) return;
        setDirectories(next);
        setNotice({ text: unknown.kind === "grant-directory" ? "已重新读取文件夹授权，请核对列表"
          : next.grants.some((row) => row.grant_ref === unknown.ref) ? "文件夹授权仍有效" : "文件夹授权已撤销" });
      } else {
        const next = await runtime.read(requestFor(subject, target));
        if (!alive.current) return;
        const confirmed = permissionMatches(unknown, next);
        setSnapshot(next);
        if (unknown.kind !== "defaults" && !defaultDirty || unknown.kind === "defaults" && confirmed) {
          setMode(next.default_mode); setRules(next.custom_rules);
          setRisk(next.review_risk_rules ?? defaultReviewRisk);
        }
        if (unknown.kind !== "subject" && !subjectDirty || unknown.kind === "subject" && confirmed) {
          setCeiling(next.subject?.ceiling ?? null);
        }
        if (unknown.kind !== "grant" && !grantDirty || unknown.kind === "grant" && confirmed) {
          setGrantRights(next.grant?.rights ?? []);
        }
        setNotice({ text: confirmed ? "已核对保存结果" : "当前设置与提交不同，草稿已保留", error: !confirmed });
      }
      setUnknown(null);
    } catch (cause) {
      if (alive.current) setNotice({ text: "仍无法核对保存结果", code: settingsDiagnosticCode(cause), error: true });
    } finally {
      writing.current = false;
      if (alive.current) setSaving(false);
    }
  }

  const checks = (values: readonly string[], chosen: readonly string[], labels: Readonly<Record<string, string>>,
    change: (value: string, checked: boolean) => void, disabled = false) => (
    <div className="llm-settings__choice-grid">{values.map((value) => (
      <label className="llm-settings__choice" key={value}>
        <input type="checkbox" checked={chosen.includes(value)} disabled={locked || disabled}
          onChange={(event) => change(value, event.currentTarget.checked)} />
        <span>{labels[value] ?? value}</span>
      </label>
    ))}</div>
  );
  const controls = (changed: boolean, onSave: () => void, onReset: () => void, label: string, disabled = false) => (
    <SettingsSaveStatus message={changed ? "修改尚未保存" : "没有待保存的修改"}>
      {changed ? <button type="button" className="settings-button" disabled={locked} onClick={onReset}>放弃此处修改</button> : null}
      <button type="button" className="settings-button" disabled={locked || disabled || !changed} onClick={onSave}>
        <Save size={16} aria-hidden="true" />{label}
      </button>
    </SettingsSaveStatus>
  );
  const models = new Map<string, PermissionSnapshot["models"]>();
  for (const option of snapshot?.models ?? []) models.set(option.channel_id, [...(models.get(option.channel_id) ?? []), option]);
  const knownModels = new Set(snapshot?.models.map((option) => option.ref));
  const toolRefs = [...new Set([...(snapshot?.tool_refs ?? []), ...Object.keys(rules)])];

  return <div className="llm-permission-settings llm-settings__sections" data-settings-dirty={dirty}
    data-settings-pending={saving || unknown !== null} aria-busy={loading || saving}>
    {loading ? <p role="status"><LoaderCircle size={16} className="spin" aria-hidden="true" /> 正在读取权限</p> : null}
    {notice ? <div role={notice.error ? "alert" : "status"}><span>{notice.text}</span><SettingsDiagnostic code={notice.code} /></div> : null}
    {unknown ? <button type="button" className="settings-button" disabled={saving} onClick={() => void reconcile()}>
      <RefreshCw size={16} aria-hidden="true" />重新核对权限</button> : null}
    {!locked && snapshot === null ? <button type="button" className="settings-button" onClick={() => setReadVersion((value) => value + 1)}>重新读取权限</button> : null}
    {!locked && dirty ? <button type="button" className="settings-button" onClick={() => setReadVersion((value) => value + 1)}>放弃草稿并重新读取</button> : null}
    {snapshot === null ? null : <>
      <SettingsGroup title="默认审批">
        <SettingsField label="新会话审批模式"><select value={mode} disabled={locked || subjectDirty || grantDirty}
          onChange={(event) => { const value = permissionModes.find((item) => item === event.currentTarget.value); if (value) setMode(value); }}>
          {permissionModes.map((item) => <option key={item} value={item}>{permissionModeLabels[item]}</option>)}
        </select></SettingsField>
        {mode === "full" ? <p className="settings-status">{fullApprovalHostCommandNotice}</p> : null}
        <details><summary>按风险辅助审批</summary>
          {reviewRiskLevels.map((level) => <SettingsField key={level} label={riskLabels[level]}>
            <select value={risk[level]} disabled={locked || subjectDirty || grantDirty}
              onChange={(event) => {
                const selected = reviewRiskModes.find((value) => value === event.currentTarget.value);
                if (selected && (level !== "unknown" || selected !== "allow")) {
                  setRisk((current) => ({ ...current, [level]: selected }));
                }
              }}>
              {(level === "unknown" ? unknownRiskModes : reviewRiskModes).map((value) =>
                <option key={value} value={value}>{riskDecisions[value]}</option>)}
            </select>
          </SettingsField>)}
        </details>
        <details><summary>自定义工具审批</summary>
          {toolRefs.length === 0 ? <p className="settings-status">暂无可配置工具</p> : toolRefs.map((ref) => (
            <SettingsField key={ref} label={ref} wide><select value={Object.hasOwn(rules, ref) ? rules[ref] : ""}
              disabled={locked || subjectDirty || grantDirty}
              onChange={(event) => {
                const selectedRule = customDecisions.find((item) => item === event.currentTarget.value);
                setRules((current) => {
                  const next = { ...current };
                  if (selectedRule) next[ref] = selectedRule; else delete next[ref];
                  return next;
                });
              }}>
              <option value="">由工具决定</option>
              {customDecisions.map((item) => <option key={item} value={item} disabled={!snapshot.tool_refs.includes(ref)}>{decisionLabels[item]}</option>)}
            </select></SettingsField>
          ))}
        </details>
        {controls(defaultDirty, () => save({ kind: "defaults", expected_revision: snapshot.revision, default_mode: mode,
          custom_rules: rules, review_risk_rules: risk }),
          () => { setMode(snapshot.default_mode); setRules(snapshot.custom_rules);
            setRisk(snapshot.review_risk_rules ?? defaultReviewRisk); }, "保存默认审批")}
      </SettingsGroup>
      <SettingsGroup title="成员、设备与助手权限">
        {snapshot.server_status !== "ready" ? <p className="settings-status" role="status">
          {snapshot.server_status === "not_configured" ? "本机服务器尚未登记" : "本机服务器名单暂不可读"}
        </p> : null}
        <SettingsField label="授权对象"><select value={subject} disabled={locked || dirty} onChange={(event) => setSubject(event.currentTarget.value)}>
          <option value="">选择授权对象</option>
          {snapshot.subjects.map((row) => <option value={row.subject_id} key={row.subject_id}>
            {row.display_name}（{kindLabels[row.kind]} · {row.core_admin ? "核心管理员" : row.status === "active" ? "有效" : row.status === "inactive" ? "未启用" : "资格未确认"}）
          </option>)}
        </select></SettingsField>
        {selected?.core_admin ? <p className="settings-status">核心管理员默认拥有全部对话操作权限。</p> : null}
        {ceiling !== null && editable ? <fieldset className="llm-settings__choice-fieldset" disabled={defaultDirty || grantDirty}>
          <fieldset className="llm-settings__choice-fieldset"><legend>可用功能</legend>
            {checks(snapshot.features, ceiling.features, featureLabels, (value, checked) => setCeiling({ ...ceiling, features: toggled(ceiling.features, value, checked) }))}
          </fieldset>
          <fieldset className="llm-settings__choice-fieldset"><legend>可用审批模式</legend>
            {permissionModes.map((item) => <label className="llm-settings__choice" key={item}>
              <input type="checkbox" checked={ceiling.allowed_modes.includes(item)} disabled={locked || item === "user_approval"}
                onChange={(event) => setCeiling({ ...ceiling, allowed_modes: toggled(ceiling.allowed_modes, item, event.currentTarget.checked) })} />
              <span>{permissionModeLabels[item]}</span>
            </label>)}
          </fieldset>
          <fieldset className="llm-settings__choice-fieldset"><legend>可用的服务连接与模型</legend>
            {models.size === 0 ? <p className="settings-status">暂无可授权的模型</p> : null}
            {[...models].map(([channel, options]) => <fieldset className="llm-settings__choice-fieldset" key={channel}>
              <legend>{channel}</legend>
              <label className="llm-settings__choice"><input type="checkbox" checked={options.every((option) => ceiling.model_refs.includes(option.ref))}
                disabled={locked} onChange={(event) => {
                  const refs = options.map((option) => option.ref);
                  setCeiling({ ...ceiling, model_refs: event.currentTarget.checked ? [...new Set([...ceiling.model_refs, ...refs])]
                    : ceiling.model_refs.filter((ref) => !refs.includes(ref)) });
                }} /><span>选择此连接下列出的模型</span></label>
              {checks(options.map((option) => option.ref), ceiling.model_refs, Object.fromEntries(options.map((option) => [option.ref, option.display_name])),
                (value, checked) => setCeiling({ ...ceiling, model_refs: toggled(ceiling.model_refs, value, checked) }))}
            </fieldset>)}
            {checks(ceiling.model_refs.filter((ref) => !knownModels.has(ref)), ceiling.model_refs, {},
              (value, checked) => setCeiling({ ...ceiling, model_refs: toggled(ceiling.model_refs, value, checked) }))}
          </fieldset>
          <details><summary>可用工具</summary>
            {checks([...new Set([...snapshot.tool_refs, ...ceiling.tool_refs])], ceiling.tool_refs, {},
              (value, checked) => setCeiling({ ...ceiling, tool_refs: toggled(ceiling.tool_refs, value, checked) }))}
          </details>
          {controls(subjectDirty, () => { if (snapshot.subject) save({ kind: "subject", subject_id: subject,
            expected_revision: snapshot.subject.revision, ceiling }); }, () => setCeiling(snapshot.subject?.ceiling ?? null), "保存授权对象的权限")}
        </fieldset> : null}
      </SettingsGroup>
      <SettingsGroup title="项目与会话授权">
        <SettingsField label="授权范围"><select value={targetValue} disabled={locked || dirty || targetLoading}
          onChange={(event) => setTargetValue(event.currentTarget.value)}>
          <option value="">选择项目或会话</option>
          <optgroup label="项目">{projects.map((row) => <option key={row.project_id} value={`project:${row.project_id}`}>{row.title}</option>)}</optgroup>
          <optgroup label="会话">{sessions.map((row) => <option key={row.session.conversation_id} value={`session:${row.session.conversation_id}`}>{row.title}</option>)}</optgroup>
        </select></SettingsField>
        {targetError ? <p role="alert">未能读取项目与会话</p> : null}
        {nextProjects || nextSessions ? <button type="button" className="settings-button" disabled={locked || targetLoading}
          onClick={() => void more()}>读取更多项目与会话</button> : null}
        {snapshot.grant !== null && editable && target !== null ? <fieldset className="llm-settings__choice-fieldset" disabled={defaultDirty || subjectDirty}>
          {checks(target.conversation_id ? sessionRights : projectRights, grantRights, rightLabels,
            (value, checked) => setGrantRights(toggled(grantRights, value, checked)))}
          {controls(grantDirty, () => { if (snapshot.grant) save({ kind: "grant", expected_revision: snapshot.grant.revision,
            subject_id: subject, target, rights: grantRights }); }, () => setGrantRights(snapshot.grant?.rights ?? []), "保存项目或会话授权")}
        </fieldset> : null}
      </SettingsGroup>
      {target !== null ? <SettingsGroup title={target.conversation_id === null ? "项目只读文件夹" : "会话额外文件夹"}
        actions={<div className="settings-actions">
          <button type="button" className="settings-button" disabled={locked || dirty || currentDirectories === null}
            onClick={() => { if (currentDirectories) grantDirectory(target, currentDirectories.revision); }}>
            <FolderOpen size={16} aria-hidden="true" />授权只读文件夹
          </button>
          <button type="button" className="settings-button" disabled={locked || dirty}
            title="重新读取文件夹授权" aria-label="重新读取文件夹授权" onClick={() => setReadVersion((value) => value + 1)}>
            <RefreshCw size={16} aria-hidden="true" />
          </button>
        </div>}>
        <p className="settings-status">新授权仅允许此{target.conversation_id === null ? "项目" : "会话"}查看所选文件夹的目录、列出压缩包成员和查看 ZIP 包内的文本。不授予修改文件、运行命令、联网或对外发布的权限。</p>
        {directoryError ? <p role="alert">未能读取文件夹授权</p> : currentDirectories === null ? <p role="status">正在读取文件夹授权</p>
          : currentDirectories.grants.length === 0 ? <p className="settings-status">没有额外文件夹授权</p>
            : currentDirectories.grants.map((row) => <div className="settings-field" key={row.grant_ref}>
              <span>{row.display_path ?? "目录不可读"}（{row.access === "read" ? "只读" : "读写"}）</span>
              <button type="button" className="settings-button" disabled={locked || dirty} onClick={() => {
                void mutate({ kind: "revoke", target, ref: row.grant_ref }, async () => {
                  const next = await runtime.revokeDirectory(target, row.grant_ref, currentDirectories.revision);
                  if (alive.current) updateDirectories(next, currentDirectories.revision);
                });
              }}>撤销</button>
            </div>)}
      </SettingsGroup> : null}
    </>}
  </div>;
}
