import {
  confirmationViewFromRequest,
  EmptyState,
  ErrorState,
  FormFieldErrors,
  fieldControlId,
  TaskProgressView,
} from "../operation-feedback.js";
import type { StandardFeedbackTool } from "./types.js";

export const standardFeedbackTool: StandardFeedbackTool = Object.freeze({
  kind: "feedback_renderers",
  packageId: "yichen.operation_feedback",
  toolIds: Object.freeze([
    "yichen.operation_feedback.confirmation",
    "yichen.operation_feedback.form_validation",
    "yichen.operation_feedback.task_progress",
  ]),
  version: "0.1.0",
  featureSlices: Object.freeze([
    "feedback.confirmation",
    "feedback.empty",
    "feedback.error",
    "feedback.form_validation",
    "feedback.task_progress",
  ]),
  confirmation: confirmationViewFromRequest,
  empty: EmptyState,
  error: ErrorState,
  fieldControlId,
  form: FormFieldErrors,
  task: TaskProgressView,
});

export function requireStandardFeedbackTool(): StandardFeedbackTool {
  return standardFeedbackTool;
}

export type { StandardFeedbackTool } from "./types.js";
