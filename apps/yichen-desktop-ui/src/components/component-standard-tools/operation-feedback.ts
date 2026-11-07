import { createElement } from "react";
import {
  requireStandardFeedbackTool as requireHostFeedbackTool,
  type StandardFeedbackTool,
} from "../../tools/standard-tools/operation-feedback.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardFeedbackTool
>();

export function requireStandardFeedbackTool(
  runtime: ComponentAuthorRuntimePort,
): StandardFeedbackTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostFeedbackTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const empty: StandardFeedbackTool["empty"] = (props) => {
    assertComponentStandardToolFeature(authorization, "feedback.empty");
    return createElement(hostTool.empty, props);
  };
  const error: StandardFeedbackTool["error"] = (props) => {
    assertComponentStandardToolFeature(authorization, "feedback.error");
    return createElement(hostTool.error, props);
  };
  const form: StandardFeedbackTool["form"] = (props) => {
    assertComponentStandardToolFeature(
      authorization,
      "feedback.form_validation",
    );
    return createElement(hostTool.form, props);
  };
  const task: StandardFeedbackTool["task"] = (props) => {
    assertComponentStandardToolFeature(authorization, "feedback.task_progress");
    return createElement(hostTool.task, props);
  };
  const tool: StandardFeedbackTool = Object.freeze({
    ...hostTool,
    featureSlices: authorization.featureSlices,
    confirmation: (...args) => {
      assertComponentStandardToolFeature(
        authorization,
        "feedback.confirmation",
      );
      return hostTool.confirmation(...args);
    },
    empty,
    error,
    fieldControlId: (...args) => {
      assertComponentStandardToolFeature(
        authorization,
        "feedback.form_validation",
      );
      return hostTool.fieldControlId(...args);
    },
    form,
    task,
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type { StandardFeedbackTool };
