import { createDefaultWorld, createFurnitureInstance, type ImageRef, type RoomMap, type World } from "./world-model.js";

/** Small geometry fixture; production defaults always come from the formal template. */
export function createTestWorld(ownerId: string): World {
  const image: ImageRef = { kind: "builtin", color: "#778877", accentColor: "#aabbcc", edgeColor: "#223344", pattern: "solid", width: 24, height: 24 };
  const entry = { column: 12, row: 15 };
  const map = (id: string, targetMapId: string): RoomMap => ({
    id, name: id, ownership: { kind: "personal", ownerId }, columns: 24, rows: 18,
    entry,
    tiles: Array.from({ length: 24 * 18 }, (_, index) => ({ definitionId: index < 24 || index >= 24 * 17 || index % 24 === 0 || index % 24 === 23 ? "wall" : "floor", walkableOverride: null })),
    furniture: id === "home" ? [createFurnitureInstance("bookshelf", "bookcase", { column: 3, row: 3 }), createFurnitureInstance("desk", "bookcase", { column: 8, row: 3 })] : [],
    portals: [{ id: `${id}-exit`, position: { column: 12, row: 16 }, targetMapId, targetPosition: entry, label: targetMapId }],
  });
  return {
    ...createDefaultWorld(ownerId),
    maps: [map("home", "yard"), map("yard", "home")],
    tileDefinitions: [
      { id: "floor", version: 1, name: "Floor", walkable: true, image, animations: {}, layer: "ground" },
      { id: "wall", version: 1, name: "Wall", walkable: false, image, animations: {}, layer: "wall" },
    ],
    furnitureDefinitions: [{
      id: "bookcase", version: 1, name: "Bookcase", category: "test", footprint: { columns: 2, rows: 2 }, blocking: true, image, anchor: { x: 0.5, y: 1 }, animations: {}, supportedOrientations: ["down"], orientationImages: {},
      usePoints: [{ id: "front", approach: { column: 0, row: 2 }, position: { column: 0, row: 2 }, direction: "up", pose: "standing", capacity: 1 }], actions: [],
    }],
  };
}
