import type {
  ActorId,
  Direction,
  Furniture,
  RoomMap,
  TileKind,
} from "./types.js";

type Span = readonly [left: number, top: number, right: number, bottom: number];

function furniture(
  id: string,
  definitionId: string,
  x: number,
  y: number,
  direction: Direction = "down",
): Furniture {
  return { id, definitionId, x, y, direction, contents: [] };
}

function paint(
  map: RoomMap,
  [left, top, right, bottom]: Span,
  kind: TileKind,
): void {
  for (let y = top; y <= bottom; y++)
    for (let x = left; x <= right; x++) map.tiles[y * map.width + x] = kind;
}

function room(
  id: string,
  name: string,
  width: number,
  height: number,
  ownerId: RoomMap["ownerId"],
  floors: readonly Span[],
  walls: readonly Span[],
): RoomMap {
  const map: RoomMap = {
    id,
    name,
    width,
    height,
    ownerId,
    outdoor: false,
    wallHeight: 3,
    tiles: Array<TileKind>(width * height).fill("grass"),
    furniture: [],
    portals: [],
  };
  for (const span of floors) paint(map, span, "wood");
  // The contour is authored as cardinal polylines. Rectangle erosion would leave diagonal-only concave turns.
  for (const span of walls) paint(map, span, "wall");
  return map;
}

function privateRoom(
  id: string,
  name: string,
  ownerId: ActorId,
  mirrored: boolean,
): RoomMap {
  const map = room(
    id,
    name,
    16,
    17,
    ownerId,
    [[1, 3, 14, 14]],
    [
      [1, 3, 14, 3],
      [14, 3, 14, 14],
      [1, 14, 14, 14],
      [1, 3, 1, 14],
    ],
  );
  map.furniture = [
    furniture(`${id}-books`, "bookshelf", mirrored ? 12 : 2, 4),
    furniture(`${id}-window`, "window", 7, 3),
    furniture(`${id}-painting`, "painting", 4, 3),
    furniture(`${id}-bed`, "bed", mirrored ? 2 : 11, 4),
    furniture(`${id}-lamp`, "lamp", mirrored ? 4 : 10, 5),
    furniture(
      `${id}-plant`,
      "plant",
      mirrored ? 2 : 13,
      7,
      mirrored ? "right" : "left",
    ),
    furniture(`${id}-desk`, "desk", mirrored ? 9 : 3, 8),
    furniture(`${id}-chair`, "chair-back", mirrored ? 10 : 4, 9, "up"),
    furniture(
      `${id}-coffee`,
      "coffee",
      mirrored ? 2 : 13,
      9,
      mirrored ? "right" : "left",
    ),
    furniture(`${id}-rug`, "rug", 6, 9),
    furniture(`${id}-books-low`, "books-low", mirrored ? 11 : 2, 13, "up"),
    furniture(`${id}-sofa`, "sofa", mirrored ? 3 : 10, 13, "up"),
    furniture(`${id}-basket`, "basket", mirrored ? 2 : 13, 13),
  ];
  map.furniture.find((item) => item.definitionId === "lamp")!.stateActionId =
    "animate";
  return map;
}

export function createHouseMaps(ownerId: ActorId = "owner"): RoomMap[] {
  const home = room(
    "home",
    "公共小屋",
    32,
    28,
    "public",
    [
      [11, 3, 21, 8],
      [2, 8, 29, 21],
      [12, 21, 21, 25],
    ],
    [
      [11, 3, 21, 3],
      [21, 3, 21, 8],
      [21, 8, 29, 8],
      [29, 8, 29, 21],
      [21, 21, 29, 21],
      [21, 21, 21, 25],
      [12, 25, 21, 25],
      [12, 21, 12, 25],
      [2, 21, 12, 21],
      [2, 8, 2, 21],
      [2, 8, 11, 8],
      [11, 3, 11, 8],
      // All partitions terminate on the contour; only these three-cell passages have free ends.
      [10, 8, 10, 12],
      [10, 16, 10, 21],
      [22, 8, 22, 13],
      [22, 17, 22, 21],
      [11, 8, 14, 8],
      [18, 8, 21, 8],
    ],
  );
  paint(home, [17, 25, 18, 25], "stone");
  home.furniture = [
    furniture("home-books", "bookshelf", 3, 9),
    furniture("home-books-low", "books-low", 8, 9),
    furniture("home-window-study", "window", 5, 8),
    furniture("home-study-plant", "plant", 9, 11, "left"),
    furniture("home-desk", "desk", 4, 12),
    furniture("home-chair", "chair-back", 5, 13, "up"),
    furniture("home-study-rug", "rug", 4, 14),
    furniture("home-easel", "easel", 8, 18),
    furniture("home-stool", "stool", 8, 19, "up"),
    furniture("home-study-basket", "basket", 3, 18),
    furniture("home-study-coffee", "coffee", 3, 20, "up"),
    furniture("home-study-flowers", "flowers", 9, 19, "left"),
    furniture("home-nook-bed", "bed", 12, 4),
    furniture("home-nook-window", "window", 17, 3),
    furniture("home-nook-lamp", "lamp", 14, 5),
    furniture("home-nook-cushion", "cushion", 16, 5),
    furniture("home-nook-books", "books-low", 20, 5, "left"),
    furniture("home-fireplace", "fireplace", 11, 9),
    furniture("home-tv", "tv", 19, 9),
    furniture("home-server", "server", 21, 12, "left"),
    furniture("home-sofa", "sofa", 12, 13),
    furniture("home-lamp", "lamp", 11, 13),
    furniture("home-lounge-rug", "rug", 12, 14),
    furniture("home-table", "table", 13, 16),
    furniture("home-lounge-chair", "chair", 15, 16, "left"),
    furniture("home-sideboard", "sideboard", 21, 18, "left"),
    furniture("home-kitchen", "kitchen", 23, 9, "right"),
    furniture("home-fridge", "fridge", 28, 9),
    furniture("home-window-kitchen", "window", 25, 8),
    furniture("home-dining", "dining", 25, 16),
    furniture("home-dining-chair-west", "chair", 24, 16, "right"),
    furniture("home-dining-chair-east", "chair", 28, 16, "left"),
    furniture("home-dining-chair-north", "chair", 26, 15),
    furniture("home-dining-chair-south", "chair-back", 26, 17, "up"),
    furniture("home-kitchen-sideboard", "sideboard", 23, 20, "up"),
    furniture("home-kitchen-flowers", "flowers", 28, 20, "up"),
    furniture("home-entry-rug", "rug", 16, 22),
    furniture("home-entry-bench", "bench", 13, 24, "up"),
    furniture("home-coatstand", "coatstand", 20, 23, "left"),
  ];
  for (const item of home.furniture)
    if (["fireplace", "lamp"].includes(item.definitionId))
      item.stateActionId = "animate";
  home.portals = [
    {
      id: "home-yard",
      x: 17,
      y: 25,
      targetMapId: "yard",
      arrival: { x: 11, y: 3 },
      name: "小庭院",
    },
    {
      id: "home-yard-east",
      x: 18,
      y: 25,
      targetMapId: "yard",
      arrival: { x: 12, y: 3 },
      name: "小庭院",
    },
  ];

  const yard: RoomMap = {
    id: "yard",
    name: "小庭院",
    width: 24,
    height: 18,
    ownerId: "public",
    outdoor: true,
    tiles: Array<TileKind>(24 * 18).fill("grass"),
    furniture: [],
    portals: [],
  };
  paint(yard, [11, 2, 12, 16], "stone");
  paint(yard, [3, 12, 20, 13], "stone");
  paint(yard, [16, 4, 21, 9], "sand");
  paint(yard, [17, 5, 20, 8], "water");
  for (const [x, y] of [
    [4, 3],
    [5, 4],
    [6, 3],
    [3, 15],
    [18, 16],
    [19, 16],
    [21, 14],
  ] as const)
    paint(yard, [x, y, x, y], "flower");
  yard.furniture = [
    furniture("yard-table", "table", 5, 10),
    furniture("yard-chair-west", "chair", 4, 10, "right"),
    furniture("yard-chair-east", "chair", 7, 10, "left"),
    furniture("yard-chair-north", "chair", 5, 9),
    furniture("yard-chair-south", "chair-back", 6, 11, "up"),
    furniture("yard-plant-west", "plant", 2, 3),
    furniture("yard-plant-east", "plant", 22, 3),
    furniture("yard-coffee", "coffee", 3, 6),
    furniture("yard-stool", "stool", 3, 7, "up"),
    furniture("yard-bench", "bench", 4, 15, "up"),
    furniture("yard-flowers-west", "flowers", 8, 15),
    furniture("yard-flowers-east", "flowers", 18, 14),
    furniture("yard-basket", "basket", 20, 11),
  ];
  yard.portals = [
    {
      id: "yard-home",
      x: 11,
      y: 2,
      targetMapId: "home",
      arrival: { x: 17, y: 24 },
      name: "公共小屋",
    },
    {
      id: "yard-home-east",
      x: 12,
      y: 2,
      targetMapId: "home",
      arrival: { x: 18, y: 24 },
      name: "公共小屋",
    },
  ];
  return [
    home,
    yard,
    privateRoom("owner-room", "我的房间", ownerId, false),
    privateRoom("neighbor-room", "相邻房间", ownerId, true),
  ];
}
