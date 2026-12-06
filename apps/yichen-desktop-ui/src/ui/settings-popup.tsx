import { type CSSProperties, type ComponentProps, useCallback, useLayoutEffect, useRef } from "react";
import type { SettingsPopupSize } from "../app/settings-popup-state.js";
import { SettingsContent } from "../components/settings/settings-content.js";
import { FullPageLayer } from "./full-page-layer.js";

export function SettingsPopup({ surface, size, onResize, onClose, ...content }: Readonly<
  Omit<ComponentProps<typeof SettingsContent>, "onRegisterCloseGuard"> & {
    surface: "workbench" | "desktop";
    size: SettingsPopupSize | null;
    onResize: (size: SettingsPopupSize) => void;
    onClose: () => void;
  }
>) {
  const region = useRef<HTMLDivElement>(null);
  const closeGuard = useRef<(() => Promise<boolean>) | null>(null);
  const registerCloseGuard = useCallback((guard: (() => Promise<boolean>) | null) => { closeGuard.current = guard; }, []);
  const saveSize = useRef(onResize);
  saveSize.current = onResize;

  useLayoutEffect(() => {
    const panel = region.current?.querySelector<HTMLElement>(".full-page-layer");
    const view = panel?.ownerDocument.defaultView;
    if (panel == null || view == null) return;

    // Native CSS resize writes the preferred dimensions inline. A host resize
    // only clamps them and must not overwrite the saved preference.
    const resize = new view.MutationObserver(() => {
      const width = Number.parseFloat(panel.style.width);
      const height = Number.parseFloat(panel.style.height);
      if (Number.isFinite(width) && Number.isFinite(height)) saveSize.current({ width, height });
    });
    resize.observe(panel, { attributes: true, attributeFilter: ["style"] });
    return () => resize.disconnect();
  }, []);

  async function requestClose() {
    if (closeGuard.current !== null && await closeGuard.current()) onClose();
  }

  const style = size === null ? undefined : {
    "--settings-popup-width": `${size.width}px`,
    "--settings-popup-height": `${size.height}px`,
  } as CSSProperties;
  return (
    <div className="settings-popup-region" ref={region} style={style} data-settings-surface={surface}>
      <FullPageLayer title="易辰设置" onClose={() => void requestClose()}>
        <SettingsContent {...content} onRegisterCloseGuard={registerCloseGuard} />
      </FullPageLayer>
    </div>
  );
}
