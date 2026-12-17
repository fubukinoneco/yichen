import { StrictMode, useEffect } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App";
import { useApplicationStyleSheet } from "./design/application-style.js";
import { AiAvatarSurfaceRoot } from "./modules/ai-avatar/ai-avatar-surface-root.js";
import { Live2dBubbleSurface } from "./modules/live2d/live2d-bubble-surface.js";
import { NotificationLayer } from "./notifications/notification-views.js";
import { startNativeComponentLocalBundleComposition } from "./platform/component-local-bundle-composition.js";
import { startResourceContentLoanListener } from "./platform/resource-content-loan-listener.js";

const root = document.getElementById("root");
if (root === null) {
  throw new Error("missing #root mount point");
}

const live2dSurface = isLive2dSurface();
const live2dBubbleSurface = getLive2dBubbleSurface();
if (live2dSurface || live2dBubbleSurface !== null) {
  document.documentElement.dataset.yichenSurface =
    live2dBubbleSurface === null ? "live2d" : "live2d-bubble";
}

if (!live2dSurface && live2dBubbleSurface === null) {
  void startNativeComponentLocalBundleComposition().catch((error: unknown) => {
    console.error("component.local_bundle.host_start_failed", error);
  });
  void startResourceContentLoanListener().catch((error: unknown) => {
    console.error("resource.content_index.loan_listener_unavailable", error);
  });
}

function FrontendReadyBoundary() {
  useApplicationStyleSheet();
  useEffect(() => {
    document.title = "易辰";
    if (live2dSurface || live2dBubbleSurface !== null) {
      document.title = "易辰 Live2D";
    }
    document.documentElement.dataset.yichenFrontend = "ready";
    return () => {
      delete document.documentElement.dataset.yichenFrontend;
    };
  }, []);

  return live2dBubbleSurface !== null ? (
    <Live2dBubbleSurface surface={live2dBubbleSurface} />
  ) : live2dSurface ? (
    <AiAvatarSurfaceRoot />
  ) : (
    <>
      <App />
      <NotificationLayer />
    </>
  );
}

export function isLive2dSurface(search = window.location.search): boolean {
  return new URLSearchParams(search).get("yichen-live2d") === "1";
}

export function getLive2dBubbleSurface(
  search = window.location.search,
): "reply" | "status" | null {
  const value = new URLSearchParams(search).get("yichen-live2d-bubble");
  return value === "reply" || value === "status" ? value : null;
}

createRoot(root).render(
  <StrictMode>
    <FrontendReadyBoundary />
  </StrictMode>,
);
