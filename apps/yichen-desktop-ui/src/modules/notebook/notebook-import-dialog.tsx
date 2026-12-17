import { useCallback, useId, useState, type MouseEvent } from "react";
import { ArrowDown, ArrowUp, CircleAlert, CircleCheck, FileText, FolderOpen, Image, Images, Info, LoaderCircle } from "lucide-react";
import type {
  NotebookImportInspection, NotebookImportKind, NotebookImportSaveRequest, NotebookImportWarning, NotebookPhotoCorners,
  NotebookPhotoMode, NotebookPhotoQuality, NotebookPhotoTrace,
} from "../../platform/notebook-import.js";
import { Modal } from "./ui-controls.js";
import type { NotebookImportScreen } from "./use-notebook-import.js";
import { useNotebookPhotoPreviews } from "./use-notebook-photo-previews.js";
import "./notebook-import.css";

const titles: Record<NotebookImportKind, string> = {
  image: "照片",
  samsung: "三星笔记",
  huawei: "华为笔记",
  onenote: "OneNote 笔记",
  pdf: "PDF 文档",
  mixed: "混合文件",
  unsupported: "未知文件",
};
const modeLabels: Record<NotebookPhotoMode, string> = {
  auto: "自动判定", image: "仅图片", photo: "文档照片",
};
const qualityLabels: Record<NotebookPhotoQuality, string> = {
  original: "原始分辨率", high: "高清 · 长边最多 6000 px", balanced: "均衡 · 长边最多 3200 px", preview: "预览 · 长边最多 1600 px",
};
const traceLabels: Record<NotebookPhotoTrace, string> = {
  off: "不描摹", pixel: "像素描摹", color: "彩色轮廓描摹",
};
const reasonLabels: Readonly<Record<string, string>> = {
  runtime_unavailable: "本机导入工具异常。请修复易辰安装后再试。",
  unsupported_format: "无法识别此文件格式。可尝试从原应用导出为图片或 PDF。",
  onenote_cloud_unsupported: "这是 OneNote 云端链接，不是本地笔记文件。请先从原应用导出。",
  onenote_container_unsupported: "无法导入此版本的 OneNote 文件。可尝试从原应用导出为图片或 PDF。",
  only_photos_can_be_combined: "请选择一个笔记文件，或只选择需要一起合订的照片。",
  container_invalid: "文件内容不完整或与源格式不符。",
  encrypted_input: "文件有密码保护，请先在原应用中另存为未加密的副本。",
  image_decode_failed: "无法读取这张图片。",
  limits_exceeded: "超出导入大小或数量限制。",
  input_unreadable: "无法读取此文件。",
};
const warningLabels = {
  native_approximation: "部分内容为近似还原。汉字字形、表情符号、链接文字的排版或纸张样式可能与原应用不同。需要保留原版式时，请先在原应用导出 PDF，再导入该 PDF。",
  onenote_layout_approximate: "经典 OneNote 的复杂页面布局、模板和文字为近似还原，可能与原笔记不同。",
  image_reencoded_for_docx: "部分图片已转换为 PNG 以兼容 Word，原文件未改动。",
} satisfies Record<NotebookImportWarning, string>;

type Save = (request: Omit<NotebookImportSaveRequest, "selection_id">) => Promise<void>;
type ConfigureScreen = Extract<NotebookImportScreen, { phase: "configure" }>;

function TransferNotice() {
  return <p className="notebook-import-notice"><Info size={16} aria-hidden="true" />
    <span>如果需要转写为标准文本，请使用对话工作台或北辰中枢完成</span></p>;
}

function ImportSaved({ name, warnings }: Extract<NotebookImportScreen, { phase: "saved" }>) {
  const notices = Object.entries(warningLabels).filter(([code]) => warnings.some((warning) => warning === code));
  return <>
    <p className="notebook-import-saved" role="status"><CircleCheck size={22} aria-hidden="true" /><span>已保存 <strong>{name}</strong></span></p>
    {notices.length > 0 && <ul className="notebook-import-result-notices" aria-label="转换提示">
      {notices.map(([code, text]) => <li key={code} className="notebook-import-notice">
        <Info size={16} aria-hidden="true" /><span>{text}</span>
      </li>)}
    </ul>}
  </>;
}

function PhotoThumbnail({ index, previews }: { index: number; previews: ReturnType<typeof useNotebookPhotoPreviews> }) {
  const { watch, urls, fail } = previews;
  const track = useCallback((slot: HTMLSpanElement | null) => slot ? watch(slot, index) : undefined, [watch, index]);
  const url = urls.get(index);
  return <span ref={track} className="notebook-import-thumbnail" aria-hidden="true">
    {url ? <img src={url} alt="" draggable={false} decoding="async" onError={() => fail(index, url)} /> : <Image size={16} />}
  </span>;
}

function formatPageRange(input: string, count?: number) {
  const range = input.trim().replaceAll("，", ",");
  if (!range) return "";
  const valid = range.split(",").every((term) => {
    const match = /^(\d{1,3})(?:\s*-\s*(\d{1,3}))?$/.exec(term.trim());
    if (!match) return false;
    const start = Number(match[1]);
    const end = Number(match[2] ?? match[1]);
    return start > 0 && end >= start && (count === undefined || end <= count);
  });
  return valid ? range : null;
}

function parsePhotoCorners(fields: string[], width: number, height: number): NotebookPhotoCorners | null {
  const next = (index: number) => {
    const value = fields[index];
    return value?.trim() ? Number(value) : NaN;
  };
  const points: NotebookPhotoCorners = [[next(0), next(1)], [next(2), next(3)], [next(4), next(5)], [next(6), next(7)]];
  if (!points.every(([x, y]) => Number.isFinite(x) && Number.isFinite(y) && x >= 0 && y >= 0 && x <= width - 1 && y <= height - 1)) return null;
  // The renderer needs a clockwise convex quadrilateral in oriented-image coordinates.
  for (let i = 0; i < 4; i++) {
    const [ax, ay] = points[i]!;
    const [bx, by] = points[(i + 1) % 4]!;
    const [cx, cy] = points[(i + 2) % 4]!;
    if ((bx - ax) * (cy - by) - (by - ay) * (cx - bx) <= 0) return null;
  }
  return points;
}

function ImportSummary({ names, inspection }: { names: string[]; inspection: NotebookImportInspection }) {
  const photos = inspection.kind === "image";
  const Icon = photos ? Images : FileText;
  const count = inspection.inputs[0]?.page_count;
  return <div className="notebook-import-summary">
    <span className="notebook-import-source-icon"><Icon size={20} aria-hidden="true" /></span>
    <div>
      <strong>{photos ? `${names.length} 张照片` : names.length === 1 ? names[0] : `${names.length} 个文件`}</strong>
      <p className="notebook-import-secondary">{photos ? "合订为一份文档" : `${titles[inspection.kind] ?? "未知文件"}${count && names.length === 1 ? ` · ${count} 页` : ""}`}</p>
    </div>
  </div>;
}

function blockedReason(reason: string | undefined) {
  return reason && Object.hasOwn(reasonLabels, reason) ? reasonLabels[reason] : undefined;
}

function BlockedSelection({ names, inspection }: { names: string[]; inspection: NotebookImportInspection }) {
  const rejected = inspection.inputs.some((input) => !input.supported);
  const group = inspection.reason === "only_photos_can_be_combined" || inspection.kind === "mixed"
    ? reasonLabels.only_photos_can_be_combined
    : !rejected ? blockedReason(inspection.reason) ?? "当前无法将所选文件导入为 Word 文档。" : undefined;
  return <>
    <ImportSummary names={names} inspection={inspection} />
    {group && <p className="notebook-import-problem" role="alert"><CircleAlert size={16} aria-hidden="true" />{group}</p>}
    {rejected && <ul className="notebook-import-blocked">
      {inspection.inputs.map((input, index) => !input.supported && <li key={index}>
        <strong>{names[index]}</strong><span>{blockedReason(input.reason) ?? "当前无法导入此文件。"}</span>
      </li>)}
    </ul>}
    <TransferNotice />
  </>;
}

function ImportForm({ screen, onSave, onClose }: { screen: ConfigureScreen; onSave: Save; onClose: () => void }) {
  const { inspection, names, saving, error } = screen;
  const photos = inspection.kind === "image";
  const previews = useNotebookPhotoPreviews(photos ? screen.readPhoto : undefined, saving);
  const modes = inspection.photo_modes?.filter((mode) => Object.hasOwn(modeLabels, mode)) ?? [];
  const traces = inspection.trace_modes?.filter((trace) => Object.hasOwn(traceLabels, trace)) ?? [];
  const [processPhotos, setProcessPhotos] = useState(false);
  const [mode, setMode] = useState<NotebookPhotoMode>(modes.includes("auto") ? "auto" : modes[0] ?? "image");
  const [quality, setQuality] = useState<NotebookPhotoQuality>("original");
  const [trace, setTrace] = useState<NotebookPhotoTrace>("off");
  const [order, setOrder] = useState(() => names.map((_, index) => index));
  const [orderAnnouncement, setOrderAnnouncement] = useState("");
  const [frame, setFrame] = useState<"auto" | "full" | "manual">("auto");
  const [coords, setCoords] = useState(() => Array<string>(8).fill(""));
  const [pages, setPages] = useState("");
  const [layers, setLayers] = useState<"ink-top" | "source">("ink-top");
  const id = useId();
  const single = inspection.inputs[0];
  const width = single?.width ?? 0;
  const height = single?.height ?? 0;
  const manualAvailable = names.length === 1 && single?.page_count === 1 && width > 0 && height > 0;
  const photoFrame = photos && processPhotos && mode === "photo";
  const manual = photoFrame && frame === "manual" && manualAvailable;
  const corners = manual ? parsePhotoCorners(coords, width, height) : null;
  const pageRange = photos ? "" : formatPageRange(pages, single?.page_count);
  const valid = pageRange !== null && (!manual || corners !== null);

  function move(event: MouseEvent<HTMLButtonElement>, position: number, direction: -1 | 1) {
    const to = position + direction;
    const fromSource = order[position];
    const toSource = order[to];
    if (fromSource === undefined || toSource === undefined) return;
    const next = order.slice();
    next[position] = toSource;
    next[to] = fromSource;
    setOrder(next);
    setOrderAnnouncement(`${names[fromSource]} 已移到第 ${to + 1} 位`);
    // At the list boundary the clicked button becomes disabled; move focus to its partner.
    if ((direction < 0 && to === 0) || (direction > 0 && to === order.length - 1)) {
      const partner = event.currentTarget.parentElement?.querySelector<HTMLButtonElement>(`[data-direction="${-direction}"]`);
      requestAnimationFrame(() => { if (partner?.isConnected && !partner.disabled) partner.focus(); });
    }
  }

  function commit() {
    if (!valid || saving) return;
    if (photos) {
      void onSave({ order, options: {
        format: "docx", process_photos: processPhotos,
        ...(processPhotos ? { mode, quality, trace,
          ...(photoFrame && frame === "full" ? { full_page: true } : {}),
          ...(corners ? { corners } : {}),
        } : {}),
      } });
    } else {
      void onSave({ options: { format: "docx",
        ...(pageRange ? { pages: pageRange } : {}),
        ...(inspection.kind === "samsung" ? { samsung_order: layers } : {}),
      } });
    }
  }

  return <>
    <div className="dialog-body notebook-import-body">
      <ImportSummary names={names} inspection={inspection} />
      <fieldset className="notebook-import-fields" disabled={saving}>
        {photos ? <div className="notebook-import-grid">
          <section aria-labelledby={`${id}-order`}>
            <h3 id={`${id}-order`}>合订顺序</h3>
            <ol className="notebook-import-order" aria-label="照片合订顺序">
              {order.map((source, index) => <li key={source}>
                <span className="notebook-import-page-number">{index + 1}</span>
                <PhotoThumbnail index={source} previews={previews} />
                <span className="notebook-import-name" title={names[source]}>{names[source]}</span>
                {order.length > 1 && <span className="notebook-import-reorder">
                  <button type="button" className="icon-button" title="上移" aria-label={`上移 ${names[source]}`} data-direction={-1} disabled={index === 0} onClick={(event) => move(event, index, -1)}><ArrowUp size={15} aria-hidden="true" /></button>
                  <button type="button" className="icon-button" title="下移" aria-label={`下移 ${names[source]}`} data-direction={1} disabled={index === order.length - 1} onClick={(event) => move(event, index, 1)}><ArrowDown size={15} aria-hidden="true" /></button>
                </span>}
              </li>)}
            </ol>
            <span className="sr-only" role="status">{orderAnnouncement}</span>
          </section>
          <section className="notebook-import-settings" aria-labelledby={`${id}-photo`}>
            <h3 id={`${id}-photo`}>照片处理</h3>
            <div className="notebook-import-segment" role="group" aria-labelledby={`${id}-photo`}>
              <label><input type="radio" name={`${id}-process`} checked={!processPhotos} onChange={() => setProcessPhotos(false)} data-initial-focus="" />保留原样</label>
              <label><input type="radio" name={`${id}-process`} checked={processPhotos} onChange={() => setProcessPhotos(true)} disabled={!modes.length} />自动处理</label>
            </div>
            {!processPhotos && <p className="notebook-import-secondary">按原图合订，不校正或增强照片。</p>}
            {!modes.length && <p className="notebook-import-secondary">照片处理组件异常，仍可按原图合订。</p>}
            {processPhotos && <>
              <label className="notebook-import-field">处理方式<select value={mode} onChange={(event) => setMode(event.target.value as NotebookPhotoMode)}>
                {modes.map((option) => <option key={option} value={option}>{modeLabels[option]}</option>)}
              </select></label>
              <label className="notebook-import-field">图像质量<select value={quality} onChange={(event) => setQuality(event.target.value as NotebookPhotoQuality)}>
                {(Object.entries(qualityLabels)).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
              </select></label>
              {traces.some((value) => value !== "off") && <label className="notebook-import-field">图像描摹<select value={trace} onChange={(event) => setTrace(event.target.value as NotebookPhotoTrace)}>
                <option value="off">{traceLabels.off}</option>
                {traces.filter((value) => value !== "off").map((option) => <option key={option} value={option}>{traceLabels[option]}</option>)}
              </select></label>}
              {photoFrame && <label className="notebook-import-field">取景范围<select value={frame} onChange={(event) => setFrame(event.target.value as typeof frame)}>
                <option value="auto">自动检测纸张边缘</option><option value="full">整张图片（仅去阴影）</option>
                {manualAvailable && <option value="manual">手动输入四角</option>}
              </select></label>}
              {manual && <fieldset className="notebook-import-corners">
                <legend>四角位置（转正后的图片像素）</legend>
                {(["左上", "右上", "右下", "左下"] as const).map((label, index) => <div key={label} className="notebook-import-corner">
                  <span>{label}</span>
                  {["X", "Y"].map((axis, offset) => <input key={axis} type="number" aria-label={`${label} ${axis}`} min={0} max={(offset === 0 ? width : height) - 1} step="any" placeholder={axis}
                    value={coords[index * 2 + offset]} onChange={(event) => {
                      const value = event.target.value;
                      setCoords((current) => current.map((entry, position) => position === index * 2 + offset ? value : entry));
                    }} />)}
                </div>)}
                <p className="notebook-import-secondary">图片尺寸：{width} × {height} px</p>
                {!corners && coords.every((value) => value.trim()) && <p className="notebook-import-validation" role="alert">四角须位于图内，不能重合或交叉。</p>}
              </fieldset>}
            </>}
          </section>
        </div> : <section className="notebook-import-note-settings" aria-label="页面参数">
          <div className="notebook-import-note-fields">
            <label className="notebook-import-field">导入页码<input type="text" value={pages} placeholder="全部页面，例如 1,3-5" data-initial-focus="" maxLength={256}
              aria-invalid={pageRange === null} aria-describedby={pageRange === null ? `${id}-pages-error` : undefined} onChange={(event) => setPages(event.target.value)} /></label>
            {inspection.kind === "samsung" && <label className="notebook-import-field">图层顺序<select value={layers} onChange={(event) => setLayers(event.target.value as typeof layers)}>
              <option value="ink-top">手写墨迹置顶</option><option value="source">按原始顺序</option>
            </select></label>}
          </div>
          {pageRange === null && <p className="notebook-import-validation" id={`${id}-pages-error`} role="alert">请输入有效页码{single?.page_count ? `（1–${single.page_count}）` : ""}，例如 1,3-5。</p>}
          <p className="notebook-import-secondary">页面以图像导入，文字不能直接编辑。{inspection.kind === "onenote" ? "页面版式为近似还原。" : ""}</p>
        </section>}
      </fieldset>
      <TransferNotice />
      {error && <p className="notebook-import-problem" role="alert"><CircleAlert size={16} aria-hidden="true" />{error}</p>}
    </div>
    <footer>
      <span className="notebook-import-output">输出 · Word 文档（.docx）</span>
      <button type="button" className="command-button" disabled={saving} onClick={onClose}>取消</button>
      <button type="button" className="command-button primary notebook-import-submit" disabled={!valid || saving} onClick={commit}>
        {saving ? <LoaderCircle size={16} className="notebook-import-spinner" aria-hidden="true" /> : <FolderOpen size={16} aria-hidden="true" />}
        {saving ? "等待保存完成…" : "选择位置并保存"}
      </button>
      {saving && <span className="sr-only" role="status">正在选择位置或生成文档。</span>}
    </footer>
  </>;
}

export function NotebookImportDialog({ screen, close, save, chooseAgain }: {
  screen: NotebookImportScreen; close: () => void; save: Save; chooseAgain: () => void;
}) {
  const title = screen.phase === "configure" ? `导入${titles[screen.inspection.kind] ?? "文件"}`
    : screen.phase === "picking" ? "导入文件"
      : screen.phase === "saved" ? "导入完成"
        : screen.phase === "blocked" ? "无法导入" : "导入未完成";

  return <Modal key={screen.phase} title={title} className="notebook-import-dialog"
    closeDisabled={screen.phase === "picking" || (screen.phase === "configure" && screen.saving)} onClose={close}>
    {screen.phase === "configure" ? <ImportForm screen={screen} onSave={save} onClose={close} /> : <>
      <div className="dialog-body notebook-import-body">
        {screen.phase === "picking" && <p className="notebook-import-picking" role="status"><LoaderCircle size={18} className="notebook-import-spinner" aria-hidden="true" />等待选择并识别文件…</p>}
        {screen.phase === "saved" && <ImportSaved {...screen} />}
        {screen.phase === "failed" && <p className="notebook-import-problem" role="alert"><CircleAlert size={16} aria-hidden="true" />{screen.message}</p>}
        {screen.phase === "blocked" && <BlockedSelection names={screen.names} inspection={screen.inspection} />}
      </div>
      {screen.phase !== "picking" && <footer>
        <button type="button" className={`command-button ${screen.phase === "saved" ? "primary" : ""}`} onClick={close} {...(screen.phase === "saved" ? { "data-initial-focus": "" } : {})}>{screen.phase === "saved" ? "完成" : "关闭"}</button>
        {(screen.phase === "blocked" || (screen.phase === "failed" && screen.chooseAgain)) && <button type="button" className="command-button primary" onClick={chooseAgain} data-initial-focus=""><FolderOpen size={16} aria-hidden="true" />重新选择</button>}
      </footer>}
    </>}
  </Modal>;
}
