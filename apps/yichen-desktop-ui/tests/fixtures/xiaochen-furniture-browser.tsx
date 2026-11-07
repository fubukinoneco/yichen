import { createRoot } from "react-dom/client";
import pack from "../../../../assets/ai-avatar/pixel-room/xiaochen/default-character.json";
import { Scene } from "../../src/modules/pixel-room/scene/scene.js";
import { parseCharacterPackage } from "../../src/modules/pixel-room/scene/characters.js";
import { createFurniturePresets } from "../../src/modules/pixel-room/scene/furniture-presets.js";
import { furniturePointGroundPosition } from "../../src/modules/pixel-room/scene/spatial.js";
import { DEFAULT_SCENE_SETTINGS } from "../../src/modules/pixel-room/scene-world.js";
import type { Actor, Avatar, Direction, Furniture, RoomMap, SceneDocument } from "../../src/modules/pixel-room/scene/types.js";

const character = parseCharacterPackage(pack);
const definitions = createFurniturePresets();
const directions: Direction[] = ["down", "left", "up", "right"];
const furniture: Furniture[] = [];
const actors: Actor[] = [];
const avatars: Avatar[] = [];
for (const [row, action] of (["sit", "work-seated", "lie"] as const).entries()) {
  for (const [column, direction] of directions.entries()) {
    const definitionId = action === "lie" ? "bed" : "chair";
    const definition = definitions.find((item) => item.id === definitionId)!;
    const id = `${action}-${direction}`;
    const item: Furniture = { id: `f-${id}`, definitionId, x: 4 + column * 5, y: 4 + row * 5, direction, contents: [] };
    const target = furniturePointGroundPosition(item, definition, "use-1")!;
    furniture.push(item);
    actors.push({ id, mapId: "preview", position: target, direction, status: "", action,
      pose: action === "lie" ? "lying" : "sitting", seatId: item.id, usePointId: "use-1",
      usingFurnitureId: item.id, usingActionId: definition.actions[0]?.id });
    avatars.push({ id, name: id, sprite: id, accent: "#387d69", characterId: character.id });
  }
}
const map: RoomMap = { id: "preview", name: "Furniture alignment", width: 26, height: 21,
  ownerId: "public", outdoor: false, tiles: Array(26 * 21).fill("wood"), furniture, portals: [] };
const document: SceneDocument = { version: 1, maps: [map], definitions, avatars, characters: [character],
  settings: { ...DEFAULT_SCENE_SETTINGS, zoom: 0.7, animations: false, lighting: {
    ...DEFAULT_SCENE_SETTINGS.lighting!, enabled: false, shadows: false, mode: "manual", phase: "noon" } } };
createRoot(globalThis.document.getElementById("root")!).render(
  <main style={{ width: "100vw", height: "100vh" }}><Scene document={document} map={map} actors={actors}
    viewerId="none" speech={[]} editor={{ enabled: false, mode: "select", tile: "wood", definitionId: "chair", selectedId: null, direction: "down" }}
    path={[]} highlighted={null} paused={false} activeFurnitureId={null} onCell={() => undefined}
    onActor={() => undefined} onHover={() => undefined} onZoom={() => undefined} /></main>
);
