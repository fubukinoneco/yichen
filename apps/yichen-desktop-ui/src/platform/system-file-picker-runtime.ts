import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open } from "@tauri-apps/plugin-dialog";

import type {
  SystemDialogOpenPort,
  SystemDialogOptions,
} from "../tools/system-file-picker.js";

export const openSystemDialog: SystemDialogOpenPort = (
  options: SystemDialogOptions,
) => open(options);

export type SystemFileDragEvent = Readonly<{
  type: "enter" | "over" | "drop" | "leave";
  paths: ReadonlyArray<string>;
  position: Readonly<{ x: number; y: number }> | null;
}>;

export async function listenForSystemFileDragEvents(
  listener: (event: SystemFileDragEvent) => void,
): Promise<() => void> {
  const currentWindow = getCurrentWindow();
  let scaleFactor = await currentWindow.scaleFactor();
  const stopScale = await currentWindow.onScaleChanged(({ payload }) => {
    scaleFactor = payload.scaleFactor;
  });
  try {
    const stopDrag = await getCurrentWebview().onDragDropEvent((event) => {
      const payload = event.payload;
      if (payload.type === "leave") {
        listener({ type: "leave", paths: [], position: null });
        return;
      }
      const position = payload.position.toLogical(scaleFactor);
      listener({
        type: payload.type,
        paths: payload.type === "over" ? [] : payload.paths,
        position: { x: position.x, y: position.y },
      });
    });
    return () => {
      stopDrag();
      stopScale();
    };
  } catch (error) {
    stopScale();
    throw error;
  }
}
