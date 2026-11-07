import type { ComponentPresentationPort } from "./component-authoring-api.js";

export type ComponentAppPresentationHost = Readonly<{
  hostKind: "window" | "full_page";
  appContentFullscreen: boolean;
  setAppContentFullscreen: (fullscreen: boolean) => Promise<void>;
}>;

type FullscreenDocument = Pick<
  Document,
  | "addEventListener"
  | "exitFullscreen"
  | "fullscreenElement"
  | "removeEventListener"
>;

/**
 * Keeps component authors behind one presentation-only host port. The author
 * cannot traverse the document or choose another component's target;
 * fullscreen ownership and state stay inside the host.
 */
export function createComponentPresentationPort(
  appHost: ComponentAppPresentationHost,
  displayTarget: () => HTMLElement | null,
  fullscreenDocument: FullscreenDocument | null = typeof document ===
  "undefined"
    ? null
    : document,
): ComponentPresentationPort {
  return Object.freeze({
    hostKind: appHost.hostKind,
    appContentFullscreen: appHost.appContentFullscreen,
    setAppContentFullscreen: (fullscreen) =>
      fullscreen === appHost.appContentFullscreen
        ? Promise.resolve()
        : appHost.setAppContentFullscreen(fullscreen),
    isDisplayFullscreen: () => {
      const target = displayTarget();
      return (
        target !== null && fullscreenDocument?.fullscreenElement === target
      );
    },
    setDisplayFullscreen: async (fullscreen) => {
      if (fullscreenDocument === null) {
        throw new Error(
          "component.presentation.display_fullscreen_unavailable",
        );
      }
      const target = displayTarget();
      if (target === null) {
        throw new Error("component.presentation.display_target_unavailable");
      }
      if (!fullscreen) {
        if (fullscreenDocument.fullscreenElement === target) {
          await fullscreenDocument.exitFullscreen();
        }
        return;
      }
      if (fullscreenDocument.fullscreenElement === target) return;
      if (typeof target.requestFullscreen !== "function") {
        throw new Error(
          "component.presentation.display_fullscreen_unavailable",
        );
      }
      await target.requestFullscreen({ navigationUI: "hide" });
    },
    subscribeDisplayFullscreen: (listener) => {
      if (fullscreenDocument === null) return () => {};
      fullscreenDocument.addEventListener("fullscreenchange", listener);
      return () =>
        fullscreenDocument.removeEventListener("fullscreenchange", listener);
    },
  });
}
