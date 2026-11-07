import { RefreshCw } from "lucide-react";
import { useCallback, useState, useSyncExternalStore } from "react";
import type { PlanningMutationAction } from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningRuntimePort } from "./api.js";
import { executePlanningMutation, planningErrorMessage } from "./errors.js";
import {
  finishPlanningOperation,
  type PlanningPendingOperation,
  planningPendingOperations,
  retainPlanningOperation,
  subscribePlanningOperations,
} from "./pending-operations.js";

const ACTION_LABELS: Readonly<Record<PlanningMutationAction, string>> = {
  event_create: "新建日程",
  event_update: "更新日程",
  task_create: "新建任务",
  task_update: "更新任务",
  task_complete: "更改任务完成状态",
  item_archive: "归档记录",
  item_restore: "恢复记录",
  item_delete: "永久删除记录",
};

export function PlanningPendingOperationView({
  runtime,
}: Readonly<{ runtime: PlanningRuntimePort }>) {
  const subscribe = useCallback(
    (listener: () => void) => subscribePlanningOperations(runtime, listener),
    [runtime],
  );
  const snapshot = useCallback(
    () => planningPendingOperations(runtime),
    [runtime],
  );
  const operations = useSyncExternalStore(subscribe, snapshot, snapshot);
  const [error, setError] = useState<unknown>(null);
  const unresolved = operations.filter(
    (operation) => operation.status !== "running",
  );
  if (unresolved.length === 0) return null;

  const resolve = async (
    operation: PlanningPendingOperation,
    retry: boolean,
  ) => {
    if (
      planningPendingOperations(runtime).find(
        (item) => item.mutationId === operation.mutationId,
      )?.status !== "uncertain"
    )
      return;
    retainPlanningOperation(runtime, { ...operation, status: "running" });
    setError(null);
    try {
      if (retry)
        await executePlanningMutation(
          runtime,
          operation.mutationId,
          operation.action,
          operation.send,
        );
      else {
        const result = await runtime.operationGet({
          mutation_id: operation.mutationId,
        });
        if (
          result.receipt !== null &&
          result.receipt.action === operation.action &&
          result.receipt.mutation_id === operation.mutationId
        )
          finishPlanningOperation(runtime, operation.mutationId, {
            mutationId: operation.mutationId,
            status: "committed",
            receipt: result.receipt,
          });
        else
          retainPlanningOperation(runtime, {
            ...operation,
            status: "uncertain",
          });
      }
    } catch (failure) {
      if (
        planningPendingOperations(runtime).some(
          (item) => item.mutationId === operation.mutationId,
        )
      )
        retainPlanningOperation(runtime, { ...operation, status: "uncertain" });
      setError(failure);
    }
  };

  return (
    <section className="planning-pending-operations" aria-label="待确认操作">
      <h3>待确认操作</h3>
      {unresolved.map((operation) => (
        <div key={operation.mutationId} className="planning-pending-operation">
          <span>
            {ACTION_LABELS[operation.action]}
            {operation.status === "resolving" ? " · 正在确认" : ""}
          </span>
          <code>{operation.mutationId}</code>
          <div className="planning-actions">
            <button
              type="button"
              className="planning-text-button"
              disabled={operation.status === "resolving"}
              onClick={() => void resolve(operation, false)}
            >
              <RefreshCw size={13} aria-hidden="true" />
              查询结果
            </button>
            <button
              type="button"
              className="planning-text-button"
              disabled={operation.status === "resolving"}
              onClick={() => void resolve(operation, true)}
            >
              重试同次操作
            </button>
          </div>
        </div>
      ))}
      {error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(error)}
        </p>
      ) : null}
    </section>
  );
}
