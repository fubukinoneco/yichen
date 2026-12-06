import { invokeDesktopCommand } from "./ipc-client.js";
import type { ModPendingInstallRecord } from "../../../../.tmp/yichen-contracts/index.js";
import type { ComponentWorkbenchPrivateToolsRegistration } from "./private-tool-composition-runtime.js";
import { requireNativePrivateToolComposition } from "./private-tool-native-composition.js";

export type ModStoreReviewRun = Readonly<{
  run_ref: string;
  pending_id: string;
}>;
export type ModStoreReviewPreview = Readonly<{
  pending_id: string;
  component_id: string;
  component_version: string;
  provider_id: string;
  zip_sha256: string;
  version_digest: string;
  permissions_digest: string;
  requested_features: readonly Readonly<{
    feature: Readonly<{ package_id: string; feature_slice: string }>;
    required: boolean;
  }>[];
}>;
type ReviewGrantRelease = Readonly<{
  released: boolean;
  release_state?: "released" | "not_released" | "unconfirmed";
  release_error?: "scope_changed" | "session_changed" | "invalid_response" | "unavailable" | "unclassified";
}>;
export type ModStoreReviewPersisted = ModStoreReviewRun & ReviewGrantRelease &
  Readonly<{
    preview: ModStoreReviewPreview | null;
    archive?: ModStoreOwnedArchiveBinding;
  }>;
export type ModStoreOwnedArchiveKind = "conversation_plugin" | "beichen_capability_protocol";
export type ModStoreOwnedArchiveBinding = Readonly<{
  pending_id: string; package_kind: ModStoreOwnedArchiveKind; package_id: string; version: string;
  zip_sha256: string; owner_content_sha256: string; handbook_ref: string;
}>;
type ModStoreOwnedReview = Readonly<{
  binding: ModStoreOwnedArchiveBinding; review_id: string; result_summary: string | null; accepted_ack_stored: boolean;
}>;
type ModStoreOwnedReceipt = Readonly<{
  delivery_id: string; package_kind: ModStoreOwnedArchiveKind; package_id: string; version: string;
  owner_content_sha256: string; owner_record_ref: string; active: boolean;
}>;
export type ModStoreOwnedArchiveView = Readonly<{
  state: "review" | "registered" | "unknown" | "cancelled";
  reviews: readonly ModStoreOwnedReview[];
  receipt: ModStoreOwnedReceipt | null;
}>;

export function ownedArchiveKind(kind: string): kind is ModStoreOwnedArchiveKind {
  return kind === "conversation_plugin" || kind === "beichen_capability_protocol";
}

export const modStoreOwnedArchiveRuntime = {
  importZip: (import_request_ref: string) => invokeDesktopCommand<unknown, ModPendingInstallRecord | null>(
    "mod_store_owned_archive_import_zip", "mod_store.owned_archive.import_zip", { contract_version: 1, import_request_ref }),
  status: (pending_id: string) => invokeDesktopCommand<unknown, ModStoreOwnedArchiveView>(
    "mod_store_owned_archive_status", "mod_store.owned_archive.status", { pending_id, review_id: null }),
  deliver: (pending_id: string, review_id: string) => invokeDesktopCommand<unknown, ModStoreOwnedArchiveView>(
    "mod_store_owned_archive_deliver", "mod_store.owned_archive.deliver", { pending_id, review_id }),
};
export type ModStoreUnsuccessfulReviewFinish = ModStoreReviewRun & ReviewGrantRelease &
  Readonly<{
    finish_disposition: "submission_rejected" | "terminal_report_dropped";
    terminal_disposition: null | "failed" | "blocked" | "cancelled";
    original_loan?: Readonly<{
      phase: "borrowed" | "admission_pending" | "active" | "cancelled" | "releasing" | "release_failed" | "released";
      root_observed: boolean;
      attempt_count: number;
    }>;
    archive_material_coverage?: Readonly<{
      text_members_required: number; text_members_covered: number; handbook_covered: boolean;
    }>;
  }>;

export function reviewGrantReleaseLabel(result: ReviewGrantRelease): string {
  if (result.released) return "原授权已归还";
  if (result.release_state === "not_released") return "原授权归还检查已返回，本次未确认归还";
  if (result.release_state !== "unconfirmed") return "原授权尚未确认归还";
  const reason = result.release_error === "scope_changed" ? "原身份或授权已变化"
    : result.release_error === "session_changed" ? "工作台进程已更换"
    : result.release_error === "invalid_response" ? "回执格式不符"
    : result.release_error === "unavailable" ? "工作台不可用" : "未获有效回执";
  return `无法确认原授权归还：${reason}`;
}
export type ModStoreFeature = Readonly<{
  package_id: string;
  feature_slice: string;
}>;
export type ModStoreReviewCursor = Readonly<{
  collected_at_unix_ms: number;
  review_id: string;
}>;
export type ModStoreSavedReview = ModStoreReviewCursor &
  Readonly<{ accepted_ack_stored: boolean }>;
export type ModStoreReviewMaterial = Readonly<{
  pending_id: string;
  pending_status: string;
  preview: ModStoreReviewPreview;
  material: Readonly<{
    review_id: string;
    task_ref: string;
    execution_ref: string;
    report_ref: string;
    original_request: unknown;
    original_task: unknown;
    original_report: unknown;
    collected_at_unix_ms: number;
  }>;
  content_kind: "terminal_result_summary";
  result_summary: string | null;
  confirmations: readonly Readonly<{
    confirmation: ModStoreLocalConfirmation;
    activation_id: string;
    receipt: ModStoreActivationReceipt | null;
  }>[];
  next_confirmation_cursor: ModStoreConfirmationCursor | null;
}>;
export type ModStoreConfirmationCursor = Readonly<{
  confirmed_at_unix_ms: number;
  confirmation_id: string;
}>;
export type ModStoreLocalConfirmation = Readonly<{
  confirmation_id: string;
  review_id: string;
  pending_id: string;
  zip_sha256: string;
  version_digest: string;
  permissions_digest: string;
  approved_features: readonly ModStoreFeature[];
  confirmed_previous_head: unknown;
  confirmed_at_unix_ms: number;
}>;
export type ModStoreActivationReceipt = Readonly<{
  activation_id: string;
  component_id: string;
  component_version: string;
  version_digest: string;
  generation: number;
  confirmation_id: string;
  activated_at_unix_ms: number;
}>;
export type ModStoreConfirmRequest = Readonly<{
  contract_version: 1;
  confirmation_request_ref: string;
  pending_id: string;
  review_id: string;
  approved_features: readonly ModStoreFeature[];
}>;
export type ModStoreActivateRequest = Readonly<{
  contract_version: 1;
  confirmation_id: string;
}>;

export const modStoreInstallationRuntime = {
  importZip: (importRequestRef: string) =>
    invokeDesktopCommand<
      { contract_version: 1; import_request_ref: string },
      { cancelled: boolean; preview: ModStoreReviewPreview | null }
    >("mod_store_runtime_import_zip", "mod_store.runtime.import_zip", {
      contract_version: 1,
      import_request_ref: importRequestRef,
    }),
  savedReviews: (
    pendingId: string,
    after: ModStoreReviewCursor | null = null,
  ) =>
    invokeDesktopCommand<
      {
        contract_version: 1;
        pending_id: string;
        limit: number;
        after: ModStoreReviewCursor | null;
      },
      {
        pending_id: string;
        reviews: readonly ModStoreSavedReview[];
        next_cursor: ModStoreReviewCursor | null;
      }
    >("mod_store_runtime_saved_reviews", "mod_store.runtime.saved_reviews", {
      contract_version: 1,
      pending_id: pendingId,
      limit: 10,
      after,
    }),
  reviewMaterial: (
    pendingId: string,
    reviewId: string,
    afterConfirmation: ModStoreConfirmationCursor | null = null,
  ) =>
    invokeDesktopCommand<
      {
        contract_version: 1;
        pending_id: string;
        review_id: string;
        after_confirmation: ModStoreConfirmationCursor | null;
      },
      ModStoreReviewMaterial
    >(
      "mod_store_runtime_review_material",
      "mod_store.runtime.review_material",
      {
        contract_version: 1,
        pending_id: pendingId,
        review_id: reviewId,
        after_confirmation: afterConfirmation,
      },
    ),
  confirmLocal: (request: ModStoreConfirmRequest) =>
    invokeDesktopCommand<ModStoreConfirmRequest, ModStoreLocalConfirmation>(
      "mod_store_runtime_confirm_local",
      "mod_store.runtime.confirm_local",
      request,
    ),
  activateConfirmed: (request: ModStoreActivateRequest) =>
    invokeDesktopCommand<ModStoreActivateRequest, ModStoreActivationReceipt>(
      "mod_store_runtime_activate_confirmed",
      "mod_store.runtime.activate_confirmed",
      request,
    ),
};

export function modStoreFeatureKey(feature: ModStoreFeature): string {
  return JSON.stringify([feature.package_id, feature.feature_slice]);
}

export function approvedModStoreFeatures(
  preview: ModStoreReviewPreview,
  checked: ReadonlySet<string>,
): readonly ModStoreFeature[] {
  const selected = preview.requested_features
    .filter(
      ({ feature, required }) =>
        required || checked.has(modStoreFeatureKey(feature)),
    )
    .map(({ feature }) => feature);
  return selected.sort((left, right) => {
    const compare = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
    return (
      compare(left.package_id, right.package_id) ||
      compare(left.feature_slice, right.feature_slice)
    );
  });
}

export function createModStoreConfirmationRequest(
  material: ModStoreReviewMaterial,
  acceptedAckStored: boolean,
  consent: boolean,
  checked: ReadonlySet<string>,
  requestRef: string,
): ModStoreConfirmRequest {
  if (!acceptedAckStored || !consent)
    throw new Error("mod_store.explicit_local_confirmation_required");
  return {
    contract_version: 1,
    confirmation_request_ref: requestRef,
    pending_id: material.pending_id,
    review_id: material.material.review_id,
    approved_features: approvedModStoreFeatures(material.preview, checked),
  };
}

export async function refreshModStoreInstalledViews(
  refreshPending: () => Promise<void>,
  refreshWorkspaceProjection: () => Promise<void>,
): Promise<void> {
  const results = await Promise.allSettled([
    Promise.resolve().then(refreshPending),
    Promise.resolve().then(refreshWorkspaceProjection),
  ]);
  const failed = results.find((result) => result.status === "rejected");
  if (failed?.status === "rejected") throw failed.reason;
}
export interface ModStoreReviewPort {
  capture(pendingId: string): Promise<ModStoreReviewRun>;
  list(): Promise<readonly ModStoreReviewRun[]>;
  prepare(runRef: string): Promise<ComponentWorkbenchPrivateToolsRegistration>;
  submit(runRef: string): Promise<unknown>;
  get(runRef: string): Promise<unknown>;
  persist(runRef: string): Promise<ModStoreReviewPersisted>;
  releaseUnsubmitted(runRef: string): Promise<boolean>;
  finishUnsuccessful(runRef: string): Promise<ModStoreUnsuccessfulReviewFinish>;
}

type RunRequest = Readonly<{ contract_version: 1; run_ref: string }>;
function runCommand<T>(operation: string, runRef: string): Promise<T> {
  return invokeDesktopCommand<RunRequest, T>(
    `mod_store_runtime_review_${operation}`,
    `mod_store.runtime_review.${operation}`,
    { contract_version: 1, run_ref: runRef },
  );
}
export const modStoreReviewRuntime: ModStoreReviewPort = {
  capture: (pendingId) =>
    invokeDesktopCommand(
      "mod_store_runtime_review_capture",
      "mod_store.runtime_review.capture",
      { contract_version: 1, pending_id: pendingId },
    ),
  list: () =>
    invokeDesktopCommand(
      "mod_store_runtime_review_list",
      "mod_store.runtime_review.list",
      { contract_version: 1 },
    ),
  prepare: (ref) => runCommand("prepare", ref),
  submit: (ref) => runCommand("submit", ref),
  get: (ref) => runCommand("get", ref),
  persist: (ref) => runCommand("persist", ref),
  releaseUnsubmitted: (ref) => runCommand("release_unsubmitted", ref),
  finishUnsuccessful: (ref) => runCommand("finish_unsuccessful", ref),
};

/** A view only orders existing caller operations; it never owns their lifetime. */
export async function submitModStoreReview(
  runRef: string,
  beforeSubmit: () => void,
  port: ModStoreReviewPort = modStoreReviewRuntime,
  attach: (loanId: string) => Promise<unknown> = (loanId) =>
    requireNativePrivateToolComposition().attachNativeModuleLoan(loanId),
): Promise<unknown> {
  const registration = await port.prepare(runRef);
  await attach(registration.loan_id);
  beforeSubmit();
  return port.submit(runRef);
}

function object(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

export function unsuccessfulModStoreReviewReason(
  value: unknown,
): "submission_rejected" | "failed" | "blocked" | "cancelled" | null {
  const response = object(value);
  if (response?.schema_version !== "2.0") return null;
  if (
    response.operation === "llm.task.submit.result" &&
    response.admitted === false
  ) {
    return "submission_rejected";
  }
  const task = object(response.task);
  if (
    response.operation !== "llm.task.get.result" ||
    response.disposition !== "final" ||
    response.error !== null ||
    task?.lifecycle_state !== "terminal"
  )
    return null;
  const terminal = task.terminal_disposition;
  return terminal === "failed" ||
    terminal === "blocked" ||
    terminal === "cancelled"
    ? terminal
    : null;
}
export function reviewTaskSummary(value: unknown): Readonly<{
  admission: "admitted" | "rejected" | "unknown";
  lifecycle: string | null;
  executionRef: string | null;
  failureCodes: readonly string[];
}> {
  const response = object(value);
  const task = object(response?.task);
  const text = (value: unknown) => (typeof value === "string" ? value : null);
  const executionRef = text(task?.execution_ref ?? response?.execution_ref);
  const unsuccessful = unsuccessfulModStoreReviewReason(value);
  const failureCodes = new Set<string>();
  if (unsuccessful !== null && unsuccessful !== "submission_rejected" && executionRef !== null &&
      executionRef.length === 69 && /^task:[0-9a-f]{64}$/u.test(executionRef) && task?.execution_ref === response?.execution_ref &&
      Array.isArray(task?.errors)) {
    for (const error of task.errors.slice(0, 256)) {
      const code = object(error)?.code;
      if (typeof code === "string" && code.length <= 192 && /^[A-Za-z0-9]/u.test(code) && !/[^A-Za-z0-9._-]/u.test(code)) {
        failureCodes.add(code);
      }
      if (failureCodes.size === 4) break;
    }
  }
  return {
    admission:
      response?.admitted === true
        ? "admitted"
        : response?.admitted === false
          ? "rejected"
          : "unknown",
    lifecycle: text(task?.lifecycle_state ?? response?.lifecycle_state),
    executionRef,
    failureCodes: [...failureCodes],
  };
}
