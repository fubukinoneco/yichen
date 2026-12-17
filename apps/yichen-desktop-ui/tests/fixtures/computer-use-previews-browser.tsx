import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { ComputerUsePreviewProvider, ComputerUsePreviews, ReadOnlyAccessNotice } from "../../src/ai/computer-use-previews.js";
import type { ComputerUsePreviewReceipt, ComputerUsePreviewScope } from "../../src/platform/computer-use-preview-runtime.js";

const hex = (id: number) => id.toString(16).padStart(32, "0");
const scopes = {
  beichen: { host: "beichen", workspace_id: "test-workspace", session_id: "test-session" },
  workbench: { host: "workbench", project_id: hex(91), conversation_id: hex(92), owner_epoch: 7 },
} as const satisfies Record<string, ComputerUsePreviewScope>;
const refs = { visible: hex(1), offscreen: hex(2), expired: hex(3), unavailable: hex(4), workbench: hex(5),
  wrongEpoch: hex(6), wrongTurn: hex(7), wrongAttempt: hex(8) };
const turn = { turn_id: hex(11), turn_epoch: hex(12), attempt_id: hex(13) };
const initial = Date.now();
const expiry = new Map<string, number>();
const revoked = new Set<string>();
const base = (preview_ref: string, available = true) => ({ preview_ref, captured_at_unix_ms: initial - 500,
  expires_at_unix_ms: expiry.get(preview_ref) ?? initial + 60_000, available: available && !revoked.has(preview_ref) });

function receipts(scope: ComputerUsePreviewScope): readonly ComputerUsePreviewReceipt[] {
  if (scope.host === "beichen" && scope.workspace_id === scopes.beichen.workspace_id && scope.session_id === scopes.beichen.session_id) {
    return [
      { ...base(refs.visible), host: "beichen", request_id: "exact" },
      { ...base(refs.offscreen), host: "beichen", request_id: "offscreen" },
      { ...base(refs.expired), expires_at_unix_ms: initial - 10, host: "beichen", request_id: "expired" },
      { ...base(refs.unavailable, false), host: "beichen", request_id: "unavailable" },
    ];
  }
  if (scope.host === "workbench" && scope.project_id === scopes.workbench.project_id &&
      scope.conversation_id === scopes.workbench.conversation_id && scope.owner_epoch === scopes.workbench.owner_epoch) {
    return [
      { ...base(refs.workbench), host: "workbench", ...turn },
      { ...base(refs.wrongEpoch), host: "workbench", ...turn, turn_epoch: hex(14) },
      { ...base(refs.wrongTurn), host: "workbench", ...turn, turn_id: hex(15) },
      { ...base(refs.wrongAttempt), host: "workbench", ...turn, attempt_id: hex(16) },
    ];
  }
  return [];
}

const png = new Promise<ArrayBuffer>((resolve, reject) => {
  const board = document.createElement("canvas");
  board.width = 400;
  board.height = 200;
  const context = board.getContext("2d")!;
  context.fillStyle = "#32847d";
  context.fillRect(0, 0, 400, 200);
  context.fillStyle = "#daeab6";
  context.fillRect(20, 20, 125, 125);
  board.toBlob((blob) => blob === null ? reject(new Error("Synthetic PNG missing")) :
    void blob.arrayBuffer().then(resolve, reject), "image/png");
});

const reads: { scope: ComputerUsePreviewScope; ref: string }[] = [];
const lists: ComputerUsePreviewScope[] = [];
const objectUrls = new Set<string>();
const created: string[] = [];
const released: string[] = [];
const createUrl = URL.createObjectURL.bind(URL);
const revokeUrl = URL.revokeObjectURL.bind(URL);
URL.createObjectURL = (blob) => {
  const url = createUrl(blob);
  objectUrls.add(url);
  created.push(url);
  return url;
};
URL.revokeObjectURL = (url) => { objectUrls.delete(url); released.push(url); revokeUrl(url); };

const callbacks = new Map<number, (message?: { payload: unknown }) => void>();
const listeners = new Set<number>();
const notices = new Set<number>();
let callbackId = 0;
let deferredRead: string | null = null;
let finishRead: (() => void) | undefined;
let deferList = false;
let finishList: (() => void) | undefined;
let mountCount = 0;

const host = window as unknown as Window & {
  isTauri: boolean;
  __TAURI_INTERNALS__: unknown;
  __TAURI_EVENT_PLUGIN_INTERNALS__: unknown;
  previewProbe: unknown;
};
host.isTauri = true;
host.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: (_: string, id: number) => {
  notices.delete(id);
  listeners.delete(id);
} };
host.__TAURI_INTERNALS__ = {
  transformCallback(handler: () => void) { callbacks.set(++callbackId, handler); return callbackId; },
  async invoke(name: string, args: { handler?: number; event?: string; eventId?: number; request?: {
    command: string; command_id: string; protocol_version: unknown; trace: unknown;
    payload: { scope: ComputerUsePreviewScope; preview_ref?: string };
  } }) {
    if (name === "plugin:event|listen" && args.event === "computer-use-preview:changed" && args.handler !== undefined) {
      listeners.add(args.handler);
      return args.handler;
    }
    if (name === "plugin:event|listen" && args.event === "computer-use:read-only-not-granted" && args.handler !== undefined) {
      notices.add(args.handler);
      return args.handler;
    }
    if (name === "plugin:event|unlisten" && args.eventId !== undefined) { callbacks.delete(args.eventId); return; }
    const request = args.request;
    if (request === undefined) throw new Error("Unexpected mock request name");
    const { scope, preview_ref: ref } = request.payload;
    if (name === "computer_use_preview_list" && request.command === "computer_use.preview.list") {
      lists.push(scope);
      const data = receipts(scope);
      if (deferList) {
        deferList = false;
        await new Promise<void>((resolve) => { finishList = resolve; });
      }
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
        outcome: { status: "succeeded", data } };
    }
    if (name === "computer_use_preview_read" && request.command === "computer_use.preview.read" && ref !== undefined) {
      reads.push({ scope, ref });
      if (!receipts(scope).some((receipt) => receipt.preview_ref === ref && receipt.available)) throw new Error("Not bound");
      if (ref === deferredRead) {
        deferredRead = null;
        await new Promise<void>((resolve) => { finishRead = resolve; });
      }
      return (await png).slice(0);
    }
    throw new Error("Unexpected mock request");
  },
};

function changed() { for (const id of listeners) callbacks.get(id)?.(); }

function Records() {
  useEffect(() => { mountCount += 1; }, []);
  return <div id="records" style={{ height: "245px", overflow: "auto", padding: "8px" }}>
    <div id="record-beichen" style={{ minHeight: "35px" }}>Beichen record <ComputerUsePreviews requestId="exact" /></div>
    <div id="record-workbench" style={{ minHeight: "35px" }}>Workbench record
      <ComputerUsePreviews turnId={turn.turn_id} turnEpoch={turn.turn_epoch} attemptId={turn.attempt_id} /></div>
    <div id="record-none" style={{ minHeight: "35px" }}>No matching screenshot <ComputerUsePreviews requestId="other" /></div>
    <div id="record-expired" style={{ minHeight: "35px" }}>Expired record <ComputerUsePreviews requestId="expired" /></div>
    <div id="record-unavailable" style={{ minHeight: "35px" }}>Unavailable record <ComputerUsePreviews requestId="unavailable" /></div>
    <div style={{ height: "360px" }} />
    <div id="record-offscreen" style={{ minHeight: "35px" }}>Offscreen record <ComputerUsePreviews requestId="offscreen" /></div>
  </div>;
}

function Harness() {
  const [scope, setScope] = useState<ComputerUsePreviewScope | null>(scopes.beichen);
  host.previewProbe = { refs,
    state: () => ({ reads, lists, active: [...objectUrls], created, released, mountCount, listeners: listeners.size,
      readHeld: finishRead !== undefined, listHeld: finishList !== undefined }),
    scope: (kind: keyof typeof scopes | null) => setScope(kind === null ? null : { ...scopes[kind] }),
    scroll: (bottom = false) => {
      const records = document.getElementById("records")!;
      records.scrollTop = bottom ? records.scrollHeight : 0;
    },
    holdRead: (ref: string) => { deferredRead = ref; },
    releaseRead: () => { finishRead?.(); finishRead = undefined; },
    holdList: () => { deferList = true; },
    releaseList: () => { finishList?.(); finishList = undefined; },
    emit: changed,
    late: (overrides: Record<string, unknown> = {}) => {
      const payload = { ...scopes.beichen, request_id: "exact", expired: true, ...overrides };
      for (const id of notices) callbacks.get(id)?.({ payload });
    },
    revoke: (ref: string) => { revoked.add(ref); changed(); },
    expireIn: (ref: string, ms: number) => { expiry.set(ref, Date.now() + ms); changed(); },
  };
  return <main className="ui-next" style={{ fontFamily: "system-ui", fontSize: "14px" }}>
    {scope?.host === "beichen" && <ReadOnlyAccessNotice scope={scope} ownsRequest={(id) => id === "exact"} />}
    <ComputerUsePreviewProvider scope={scope}><Records /></ComputerUsePreviewProvider>
  </main>;
}

createRoot(document.getElementById("root")!).render(<Harness />);
