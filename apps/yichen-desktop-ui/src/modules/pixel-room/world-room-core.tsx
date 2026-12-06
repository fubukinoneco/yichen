import { Power } from "lucide-react";
import {
  useCallback,
  useEffect,
  useInsertionEffect,
  useRef,
  useState,
} from "react";
import { installComponentStyleSheet } from "../../components/component-style-loader.js";
import type { PixelRoomActivityProjection } from "./contracts.js";
import {
  loadPixelRoomSettings,
  PIXEL_ROOM_SETTINGS_EVENT,
  savePixelRoomSettings,
} from "./settings.js";
import type { WorldAssetPort } from "./world-assets-core.js";
import type { WorldRoomHostPorts } from "./world-ports.js";
import sceneHostCss from "./world-scene-host.css?inline";
import { WorldSceneViewCore, type WorldRoomPresentationPorts } from "./world-scene-view-core.js";

export type WorldRoomCoreProps = Readonly<{
  personId: string;
  preferenceId?: string;
  userDisplayName?: string;
  activity?: PixelRoomActivityProjection | null;
  host?: WorldRoomHostPorts;
  active?: boolean;
  assetPort?: WorldAssetPort;
  presentationPorts: WorldRoomPresentationPorts;
}>;

/** The host owns activation. A closed view owns no scene, leases or timers. */
export function WorldRoomCore(props: WorldRoomCoreProps) {
  useInsertionEffect(() => {
    const scene = installComponentStyleSheet(
      "system.pixel_room.scene.v3",
      sceneHostCss,
    );
    return scene;
  }, []);
  const ownerId = props.host?.ownerId ?? props.personId;
  const preferenceId = props.preferenceId ?? ownerId;
  const [settings, setSettings] = useState(() =>
    loadPixelRoomSettings(preferenceId),
  );
  const activity = useRef(props.activity ?? null);
  activity.current = props.activity ?? null;
  const readActivity = useCallback(
    async (_signal: AbortSignal) => activity.current,
    [],
  );
  useEffect(() => {
    const receive = () => setSettings(loadPixelRoomSettings(preferenceId));
    receive();
    globalThis.addEventListener?.(PIXEL_ROOM_SETTINGS_EVENT, receive);
    return () =>
      globalThis.removeEventListener?.(PIXEL_ROOM_SETTINGS_EVENT, receive);
  }, [preferenceId]);
  const toggle = () =>
    setSettings(
      savePixelRoomSettings(preferenceId, {
        ...loadPixelRoomSettings(preferenceId),
        enabled: !settings.enabled,
      }),
    );
  if (props.active === false) return null;
  return (
    <section
      role="application"
      className="world-room pixel-room-scene"
      data-pixel-room-version="3"
      data-enabled={settings.enabled}
      onContextMenu={(event) => event.preventDefault()}
    >
      {settings.enabled ? (
        <WorldSceneViewCore
          key={`${ownerId}:${props.host?.mode ?? "personal"}:${props.host?.member.memberId ?? props.personId}`}
          {...props}
          ownerId={ownerId}
          settings={settings}
          readActivity={readActivity}
          onDisable={toggle}
        />
      ) : (
        <>
          <header className="world-toolbar">
            <strong>像素房间</strong>
          </header>
          <div className="world-empty">
            <button type="button" onClick={toggle}>
              <Power size={16} />
              开启像素房间
            </button>
          </div>
        </>
      )}
    </section>
  );
}
