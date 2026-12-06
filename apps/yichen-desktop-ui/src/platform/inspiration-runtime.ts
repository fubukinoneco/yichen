import type { ComponentWorkbenchTaskSubmitRequest, ComponentWorkbenchTaskSubmitResponse } from "./component-llm-workbench-runtime.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type InspirationDurableState<D, S> = Readonly<{
  revision: number;
  draft_revision: number;
  result_revision: number;
  draft: D | null;
  result: S | null;
  pending: Readonly<{ caller_key: string; execution_ref: string | null; started: boolean; rejected: boolean }> | null;
  last_ack: Readonly<{
    report_ref: string; caller_key: string; disposition: "accepted" | "dropped"; reason: string | null; confirmed: boolean;
  }> | null;
  last_unconfirmed: Readonly<{
    caller_key: string; execution_ref: string | null; report_ref: string | null; reason: "worker_replaced" | "origin_unverified";
  }> | null;
}>;

type Mutation<D, S> =
  | { kind: "draft"; expected_draft_revision: number; draft: D }
  | { kind: "begin"; expected_result_revision: number; expected_draft_revision: number; caller_key: string; result: S }
  | { kind: "failed"; expected_result_revision: number; caller_key: string; result: S }
  | { kind: "save"; expected_result_revision: number; result: S }
  | { kind: "consume"; expected_result_revision: number; execution_ref: string; report_ref: string; disposition: "accepted" | "dropped"; reason: string | null; result: S };

export type InspirationSessionPort<D, S> = ReturnType<typeof createInspirationSessionPort<D, S>>;

export function createInspirationSessionPort<D, S>(instance_id: string, projection: string | null) {
  const session = <T>(action: unknown) => invokeDesktopCommand<unknown, T>(
    "inspiration_session", "component.inspiration.session", { instance_id, action },
  );
  return Object.freeze({
    read: () => session<InspirationDurableState<D, S>>({ kind: "read" }),
    claim: () => session<{ claim: string; document: InspirationDurableState<D, S> }>({ kind: "claim", projection }),
    release: (claim: string) => session<null>({ kind: "release", claim }),
    recover: (claim: string) => session<InspirationDurableState<D, S>>({ kind: "recover", claim }),
    mutate: (claim: string, mutation: Mutation<D, S>, projection_proof?: string) => session<InspirationDurableState<D, S>>({ kind: "mutate", claim, mutation, projection_proof: projection_proof ?? null }),
    submit: (claim: string, request: ComponentWorkbenchTaskSubmitRequest, admission_proof?: string) =>
      invokeDesktopCommand<unknown, ComponentWorkbenchTaskSubmitResponse>(
        "inspiration_task_submit", "component.inspiration.task.submit", { instance_id, claim, request, admission_proof: admission_proof ?? null },
      ),
    admission: (caller_key: string) => invokeDesktopCommand<unknown, InspirationDurableState<D, S>>(
      "inspiration_task_admission", "component.inspiration.task.admission", { instance_id, caller_key },
    ),
  });
}
