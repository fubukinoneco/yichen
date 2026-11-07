import { invokeDesktopCommand } from "./ipc-client.js";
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
export type ModStoreReviewPersisted = ModStoreReviewRun &
  Readonly<{
    preview: ModStoreReviewPreview;
    released: boolean;
  }>;
export type ModStoreUnsuccessfulReviewFinish = ModStoreReviewRun &
  Readonly<{
    finish_disposition: "submission_rejected" | "terminal_report_dropped";
    terminal_disposition: null | "failed" | "blocked" | "cancelled";
    released: boolean;
  }>;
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
}> {
  const response = object(value);
  const task = object(response?.task);
  const text = (value: unknown) => (typeof value === "string" ? value : null);
  return {
    admission:
      response?.admitted === true
        ? "admitted"
        : response?.admitted === false
          ? "rejected"
          : "unknown",
    lifecycle: text(task?.lifecycle_state ?? response?.lifecycle_state),
    executionRef: text(task?.execution_ref ?? response?.execution_ref),
  };
}
