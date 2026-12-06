import type { XingshiFormalDisplayScope } from "../../../platform/xingshi-formal-runtime.js";

export type BeichenSettingsDocument = Readonly<{
  document_id: string;
  view_sequence: number;
}>;
type LeaveSnapshot = BeichenSettingsDocument & Readonly<{
  state: "clean" | "dirty" | "blocked";
}>;

const requestSource = "yichen.desktop.beichen_settings_ui";
const responseSource = "yichen.beichen.settings_ui";
const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

export function createBeichenSettingsLeaveClient(
  host: Window,
  frame: HTMLIFrameElement,
  origin: string,
  scope: XingshiFormalDisplayScope,
  timeoutMs = 1_500,
) {
  let active = true;
  let pending: {
    child: Window;
    id: string;
    expected: BeichenSettingsDocument | undefined;
    timer: number;
    resolve: (value: LeaveSnapshot | null) => void;
  } | null = null;
  const finish = (value: LeaveSnapshot | null) => {
    const request = pending;
    pending = null;
    if (!request) return;
    host.clearTimeout(request.timer);
    request.resolve(value);
  };
  const receive = (event: MessageEvent<unknown>) => {
    if (!active || !pending || event.origin !== origin || event.source !== pending.child
        || frame.contentWindow !== pending.child || typeof event.data !== "object" || event.data === null) return;
    const response = event.data as Record<string, unknown>;
    const { state, document_id, view_sequence } = response;
    if (response.source !== responseSource || response.version !== 1
        || response.kind !== "leave_state" || response.request_id !== pending.id
        || typeof document_id !== "string" || !uuid.test(document_id)
        || typeof view_sequence !== "number" || !Number.isSafeInteger(view_sequence) || view_sequence < 1
        || (state !== "clean" && state !== "dirty" && state !== "blocked")) return;
    const expected = pending.expected;
    if (expected && (expected.document_id !== document_id || expected.view_sequence !== view_sequence)) return;
    finish({ state, document_id, view_sequence });
  };
  host.addEventListener("message", receive);
  return {
    read(expected?: BeichenSettingsDocument): Promise<LeaveSnapshot | null> {
      const child = frame.contentWindow;
      if (!active || pending || !child) return Promise.resolve(null);
      return new Promise(resolve => {
        try {
          const id = host.crypto.randomUUID();
          const timer = host.setTimeout(() => finish(null), timeoutMs);
          pending = { child, id, expected, timer, resolve };
          child.postMessage({
            source: requestSource, version: 1, kind: "inspect_leave", request_id: id,
            display_scope: scope,
            ...(expected ? { expected: { document_id: expected.document_id, view_sequence: expected.view_sequence } } : {}),
          }, origin);
        } catch {
          if (pending) finish(null);
          else resolve(null);
        }
      });
    },
    invalidate() { finish(null); },
    dispose() {
      active = false;
      host.removeEventListener("message", receive);
      finish(null);
    },
  };
}
