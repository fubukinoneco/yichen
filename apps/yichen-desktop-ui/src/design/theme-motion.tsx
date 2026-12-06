import { useEffect } from "react";

/** Decorative motion follows visibility and focus without a React render clock. */
export function ThemeMotion({ enabled }: { enabled: boolean }) {
  useEffect(() => {
    if (!enabled) return;
    const attribute = "data-glass-active";
    const root = document.documentElement;
    const sync = () =>
      root.toggleAttribute(attribute, !document.hidden && document.hasFocus());
    sync();
    document.addEventListener("visibilitychange", sync);
    window.addEventListener("focus", sync);
    window.addEventListener("blur", sync);
    return () => {
      document.removeEventListener("visibilitychange", sync);
      window.removeEventListener("focus", sync);
      window.removeEventListener("blur", sync);
      root.removeAttribute(attribute);
    };
  }, [enabled]);
  return null;
}
