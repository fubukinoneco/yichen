import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";

export type ComponentStandardToolRequirement = Readonly<{
  packageId: string;
  featureSlices: ReadonlyArray<string>;
}>;

export type ComponentStandardToolAuthorization = Readonly<{
  packageId: string;
  featureSlices: ReadonlyArray<string>;
  hasFeatureSlice: (featureSlice: string) => boolean;
}>;

export type ComponentStandardToolAuthorizationErrorCode =
  | "component.standard_tool_feature_not_authorized"
  | "component.standard_tool_manifest_invalid"
  | "component.standard_tool_package_not_authorized"
  | "component.standard_tool_runtime_mismatch"
  | "component.standard_tool_runtime_unbound";

export class ComponentStandardToolAuthorizationError extends Error {
  readonly code: ComponentStandardToolAuthorizationErrorCode;
  readonly packageId: string | null;
  readonly featureSlice: string | null;

  constructor(
    code: ComponentStandardToolAuthorizationErrorCode,
    packageId: string | null = null,
    featureSlice: string | null = null,
  ) {
    super(code);
    this.name = "ComponentStandardToolAuthorizationError";
    this.code = code;
    this.packageId = packageId;
    this.featureSlice = featureSlice;
  }
}

const FEATURE_SLICE_PATTERN = /^[a-z0-9]+(?:[._-][a-z0-9]+)+$/u;
const PACKAGE_ID_PATTERN = /^[a-z0-9]+(?:[._-][a-z0-9]+)+$/u;

const canonicalStandardToolPackageId = (packageId: string): string =>
  packageId === "yichen.llm_workbench" ? "yichen.workbench" : packageId;

const requirementsByRuntime = new WeakMap<
  ComponentAuthorRuntimePort,
  ReadonlyMap<string, ComponentStandardToolAuthorization>
>();

/** Host-only binding between an exact runtime object and its generated manifest grant. */
export function bindComponentStandardToolRequirements(
  runtime: ComponentAuthorRuntimePort,
  componentId: string,
  requirements: ReadonlyArray<ComponentStandardToolRequirement>,
): ComponentAuthorRuntimePort {
  if (runtime.componentId !== componentId) {
    throw new ComponentStandardToolAuthorizationError(
      "component.standard_tool_runtime_mismatch",
    );
  }
  if (requirementsByRuntime.has(runtime)) {
    throw new ComponentStandardToolAuthorizationError(
      "component.standard_tool_runtime_mismatch",
    );
  }

  const grants = new Map<string, ComponentStandardToolAuthorization>();
  for (const requirement of requirements) {
    const packageId = canonicalStandardToolPackageId(requirement.packageId);
    if (
      !PACKAGE_ID_PATTERN.test(requirement.packageId) ||
      grants.has(packageId) ||
      requirement.featureSlices.length === 0
    ) {
      throw new ComponentStandardToolAuthorizationError(
        "component.standard_tool_manifest_invalid",
        requirement.packageId,
      );
    }
    const featureSlices = [...requirement.featureSlices];
    if (
      featureSlices.some((slice) => !FEATURE_SLICE_PATTERN.test(slice)) ||
      featureSlices.some(
        (slice, index) =>
          index > 0 && (featureSlices[index - 1] ?? "") >= slice,
      )
    ) {
      throw new ComponentStandardToolAuthorizationError(
        "component.standard_tool_manifest_invalid",
        requirement.packageId,
      );
    }
    const featureSliceSet = new Set(featureSlices);
    grants.set(
      packageId,
      Object.freeze({
        packageId,
        featureSlices: Object.freeze(featureSlices),
        hasFeatureSlice: (featureSlice: string) =>
          featureSliceSet.has(featureSlice),
      }),
    );
  }
  requirementsByRuntime.set(runtime, grants);
  return runtime;
}

export function requireComponentStandardToolAuthorization(
  runtime: ComponentAuthorRuntimePort,
  packageId: string,
  availableFeatureSlices: ReadonlyArray<string>,
): ComponentStandardToolAuthorization {
  const grants = requirementsByRuntime.get(runtime);
  if (grants === undefined) {
    throw new ComponentStandardToolAuthorizationError(
      "component.standard_tool_runtime_unbound",
      packageId,
    );
  }
  const authorization = grants.get(canonicalStandardToolPackageId(packageId));
  if (authorization === undefined) {
    throw new ComponentStandardToolAuthorizationError(
      "component.standard_tool_package_not_authorized",
      packageId,
    );
  }
  const available = new Set(availableFeatureSlices);
  const unknownSlice = authorization.featureSlices.find(
    (slice) => !available.has(slice),
  );
  if (unknownSlice !== undefined) {
    throw new ComponentStandardToolAuthorizationError(
      "component.standard_tool_manifest_invalid",
      packageId,
      unknownSlice,
    );
  }
  return authorization;
}

export function assertComponentStandardToolFeature(
  authorization: ComponentStandardToolAuthorization,
  featureSlice: string,
): void {
  if (!authorization.hasFeatureSlice(featureSlice)) {
    throw new ComponentStandardToolAuthorizationError(
      "component.standard_tool_feature_not_authorized",
      authorization.packageId,
      featureSlice,
    );
  }
}

export function assertComponentStandardToolFeatures(
  authorization: ComponentStandardToolAuthorization,
  featureSlices: ReadonlyArray<string>,
): void {
  for (const featureSlice of featureSlices) {
    assertComponentStandardToolFeature(authorization, featureSlice);
  }
}
