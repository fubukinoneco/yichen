import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

/**
 * A direct bridge for the operating-system title-bar close button. Rust also
 * emits the lifecycle event; this listener keeps the control responsive if
 * that event is requested before the grouped runtime subscription is ready.
 */
export async function listenForNativeWindowClose(
  handler: () => void,
): Promise<() => void> {
  if (!isTauri()) return () => undefined;
  return getCurrentWindow().onCloseRequested((event) => {
    event.preventDefault();
    handler();
  });
}
