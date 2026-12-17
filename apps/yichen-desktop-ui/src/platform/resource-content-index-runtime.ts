import { invoke } from "@tauri-apps/api/core";
import { DesktopRuntimeError } from "./ipc-client.js";
import {
  contentIndexTargetKey,
  isContentExecutionRef,
  isContentObject,
  type ContentIndexTarget,
  type ContentOriginalAction,
  type ContentQueueReceipt,
  type ContentTaskObservations,
  type ObservedContentTask,
  type ResourceContentIndexPort,
} from "../components/resources/resource-content-index-model.js";

type ContentCommand =
  | "definition"
  | "package"
  | "load"
  | "refresh"
  | "refresh_package"
  | "open"
  | "approve"
  | "discard"
  | "status"
  | "activities"
  | "reconcile"
  | "acknowledge_history"
  | "start_mixed_batch"
  | "reindex_review"
  | "settings"
  | "information_preference_save"
  | "wiki_allowlist_save"
  | "extra_prompt"
  | "extra_prompt_save"
  | "attach_read"
  | "attach_complete";

const invalidResponse = () =>
  new DesktopRuntimeError("resource.content_index.invalid_response", "");

export async function invokeResourceContent<T>(
  command: ContentCommand,
  args: Record<string, unknown> = {},
): Promise<T> {
  try {
    return await invoke<T>("resource_manager_content_command", {
      request: { command, args },
    });
  } catch (cause) {
    const code =
      typeof cause === "string" &&
      /^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$/u.test(cause)
        ? cause
        : "resource.content_index.response_unconfirmed";
    throw new DesktopRuntimeError(code, "");
  }
}

const isCount = (value: unknown): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0;

const isResourceRunRef = (value: unknown): value is string =>
  typeof value === "string" && /^resource-content:[a-f0-9]{64}$/u.test(value);

function targetKey(
  entry_id: unknown,
  resource_id: unknown,
  item_id: unknown,
): string {
  if (
    typeof entry_id !== "string" ||
    !entry_id ||
    !isCount(resource_id) ||
    resource_id === 0 ||
    typeof item_id !== "string" ||
    !item_id
  )
    throw invalidResponse();
  return contentIndexTargetKey({ entry_id, resource_id, item_id });
}

export function readContentQueueReceipt(
  value: unknown,
  requested: readonly ContentIndexTarget[],
): ContentQueueReceipt {
  if (!isContentObject(value)) throw invalidResponse();
  const { queued, skipped, packages } = value;
  if (
    !Array.isArray(queued) ||
    !Array.isArray(skipped) ||
    !Array.isArray(packages) ||
    queued.length + skipped.length !== requested.length
  )
    throw invalidResponse();
  const remaining = new Set(requested.map(contentIndexTargetKey));
  const queuedRefs = new Map<string, string>();
  for (const row of queued) {
    if (
      !isContentObject(row) ||
      row.phase !== "queued" ||
      row.execution_ref !== null ||
      !isResourceRunRef(row.run_ref)
    )
      throw invalidResponse();
    const key = targetKey(row.entry_id, row.resource_id, row.item_id);
    if (!remaining.delete(key)) throw invalidResponse();
    queuedRefs.set(key, row.run_ref);
  }
  for (const row of skipped) {
    if (
      !isContentObject(row) ||
      typeof row.error_code !== "string" ||
      !row.error_code ||
      !remaining.delete(targetKey(row.entry_id, row.resource_id, row.item_id))
    )
      throw invalidResponse();
  }
  const packageKeys = new Set<string>();
  const runRefs = new Set<string>();
  for (const row of packages) {
    if (
      !isContentObject(row) ||
      row.kind !== "content" ||
      row.phase !== "queued" ||
      row.execution_ref !== null ||
      !isResourceRunRef(row.run_ref) ||
      runRefs.has(row.run_ref) ||
      !Array.isArray(row.item_ids) ||
      !row.item_ids.length
    )
      throw invalidResponse();
    const packageKey = JSON.stringify([row.entry_id, row.resource_id]);
    if (packageKeys.has(packageKey)) throw invalidResponse();
    packageKeys.add(packageKey);
    runRefs.add(row.run_ref);
    for (const item of row.item_ids) {
      const key = targetKey(row.entry_id, row.resource_id, item);
      if (queuedRefs.get(key) !== row.run_ref) throw invalidResponse();
      queuedRefs.delete(key);
    }
  }
  if (remaining.size > 0 || queuedRefs.size > 0) throw invalidResponse();
  return {
    queued: queued.length,
    skipped: skipped.length,
    packages: packages.length,
  };
}

const phaseMap: Readonly<Record<string, string>> = {
  queued: "waiting_dispatch",
  activating: "dispatching",
  submitting: "dispatching",
  admitted: "admitted",
  settling: "settling",
  settled: "delivered",
  failed: "failed",
  refused: "rejected",
  cancelled: "cancelled",
  dispatch_blocked: "dispatch_blocked",
  activation_failed: "dispatch_failed",
  not_dispatched: "not_dispatched",
  unconfirmed: "unconfirmed",
  historical_unconfirmed: "historical_unconfirmed",
  submit_unconfirmed: "unconfirmed",
  delivery_unconfirmed: "unconfirmed",
};
const taskPhase = (phase: string) =>
  Object.hasOwn(phaseMap, phase) ? phaseMap[phase]! : "unconfirmed";

export function observeResourceContentTasks(
  value: unknown,
): ContentTaskObservations {
  if (!Array.isArray(value)) throw invalidResponse();
  const observations = new Map<string, ObservedContentTask>();
  const pending = new Map<string, ContentOriginalAction[]>();
  const packageKey = (entryId: string, resourceId: number) =>
    JSON.stringify([entryId, resourceId]);
  for (const row of value) {
    if (!isContentObject(row)) throw invalidResponse();
    if (row.kind !== "content") continue;
    const {
      entry_id,
      resource_id,
      item_id,
      item_ids,
      phase: hostPhase,
      execution_ref,
    } = row;
    const items: unknown[] = Array.isArray(item_ids) ? item_ids : [item_id];
    if (
      typeof entry_id !== "string" ||
      !entry_id ||
      !isCount(resource_id) ||
      resource_id === 0 ||
      !items.length ||
      typeof hostPhase !== "string"
    )
      throw invalidResponse();
    const executionRef = isContentExecutionRef(execution_ref)
      ? execution_ref
      : null;
    const parsedPhase = taskPhase(hostPhase);
    const received = Array.isArray(row.received_item_ids)
      ? new Set(row.received_item_ids)
      : null;
    const settlementConfirmed =
      row.acknowledged === true &&
      typeof row.report_ref === "string" &&
      row.report_ref !== "" &&
      received?.size === items.length &&
      items.every((item) => received.has(item));
    const phase =
      ((parsedPhase === "delivered" ||
        parsedPhase === "admitted" ||
        parsedPhase === "settling") &&
        !executionRef) ||
      (parsedPhase === "delivered" && !settlementConfirmed)
        ? "unconfirmed"
        : parsedPhase;
    if (isResourceRunRef(row.run_ref)) {
      const bind = {
        runRef: row.run_ref,
        entryId: entry_id,
        resourceId: resource_id,
      };
      const action: ContentOriginalAction | undefined =
        phase === "unconfirmed" && executionRef && row.can_reconcile === true
          ? { ...bind, executionRef, kind: "reconcile" }
          : phase === "historical_unconfirmed" &&
              row.fresh_attempt_acknowledged === false
            ? { ...bind, executionRef, kind: "history" }
            : undefined;
      if (action) {
        const key = packageKey(entry_id, resource_id);
        const list = pending.get(key) ?? [];
        list.push(action);
        pending.set(key, list);
      }
    }
    const error =
      [row.error_code, row.error_detail]
        .filter(
          (part): part is string => typeof part === "string" && part !== "",
        )
        .join(": ") ||
      (parsedPhase === "delivered" && phase === "unconfirmed"
        ? "resource.content_index.delivery_unconfirmed"
        : null);
    for (const id of items) {
      if (typeof id !== "string" || !id) throw invalidResponse();
      const target: ContentIndexTarget = { entry_id, resource_id, item_id: id };
      observations.set(contentIndexTargetKey(target), {
        target,
        executionRef,
        phase,
        error,
        queue: executionRef === null,
        ...(typeof row.tool_loan_released === "boolean"
          ? { loanReleased: row.tool_loan_released }
          : {}),
      });
    }
  }
  for (const [key, task] of observations) {
    const originals = pending.get(
      packageKey(task.target.entry_id, task.target.resource_id),
    );
    if (originals) observations.set(key, { ...task, originals });
  }
  return Object.fromEntries(observations);
}

function readPrompt(value: unknown): string {
  if (!isContentObject(value) || typeof value.text !== "string")
    throw invalidResponse();
  return value.text;
}

export async function actOnContentOriginal(
  action: ContentOriginalAction,
  send: (
    command: "reconcile" | "acknowledge_history",
    args: Record<string, unknown>,
  ) => Promise<unknown> = invokeResourceContent,
): Promise<void> {
  const {
    runRef: run_ref,
    entryId: entry_id,
    resourceId: resource_id,
  } = action;
  if (
    !isResourceRunRef(run_ref) ||
    !entry_id ||
    !isCount(resource_id) ||
    resource_id === 0 ||
    (action.kind === "reconcile" && !isContentExecutionRef(action.executionRef))
  )
    throw invalidResponse();
  const binding = { run_ref, entry_id, resource_id };
  const result =
    action.kind === "reconcile"
      ? await send("reconcile", {
          ...binding,
          execution_ref: action.executionRef,
        })
      : await send("acknowledge_history", {
          ...binding,
          confirm_original_outcome_unknown: true,
        });
  if (
    !isContentObject(result) ||
    result.run_ref !== run_ref ||
    result.entry_id !== entry_id ||
    result.resource_id !== resource_id ||
    result.execution_ref !== action.executionRef ||
    (action.kind === "reconcile"
      ? result.phase !== "settling"
      : result.phase !== "historical_unconfirmed" ||
        result.fresh_attempt_acknowledged !== true)
  )
    throw invalidResponse();
}

export const resourceContentIndexRuntime: ResourceContentIndexPort = {
  definition: () => invokeResourceContent("definition"),
  loadPackage: (entry_id) => invokeResourceContent("package", { entry_id }),
  load: (target) => invokeResourceContent("load", target),
  refresh: (target) => invokeResourceContent("refresh", target),
  refreshPackage: (entry_id) =>
    invokeResourceContent("refresh_package", { entry_id }),
  open: (target, relative_ref) =>
    invokeResourceContent("open", { ...target, relative_ref }),
  approve: (target, execution_ref, edits) =>
    invokeResourceContent("approve", {
      ...target,
      execution_ref,
      ...(edits === undefined ? {} : { edits }),
    }),
  discard: (target, execution_ref) =>
    invokeResourceContent("discard", { ...target, execution_ref }),
  status: async (target, execution_ref) => {
    if (!isContentExecutionRef(execution_ref)) throw invalidResponse();
    const value = await invokeResourceContent<unknown>("status", {
      ...target,
      execution_ref,
    });
    if (
      !isContentObject(value) ||
      typeof value.phase !== "string" ||
      (value.execution_ref !== undefined &&
        value.execution_ref !== execution_ref)
    )
      throw invalidResponse();
    const { phase, error_code, error_detail, next_execution_ref } = value;
    return {
      phase:
        phase === "completed" || phase === "settled"
          ? "completed"
          : taskPhase(phase),
      ...(typeof error_code === "string" ? { error_code } : {}),
      ...(typeof error_detail === "string" ? { error_detail } : {}),
      ...(isContentExecutionRef(next_execution_ref)
        ? { next_execution_ref }
        : {}),
    };
  },
  activities: async () =>
    observeResourceContentTasks(await invokeResourceContent("activities")),
  actOnOriginal: actOnContentOriginal,
  startMixedBatch: async (rows) =>
    readContentQueueReceipt(
      await invokeResourceContent("start_mixed_batch", {
        targets: rows.map(({ target, force }) => ({ ...target, force })),
      }),
      rows.map(({ target }) => target),
    ),
  reindexReview: async (rows) =>
    readContentQueueReceipt(
      await invokeResourceContent("reindex_review", {
        targets: rows.map(({ target, executionRef }) => ({
          ...target,
          execution_ref: executionRef,
        })),
      }),
      rows.map(({ target }) => target),
    ),
  settings: () => invokeResourceContent("settings"),
  saveInformationPreference: (expected_revision, text) =>
    invokeResourceContent("information_preference_save", {
      expected_revision,
      text,
    }),
  saveWikiAllowlist: (expected_revision, sites) =>
    invokeResourceContent("wiki_allowlist_save", { expected_revision, sites }),
  extraPrompt: async (target) =>
    readPrompt(await invokeResourceContent("extra_prompt", target)),
  saveExtraPrompt: async (target, expected_text, text) =>
    readPrompt(
      await invokeResourceContent("extra_prompt_save", {
        ...target,
        expected_text,
        text,
      }),
    ),
};
