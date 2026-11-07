import { Component, createElement, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import type { ComponentAuthorRendererLoader, GeneratedAuthorRendererDescriptor } from "./component-authoring-api.js";
import { createComponentAuthorRuntimePortCore } from "./component-author-runtime-core.js";
import { acquireComponentInstanceResource, acquireComponentInstanceService, retainComponentInstanceResources } from "./component-instance-resource-owner.js";
import { registerComponentProjectionHandoff } from "./component-projection-handoff.js";
import { bindComponentStandardToolRequirements } from "./component-standard-tool-authority.js";
import { bindComponentMediaSourceProvider } from "./component-standard-tool-media-source-provider.js";
import { bindLocalComponentEntryTools } from "./component-local-bundle-entry-tools.js";
import { createLocalComponentBundleRpcClient } from "./component-local-bundle-rpc-client.js";
import { createLocalComponentOwnerProxy } from "./component-local-bundle-owner.js";
import { bindLocalComponentResourceSave } from "./component-local-bundle-resource-save.js";
import { bindLocalComponentPdfExport } from "./component-local-bundle-pdf-export.js";
import { bindLocalComponentPptxExport } from "./component-local-bundle-pptx-export.js";
import { bindLocalComponentTaskImage } from "./component-local-bundle-task-image.js";
import { bindLocalComponentDocumentReader } from "./component-local-bundle-document-reader.js";
import { readLocalComponentAttachments, localComponentAttachmentIdentity, type LocalComponentAttachment } from "./component-local-bundle-attachments.js";
import type { ComponentAuthorRendererMap, ComponentAuthorRendererModule } from "./component-authoring-api.js";
import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import { bindComponentAuthorDiagnostics } from "../../../yichen-remote-client/frontend/src/component-author-diagnostics.js";
import { installComponentAuthorPort } from "../../../yichen-remote-client/frontend/src/component-author-port.js";
import { bindComponentNativeToolProviders } from "../../../yichen-remote-client/frontend/src/component-tool-native-provider.js";
import { createComponentNativeMediaProvider } from "../../../yichen-remote-client/frontend/src/component-native-media-provider.js";

type RendererIdentity = Pick<GeneratedAuthorRendererDescriptor,
  "componentId" | "rendererId" | "styleScope" | "toolRequirements">;
let started = false;

class AuthorBoundary extends Component<{ children: ReactNode; reportFailure: () => void }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  componentDidCatch() { this.props.reportFailure(); }
  render() { return this.state.failed ? <p role="alert">Component unavailable.</p> : this.props.children; }
}

/** Fixed local SDK entry. Native capture, never workspaceId, supplies authority. */
export async function mountComponentAuthorRenderer(
  identity: RendererIdentity,
  load: ComponentAuthorRendererLoader | undefined,
): Promise<void> {
  if (typeof load !== "function") throw new Error("component.renderer_unsupported");
  return mountComponentLocalBundleRenderers([identity], { [identity.rendererId]: load });
}

class CommitProbe extends Component<{ committed: () => void }> {
  componentDidMount() { this.props.committed(); }
  render() { return null; }
}

/** One bundle/realm/runtime per native instance; attachments own presentation only. */
export async function mountComponentLocalBundleRenderers(
  identities: readonly RendererIdentity[],
  loaders: ComponentAuthorRendererMap,
): Promise<void> {
  if (started || identities.length === 0 || identities.length > 128) throw new Error("component.renderer_unsupported");
  started = true;
  let rpcPort!: ReturnType<typeof createComponentAuthorRpc>;
  const port = installComponentAuthorPort(rpc => {
    rpcPort = rpc;
    bindLocalComponentResourceSave(rpc);
    return createLocalComponentBundleRpcClient(rpc, createLocalComponentOwnerProxy);
  });
  const bootstrap = port.bootstrap;
  const client = port.extension!;
  const dispose = () => { client.dispose(); port.dispose(); };
  const identity = identities.find(candidate => candidate.rendererId === bootstrap.rendererId);
  const rendererIds = new Set(identities.map(candidate => candidate.rendererId));
  if (!identity || rendererIds.size !== identities.length || identities.some(candidate =>
    candidate.componentId !== bootstrap.componentId || typeof loaders[candidate.rendererId] !== "function"
    || JSON.stringify(candidate.toolRequirements) !== JSON.stringify(identity.toolRequirements))) {
    dispose();
    throw new Error("component.port_scope_invalid");
  }
  const element = document.getElementById("root");
  if (!element) {
    dispose();
    throw new Error("component.renderer_mount_failed");
  }
  const captured = Object.freeze({ componentId: bootstrap.componentId, instanceId: bootstrap.instanceId });
  const runtime = createComponentAuthorRuntimePortCore(captured.componentId, captured.instanceId, {
    backend: port.backend,
    services: { acquireInstanceResource: acquireComponentInstanceResource,
      acquireInstanceService: acquireComponentInstanceService, registerProjectionHandoff: registerComponentProjectionHandoff },
    diagnostics: bindComponentAuthorDiagnostics(captured, port.reportDiagnostic),
  });
  let detached = false;
  let retireTools: (() => void) | undefined;
  let retireMedia: (() => void) | undefined;
  const retire = () => { retireTools?.(); retireMedia?.(); };
  type Slot = { element: HTMLDivElement; root: Root; attachment: LocalComponentAttachment;
    revision: number; module?: ComponentAuthorRendererModule };
  const slots = new Map<string, Slot>();
  const modules = new Map<string, Promise<ComponentAuthorRendererModule>>();
  let stopEvents: (() => void) | undefined;
  const remove = (surface: string) => {
    const slot = slots.get(surface);
    if (!slot) return;
    retainComponentInstanceResources(captured.componentId, captured.instanceId);
    slots.delete(surface);
    slot.root.unmount(); slot.element.remove();
  };
  window.addEventListener("pagehide", () => {
    detached = true; stopEvents?.();
    for (const surface of slots.keys()) remove(surface);
    retire(); client.dispose();
  }, { once: true });
  const reportFailure = () => {
    void port.reportDiagnostic(`${bootstrap.componentId}.renderer_mount_failed`).catch(() => {});
  };
  try {
    bindLocalComponentPdfExport(captured, rpcPort);
    bindLocalComponentPptxExport(rpcPort);
    bindLocalComponentTaskImage(captured, rpcPort);
    bindLocalComponentDocumentReader(rpcPort);
    bindComponentStandardToolRequirements(runtime, captured.componentId, identity.toolRequirements);
    const support = await port.nativeTools.support();
    if (detached) return;
    retireTools = bindComponentNativeToolProviders(captured, port.nativeTools, port.isCurrent, support).retire;
    bindLocalComponentEntryTools(runtime, client, port.nativeTools);
    retireMedia = bindComponentMediaSourceProvider(runtime,
      createComponentNativeMediaProvider(captured, port.nativeMedia, port.isCurrent));
    document.documentElement.style.height = "100%";
    document.body.style.margin = "0";
    document.body.style.height = "100%";
    element.style.height = "100%";
    element.style.position = "relative";
    const paint = (slot: Slot) => {
      if (detached || slots.get(slot.attachment.surface_ref) !== slot || !slot.module) return;
      const attachment = slot.attachment;
      const attachmentRevision = slot.revision;
      slot.root.render(<AuthorBoundary reportFailure={reportFailure}>
        {createElement(slot.module.default, { instanceId: bootstrap.instanceId, workspaceId: bootstrap.workspaceId,
          viewportStyleId: attachment.viewport_style_id, runtime, canonicalFileMediaSeed: null })}
        <CommitProbe committed={() => {
          if (detached || slots.get(attachment.surface_ref) !== slot) return;
          void rpcPort.call("localAttachmentMounted", { surface_ref: attachment.surface_ref,
            surface_session_id: attachment.surface_session_id, binding_revision: attachment.binding_revision,
            attachment_revision: attachmentRevision }).catch(reportFailure);
        }} />
      </AuthorBoundary>);
    };
    let appliedRevision = 0;
    stopEvents = rpcPort.subscribeEvents(value => {
      if (detached || value === null || typeof value !== "object" || !("kind" in value)
        || value.kind !== "local_component_attachments") return;
      try {
        const snapshot = readLocalComponentAttachments(value, rendererIds);
        if (snapshot.revision <= appliedRevision) return;
        appliedRevision = snapshot.revision;
        const next = new Set(snapshot.attachments.map(attachment => attachment.surface_ref));
        for (const surface of slots.keys()) if (!next.has(surface)) remove(surface);
        for (const attachment of snapshot.attachments) {
          let slot = slots.get(attachment.surface_ref);
          if (slot && localComponentAttachmentIdentity(slot.attachment) !== localComponentAttachmentIdentity(attachment)) {
            remove(attachment.surface_ref); slot = undefined;
          }
          if (!slot) {
            const node = document.createElement("div");
            element.append(node);
            slot = { element: node, root: createRoot(node), attachment, revision: snapshot.revision };
            slots.set(attachment.surface_ref, slot);
          }
          slot.attachment = attachment; slot.revision = snapshot.revision;
          Object.assign(slot.element.style, { position: "absolute", overflow: "hidden", left: `${attachment.bounds.x}px`,
            top: `${attachment.bounds.y}px`, width: `${attachment.bounds.width}px`, height: `${attachment.bounds.height}px`,
            display: attachment.visible ? "" : "none" });
          if (slot.module) paint(slot);
          else {
            let loading = modules.get(attachment.renderer_id);
            if (!loading) {
              loading = loaders[attachment.renderer_id]!();
              modules.set(attachment.renderer_id, loading);
            }
            const capturedSlot = slot;
            void loading.then(module => {
              if (module.default == null) throw new Error("component.renderer_unsupported");
              capturedSlot.module = module; paint(capturedSlot);
            }).catch(reportFailure);
          }
        }
      } catch { reportFailure(); }
    });
    await rpcPort.call("localRealmReady", {});
  } catch {
    if (!detached) {
      stopEvents?.();
      for (const surface of slots.keys()) remove(surface);
      retire(); reportFailure(); client.dispose(); element.textContent = "Component unavailable.";
    }
  }
  // Visibility detaches display/polling only, never native instance work or Tasks.
}
