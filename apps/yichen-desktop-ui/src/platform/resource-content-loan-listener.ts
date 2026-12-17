import { isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { isContentObject } from "../components/resources/resource-content-index-model.js";
import { invokeResourceContent } from "./resource-content-index-runtime.js";
import { requireNativePrivateToolComposition } from "./private-tool-native-composition.js";

const nativeRef = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$/u.test(value);

let registration: Promise<void> | undefined;

/** A main-window listener, not a resource view lifetime. */
export async function startResourceContentLoanListener(): Promise<void> {
  if (!isTauri() || getCurrentWebview().label !== "main") return;
  const pending = new Set<string>();
  registration ??= listen<unknown>(
    "resource-content-loan-ready",
    ({ payload }) => {
      if (
        !isContentObject(payload) ||
        !nativeRef(payload.run_ref) ||
        pending.has(payload.run_ref)
      )
        return;
      const run_ref = payload.run_ref;
      pending.add(run_ref);
      void attach(run_ref)
        .catch(() => {
          // Native can repeat the notification, or report an unconfirmed attachment.
        })
        .finally(() => pending.delete(run_ref));
    },
    { target: { kind: "Webview", label: "main" } },
  )
    .then(() => undefined)
    .catch((cause) => {
      registration = undefined;
      throw cause;
    });
  await registration;
}

async function attach(run_ref: string): Promise<void> {
  // The event carries no authority. Only a live resource run may tell the main webview which loan to attach.
  const readback = await invokeResourceContent<unknown>("attach_read", {
    run_ref,
  });
  if (!isContentObject(readback) || !nativeRef(readback.loan_id)) return;
  const loan_id = readback.loan_id;
  let attached = false;
  try {
    await requireNativePrivateToolComposition().attachNativeModuleLoan(loan_id);
    attached = true;
  } finally {
    await invokeResourceContent("attach_complete", {
      run_ref,
      loan_id,
      attached,
    });
  }
}
