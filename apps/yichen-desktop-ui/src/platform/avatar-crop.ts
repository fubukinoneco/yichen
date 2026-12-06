import { createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { Minus, Plus, RotateCcw, X } from "lucide-react";
import "../../../../core/beichen_hub/native_ui/avatar-crop.js";
import cropCss from "../../../../core/beichen_hub/native_ui/avatar-crop.css?inline";
import type {
  AvatarCropOptions,
  AvatarCropResult,
} from "../../../../core/beichen_hub/native_ui/avatar-crop.js";

export async function openAvatarCrop(
  source: Blob,
  options: Omit<AvatarCropOptions, "icon" | "encode"> = {},
): Promise<AvatarCropResult | null> {
  if (document.getElementById("yichen-avatar-crop-style") === null) {
    const style = document.createElement("style");
    style.id = "yichen-avatar-crop-style";
    style.textContent = cropCss;
    document.head.append(style);
  }
  const roots: Root[] = [];
  const icons = { minus: Minus, plus: Plus, reset: RotateCcw, close: X };
  try {
    return await globalThis.YichenAvatarCrop.open(source, {
      ...options,
      icon: (name, button) => {
        const root = createRoot(button);
        roots.push(root);
        root.render(createElement(icons[name], { size: 18, "aria-hidden": true }));
      },
    });
  } finally {
    for (const root of roots) root.unmount();
  }
}
