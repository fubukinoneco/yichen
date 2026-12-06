import { useCallback, useEffect, useState } from "react";
import { listenDesktopPetSurfaceState } from "../../platform/desktop-pet-surface-runtime.js";
import {
  announceLive2dReady,
  requestAiAvatarWindowClose,
} from "../../platform/live2d-runtime.js";
import { Live2dOverlay } from "../live2d/live2d-overlay.js";
import { reportDesktopPetError } from "./desktop-pet-diagnostics.js";
import { DesktopPetOverlay } from "./desktop-pet-overlay.js";
import {
  type DesktopPetSurfaceState,
  desktopPetSurfaceRuntimeKey,
  readDesktopPetSurfaceIntent,
  selectDesktopPetSurfaceState,
} from "./desktop-pet-surface-contract.js";

export function AiAvatarSurfaceRoot() {
  const [desktopPet, setDesktopPet] = useState<DesktopPetSurfaceState | null>(
    () => readDesktopPetSurfaceIntent(),
  );

  useEffect(() => {
    let disposed = false;
    let unlisten: () => void = () => undefined;
    void listenDesktopPetSurfaceState((state) => {
      if (disposed) return;
      setDesktopPet((current) => selectDesktopPetSurfaceState(current, state));
    })
      .then((remove) => {
        if (disposed) remove();
        else {
          unlisten = remove;
          // The model window can be created after the controller publishes its
          // first state. Announce only after this listener exists so the
          // controller can replay the current generation without relying on
          // cross-window storage timing.
          void announceLive2dReady().catch((error: unknown) =>
            reportDesktopPetError("surface-ready", error),
          );
        }
      })
      .catch((error: unknown) =>
        reportDesktopPetError("surface-listener", error),
      );
    return () => {
      disposed = true;
      unlisten();
    };
  }, []);

  const closeDesktopPet = useCallback(() => {
    if (desktopPet?.active !== true) return;
    void requestAiAvatarWindowClose({
      sessionOwner: desktopPet.sessionOwner,
      generation: desktopPet.generation,
    }).catch((error: unknown) => reportDesktopPetError("surface-close", error));
  }, [desktopPet]);

  if (desktopPet === null) return <Live2dOverlay />;
  if (!desktopPet.active) return null;
  return (
    <DesktopPetOverlay
      key={desktopPetSurfaceRuntimeKey(desktopPet)}
      state={desktopPet}
      onClose={closeDesktopPet}
    />
  );
}
