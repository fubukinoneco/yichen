import type { ErrorEnvelope } from "../../../../.tmp/yichen-contracts/index.js";

export class DesktopRuntimeError extends Error {
  readonly code: string;
  readonly traceId: string;
  readonly category: ErrorEnvelope["category"] | null;
  readonly retryability: ErrorEnvelope["retryability"] | null;
  readonly safeParams: Readonly<ErrorEnvelope["safe_params"]>;
  readonly retryAfterUnixMs: number | null;
  readonly retryAfterMs: number | null;

  constructor(
    code: string,
    traceId: string,
    metadata?: Pick<ErrorEnvelope, "category" | "retryability" | "safe_params">,
  ) {
    super("Desktop runtime command failed");
    this.name = "DesktopRuntimeError";
    this.code = code;
    this.traceId = traceId;
    this.category = metadata?.category ?? null;
    this.retryability = metadata?.retryability ?? null;
    this.safeParams = Object.freeze({ ...(metadata?.safe_params ?? {}) });
    const retryAfter = this.safeParams.retry_after_unix_ms;
    this.retryAfterUnixMs =
      typeof retryAfter === "number" &&
      Number.isSafeInteger(retryAfter) &&
      retryAfter > 0
        ? retryAfter
        : null;
    const retryAfterDuration = this.safeParams.retry_after_ms;
    this.retryAfterMs =
      typeof retryAfterDuration === "number" &&
      Number.isSafeInteger(retryAfterDuration) &&
      retryAfterDuration >= 0
        ? retryAfterDuration
        : null;
  }
}
