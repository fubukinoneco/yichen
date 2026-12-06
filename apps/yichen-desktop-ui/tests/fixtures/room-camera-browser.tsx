import { useEffect, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { Scene } from "../../src/modules/pixel-room/scene/scene.js";
import type {
  Actor,
  SceneDocument,
} from "../../src/modules/pixel-room/scene/types.js";
import {
  DEFAULT_SCENE_SETTINGS,
  worldToScene,
} from "../../src/modules/pixel-room/scene-world.js";
import { createDefaultWorld } from "../../src/modules/pixel-room/world-model.js";

const visitor = `member:${"b".repeat(32)}`;
const source = createDefaultWorld("a".repeat(64));
const initial = worldToScene(source, "home", DEFAULT_SCENE_SETTINGS);
const memberAvatar = initial.avatars.find((avatar) => avatar.id === "owner");
const beichenAvatar = initial.avatars.find((avatar) => avatar.id === "beichen");
if (!memberAvatar || !beichenAvatar)
  throw new Error("original source avatars required");
initial.avatars.push({ ...memberAvatar, id: visitor, name: "Member B" });
initial.avatars.push({
  ...beichenAvatar,
  id: `beichen:${"b".repeat(32)}`,
  name: "Guest Beichen",
});
const actors: Actor[] = [
  {
    id: "owner",
    mapId: "home",
    position: { x: 10, y: 13 },
    direction: "down",
    status: "Owner",
  },
  {
    id: "beichen",
    mapId: "home",
    position: { x: 13, y: 11 },
    direction: "down",
    status: "Host Beichen",
  },
  {
    id: visitor,
    mapId: "home",
    position: { x: 10, y: 13 },
    direction: "down",
    status: "Visitor",
  },
  {
    id: `beichen:${"b".repeat(32)}`,
    mapId: "home",
    position: { x: 10, y: 13 },
    direction: "down",
    status: "Guest Beichen",
  },
];

declare global {
  interface Window {
    roomCameraTest: {
      visitor: string;
      setZoom(value: number): void;
      reveal(): void;
    };
  }
}

function Fixture() {
  const [zoom, setZoom] = useState(DEFAULT_SCENE_SETTINGS.zoom);
  const [hidden, setHidden] = useState(
    new URLSearchParams(location.search).has("hidden"),
  );
  const document = useMemo<SceneDocument>(
    () => ({
      ...initial,
      settings: {
        ...initial.settings,
        zoom,
        animations: false,
        lighting: {
          ...initial.settings.lighting,
          enabled: false,
          shadows: false,
          mode: "manual",
          phase: "noon",
        },
      },
    }),
    [zoom],
  );
  useEffect(() => {
    window.roomCameraTest = {
      visitor,
      setZoom,
      reveal: () => setHidden(false),
    };
  }, []);
  const map = document.maps.find((item) => item.id === "home");
  if (!map) throw new Error("original source map required");
  return (
    <main
      style={{
        width: "100vw",
        height: "100vh",
        display: hidden ? "none" : "block",
      }}
    >
      <Scene
        document={document}
        map={map}
        actors={actors}
        viewerId={visitor}
        speech={[]}
        editor={{
          enabled: false,
          mode: "select",
          tile: "wood",
          definitionId: "chair",
          selectedId: null,
          direction: "down",
        }}
        path={[]}
        highlighted={null}
        paused={false}
        activeFurnitureId={null}
        onCell={() => undefined}
        onActor={() => undefined}
        onHover={() => undefined}
        onZoom={setZoom}
      />
    </main>
  );
}

const element = document.getElementById("root");
if (!element) throw new Error("fixture root required");
createRoot(element).render(<Fixture />);
