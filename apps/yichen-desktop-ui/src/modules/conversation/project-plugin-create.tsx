import { FolderPlus, Puzzle, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import { interactiveProjectDirectoryLimit, type InteractiveConversationRuntime } from "../../platform/interactive-conversation-runtime.js";
import type { ProjectPluginAccess, ProjectPluginCreateRequest } from "../../platform/interactive-project-plugin-runtime.js";
import { LocalConfirmationForm } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

type Folder = { ref: string; path: string; access: ProjectPluginAccess | "" };

export function ProjectPluginCreate({ runtime, onCreated, onClose }: Readonly<{
  runtime: InteractiveConversationRuntime; onCreated: (projectId: string) => void; onClose: () => void;
}>) {
  const [name, setName] = useState("");
  const [purpose, setPurpose] = useState("");
  const [generateNavigation, setGenerateNavigation] = useState(false);
  const [folders, setFolders] = useState<Folder[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [prepared, setPrepared] = useState<string | null>(null);
  const [original, setOriginal] = useState<Readonly<{ request: ProjectPluginCreateRequest; generateNavigation: boolean }> | null>(null);
  const active = useRef(false), running = useRef(false);
  useEffect(() => { active.current = true; return () => { active.current = false; }; }, []);
  const locked = busy || original !== null;
  const invalid = !runtime.projectPlugins?.create || !name.trim() || !purpose.trim() || !folders.length ||
    (generateNavigation && folders.some((f) => !f.access)) || name.includes("\0") || purpose.includes("\0");
  async function pick() {
    if (locked || running.current || folders.length >= interactiveProjectDirectoryLimit) return;
    running.current = true; setBusy(true); setError(null);
    try {
      const row = await runtime.selectProjectDirectory({ request_id: conversationSessionMutationId() });
      if (active.current && row.status === "selected") {
        if (folders.some((f) => f.path === row.display_path)) setError("这个文件夹已在列表中。");
        else setFolders([...folders, { ref: row.directory_selection_ref, path: row.display_path, access: "" }]);
      }
    } catch { if (active.current) setError("无法选择本机文件夹。"); }
    finally { running.current = false; if (active.current) setBusy(false); }
  }
  async function submit() {
    if (prepared) { onCreated(prepared); return; }
    const owner = runtime.projectPlugins;
    if (invalid || running.current || !owner?.create) return;
    const intent = original ?? { generateNavigation, request: {
      mutation_id: conversationSessionMutationId(), title: name.trim(), purpose: purpose.trim(),
      directory_selections: Object.fromEntries(folders.map((f) => [f.ref, f.access || "read"] as const)),
      ...(folders.length > 1 ? { directory_order: folders.map((f) => f.ref) } : {}),
    } };
    running.current = true; setBusy(true); setOriginal(intent); setError(null);
    try {
      const publish = await owner.create(intent.request);
      if (!active.current) return;
      const id = publish.request.project_id;
      if (!intent.generateNavigation) { onCreated(id); return; }
      setPrepared(id);
      try { await owner.mutate(publish); }
      catch (cause) {
        if (!active.current) return;
        const status = await owner.receipt(publish).then((receipt) => receipt.status, () => "unknown");
        if (status !== "committed") {
          const reason = interactiveErrorCode(cause);
          const message = reason.endsWith(".project_plugin_model_unavailable") ? "工作台没有可用的生成模型。请配置模型后在原项目中重试。" :
            reason.endsWith(".project_plugin_channel_unavailable") ? "模型渠道不可用。请检查渠道和凭据后在原项目中重试。" :
            reason.endsWith(".project_plugin_source_unavailable") ? "无法读取项目文件夹。请检查路径和本机授权。" :
            reason.endsWith(".project_plugin_source_changed") ? "文件夹在读取时发生变化。请打开原项目刷新后重试。" :
            status === "pending" ? "导航 Skill 仍待核对。请打开原项目继续。" :
            "尚未确认导航 Skill 已登记。请打开原项目核对或继续编辑，不要重新创建。";
          if (active.current) setError("项目已保存。" + message);
          return;
        }
      }
      if (active.current) onCreated(id);
    } catch (cause) {
      if (!active.current) return;
      const code = interactiveErrorCode(cause);
      // Only explicit preflight refusals permit changing the original request.
      if (code === "conversation.framework.project_directory_capacity_invalid") {
        setOriginal(null); setError("所选目录路径总长度超出限制。请移除部分文件夹或选择路径更短的文件夹。");
      } else if (/^conversation\.framework\.(?:directory_selection_(?:expired|changed|stale)|project_directory_duplicate_invalid)$/u.test(code)) {
        setOriginal(null); setFolders([]); setError("所选目录已过期、重复或发生变化，请重新选择。");
      } else setError("未能确认创建结果。请重试同一请求，或返回目录核对已保存的项目。");
    } finally { running.current = false; if (active.current) setBusy(false); }
  }
  return <LocalConfirmationForm title="新建易辰项目" icon={Puzzle} busy={busy} error={error} disabled={invalid}
    confirmLabel={prepared ? "打开原项目" : original ? "核对原请求" : "创建"}
    onCancel={() => { if (prepared) onCreated(prepared); else onClose(); }} onConfirm={() => void submit()}>
    <label className="interactive-dialog-field">名称<input maxLength={128} value={name} disabled={locked}
      onChange={(event) => setName(event.currentTarget.value)} /></label>
    <label className="interactive-dialog-field">用途<textarea rows={3} maxLength={1024} value={purpose} disabled={locked}
      onChange={(event) => setPurpose(event.currentTarget.value)} /></label>
    <fieldset className="interactive-project-plugin-folders"><legend>创建方式</legend>
      <label><input type="radio" name="project-plugin-create-mode" checked={!generateNavigation} disabled={locked}
        onChange={() => setGenerateNavigation(false)} /> 从空白创建</label>
      <label><input type="radio" name="project-plugin-create-mode" checked={generateNavigation} disabled={locked}
        onChange={() => setGenerateNavigation(true)} /> 生成旧版导航 Skill</label>
    </fieldset>
    <fieldset className="interactive-project-plugin-folders"><legend>{generateNavigation ? "项目文件夹与旧导航 Skill 权限" : "项目文件夹"}</legend>
      {folders.map((f, index) => <div key={f.ref}><label className="interactive-dialog-field">
        <small>{index === 0 ? "项目根目录" : "附加目录"}</small><span>{f.path}</span>
        <select value={f.access || (generateNavigation ? "" : "read")} disabled={locked} onChange={(event) => {
          const access = event.currentTarget.value;
          if (access === "read" || access === "read_write") setFolders(folders.map((row) => row === f ? { ...row, access } : row));
        }}><option disabled value="">选择权限</option><option value="read">只读</option><option value="read_write">读写</option></select>
      </label><button type="button" disabled={locked} title="移除文件夹" aria-label={`移除 ${f.path}`}
        onClick={() => setFolders(folders.filter((row) => row !== f))}><X size={15} /></button></div>)}
      <button type="button" disabled={locked || folders.length >= interactiveProjectDirectoryLimit} onClick={() => void pick()}>
        <FolderPlus size={15} /> 添加文件夹</button>
    </fieldset>
  </LocalConfirmationForm>;
}
