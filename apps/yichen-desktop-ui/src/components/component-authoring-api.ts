import type { ComponentType } from "react";

import type {
  ActivityObjectRef,
  CanonicalFileMediaSourceOpenRequest,
  ComponentContentDocument,
  ComponentContentPatchEnvelope,
  ComponentContentState,
  ComponentInstanceCommandAckResult,
  ComponentInstanceCommandPullResult,
  InstanceRuntimeEntry,
  InstanceStatusDraft,
  LocalFileMediaSourceOpenRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { InspirationSessionPort } from "../platform/inspiration-runtime.js";
import type {
  ComponentInstanceResource,
  ComponentInstanceResourceLease,
} from "./component-instance-resource-owner.js";
import type { ComponentProjectionHandoffContext } from "./component-projection-handoff.js";

export type {
  ComponentContentDocument,
  ComponentContentPatch,
  ComponentContentPatchEnvelope,
  ComponentContentPatchRejectRequest,
  ComponentContentState,
  ComponentInstanceCommand,
  ComponentInstanceCommandAckResult,
  ComponentInstanceCommandPullResult,
  InstanceRuntimeEntry,
  InstanceStatusDraft,
} from "../../../../.tmp/yichen-contracts/index.js";

/** Stable host inputs available to component renderers. */
export type ComponentRendererProps = Readonly<{
  instanceId: string;
  viewportStyleId: string;
  businessObjectRef: string | null;
  workspaceId: string | null;
  /** Host source binding for readiness hints, never an authorization grant. */
  sourcePersonId?: string | undefined;
  presentation: ComponentPresentationPort;
  onActivitySelectionChange: (selection: ActivityObjectRef | null) => void;
  /** A native-validated auxiliary projection, not an alternate task authority. */
  auxiliaryProjection?: Readonly<{ id: string; requireCurrent: () => Promise<string> }>;
  localFileMediaSeed?: LocalFileMediaSeed | null | undefined;
  onLocalFileMediaSeedConsumed?: ((seed: LocalFileMediaSeed) => void) | undefined;
}>;

/** Narrow host-owned presentation controls available to trusted component renderers. */
export type ComponentPresentationPort = Readonly<{
  hostKind: "window" | "full_page";
  appContentFullscreen: boolean;
  setAppContentFullscreen: (fullscreen: boolean) => Promise<void>;
  isDisplayFullscreen: () => boolean;
  setDisplayFullscreen: (fullscreen: boolean) => Promise<void>;
  subscribeDisplayFullscreen: (listener: () => void) => () => void;
}>;

export type ComponentRendererInput =
  | "activity_selection"
  | "business_object_ref"
  | "instance_id"
  | "viewport_style_id"
  | "workspace_id";

export type ComponentRendererModule = Readonly<{
  default: ComponentType<ComponentRendererProps>;
}>;

export type {
  ComponentInstanceResource,
  ComponentInstanceResourceLease,
} from "./component-instance-resource-owner.js";
export type { ComponentProjectionHandoffContext } from "./component-projection-handoff.js";
export type { InspirationDurableState, InspirationSessionPort } from "../platform/inspiration-runtime.js";
export {
  type ComponentProjectionExecutionDisposition,
  type ComponentProjectionHandoffRequestContext,
  type ComponentProjectionResourceDisposition,
  type NormalizedComponentProjectionHandoffContext,
  normalizeComponentProjectionHandoffContext,
} from "./component-projection-handoff.js";

export type ComponentRendererLoader = () => Promise<ComponentRendererModule>;

export type ComponentAuthorRuntimePort = Readonly<{
  componentId: string;
  instanceId: string;
  sourcePersonId?: string | undefined;
  sourceWorkspaceId?: string | undefined;
  /** Persists only a bounded cause within this component's namespace. */
  reportDiagnostic: (cause: string) => Promise<void>;
  /** Overwrites an existing file through a scoped write reference. */
  writeFile: (
    request: Readonly<{
      target_reference_id: string;
      bytes: ReadonlyArray<number>;
      expected_extension: string;
    }>,
  ) => Promise<void>;
  registerProjectionHandoff: (
    handler: (
      context: ComponentProjectionHandoffContext,
    ) => void | Promise<void>,
  ) => () => void;
  acquireInstanceResource: <T>(
    resourceId: string,
    create: () => ComponentInstanceResource<T>,
  ) => ComponentInstanceResourceLease<T>;
  /**
   * Host-backed singleton for side-effect controllers. Optional only for
   * compatibility with older test/component ports; current hosts provide it.
   */
  acquireInstanceService?: <T>(
    serviceId: string,
    create: () => ComponentInstanceResource<T>,
  ) => ComponentInstanceResourceLease<T>;
  getStatus: () => Promise<InstanceRuntimeEntry>;
  publishStatus: (
    expectedRuntimeRevision: number,
    status: InstanceStatusDraft,
  ) => Promise<InstanceRuntimeEntry>;
  getContent: () => Promise<ComponentContentState>;
  publishContent: (
    expectedRevision: number,
    document: ComponentContentDocument,
    appliedPatchIds?: ReadonlyArray<string>,
  ) => Promise<ComponentContentState>;
  /** Rejects one exact pending patch without advancing the content revision. */
  rejectContentPatch: (
    patchId: string,
    expectedRevision: number,
    cause: string,
  ) => Promise<ComponentContentState>;
  subscribeContentPatches: (
    listener: (patch: ComponentContentPatchEnvelope) => void,
  ) => Promise<() => void>;
  /** Pulls durable, redelivered commands; expected_revision is admission provenance. */
  pullCommands: (limit?: number) => Promise<ComponentInstanceCommandPullResult>;
  /** Marks an exact command terminally consumed, whether successful or permanently failed. */
  acknowledgeCommand: (
    commandId: string,
  ) => Promise<ComponentInstanceCommandAckResult>;
  subscribeCommandHints: (listener: () => void) => Promise<() => void>;
}>;

/** Component packages receive only component-generic host context. */
export type CanonicalFileMediaSeed = Readonly<Omit<CanonicalFileMediaSourceOpenRequest, "component_id" | "instance_id">>;
export type LocalFileMediaSeed = Readonly<Omit<LocalFileMediaSourceOpenRequest, "component_id" | "instance_id">>;

export type ComponentAuthorRendererProps = Readonly<
  Pick<
    ComponentRendererProps,
    "instanceId" | "viewportStyleId" | "workspaceId" | "auxiliaryProjection"
  > & {
    presentation?: ComponentPresentationPort;
    runtime: ComponentAuthorRuntimePort;
    /** Only the local built-in Inspiration host supplies its instance-bound session port. */
    inspirationSession?: <Draft, Snapshot>() => InspirationSessionPort<Draft, Snapshot>;
    /** Local captured display input, never a Host instance creation argument. */
    canonicalFileMediaSeed?: CanonicalFileMediaSeed | null;
    /** Current native browse input only; never serialized with an instance or layout. */
    localFileMediaSeed?: LocalFileMediaSeed | null | undefined;
    onLocalFileMediaSeedConsumed?: ((seed: LocalFileMediaSeed) => void) | undefined;
  }
>;

export type ComponentAuthorRendererModule = Readonly<{
  default: ComponentType<ComponentAuthorRendererProps>;
}>;

export type ComponentAuthorRendererLoader =
  () => Promise<ComponentAuthorRendererModule>;

/**
 * The only runtime export required from a system component's frontend entry.
 * Keys must exactly match its manifest's host-built-in renderer ids.
 */
export type ComponentAuthorRendererMap = Readonly<
  Record<string, ComponentAuthorRendererLoader>
>;

export type GeneratedAuthorRendererDescriptor = Readonly<{
  componentId: string;
  rendererId: string;
  label: string;
  styleId: string;
  styleScope: string;
  toolRequirements: ReadonlyArray<
    Readonly<{
      packageId: string;
      featureSlices: ReadonlyArray<string>;
    }>
  >;
  inputs: ReadonlyArray<ComponentRendererInput>;
  load: ComponentAuthorRendererLoader;
  loadStyle: () => Promise<string>;
}>;
