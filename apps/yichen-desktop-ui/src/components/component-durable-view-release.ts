import type { ComponentViewBinding } from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../platform/ipc-client.js";
import { runComponentProjectionTransition } from "./component-projection-handoff.js";

type DurableProjection = Readonly<{
  componentId: string;
  instanceId: string;
  bindingId: string;
  bindingRevision: number;
  desktopId: string;
  renderTarget: ComponentViewBinding["render_target"];
}>;

export function isDurableInspirationView(view: DurableProjection, localPersonal: boolean): boolean {
  return localPersonal && view.componentId === "yichen.inspiration_generator" &&
    view.renderTarget.kind === "host_builtin" && /^instance-[0-9a-f]{32}$/u.test(view.instanceId) &&
    /^view-binding-[0-9a-f]{32}$/u.test(view.bindingId);
}

export async function releaseDurableInspirationView(
  view: DurableProjection,
  reason: "desktop_switch" | "projection_close",
  release: (id: string, revision: number) => Promise<ComponentViewBinding>,
): Promise<void> {
  await runComponentProjectionTransition(view.componentId, view.instanceId, async () => {
    try {
      const result = await release(view.bindingId, view.bindingRevision);
      if (result.state !== "released" || result.binding_id !== view.bindingId || result.instance_id !== view.instanceId ||
          result.component_id !== view.componentId || result.logical_desktop_id !== view.desktopId ||
          result.revision !== view.bindingRevision + 1) throw new Error("component.primary_release_unconfirmed");
    } catch (error) {
      if (!(error instanceof DesktopRuntimeError) || error.code !== "component.view_binding_not_found") throw error;
    }
  }, { executionDisposition: "continue", resourceDisposition: "release", reason });
}
