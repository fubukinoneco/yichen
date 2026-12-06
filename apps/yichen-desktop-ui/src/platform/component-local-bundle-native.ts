import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ComponentToolRequirement } from "../../../../.tmp/yichen-contracts/index.js";
import type { ComponentLocalBundleSurfaceHost } from "../components/component-local-bundle-surface.js";

export type LocalComponentRuntimeDescriptor = Readonly<{
  source: Readonly<{
    canonical_runtime_ref: string; data_scope_ref: string;
    person_id: string; workspace_id: string; component_id: string;
    component_version: string; version_digest: string; instance_id: string; source_generation: number;
  }>;
  tool_requirements: readonly ComponentToolRequirement[];
  media_protocol_available: boolean;
}>;
export type LocalComponentRealmRequest = Readonly<{
  runtime: LocalComponentRuntimeDescriptor; request_id: string; method: string; args: unknown;
}>;
export type LocalComponentRealmReply = Readonly<{
  runtime_ref: string; request_id: string; ok: boolean; value?: unknown; error?: string;
}>;
export type LocalComponentBundleNativePort = ComponentLocalBundleSurfaceHost & Readonly<{
  subscribeRequests(listener: (request: LocalComponentRealmRequest) => void): Promise<() => void>;
  subscribeRetired(listener: (event: Readonly<{ runtime_ref: string; reason: string }>) => void): Promise<() => void>;
  reply(request: LocalComponentRealmReply): Promise<void>;
  notify(runtimeRef: string, event: unknown): Promise<void>;
}>;

/** Main-window-only commands. Author realms have no Tauri transport. */
export const componentLocalBundleNative: LocalComponentBundleNativePort = Object.freeze<LocalComponentBundleNativePort>({
  open: request => invoke("component_local_surface_open", { request }),
  subscribe: listener => listen("component-local-surface-state", event => listener(event.payload as Parameters<typeof listener>[0])),
  layout: request => invoke("component_local_surface_layout", { request }),
  focus: (surfaceRef, surfaceSessionId) => invoke("component_local_surface_focus", { surfaceRef, surfaceSessionId }),
  hide: (surfaceRef, surfaceSessionId) => invoke("component_local_surface_hide", { surfaceRef, surfaceSessionId }),
  subscribeRequests: listener => listen("component-local-realm-rpc", event => listener(event.payload as LocalComponentRealmRequest)),
  subscribeRetired: listener => listen("component-local-realm-retired", event => listener(event.payload as Parameters<typeof listener>[0])),
  reply: request => invoke("component_local_realm_reply", { request }),
  notify: (runtimeRef, event) => invoke("component_local_realm_notify", { runtimeRef, event }),
});
