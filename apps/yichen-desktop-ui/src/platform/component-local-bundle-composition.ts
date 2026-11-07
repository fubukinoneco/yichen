import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { createComponentLocalBundleHost } from "../components/component-local-bundle-host.js";
import { bindComponentLocalBundleSurfaceHost } from "../components/component-local-bundle-surface.js";

type Host = ReturnType<typeof createComponentLocalBundleHost>;
const disposed = () => new Error("component.local_bundle.composition_disposed");

/** Main-window owner lifecycle, never a component view's mount/unmount resource. */
export function createComponentLocalBundleComposition(
  ports: Readonly<{
    createHost: () => Host;
    bindSurfaceHost: typeof bindComponentLocalBundleSurfaceHost;
  }>,
) {
  let host: Host | undefined;
  let startup: Promise<void> | undefined;
  let teardown: Promise<void> | undefined;
  let hostDisposal: Promise<void> | undefined;
  let unbind: (() => void) | undefined;
  let stopped = false;

  const disposeHost = () =>
    (hostDisposal ??= host?.dispose() ?? Promise.resolve());
  const start = () => {
    if (stopped) return Promise.reject(disposed());
    return (startup ??= (async () => {
      try {
        host = ports.createHost();
        await host.start();
        if (stopped) throw disposed();
        const release = ports.bindSurfaceHost(host.surface);
        if (stopped) {
          release();
          throw disposed();
        }
        unbind = release;
      } catch (error) {
        // Cleanup must not turn a failed native subscription into a different startup error.
        await disposeHost().catch(() => undefined);
        throw error;
      }
    })());
  };
  const dispose = () => {
    if (teardown !== undefined) return teardown;
    stopped = true;
    const release = unbind;
    unbind = undefined;
    return (teardown = (async () => {
      try {
        release?.();
      } finally {
        // Stop admission now, and wait for late native listeners to be released by host.start().
        await Promise.all([disposeHost(), startup?.catch(() => undefined)]);
      }
    })());
  };
  return Object.freeze({ start, dispose });
}

let composition:
  | ReturnType<typeof createComponentLocalBundleComposition>
  | undefined;

/** Assembly gate only. Native commands still enforce their original main-window guards. */
export function startNativeComponentLocalBundleComposition(): Promise<void> {
  try {
    if (!isTauri() || getCurrentWindow().label !== "main")
      return Promise.resolve();
    composition ??= createComponentLocalBundleComposition({
      createHost: createComponentLocalBundleHost,
      bindSurfaceHost: bindComponentLocalBundleSurfaceHost,
    });
    return composition.start();
  } catch (error) {
    return Promise.reject(error);
  }
}
