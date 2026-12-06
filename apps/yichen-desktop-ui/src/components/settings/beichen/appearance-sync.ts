import { type RefObject, useCallback, useEffect, useMemo, useRef } from "react";
import { resolveColorScheme } from "../../../design/color-themes.js";
import {
  resolveDisplayVisualSurfaces,
  type VisualPreferences,
} from "../../../design/visual-preferences.js";

const appearanceSource = "yichen.desktop.beichen_appearance";

export function beichenAppearanceOrigin(
  frontendUrl: string | null,
): string | null {
  if (!frontendUrl?.startsWith("http://127.0.0.1:")) return null;
  try {
    const url = new URL(frontendUrl);
    return url.hostname === "127.0.0.1" &&
      url.port !== "" &&
      url.pathname === "/settings" &&
      url.search === "" &&
      url.username === "" &&
      url.password === "" &&
      /^#access_token=[a-f0-9]{64}$/i.test(url.hash)
      ? url.origin
      : null;
  } catch {
    return null;
  }
}

function appearanceProjection(preferences: VisualPreferences) {
  const { systemSubpage, taskbar, workspace } =
    resolveDisplayVisualSurfaces(preferences);
  return {
    material: preferences.theme === "liuli" ? "liuli" : "default",
    scheme: resolveColorScheme(preferences),
    content: systemSubpage.color,
    contentText: systemSubpage.textColor,
    toolbar: taskbar.color,
    toolbarText: taskbar.textColor,
    sidebar: workspace.color,
    sidebarText: workspace.textColor,
  };
}

/** Projects only display colors to the current, already scoped settings iframe. */
export function useBeichenAppearanceSync(
  frame: RefObject<HTMLIFrameElement | null>,
  frontendUrl: string | null,
  preferences: VisualPreferences,
): () => void {
  const loaded = useRef<{ frame: HTMLIFrameElement; url: string } | null>(null);
  const origin = useMemo(
    () => beichenAppearanceOrigin(frontendUrl),
    [frontendUrl],
  );
  const {
    material,
    scheme,
    content,
    contentText,
    toolbar,
    toolbarText,
    sidebar,
    sidebarText,
  } = useMemo(() => appearanceProjection(preferences), [preferences]);

  const publish = useCallback(() => {
    const iframe = frame.current;
    if (
      !iframe ||
      origin === null ||
      iframe.getAttribute("src") !== frontendUrl
    )
      return;
    iframe.contentWindow?.postMessage(
      {
        source: appearanceSource,
        version: 1,
        material,
        scheme,
        colors: {
          content,
          contentText,
          toolbar,
          toolbarText,
          sidebar,
          sidebarText,
        },
      },
      origin,
    );
  }, [
    frame,
    frontendUrl,
    origin,
    material,
    scheme,
    content,
    contentText,
    toolbar,
    toolbarText,
    sidebar,
    sidebarText,
  ]);

  useEffect(() => {
    const previous = loaded.current;
    if (previous === null) return;
    if (previous.frame !== frame.current || previous.url !== frontendUrl) {
      loaded.current = null;
      return;
    }
    publish();
  }, [frame, frontendUrl, publish]);

  return useCallback(() => {
    if (origin === null || frontendUrl === null || !frame.current) return;
    loaded.current = { frame: frame.current, url: frontendUrl };
    publish();
  }, [frame, frontendUrl, origin, publish]);
}
