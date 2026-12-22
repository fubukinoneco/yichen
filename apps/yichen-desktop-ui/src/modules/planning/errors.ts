import type {
  PlanningMutationAction,
  PlanningMutationResult,
  PlanningOperationReceipt,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { PlanningReadonly, PlanningRuntimePort } from "./api.js";
import {
  finishPlanningOperation,
  retainPlanningOperation,
} from "./pending-operations.js";

function metadata(
  error: unknown,
): Readonly<{ code: string; field: string | null; category: string | null }> {
  if (error === null || typeof error !== "object")
    return { code: "planning.transport_failed", field: null, category: null };
  const code =
    "code" in error && typeof error.code === "string"
      ? error.code
      : "planning.transport_failed";
  const params = "safeParams" in error ? error.safeParams : null;
  const field =
    params !== null &&
    typeof params === "object" &&
    "field" in params &&
    typeof params.field === "string"
      ? params.field
      : null;
  const category =
    "category" in error && typeof error.category === "string"
      ? error.category
      : null;
  return { code, field, category };
}

const definiteRejections = new Set([
  "planning.request_invalid",
  "planning.item_not_found",
  "planning.revision_conflict",
  "planning.mutation_conflict",
  "planning.item_kind_mismatch",
  "planning.item_archived",
  "planning.item_not_archived",
  "planning.reference_not_found",
  "planning.reference_archived",
  "planning.state_conflict",
  "planning.recurrence_window_incomplete",
  "planning.scope_denied",
  "planning.scope_closed",
]);

export function isPlanningDefiniteRejection(error: unknown): boolean {
  const information = metadata(error);
  return (
    definiteRejections.has(information.code) ||
    [
      "validation",
      "authentication",
      "authorization",
      "not_found",
      "conflict",
    ].includes(information.category ?? "")
  );
}

export class PlanningMutationUncertainError extends Error {
  readonly code = "planning.effect_uncertain";
  constructor(
    readonly mutationId: string,
    readonly originalError: unknown,
  ) {
    super("Planning operation outcome has not been confirmed");
    this.name = "PlanningMutationUncertainError";
  }
}

export async function executePlanningMutation(
  runtime: PlanningRuntimePort,
  mutationId: string,
  action: PlanningMutationAction,
  send: () => Promise<PlanningReadonly<PlanningMutationResult>>,
): Promise<PlanningReadonly<PlanningOperationReceipt>> {
  const operation = retainPlanningOperation(runtime, {
    mutationId,
    action,
    status: "running",
    send,
  });
  try {
    const result = await operation.send();
    if (
      result.receipt.mutation_id !== mutationId ||
      result.receipt.action !== action
    )
      throw new Error(
        "Planning receipt does not match the submitted operation",
      );
    finishPlanningOperation(runtime, mutationId, {
      mutationId,
      status: "committed",
      receipt: result.receipt,
    });
    return result.receipt;
  } catch (error) {
    if (isPlanningDefiniteRejection(error)) {
      finishPlanningOperation(runtime, mutationId, {
        mutationId,
        status: "rejected",
        error,
      });
      throw error;
    }
    try {
      const result = await runtime.operationGet({ mutation_id: mutationId });
      if (
        result.receipt !== null &&
        result.receipt.mutation_id === mutationId &&
        result.receipt.action === action
      ) {
        finishPlanningOperation(runtime, mutationId, {
          mutationId,
          status: "committed",
          receipt: result.receipt,
        });
        return result.receipt;
      }
    } catch {
      // An unavailable receipt lookup is not proof that the write failed.
    }
    retainPlanningOperation(runtime, { ...operation, status: "uncertain" });
    throw new PlanningMutationUncertainError(mutationId, error);
  }
}

export function isPlanningRevisionConflict(error: unknown): boolean {
  return metadata(error).code === "planning.revision_conflict";
}

export function planningErrorMessage(error: unknown): string {
  const { code, field, category } = metadata(error);
  const readLimitMessages: Readonly<Record<string, string>> = {
    "task_tree.maximum_items": "完整任务树超过 5000 项，未返回残缺任务树",
    "range.maximum_days": "筛选范围超过 3660 天，请缩小日期范围",
    "projection.maximum_record_groups": "收支统计分组过多，请缩小筛选范围",
    "projection.maximum_budget_groups": "预算统计分组过多，请缩小筛选范围",
  };
  if (code === "planning.request_invalid" && field !== null && readLimitMessages[field] !== undefined)
    return `${readLimitMessages[field]} [${code}]`;
  const messages: Readonly<Record<string, string>> = {
    "planning.request_invalid": "内容不符合要求，请检查填写项",
    "planning.item_not_found": "这条记录不存在或已不可访问",
    "planning.revision_conflict": "记录已在其他位置更新，你的输入仍保留",
    "planning.drag_revision_conflict": "这条安排已更新或不再显示，请重新拖动",
    "planning.mutation_conflict":
      "这次操作的内容与已提交内容不一致，请先确认原操作结果",
    "planning.item_kind_mismatch": "记录类型与操作不匹配",
    "planning.item_archived": "记录已归档，请先恢复",
    "planning.item_not_archived": "记录尚未归档",
    "planning.reference_not_found": "关联任务不存在",
    "planning.reference_archived": "关联任务已归档",
    "planning.state_conflict": "记录状态已改变，请查看最新内容",
    "planning.cursor_expired": "列表已发生变化，请刷新后继续",
    "planning.recurrence_window_incomplete": "重复日程来源过多，未能完整读取，请缩小日期范围",
    "planning.storage_unavailable": "计划数据暂时不可用，请重试",
    "planning.storage_integrity": "计划数据校验失败，未覆盖你的输入",
    "planning.effect_uncertain":
      "操作结果尚未确认。请查询结果，或重试同一次操作",
    "planning.scope_denied": "当前工作区没有计划模块访问权限",
    "planning.scope_closed": "工作区已切换，本次读取已停止",
    "planning.read_invalidated": "数据已更新，请刷新",
    "planning.date_invalid": "日期无效",
    "planning.time_nonexistent": "这个当地时间不存在，请选择其他时间",
    "planning.time_ambiguous": "这个当地时间对应两个时刻，请选择一个",
    "planning.duration_invalid": "结束时间必须晚于开始时间",
    "planning.title_required": "请填写标题",
    "planning.schedule_required": "请先安排时间",
    "planning.recurrence_dates_required": "请选择至少一个重复日期",
    "planning.finance_conversion_invalid": "请填写换算后的币种和有效金额",
  };
  const message =
    messages[code] ??
    (category === "authorization"
      ? "当前工作区没有计划模块访问权限"
      : category === "authentication"
        ? "请先登录"
        : "操作未完成，请重试");
  return `${message}${field === null ? "" : `（${field}）`} [${code}]`;
}

export function planningInputError(
  code: string,
): Error & Readonly<{ code: string }> {
  return Object.assign(new Error(code), { code });
}
