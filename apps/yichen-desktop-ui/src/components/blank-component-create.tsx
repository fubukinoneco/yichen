import { Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { blankComponentRuntime, type BlankComponentInfo } from "../platform/blank-component-runtime.js";
import { LocalConfirmationForm } from "../ui/confirmation-layer.js";

export function BlankComponentCreate({ onCreated, onClose, runtime = blankComponentRuntime }: Readonly<{
  onCreated: (result: BlankComponentInfo) => void;
  onClose: () => void;
  runtime?: Pick<typeof blankComponentRuntime, "create">;
}>) {
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [blocked, setBlocked] = useState(false);
  const [request, setRequest] = useState<Readonly<{ name: string; id: string }> | null>(null);
  const running = useRef(false);
  const active = useRef(false);
  useEffect(() => { active.current = true; return () => { active.current = false; }; }, []);
  const trimmed = name.trim();
  const invalidLength = [...trimmed].length > 64 || new TextEncoder().encode(trimmed).length > 128;
  const invalid = !trimmed || invalidLength || /\p{Cc}/u.test(trimmed);
  async function submit() {
    if (running.current || invalid) return;
    const original = request ?? { name: trimmed, id: crypto.randomUUID() };
    running.current = true; setBusy(true); setRequest(original); setError(null);
    try {
      const result = await runtime.create(original.name, original.id);
      if (active.current) onCreated(result);
    } catch (cause) {
      if (!active.current) return;
      const code = typeof cause === "string" ? cause : cause instanceof Error ? cause.message : "";
      switch (code) {
        case "component.source_unavailable":
          setError("组件目录暂时无法读取，本次请求未进入保存。请稍后重试原请求，或返回组件列表核对。"); break;
        case "component.blank_name_invalid":
          setRequest(null); setError("组件名称无效，请修改后重试。"); break;
        case "component.blank_capacity_reached":
          setBlocked(true); setError("已达到此工作区的通用组件数量上限。"); break;
        case "component.blank_data_missing":
          setBlocked(true); setError("组件已登记，但其数据目录不可用。请返回组件列表核对。"); break;
        case "component.blank_data_conflict":
          setBlocked(true); setError("组件数据目录已有内容，本次未创建，原数据已保留。"); break;
        case "component.blank_request_conflict":
          setBlocked(true); setError("创建请求与已有组件冲突。请返回组件列表核对。"); break;
        case "identity.authentication_required":
        case "component.blank_local_only":
          setBlocked(true); setError("请在本人已登录的本机个人工作区创建组件。"); break;
        default:
          setError("未能确认创建结果。请重试原请求，或返回组件列表核对。");
      }
    } finally {
      running.current = false;
      if (active.current) setBusy(false);
    }
  }
  return <LocalConfirmationForm title="创建通用组件" icon={Plus} busy={busy} error={invalidLength ? "组件名称过长，请缩短。" : error} disabled={blocked || invalid}
    confirmLabel={request ? "重试原请求" : "创建"} onCancel={onClose} onConfirm={() => void submit()}>
    <label className="interactive-dialog-field">组件名称<input autoFocus maxLength={128} value={name}
      disabled={request !== null} onChange={(event) => setName(event.currentTarget.value)} /></label>
  </LocalConfirmationForm>;
}
