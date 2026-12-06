import { Download, ExternalLink, Eye, FolderOpen, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ConversationDeliveryCard } from "../../ai/conversation-delivery-card.js";
import { actOnWorkbenchAttachment } from "../../platform/conversation-desktop-targets.js";
import { createInteractiveAttachmentRuntime, interactiveAttachmentId, type InteractiveAttachmentRuntime } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveConversationRef, InteractiveTurn } from "../../platform/interactive-conversation-runtime.js";
import type { InteractiveOriginalOutput, InteractiveOriginalOutputRuntime, InteractiveOutputAnchor } from "../../platform/interactive-original-output-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "../../platform/ipc-client.js";
import { saveSystemFile } from "../../tools/system-file-picker.js";
import { ConversationBoundedPreview, isConversationLongImage } from "./conversation-bounded-preview.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "./interactive-transcript.js";

export function useInteractiveOriginalOutputs(runtime: InteractiveOriginalOutputRuntime | undefined, scope: InteractiveConversationRef,
  rows: readonly InteractiveTranscriptRow[], turns: ReadonlyMap<string, InteractiveTurn>, revision: string,
  originalAccess?: OriginalAccess) {
  type RequestRow = [string, InteractiveOutputAnchor, boolean];
  const selection = JSON.stringify(rows.flatMap((row): RequestRow[] => {
    if (row.kind === "tool" && row.tool.state === "completed" && row.tool.descriptor_ref === "workbench.common.conversation-engineering.write-text.v1") {
      const { turn_id, turn_epoch, effect_id: item_id } = row.tool;
      return [[row.key, { kind: "tool", turn_id, turn_epoch, item_id }, false]];
    }
    if (row.kind === "message" && row.message.complete && row.message.role === "assistant" && row.message.text.includes("[")) {
      const { turn_id, turn_epoch, message_id: item_id } = row.message;
      return [[row.key, { kind: "message", turn_id, turn_epoch, item_id }, turns.get(interactiveTurnKey(row.message))?.state === "completed"]];
    }
    return [];
  }));
  const anchors = useMemo(() => JSON.parse(selection) as RequestRow[], [selection]);
  const requestedKeys = useMemo(() => new Set(anchors.map(([key]) => key)), [anchors]);
  const [found, setFound] = useState<{ scope: InteractiveConversationRef; runtime: InteractiveOriginalOutputRuntime;
    revision: string; groups: Map<string, InteractiveOriginalOutput[]> } | null>(null);
  useEffect(() => {
    if (runtime === undefined || anchors.length === 0) return;
    let current = true;
    void runtime.list(scope, anchors.map(([, anchor]) => anchor)).then((records) => {
      if (!current) return;
      const groups = new Map<string, InteractiveOriginalOutput[]>();
      for (const output of records) {
        const key = anchors[output.anchor]?.[0];
        if (key === undefined) continue;
        const group = groups.get(key);
        if (group) group.push(output); else groups.set(key, [output]);
      }
      setFound({ scope, runtime, revision, groups });
    }, () => { if (current) setFound(null); });
    return () => { current = false; };
  }, [scope, runtime, anchors, revision]);
  const groups = found?.scope === scope && found.runtime === runtime && found.revision === revision ? found.groups : undefined;
  return useCallback((key: string, allowDelivery: boolean) => {
    const outputs = requestedKeys.has(key) ? groups?.get(key) : undefined;
    return runtime === undefined || outputs === undefined ? null :
      <InteractiveOriginalOutputs runtime={runtime} scope={scope} outputs={outputs} allowDelivery={allowDelivery} originalAccess={originalAccess} />;
  }, [groups, requestedKeys, runtime, scope, originalAccess]);
}

type OutputFile = Readonly<{ id: string; name: string; size: number; width?: number; height?: number }>;
type OutputReadPort = Pick<InteractiveAttachmentRuntime, "preview" | "previewVisual">;
type OutputOpen = (scope: InteractiveConversationRef, id: string) => Promise<void>;
type OriginalAccess = Readonly<{ read: OutputReadPort; open?: OutputOpen }>;
type DeliveryAnchor = Readonly<{ turn_id: string; turn_epoch: string; item_id: string; terminal_event_id: string }>;
type DeliveryProjection = Readonly<{ anchor: number; attachments: readonly OutputFile[] }>;

const deliveryBatchSize = 96;

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export async function readInteractiveDeliveries(scope: InteractiveConversationRef, delivery_anchors: readonly DeliveryAnchor[]):
  Promise<readonly DeliveryProjection[]> {
  const value = await invokeDesktopCommand<typeof scope & { delivery_anchors: readonly DeliveryAnchor[] }, unknown>(
    "conversation_framework_attachment_list", "conversation.framework.attachment.list", { ...scope, delivery_anchors },
  );
  if (!record(value) || !Array.isArray(value.deliveries)) throw new Error("附件投影不可用");
  const deliveries: DeliveryProjection[] = [];
  const seen = new Set<number>();
  for (const row of value.deliveries) {
    if (!record(row) || typeof row.anchor !== "number" || !Number.isInteger(row.anchor) ||
        row.anchor < 0 || row.anchor >= delivery_anchors.length || seen.has(row.anchor) || !Array.isArray(row.attachments)) continue;
    const attachments: OutputFile[] = [];
    const ids = new Set<string>();
    for (const file of row.attachments) {
      if (!record(file) || file.kind !== "copy" || !interactiveAttachmentId(file.id) || ids.has(file.id) ||
          typeof file.name !== "string" || !file.name || file.name.length > 512 || /[/\\\x00-\x1f\x7f]/u.test(file.name) ||
          typeof file.size !== "number" || !Number.isSafeInteger(file.size) || file.size <= 0 || file.size > 10 * 1024 * 1024) continue;
      const { width, height } = file;
      const dimensions = typeof width === "number" && typeof height === "number" && Number.isSafeInteger(width) &&
        Number.isSafeInteger(height) && width > 0 && height > 0 ? { width, height } : {};
      attachments.push({ id: file.id, name: file.name, size: file.size, ...dimensions });
      ids.add(file.id);
    }
    deliveries.push({ anchor: row.anchor, attachments });
    seen.add(row.anchor);
  }
  return deliveries;
}

export function useInteractiveDeliveredAttachments(runtime: OutputReadPort | undefined, scope: InteractiveConversationRef,
  rows: readonly InteractiveTranscriptRow[], turns: ReadonlyMap<string, InteractiveTurn>, terminalEventIds: WeakMap<InteractiveTurn, string>,
  revision: string, list = readInteractiveDeliveries) {
  type RequestRow = [string, DeliveryAnchor];
  const selection = JSON.stringify(rows.flatMap((row): RequestRow[] => {
    if (runtime === undefined || row.kind !== "message" || row.message.role !== "assistant" || !row.message.complete) return [];
    const turn = turns.get(interactiveTurnKey(row.message));
    const item_id = row.message.item_id ?? row.message.message_id;
    if (turn?.state !== "completed" || turn.code !== null || turn.final_item_id !== item_id) return [];
    const terminal_event_id = terminalEventIds.get(turn);
    return terminal_event_id === undefined ? [] : [[row.key, { turn_id: turn.turn_id, turn_epoch: turn.turn_epoch, item_id, terminal_event_id }]];
  }));
  const anchors = useMemo(() => JSON.parse(selection) as RequestRow[], [selection]);
  const [found, setFound] = useState<Readonly<{ scope: InteractiveConversationRef; anchors: readonly RequestRow[];
    revision: string; groups: ReadonlyMap<string, readonly OutputFile[]> }> | null>(null);
  useEffect(() => {
    if (anchors.length === 0) return;
    let current = true;
    const pages = [];
    for (let offset = 0; offset < anchors.length; offset += deliveryBatchSize) {
      const page = anchors.slice(offset, offset + deliveryBatchSize);
      pages.push(list(scope, page.map(([, anchor]) => anchor)).then((values) => values.flatMap((row) => {
        const key = page[row.anchor]?.[0];
        return key === undefined ? [] : [[key, row.attachments] as const];
      }), () => []));
    }
    void Promise.all(pages).then((values) => {
      if (current) setFound({ scope, anchors, revision, groups: new Map(values.flat()) });
    });
    return () => { current = false; };
  }, [anchors, list, revision, scope]);
  const groups = found?.scope === scope && found.anchors === anchors && found.revision === revision ? found.groups : undefined;
  return useCallback((key: string) => {
    const files = groups?.get(key);
    return files === undefined ? null : <InteractiveDeliveredAttachments files={files} runtime={runtime} scope={scope} />;
  }, [groups, runtime, scope]);
}

export const interactiveOriginalFileRead: OutputReadPort = createInteractiveAttachmentRuntime(
  (name, operation, request) => invokeDesktopCommand(name, operation, { ...request as object, original: true }),
);

const openAttachment: OutputOpen = (scope, id) => actOnWorkbenchAttachment(scope, id, "open");

export function InteractiveDeliveredAttachments({ files, runtime, scope }: Readonly<{
  files: readonly OutputFile[]; runtime: OutputReadPort | undefined; scope: InteractiveConversationRef;
}>) {
  if (files.length === 0) return null;
  return <ul className="interactive-message-attachments" aria-label="交付附件">
    {files.map((file) => <li key={file.id}>{runtime === undefined
      ? <ConversationDeliveryCard displayName={file.name} sizeBytes={file.size} />
      : <InteractiveOutputFile file={file} scope={scope} runtime={runtime} open={openAttachment} />}</li>)}
  </ul>;
}

function InteractiveOutputFile({ file, scope, runtime, open, reveal }: Readonly<{
  file: OutputFile; scope: InteractiveConversationRef; runtime: OutputReadPort;
  open?: OutputOpen | undefined; reveal?: OutputOpen;
}>) {
  const { id, name, size, width, height } = file;
  const [view, setView] = useState<"preview" | "original" | null>(null);
  const preview = view !== null;
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const action = useRef<AbortController | null>(null);
  const read = useCallback(() => runtime.preview(scope, id), [runtime, scope, id]);
  const readVisual = useCallback((signal: AbortSignal) => runtime.previewVisual?.(scope, id, signal) ??
    Promise.reject(new Error("完整文件暂不可用")), [runtime, scope, id]);
  const readFull = useCallback(async (signal: AbortSignal) => {
    const data = size === 0 ? await read() : await readVisual(signal);
    signal.throwIfAborted();
    if (data.truncated || data.bytes.length !== size) throw new Error("文件不完整");
    return data;
  }, [read, readVisual, size]);
  useEffect(() => () => { action.current?.abort(); }, []);
  useEffect(() => {
    const node = dialog.current;
    if (!preview || node === null || typeof node.showModal !== "function") return;
    node.showModal();
    return () => node.close();
  }, [preview]);

  const image = /\.(?:png|jpe?g|gif|webp)$/iu.test(name);
  const detail = width !== undefined && height !== undefined && isConversationLongImage(width, height) ? `长图 · ${width} × ${height}` : undefined;
  const openLabel = image ? "打开原图" : "打开原件";
  const saveLabel = image ? "另存原图" : "另存为";

  async function run(operation: (signal: AbortSignal) => Promise<void>, failure: string) {
    if (action.current !== null) return;
    const controller = new AbortController();
    action.current = controller;
    setBusy(true);
    setProblem(null);
    try { await operation(controller.signal); }
    catch { if (!controller.signal.aborted) setProblem(failure); }
    finally {
      action.current = null;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  async function save(signal: AbortSignal) {
    const extension = /\.([a-z0-9]{1,24})$/iu.exec(name)?.[1]?.toLowerCase();
    const bytes = await readFull(signal);
    const result = await saveSystemFile({
      suggested_name: extension === undefined && name.includes(".") ? `${name}.bin` : name,
      format: extension ?? "bin",
      mime_type: extension === "png" ? "image/png" : extension === "jpg" || extension === "jpeg" ? "image/jpeg" : "application/octet-stream",
      bytes: Array.from(bytes.bytes),
    });
    if (result.status !== "cancelled" && (result.status !== "saved" || result.size_bytes !== size)) throw new Error("保存结果未确认");
  }

  const actions = <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
    {open === undefined ? null : <button type="button" className="interactive-session__control" disabled={busy}
      title={`${openLabel}：${name}`} onClick={() => void run(() => open(scope, id), `未能${openLabel}。`)}>
      <ExternalLink size={14} aria-hidden="true" />{openLabel}
    </button>}
    {open !== undefined || reveal === undefined || view === "original" ? null :
      <button type="button" className="interactive-session__control" disabled={size > 0 && runtime.previewVisual === undefined}
        title={`查看完整原件：${name}`} onClick={() => setView("original")}><Eye size={14} aria-hidden="true" />查看完整原件</button>}
    <button type="button" className="interactive-session__control" disabled={busy || (size > 0 && runtime.previewVisual === undefined)}
      title={`${saveLabel}：${name}`} onClick={() => void run(save, "未能确认文件已保存。")}>
      <Download size={14} aria-hidden="true" />{saveLabel}
    </button>
    {reveal === undefined ? null : <button type="button" className="interactive-session__control" disabled={busy}
      title={`定位原件：${name}`} onClick={() => void run(() => reveal(scope, id), "未能定位原件。")}>
      <FolderOpen size={14} aria-hidden="true" />定位原件
    </button>}
  </div>;
  return <>
    <ConversationDeliveryCard displayName={name} sizeBytes={size} {...(detail === undefined ? {} : { detail })}
      actionIcon={Eye} actionLabel={`预览：${name}`} onOpen={() => setView("preview")} />
    {preview ? <dialog ref={dialog} className="conversation-attachment-details" data-preview="true"
      aria-label={`${view === "original" ? "完整原件" : "预览"}：${name}`}
      onCancel={(event) => { event.preventDefault(); setView(null); }}>
      <header><h3>{name}</h3><button type="button" title="关闭" aria-label="关闭附件预览" onClick={() => setView(null)}>
        <X size={17} aria-hidden="true" />
      </button></header>
      <ConversationBoundedPreview embedded title={name} read={view === "original" ? readFull : read}
        {...(view === "original" || runtime.previewVisual === undefined ? {} : { readVisual })} />
      {actions}
      {problem === null ? null : <p role="status">{problem}</p>}
    </dialog> : <>{actions}{problem === null ? null : <p role="status">{problem}</p>}</>}
  </>;
}

export function InteractiveOriginalOutputs({ runtime, scope, outputs, allowDelivery, originalAccess }: Readonly<{
  runtime: InteractiveOriginalOutputRuntime;
  scope: InteractiveConversationRef;
  outputs: readonly InteractiveOriginalOutput[];
  allowDelivery: boolean;
  originalAccess?: OriginalAccess | undefined;
}>) {
  const [pending, setPending] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const inFlight = useRef(false);
  async function reveal(id: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(id);
    setProblem(null);
    try {
      await runtime.reveal(scope, id);
    } catch (cause) {
      const code = cause instanceof DesktopRuntimeError ? cause.code : null;
      setProblem(code === "conversation.framework.engineering_original_denied" || code === "conversation.framework.engineering_original_unavailable"
        ? "原件已变更或不可用。" : "未能确认原件定位。");
    } finally {
      inFlight.current = false;
      setPending(null);
    }
  }

  if (outputs.length === 0) return null;
  const delivered = allowDelivery && outputs.every((output) => output.delivery);
  return <div className="interactive-originals" aria-label={delivered ? "最终交付文件" : "相关文件"}>
    {delivered ? <ul className="interactive-message-attachments">
      {outputs.map((file) => <li key={file.id}>{originalAccess === undefined
        ? <ConversationDeliveryCard displayName={file.name} sizeBytes={file.size} actionIcon={FolderOpen}
          actionLabel={`定位原件：${file.name}`} disabled={pending !== null} onOpen={() => void reveal(file.id)} />
        : <InteractiveOutputFile file={file} scope={scope} runtime={originalAccess.read} open={originalAccess.open} reveal={runtime.reveal} />}</li>)}
    </ul> : outputs.map(({ id, name }) =>
      <button type="button" className="interactive-original-link" key={id} disabled={pending !== null}
        aria-label={`定位原件：${name}`} onClick={() => void reveal(id)}><FolderOpen size={13} aria-hidden="true" />{name}</button>)}
    {problem === null ? null : <p role="status">{problem}</p>}
  </div>;
}
