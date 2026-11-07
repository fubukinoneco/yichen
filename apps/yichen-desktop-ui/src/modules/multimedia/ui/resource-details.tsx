import { useEffect, useRef } from "react";
import { ArrowLeft, FileSearch, FolderOpen, Info, RefreshCw } from "lucide-react";
import type { InstanceSnapshot } from "../contracts.js";
import type { MultimediaResourceDetailsPort } from "../resource-details.js";
import type { Perform, ResourceInspection } from "./types.js";
import { Empty, formatTime, IconButton, statusLabel } from "./common.js";
import { formatResourceUpdatedAt, inspectionResource, useResourceDetails } from "./use-resource-details.js";

export function ResourceDetails({ instance, onBack, port, perform, onReveal, inspection, backLabel = "返回播放器" }: {
  instance: InstanceSnapshot; onBack: () => void; port?: MultimediaResourceDetailsPort | undefined; perform?: Perform;
  onReveal?: ((mode: "open_directory" | "select_target") => void | Promise<void>) | undefined;
  inspection?: ResourceInspection | null; backLabel?: string;
}) {
  const page = useRef<HTMLElement>(null);
  const current = inspectionResource(instance, inspection);
  const displayed = current ?? inspection;
  const detail = useResourceDetails(instance, port, current);
  useEffect(() => {
    const previous = document.activeElement;
    page.current?.querySelector<HTMLButtonElement>(".mm-browser-header button")?.focus();
    return () => { if (previous instanceof HTMLElement && previous.isConnected) previous.focus(); };
  }, []);
  const ref = displayed?.ref;
  const source = ref?.kind === "local" ? "本地资源" : ref?.kind === "external" ? "外部资源" : "临时文件";
  const rows = displayed ? [
    ["标题", displayed.title], ["说明", displayed.subtitle ?? "--"], ["来源", source],
    ["播放位置", current ? instance.context?.name ?? "--" : "--"], ["格式", current?.mimeType ?? "--"],
    ["位置", current?.location ?? "--"], ["播放来源版本", current?.revision || "--"],
    ...(inspection?.resourceRevision ? [["列表记录版本", inspection.resourceRevision]] : []),
    ["资源标识", ref?.kind === "local" ? ref.resourceId : ref?.kind === "external" ? ref.resourceId : ref?.id ?? "--"],
    ...(ref?.kind === "local" ? [["条目标识", ref.itemId]] : []),
    ...(ref?.kind === "external" ? [["提供方", ref.providerId]] : []),
    ["播放状态", current ? statusLabel(instance) : "未在此实例播放"], ["时长", formatTime(current ? instance.media.duration : null)],
    ["画面", !current ? "--" : instance.media.picture === "present" ? `${instance.media.width} x ${instance.media.height}`
      : instance.media.picture === "absent" ? "无画面" : "待确认"],
  ] : [];
  return <section ref={page} className="mm-browser-page mm-resource-details" aria-label={inspection ? "选中资源信息" : "当前资源信息"}>
    <header className="mm-browser-header"><IconButton icon={ArrowLeft} label={backLabel} onClick={onBack} />
      <div><h1>资源信息</h1><p>{displayed?.title ?? "未选择资源"}</p></div>
      {detail.connected && <IconButton icon={RefreshCw} label="刷新资源资料" disabled={detail.loading} onClick={detail.refresh} />}
      {detail.value?.canReveal && port && current && <>
        <IconButton icon={FolderOpen} label="打开资源目录" disabled={!perform || !onReveal} onClick={() => perform?.(() => onReveal?.("open_directory"))} />
        <IconButton icon={FileSearch} label="在目录中定位资源" disabled={!perform || !onReveal} onClick={() => perform?.(() => onReveal?.("select_target"))} />
      </>}</header>
    <div className="mm-browser-list">
      {displayed ? <dl>{rows.map(([name, value]) => <div key={name}><dt>{name}</dt><dd>{value}</dd></div>)}</dl>
        : <Empty icon={Info} title="未选择资源" />}
      {displayed && !detail.connected && <p role="status">{ref?.kind === "preview" ? "临时文件没有正式资源凭证"
        : !current?.revision.trim() ? "尚未取得完整资源资料，正式资料暂不可用" : "资源资料尚未接入"}</p>}
      {detail.loading && <p role="status">正在读取资源资料</p>}
      {detail.error && <p role="status">{detail.error}</p>}
      {detail.value && <section className="mm-credential-fields" aria-label="正式资源资料">
        <h2>{detail.value.source}</h2><p>资料版本 {detail.value.metadataRevision}</p>
        <p>资料更新 {formatResourceUpdatedAt(detail.value.updatedAt)}</p>
        {detail.value.fields.map((field, index) => <details key={`${field.stage}:${field.key}:${index}`}>
          <summary>{field.key}<small>{field.stage}</small></summary>
          {field.values.map((value, valueIndex) => <pre key={valueIndex}>{value}</pre>)}
          {field.definition && <details><summary>字段定义</summary><pre>{field.definition}</pre></details>}
          {!!field.provenance.length && <details><summary>来源记录</summary><pre>{field.provenance.join("\n\n")}</pre></details>}
        </details>)}
        {!detail.value.fields.length && <p>暂无已发布索引字段</p>}
      </section>}
    </div>
  </section>;
}
