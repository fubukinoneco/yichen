import { Component, createElement, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import type { ComponentAuthorRendererLoader, GeneratedAuthorRendererDescriptor } from "../../../yichen-desktop-ui/src/components/component-authoring-api.js";
import { createComponentAuthorRuntimePortCore } from "../../../yichen-desktop-ui/src/components/component-author-runtime-core.js";
import { acquireComponentInstanceResource, acquireComponentInstanceService } from "../../../yichen-desktop-ui/src/components/component-instance-resource-owner.js";
import { registerComponentProjectionHandoff } from "../../../yichen-desktop-ui/src/components/component-projection-handoff.js";
import { bindComponentAuthorDiagnostics } from "./component-author-diagnostics.js";
import { installComponentAuthorPort } from "./component-author-port.js";
import { bindComponentNativeToolProviders } from "./component-tool-native-provider.js";
import { createComponentNativeMediaProvider } from "./component-native-media-provider.js";
import { bindComponentMediaSourceProvider } from "../../../yichen-desktop-ui/src/components/component-standard-tool-media-source-provider.js";
import { bindComponentStandardToolRequirements } from "../../../yichen-desktop-ui/src/components/component-standard-tool-authority.js";

type RendererIdentity = Pick<GeneratedAuthorRendererDescriptor,
  "componentId" | "rendererId" | "styleScope" | "toolRequirements">;

let started = false;

class AuthorBoundary extends Component<{
  children: ReactNode;
  reportFailure: () => void;
}, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() { return { failed: true }; }

  componentDidCatch() { this.props.reportFailure(); }

  render() {
    return this.state.failed ? <p role="alert">Component unavailable.</p> : this.props.children;
  }
}

/** Mounts only the local bundled renderer under the captured raw-Wry port. */
export async function mountComponentAuthorRenderer(
  identity: RendererIdentity,
  load: ComponentAuthorRendererLoader | undefined,
): Promise<void> {
  if (started || typeof load !== "function") throw new Error("component.renderer_unsupported");
  started = true;
  const port = installComponentAuthorPort();
  const bootstrap = port.bootstrap;
  if (bootstrap.componentId !== identity.componentId || bootstrap.rendererId !== identity.rendererId) {
    port.dispose();
    throw new Error("component.port_scope_invalid");
  }
  const element = document.getElementById("root");
  if (!element) {
    port.dispose();
    throw new Error("component.renderer_mount_failed");
  }
  const diagnostics = bindComponentAuthorDiagnostics({
    componentId: bootstrap.componentId, instanceId: bootstrap.instanceId,
  }, port.reportDiagnostic);
  const runtime = createComponentAuthorRuntimePortCore(bootstrap.componentId, bootstrap.instanceId, {
    backend: port.backend,
    services: {
      acquireInstanceResource: acquireComponentInstanceResource,
      acquireInstanceService: acquireComponentInstanceService,
      registerProjectionHandoff: registerComponentProjectionHandoff,
    },
    diagnostics,
  });
  let detached = false;
  let retireTools: (() => void) | undefined;
  let retireMedia: (() => void) | undefined;
  const captured = Object.freeze({ componentId: bootstrap.componentId, instanceId: bootstrap.instanceId });
  window.addEventListener("pagehide", () => {
    detached = true;
    retireTools?.(); retireMedia?.();
  }, { once: true });
  const reportFailure = () => {
    void port.reportDiagnostic(`${bootstrap.componentId}.renderer_mount_failed`).catch(() => {});
  };
  try {
    bindComponentStandardToolRequirements(runtime, bootstrap.componentId, identity.toolRequirements);
    const support = await port.nativeTools.support();
    if (detached) return;
    const tools = bindComponentNativeToolProviders(captured, port.nativeTools, port.isCurrent, support);
    retireTools = tools.retire;
    retireMedia = bindComponentMediaSourceProvider(runtime,
      createComponentNativeMediaProvider(captured, port.nativeMedia, port.isCurrent));
    const module = await load();
    if (detached) return;
    if (module.default == null) throw new Error("component.renderer_unsupported");
    document.documentElement.style.height = "100%";
    document.body.style.margin = "0";
    document.body.style.height = "100%";
    element.style.height = "100%";
    createRoot(element).render(<AuthorBoundary reportFailure={reportFailure}>
      {createElement(module.default, {
        instanceId: bootstrap.instanceId, workspaceId: bootstrap.workspaceId,
        viewportStyleId: bootstrap.viewportStyleId, runtime,
        canonicalFileMediaSeed: bootstrap.canonicalFileMediaSeed,
      })}
    </AuthorBoundary>);
  } catch {
    if (!detached) {
      retireTools?.(); retireMedia?.();
      reportFailure();
      element.textContent = "Component unavailable.";
    }
  }
  // Hiding is handled by the port's visibility hook; it never unmounts services or cancels Host work.
}
