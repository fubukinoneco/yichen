import {
  type BeichenRuntimeStatus,
  stableBeichenErrorCode,
} from "../../../platform/beichen-runtime.js";
import { xingshiFormalBridgeOrigin } from "../../../platform/xingshi-formal-runtime.js";
import { embeddedFrontendFailureMessage } from "./frontend-error.js";
import { beichenRuntimePhaseIsLoading } from "./runtime-labels.js";

export type BeichenSettingsState =
  | Readonly<{ kind: "checking" }>
  | Readonly<{
      kind: "identity_wait";
      status: BeichenRuntimeStatus;
      timedOut: boolean;
    }>
  | Readonly<{ kind: "runtime"; status: BeichenRuntimeStatus }>
  | Readonly<{ kind: "frontend_loading"; status: BeichenRuntimeStatus }>
  | Readonly<{ kind: "ready"; status: BeichenRuntimeStatus; url: string }>
  | Readonly<{
      kind: "frontend_failed";
      status: BeichenRuntimeStatus;
      code: string;
      message: string;
    }>
  | Readonly<{ kind: "status_failed"; code: string; message: string }>;

type SettingsReadinessPort = Readonly<{
  readStatus: () => Promise<BeichenRuntimeStatus>;
  loadFrontend: () => Promise<string>;
  isCurrent: () => boolean;
  publish: (state: BeichenSettingsState) => void;
  pause: (delayMs: number) => Promise<void>;
  now: () => number;
}>;

// A runtime can be ready slightly before its embedded HTTP frontend is reachable.
const TRANSIENT_FAILURE_GRACE_MS = 5_000;

export async function watchBeichenSettingsFrontend(
  personId: string | null,
  port: SettingsReadinessPort,
): Promise<void> {
  let loaded: { status: BeichenRuntimeStatus; url: string } | null = null;
  let frontendPublished = false;
  let failureStartedAt: number | null = null;
  let waitingForFrontend = false;
  let failureDelayMs = 500;
  const failureIsPersistent = () => {
    failureStartedAt ??= port.now();
    return port.now() - failureStartedAt >= TRANSIENT_FAILURE_GRACE_MS;
  };
  port.publish({ kind: "checking" });

  while (port.isCurrent()) {
    let status: BeichenRuntimeStatus;
    try {
      status = await port.readStatus();
      failureDelayMs = 500;
    } catch (error: unknown) {
      if (!port.isCurrent()) return;
      if (failureIsPersistent()) {
        frontendPublished = false;
        const code = stableBeichenErrorCode(
          error,
          "beichen.runtime_status_unavailable",
        );
        port.publish({
          kind: "status_failed",
          code,
          message: `无法读取北辰中枢运行状态（错误码：${code}）`,
        });
      }
      await port.pause(failureDelayMs);
      failureDelayMs = Math.min(failureDelayMs * 2, 3_000);
      continue;
    }
    if (!port.isCurrent()) return;
    const ownerlessFailure =
      status.person_id === null &&
      (status.phase === "inactive" || status.phase === "failed");
    if (
      personId === null ||
      (status.person_id !== personId && !ownerlessFailure)
    ) {
      loaded = null;
      waitingForFrontend = false;
      frontendPublished = false;
      port.publish({
        kind: "identity_wait",
        status,
        timedOut: failureIsPersistent(),
      });
      await port.pause(750);
      continue;
    }
    if (status.phase !== "normal_ready") {
      loaded = null;
      waitingForFrontend = false;
      frontendPublished = false;
      failureStartedAt = null;
      port.publish({ kind: "runtime", status });
      await port.pause(
        beichenRuntimePhaseIsLoading(status.phase) ? 750 : 1_500,
      );
      continue;
    }
    if (
      loaded !== null &&
      loaded.status.person_id === status.person_id &&
      loaded.status.identity_epoch === status.identity_epoch &&
      loaded.status.worker_generation === status.worker_generation
    ) {
      failureStartedAt = null;
      if (!frontendPublished) {
        port.publish({ kind: "ready", status, url: loaded.url });
        frontendPublished = true;
      }
      await port.pause(3_000);
      continue;
    }
    // Never retain an iframe belonging to an obsolete owner or worker generation.
    if (loaded !== null) {
      loaded = null;
      frontendPublished = false;
      waitingForFrontend = false;
      failureStartedAt = null;
    }
    if (!waitingForFrontend) {
      waitingForFrontend = true;
      failureStartedAt = null;
      port.publish({ kind: "frontend_loading", status });
    }
    try {
      const url = await port.loadFrontend();
      if (!port.isCurrent()) return;
      xingshiFormalBridgeOrigin(url);
      loaded = { status, url };
      frontendPublished = true;
      waitingForFrontend = false;
      failureStartedAt = null;
      port.publish({ kind: "ready", status, url });
      await port.pause(3_000);
    } catch (error: unknown) {
      if (!port.isCurrent()) return;
      frontendPublished = false;
      if (failureIsPersistent()) {
        const code = stableBeichenErrorCode(
          error,
          "beichen.frontend_unavailable",
        );
        port.publish({
          kind: "frontend_failed",
          status,
          code,
          message: embeddedFrontendFailureMessage("beichen_settings", error),
        });
      }
      await port.pause(1_500);
    }
  }
}
