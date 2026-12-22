import { Archive, FolderOpen } from "lucide-react";
import { useRef, useState } from "react";
import type {
  ImportedProjectPlugin, ProjectArchiveDestination, ProjectArchiveParts,
  ProjectPluginArchivePreview, ProjectPluginArchiveRuntime,
} from "../../platform/project-plugin-archive-runtime.js";
import { PROJECT_BUNDLE_V2 } from "../../platform/project-plugin-archive-runtime.js";
import { LocalConfirmationForm } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

type Mode = "export" | "import";
type Target = Readonly<{ project_id: string; revision: number }>;
type Draft = Readonly<{ owner: object; mode: Mode; preview: ProjectPluginArchivePreview }>;
const legacyNotice = "旧版项目包只保存了导航草稿，未在工具与技能（序轨协议）中登记技能（Skill）。";
const parts = ["skill", "folders", "chats"] as const;
const partNames = { skill: "导航 Skill", folders: "项目文件夹", chats: "项目对话记录" } as const;
const initialSelection = (preview: ProjectPluginArchivePreview): ProjectArchiveParts => ({
  include_skill: preview.parts.skill.present, include_folders: false, include_chats: false,
  ...(preview.format === PROJECT_BUNDLE_V2 ? { include_pages: preview.pages.length > 0 } : {}),
});

function friendlyError(cause: unknown, writing: boolean): string {
  const code = interactiveErrorCode(cause);
  if (code.endsWith("_complete_selection_required")) return "完整插件必须包含所有已绑定的 Skill 和自制页，不能拆开导出。";
  if (code.endsWith("_legacy_material_conflict")) return "旧导航草稿与完整插件版本不兼容，原材料均未删除。";
  if (code.endsWith("_complete_material_unavailable")) return "未能核实完整的 Skill 或页面原件，不能打包为可用插件。";
  if (code === "conversation.framework.project_plugin_archive_dialog_timed_out") return "系统对话框等待超时，本次未写入。请关闭该窗口，再重新打开导入或打包。";
  if (code === "conversation.framework.project_plugin_archive_dialog_busy") return "上一个系统对话框还没关闭，本次未写入。请先关闭该窗口。";
  if (code.endsWith("_partial_retained")) return "导入未完成。已写入的文件会保留，请先检查目标目录，不要重复提交。";
  if (code.endsWith("_invalid") || code.endsWith("_unrecognized")) return "未识别到项目插件 ZIP。通用分发 ZIP 请从模组仓库入口导入。";
  if (code.endsWith("_conflict") || code.endsWith("_expired")) return "原项目或 ZIP 预览已经变化，请关闭后重新打开。";
  if (code.endsWith("_denied")) return "当前入口没有此项目或目录的权限。";
  if (code.endsWith("_capacity") || code.endsWith("_too_large")) return "所选内容超出项目 ZIP 的大小限制。";
  if (code.endsWith("_exists") || code.endsWith("_destination_in_use")) return "所选位置已有内容，不会覆盖。";
  return writing ? "未能确认操作结果。请先检查项目或保存位置，不要重复提交。"
    : "无法读取项目插件 ZIP。请检查文件和目录后重试。";
}

function incompleteImport(value: Readonly<{ status: "unknown" | "not_ready"; phase: string; reason: string; skill_limit?: number }>) {
  if (value.reason === "partial_retained") return "导入中断，已写入的材料仍在。请先检查原项目，不要重复导入。";
  if (value.status === "unknown") return value.phase === "skills"
    ? "无法确认 Skill 注册结果。请重新选择同一份 ZIP 核对原回执，不会再次发起注册。"
    : "未能确认原导入结果。请先核对项目，不要重复提交。";
  switch (value.reason) {
    case "skill_limit_exceeded":
      return `包内 Skill 数超过当前上限${value.skill_limit === undefined ? "" : `（${value.skill_limit}）`}。请到「设置 → 对话工作台 → 插件」调整后重新预览。`;
    case "skill_not_staged":
      return "项目和材料已保存，但工具与技能（序轨协议）尚未就绪，还没有提交技能登记。请等北辰中枢（AI）就绪后重新选择同一份 ZIP，确认继续原项目。";
    case "skill_not_applied":
      return "项目已保留，技能（Skill）未绑定，自制页尚未开放。请核对原项目和工具与技能（序轨协议）中的登记记录，重复导入不会重新注册。";
    case "original_binding_unavailable":
      return "无法核实原项目的绑定关系，未创建副本。请检查原项目是否仍在。";
    case "original_material_changed":
      return "原项目的目录、Skill 或自制页与上次导入不一致。已保留原项目，不会覆盖。";
    default:
      return value.phase === "pages" ? "自制页未通过核对，尚未启用。请检查原项目和页面材料。"
        : "未能核实原项目的 Skill 或自制页，未标记为已就绪。";
  }
}

export function useProjectPluginArchives(runtime: ProjectPluginArchiveRuntime | undefined, owner: object) {
  const current = useRef(owner);
  current.current = owner;
  const activeRequest = useRef<object | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [running, setRunning] = useState<object | null>(null);
  const [feedback, setFeedback] = useState<Readonly<{ owner: object; notice?: string; error?: string; failedWrite?: true }> | null>(null);
  const dialog = draft?.owner === owner ? draft : null;
  const busy = running === owner;
  const same = () => current.current === owner;
  const error = feedback?.owner === owner ? feedback.error ?? null : null;
  const notice = feedback?.owner === owner ? feedback.notice ?? null : null;
  const blockedWrite = feedback?.owner === owner && feedback.failedWrite === true;

  async function execute<T>(operation: () => Promise<T>, writing: boolean, accept: (value: T) => void) {
    if (!same() || activeRequest.current === owner || runtime === undefined) return;
    setFeedback(null);
    activeRequest.current = owner;
    setRunning(owner);
    try {
      const value = await operation();
      if (same()) accept(value);
    } catch (cause) {
      if (same()) setFeedback({ owner, error: friendlyError(cause, writing), ...(writing ? { failedWrite: true } : {}) });
    } finally {
      if (activeRequest.current === owner) activeRequest.current = null;
      if (same()) setRunning(null);
    }
  }

  return {
    available: runtime !== undefined, dialog, busy, error, notice, blockedWrite,
    inspectSkill: runtime === undefined ? undefined : (target: Target) => runtime.inspectSkill(target.project_id, target.revision),
    previewImport: () => {
      if (runtime) return execute(() => runtime.previewImport(), false, (value) => {
        if (value.status === "preview") setDraft({ owner, mode: "import", preview: value });
      });
    },
    previewExport: (target: Target) => {
      if (runtime) return execute(() => runtime.previewExport(target.project_id, target.revision), false, (value) => {
        if (value.status === "preview") setDraft({ owner, mode: "export", preview: value });
      });
    },
    cancel: () => { if (!busy) { setDraft(null); setFeedback(null); } },
    save: (selection: ProjectArchiveParts) => {
      if (runtime && dialog?.mode === "export" && !blockedWrite) {
        return execute(() => runtime.save(dialog.preview.preview_ref, selection), true, (value) => {
          setDraft(null);
          if (value.status === "saved") setFeedback({ owner, notice: "项目插件 ZIP 已保存。" });
        });
      }
    },
    import: (destination: ProjectArchiveDestination, onImported: (value: ImportedProjectPlugin) => void) => {
      if (runtime && dialog?.mode === "import" && !blockedWrite) {
        return execute(() => runtime.import(dialog.preview.preview_ref, destination), true, (value) => {
          if (value.status === "cancelled") { setDraft(null); return; }
          if ("reason" in value) {
            setFeedback({ owner, error: incompleteImport(value), failedWrite: true }); return;
          }
          const { preview } = dialog;
          if (preview.format === PROJECT_BUNDLE_V2 && (!value.counts || value.counts.registered !== preview.skills.length ||
            value.counts.bound !== preview.skills.length || value.counts.pages !== preview.pages.length)) {
            setFeedback({ owner, error: "导入回执与包内清单不一致，未确认项目就绪。请先检查原项目。", failedWrite: true });
            return;
          }
          setDraft(null);
          setFeedback({ owner, notice: preview.format === PROJECT_BUNDLE_V2 ?
            `${value.status === "already_imported" ? "已核对此前导入的项目" : "项目插件已导入"}：已绑定 ${preview.skills.length} 项 Skill，已接入 ${preview.pages.length} 个自制页。` : legacyNotice });
          onImported(value);
        });
      }
    },
  };
}

export type ProjectPluginArchiveController = ReturnType<typeof useProjectPluginArchives>;

function showBytes(size: number | null) {
  if (size === null) return "大小待确认";
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  if (size < 1024 * 1024 * 1024) return `${(size / (1024 * 1024)).toFixed(1)} MB`;
  return `${(size / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

export function ProjectPluginArchiveDialog({ controller, onImported }: Readonly<{
  controller: ProjectPluginArchiveController; onImported: (value: ImportedProjectPlugin) => void;
}>) {
  if (controller.dialog === null) return null;
  return <ArchiveForm key={controller.dialog.preview.preview_ref} dialog={controller.dialog} controller={controller} onImported={onImported} />;
}

function ArchiveForm({ dialog, controller, onImported }: Readonly<{
  dialog: Draft; controller: ProjectPluginArchiveController; onImported: (value: ImportedProjectPlugin) => void;
}>) {
  const { mode, preview } = dialog;
  const exporting = mode === "export";
  const complete = preview.format === PROJECT_BUNDLE_V2 ? preview : null;
  const overLimit = !exporting && complete?.skill_limit !== undefined && complete.skills.length > complete.skill_limit;
  const [selection, setSelection] = useState(() => initialSelection(preview));
  const [destination, setDestination] = useState<ProjectArchiveDestination>(preview.parts.folders.present ? "default" : "bind");
  const selectedParts = parts.filter((part) => selection[`include_${part}`]);
  const sizes = selectedParts.map((part) => preview.parts[part].size_bytes);
  if (complete?.parts.pages?.present) sizes.push(complete.parts.pages.size_bytes);
  const size = sizes.some((entry) => entry === null) ? null : sizes.reduce<number>((sum, entry) => sum + (entry ?? 0), 0);
  return <LocalConfirmationForm title={exporting ? "打包插件" : "导入易辰项目插件"} icon={exporting ? Archive : FolderOpen}
    confirmLabel={exporting ? "保存 ZIP" : complete ? "导入并绑定" : "导入"} busy={controller.busy} disabled={controller.blockedWrite || overLimit}
    error={controller.error} onCancel={controller.cancel}
    onConfirm={() => {
      if (exporting) void controller.save(selection);
      else void controller.import(destination, onImported);
    }}>
    <strong>{preview.name}</strong>
    <p className="interactive-folder-path">{preview.purpose}</p>
    {complete ? <div className="interactive-plugin-bundle-contents">
      <h4>随包 Skill（{complete.skills.length}）</h4>
      {complete.skills.length > 0 ? <ol>{complete.skills.map(skill => <li key={skill.slot}>{skill.name} · {showBytes(skill.size_bytes)}</li>)}</ol> : <p>未绑定 Skill。</p>}
      <h4>自制页（{complete.pages.length}）</h4>
      {complete.pages.length > 0 ? <ol>{complete.pages.map(page => <li key={page.page_id}>{page.title} · {page.asset_count} 个文件</li>)}</ol> : <p>仅有默认设置页。</p>}
      {overLimit ? <p role="alert">此包包含 {complete.skills.length} 项 Skill，当前每插件上限为 {complete.skill_limit}。请在「设置 → 对话工作台 → 插件」中调整。</p> : null}
    </div> :
    <ul aria-label="包内展示入口">
      <li>插件窗口：{preview.presentations.plugin ? "有" : "无"}</li>
      <li>组件窗口：{preview.presentations.component ? "有" : "无"}</li>
    </ul>}
    {exporting ? <>
      <fieldset className="interactive-project-plugin-folders">
        <legend>打包内容</legend>
        {parts.filter(part => !complete || part !== "skill").map((part) => <label key={part}>
          <input type="checkbox" checked={selection[`include_${part}`]} disabled={!preview.parts[part].present || controller.busy}
            onChange={(event) => setSelection({ ...selection, [`include_${part}`]: event.currentTarget.checked })} />
          {partNames[part]} · {preview.parts[part].present ? showBytes(preview.parts[part].size_bytes) : "无可打包内容"}
        </label>)}
        <small>勾选文件夹会复制全部 {preview.roots.length} 个绑定目录。</small>
        <small>勾选对话记录会复制当前项目的对话工作台记录。不打算分享时请不要勾选。</small>
      </fieldset>
      <p role="status">所选内容未压缩大小：{showBytes(size)}</p>
    </> : <>
      <ul aria-label="包内内容">{parts.filter(part => !complete || part !== "skill").map((part) => <li key={part}>
        {partNames[part]}：{preview.parts[part].present ? showBytes(preview.parts[part].size_bytes) : "未包含"}
      </li>)}</ul>
      {preview.parts.folders.present ? <label className="interactive-dialog-field">解压位置<select disabled={controller.busy}
        value={destination} onChange={(event) => setDestination(event.currentTarget.value === "choose" ? "choose" : "default")}>
        <option value="default">易辰 Data 目录</option><option value="choose">选择其他本机目录</option>
      </select></label> : <p>继续后，请为 {preview.roots.length} 个项目目录选择本机现有文件夹。</p>}
      <p>{complete ? "导入会在本机注册并绑定上列 Skill，保留默认设置页。不会自动运行工程命令，也不会继承原设备的目录授权。" :
        `导入不会继承另一台机器的目录授权。${legacyNotice}`}</p>
    </>}
    {controller.busy ? <progress aria-label={exporting ? "正在打包项目插件" : "正在导入项目插件"} /> : null}
  </LocalConfirmationForm>;
}
