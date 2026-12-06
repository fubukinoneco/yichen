import {
  type ComponentType,
  createElement,
  type LazyExoticComponent,
  lazy,
  useInsertionEffect,
  useMemo,
} from "react";
import { componentRuntime } from "../platform/component-runtime.js";
import { createInspirationSessionPort } from "../platform/inspiration-runtime.js";
import { remoteComponentRuntime } from "../platform/remote-component-runtime.js";
import { createComponentAuthorRuntimePort } from "./component-author-runtime.js";
import type {
  ComponentAuthorRendererProps,
  ComponentRendererInput,
  ComponentRendererModule,
  ComponentRendererProps,
  GeneratedAuthorRendererDescriptor,
} from "./component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "./component-standard-tool-authority.js";
import { installComponentStyleSheet } from "./component-style-loader.js";
import { generatedAuthorRendererDescriptors } from "./generated-author-renderers.js";

export type {
  ComponentAuthorRendererLoader,
  ComponentAuthorRendererMap,
  ComponentAuthorRendererModule,
  ComponentAuthorRendererProps,
  ComponentRendererInput,
  ComponentRendererLoader,
  ComponentRendererModule,
  ComponentRendererProps,
} from "./component-authoring-api.js";

export type ComponentRendererMetadata = Readonly<{
  rendererId: string;
  label: string;
  featureId: string;
  inputs: ReadonlyArray<ComponentRendererInput>;
}>;

export type ComponentRendererRegistration = Readonly<{
  metadata: ComponentRendererMetadata;
  load: () => Promise<ComponentRendererModule>;
  Renderer: LazyExoticComponent<ComponentType<ComponentRendererProps>>;
}>;

export class ComponentRendererLoadError extends Error {
  constructor() {
    super("component.renderer_load_failed");
    this.name = "ComponentRendererLoadError";
  }
}

function defineRenderer(
  metadata: ComponentRendererMetadata,
  load: () => Promise<ComponentRendererModule>,
): ComponentRendererRegistration {
  const loadWithDiagnostics = async (): Promise<ComponentRendererModule> => {
    try {
      return await load();
    } catch {
      throw new ComponentRendererLoadError();
    }
  };
  return Object.freeze({
    metadata: Object.freeze({
      ...metadata,
      inputs: Object.freeze([...metadata.inputs]),
    }),
    load: loadWithDiagnostics,
    Renderer: lazy(loadWithDiagnostics),
  });
}

function defineAuthorRenderer(
  descriptor: GeneratedAuthorRendererDescriptor,
): ComponentRendererRegistration {
  return defineRenderer(
    {
      rendererId: descriptor.rendererId,
      label: descriptor.label,
      featureId: descriptor.componentId,
      inputs: descriptor.inputs,
    },
    async () => {
      const [module, cssText] = await Promise.all([
        descriptor.load(),
        descriptor.loadStyle(),
      ]);
      const AuthorRenderer = module.default;
      return {
        default: function ScopedAuthorRenderer({
          instanceId,
          presentation,
          viewportStyleId,
          workspaceId,
          sourcePersonId,
          localFileMediaSeed,
          onLocalFileMediaSeedConsumed,
          auxiliaryProjection,
        }: ComponentRendererProps) {
          const remote = remoteComponentRuntime.isRemoteInstance(instanceId);
          if (remote && descriptor.toolRequirements.length > 0) {
            throw new ComponentRendererLoadError();
          }
          useInsertionEffect(
            () => installComponentStyleSheet(descriptor.styleId, cssText),
            [],
          );
          const runtime = useMemo(
            () =>
              bindComponentStandardToolRequirements(
                createComponentAuthorRuntimePort(
                  descriptor.componentId,
                  instanceId,
                  remote
                    ? {
                        ...componentRuntime,
                        writeFile: () =>
                          Promise.reject(
                            new Error("remote.component_control_unsupported"),
                          ),
                        subscribeCommands: async () => () => {},
                        subscribeContentPatches: async () => () => {},
                      }
                    : componentRuntime,
                  sourcePersonId,
                  workspaceId ?? undefined,
                ),
                descriptor.componentId,
                descriptor.toolRequirements,
              ),
            [instanceId, remote, sourcePersonId, workspaceId],
          );
          const projectionId = auxiliaryProjection?.id ?? null;
          const inspirationSession = useMemo<ComponentAuthorRendererProps["inspirationSession"]>(
            () => !remote && descriptor.componentId === "yichen.inspiration_generator"
              && descriptor.rendererId === "renderer.yichen_inspiration_generator_main"
              ? <Draft, Snapshot,>() => createInspirationSessionPort<Draft, Snapshot>(runtime.instanceId, projectionId)
              : undefined,
            [projectionId, remote, runtime],
          );
          return createElement(AuthorRenderer, {
            instanceId,
            presentation,
            runtime,
            viewportStyleId,
            workspaceId,
            localFileMediaSeed: remote ? null : localFileMediaSeed,
            onLocalFileMediaSeedConsumed,
            ...(auxiliaryProjection ? { auxiliaryProjection } : {}),
            ...(inspirationSession ? { inspirationSession } : {}),
          });
        },
      };
    },
  );
}

const registrations = Object.freeze([
  ...generatedAuthorRendererDescriptors.map(defineAuthorRenderer),
]);

const registrationById = new Map(
  registrations.map(
    (registration) => [registration.metadata.rendererId, registration] as const,
  ),
);

if (registrationById.size !== registrations.length) {
  throw new Error("Component renderer ids must be unique");
}

export function registeredComponentRenderers(): ReadonlyArray<ComponentRendererRegistration> {
  return registrations;
}

export function resolveComponentRenderer(
  rendererId: string,
): ComponentRendererRegistration | null {
  return registrationById.get(rendererId) ?? null;
}
