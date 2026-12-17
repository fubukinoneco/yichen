import { CirclePlay, Film, FolderOpen, Image as Picture, RefreshCw, Trash2, X } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ConversationFileTarget } from "../../../ai/conversation-targets.js";
import type { InteractiveSession } from "../../../platform/interactive-conversation-runtime.js";
import { createDesignMaterials, type DesignMaterial, type DesignMaterialsPort } from "../../../platform/interactive-design-materials.js";
import type { DesignFile } from "../../../platform/interactive-design-runtime.js";
import { DesktopRuntimeError } from "../../../platform/ipc-client.js";
import { saveSystemFile } from "../../../tools/system-file-picker.js";
import { ConversationPreviewMedia, useBoundedPreview } from "../conversation-bounded-preview.js";

function materialError(error: unknown) {
  if (error instanceof DesktopRuntimeError) {
    switch (error.code) {
      case "conversation.framework.design_material_limit": return "本课件最多保留 8 份素材，合计不超过 64 MiB。";
      case "conversation.framework.design_material_invalid": return "请选择不超过 16 MiB 的本机 MP4 视频。";
      case "conversation.framework.design_material_picker_busy": return "已有文件选择框打开。";
      case "conversation.framework.design_material_picker_timed_out": return "选择已超时，请重新选择。";
    }
  }
  return "暂时无法确认课件素材，请刷新列表。";
}

type MaterialProps = Readonly<{ item: DesignMaterial; port: DesignMaterialsPort }>;

async function saveMaterial({ item, port }: MaterialProps) {
  const result = await port.read(item.ref);
  if (result.mime_type !== item.mime_type || result.size_bytes !== item.size_bytes) throw new Error("changed");
  const saved = await saveSystemFile({ suggested_name: result.name, format: result.mime_type === "image/png" ? "png" : "mp4",
    mime_type: result.mime_type, bytes: Array.from(result.bytes) });
  if (saved.status !== "cancelled" && (saved.status !== "saved" || saved.size_bytes !== result.bytes.length)) throw new Error("incomplete");
}

function DesignImage({ item, port }: MaterialProps) {
  const anchor = useRef<HTMLDivElement>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    const target = anchor.current;
    if (!target) return;
    if (typeof IntersectionObserver === "undefined") { setVisible(true); return; }
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) {
        observer.disconnect();
        setVisible(true);
      }
    }, { rootMargin: "160px" });
    observer.observe(target);
    return () => observer.disconnect();
  }, []);
  const read = useCallback(async (signal: AbortSignal) => {
    const image = await port.read(item.ref, signal);
    if (image.mime_type !== "image/png" || image.size_bytes !== item.size_bytes) throw new Error("changed");
    return { bytes: image.bytes, truncated: false };
  }, [item.ref, item.size_bytes, port]);
  const { preview, failed } = useBoundedPreview(item.name, visible ? read : undefined, undefined, "image/png");
  const enlarge = () => dialog.current?.showModal();
  return <div ref={anchor} className="design-image">
    {preview?.kind === "image" ? <ConversationFileTarget name={item.name} preview={enlarge} previewLabel="查看大图"
      save={() => saveMaterial({ item, port })}>
      <button type="button" className="design-image__view" onClick={enlarge} title={"放大：" + item.name}>
        <ConversationPreviewMedia media={preview} title={item.name} onError={failed} />
      </button>
      <dialog ref={dialog} className="design-image__zoom" aria-label={item.name}>
        <button type="button" className="design-tool" title="关闭大图" aria-label="关闭大图"
          onClick={() => dialog.current?.close()}><X size={18} aria-hidden="true" /></button>
        <ConversationPreviewMedia media={preview} title={item.name} onError={failed} />
      </dialog>
    </ConversationFileTarget> : <small>{preview ? "无法显示这张图片" : item.name}</small>}
  </div>;
}

function DesignVideo({ item, port }: MaterialProps) {
  const [playing, setPlaying] = useState(false);
  const [problem, setProblem] = useState("");
  const [ready, setReady] = useState(false);
  const player = useRef<HTMLVideoElement>(null);
  useEffect(() => {
    const node = player.current;
    if (!playing || !node) return;
    const request = new AbortController();
    let url: string | undefined;
    void port.read(item.ref, request.signal).then(video => {
      if (request.signal.aborted) return;
      if (video.mime_type !== "video/mp4" || video.name !== item.name || video.size_bytes !== item.size_bytes) throw new Error("changed");
      url = URL.createObjectURL(new Blob([video.bytes], { type: video.mime_type }));
      node.src = url;
      setReady(true);
      // WebView can require a second user gesture after an async read. Keep its native controls.
      void node.play().catch(() => undefined);
    }).catch(() => {
      if (request.signal.aborted) return;
      setProblem("暂时无法读取此视频，请核对课件中的本机视频。");
      setPlaying(false);
    });
    return () => {
      request.abort();
      if (url) {
        node.pause();
        node.removeAttribute("src");
        node.load();
        URL.revokeObjectURL(url);
      }
    };
  }, [item.name, item.ref, item.size_bytes, playing, port]);

  return <ConversationFileTarget name={item.name} save={() => saveMaterial({ item, port })}>
  <figure className="design-video">
    {playing ? <>
      <video ref={player} aria-label={item.name} controls playsInline preload="none" onError={({ currentTarget }) => {
        if (!currentTarget.hasAttribute("src")) return;
        setProblem("当前播放器无法解码，请换用 H.264 编码的 MP4 视频。");
        setPlaying(false);
      }} />
      <figcaption><span>{ready ? item.name : "正在读取视频…"}</span>
        <button type="button" className="design-tool" aria-label="关闭视频" title="关闭视频"
          onClick={() => setPlaying(false)}><X size={16} aria-hidden="true" /></button>
      </figcaption>
    </> : <button type="button" className="design-video__play" onClick={() => {
      setProblem("");
      setReady(false);
      setPlaying(true);
    }}>
      <CirclePlay size={26} aria-hidden="true" /><span>播放 {item.name}</span>
    </button>}
    {problem && <small role="status">{problem}</small>}
  </figure></ConversationFileTarget>;
}

type Library = Readonly<{
  port: DesignMaterialsPort | null;
  items: readonly DesignMaterial[];
  busy: boolean;
  error: string;
}>;

export function useDesignMaterials(session: InteractiveSession | undefined, active: boolean, file: DesignFile | null | undefined) {
  // File revisions and sibling chats must not replace the course's media authority.
  const port = useMemo(() => session && active ? createDesignMaterials(session) : null, [
    active, session?.session.source_workspace_id, session?.project_id, session?.session.conversation_id, session?.owner_epoch,
  ]);
  const [snapshot, setSnapshot] = useState<Library>({ port: null, items: [], busy: false, error: "" });
  const state = snapshot.port === port ? snapshot : { port, items: [], busy: true, error: "" };
  const current = useRef<DesignMaterialsPort | null>(null);
  const reload = useCallback(async (target: DesignMaterialsPort) => {
    try {
      const items = await target.list();
      if (current.current === target) setSnapshot({ port: target, items, busy: false, error: "" });
    } catch (error) {
      if (current.current === target) setSnapshot({ port: target, items: [], busy: false, error: materialError(error) });
    }
  }, []);
  useEffect(() => {
    current.current = port;
    if (port) void reload(port);
    else setSnapshot({ port: null, items: [], busy: false, error: "" });
    return () => { current.current = null; };
  }, [port, reload]);
  // A tool may have imported a new asset while writing a page. Don't poll or read its bytes here.
  const lastChecked = useRef<DesignFile | null>(null);
  useEffect(() => {
    if (!port || !file || state.busy || state.error || lastChecked.current === file) return;
    lastChecked.current = file;
    const known = new Set(state.items.map(item => item.ref));
    if (file.pages.some(page => page.body.match(/att_[0-9a-f]{32}/gu)?.some(ref => !known.has(ref)))) {
      setSnapshot({ ...state, busy: true });
      void reload(port);
    }
  }, [port, file, state, reload]);
  async function change(action: "select" | "list" | "remove", ref?: string) {
    if (!port || state.busy || current.current !== port) return;
    setSnapshot({ ...state, busy: true, error: "" });
    try {
      if (action === "list") return await reload(port);
      let items: readonly DesignMaterial[];
      if (action === "remove") {
        if (!ref) throw new Error("no ref");
        await port.remove(ref);
        items = state.items.filter(item => item.ref !== ref);
      } else {
        const added = await port.select();
        items = added ? [...state.items.filter(item => item.ref !== added.ref), added] : state.items;
      }
      if (current.current === port) setSnapshot({ port, items, busy: false, error: "" });
    } catch (error) {
      if (current.current === port) setSnapshot({ ...state, busy: false, error: materialError(error) });
    }
  }
  const media = useMemo(() => {
    const players = new Map<string, ReactNode>();
    if (port) for (const item of state.items) {
      const Preview = item.mime_type === "image/png" ? DesignImage : DesignVideo;
      players.set(item.ref, <Preview key={item.ref} port={port} item={item} />);
    }
    return players;
  }, [port, state.items]);
  return { ...state, media, change };
}

export function DesignMaterialLibrary({ videos }: Readonly<{ videos: ReturnType<typeof useDesignMaterials> }>) {
  const [removing, setRemoving] = useState<string | null>(null);
  return <section className="design-videos" aria-label="课件素材">
    <header><strong>课件素材</strong>
      <button type="button" className="design-tool" disabled={videos.busy} aria-label="刷新素材列表"
        title="刷新素材列表" onClick={() => void videos.change("list")}><RefreshCw size={16} aria-hidden="true" /></button>
    </header>
    <p>本机视频只保存在课件里，模型可见名称等资料信息，不接收视频内容。</p>
    {videos.items.map(item => <div key={item.ref} className="design-videos__row">
      {item.mime_type === "image/png" ? <Picture size={17} aria-hidden="true" /> : <Film size={17} aria-hidden="true" />}
      <span>{item.name}{item.source_url && <small title={item.source_url}>来源：{new URL(item.source_url).hostname}</small>}</span>
      {removing === item.ref ? <div className="design-videos__confirm">
        <span>移除后课件中的引用将失效，原文件不变。</span>
        <button type="button" className="design-tool" disabled={videos.busy} onClick={() => setRemoving(null)}>取消</button>
        <button type="button" className="design-tool" disabled={videos.busy} onClick={() => {
          setRemoving(null);
          void videos.change("remove", item.ref);
        }}>确认移除</button>
      </div> : <button type="button" className="design-tool" title="移除素材" aria-label={"移除 " + item.name}
        disabled={videos.busy} onClick={() => setRemoving(item.ref)}><Trash2 size={15} aria-hidden="true" /></button>}
    </div>)}
    {videos.error && <p role="status">{videos.error}</p>}
    <footer><button type="button" className="design-tool" disabled={videos.busy || videos.items.length >= 8}
      onClick={() => void videos.change("select")}><FolderOpen size={16} aria-hidden="true" />添加本机视频</button>
      <small>MP4 · 每个最多 16 MiB</small>
    </footer>
  </section>;
}
