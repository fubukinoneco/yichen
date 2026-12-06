import type { Direction, TileKind } from "./types.js";

export const ART_PACK_ID = "cozy-rpg-v3";
export const ART_DIRECTIONS: readonly Direction[] = [
  "down",
  "left",
  "up",
  "right",
];

export interface ArtAtlas {
  source: string;
  width: number;
  height: number;
  rows: readonly string[];
  rowEdges: readonly number[];
  columnEdges: readonly (readonly number[])[];
  columnDirections?:
    | Readonly<Partial<Record<string, readonly Direction[]>>>
    | undefined;
}

// Atlas bands are measured from the delivered bitmaps, not inferred from equal-height rows.
export const FURNITURE_ATLASES: readonly ArtAtlas[] = [
  {
    source: "/pixel-room/v3/art-v3/furniture-a.png",
    width: 948,
    height: 1659,
    rows: ["bookshelf", "desk", "sofa", "tv", "plant", "easel", "stool"],
    rowEdges: [0, 310, 536, 730, 956, 1186, 1440, 1659],
    columnEdges: [
      [0, 267, 470, 739, 948],
      [0, 275, 457, 745, 948],
      [0, 299, 458, 760, 948],
      [0, 298, 453, 762, 948],
      [0, 255, 472, 734, 948],
      [0, 255, 481, 729, 948],
      [0, 252, 481, 724, 948],
    ],
  },
  {
    source: "/pixel-room/v3/art-v3/furniture-b.png",
    width: 948,
    height: 1659,
    rows: ["lamp", "bed", "table", "chair", "door", "fireplace", "kitchen"],
    rowEdges: [0, 244, 479, 657, 862, 1100, 1350, 1659],
    columnEdges: [
      [0, 258, 495, 729, 948],
      [0, 253, 509, 709, 948],
      [0, 281, 470, 751, 948],
      [0, 257, 497, 722, 948],
      [0, 274, 460, 761, 948],
      [0, 287, 464, 757, 948],
      [0, 281, 457, 766, 948],
    ],
    // This row's second chair opens right and its fourth opens left; the corrected sofa/bed rows do not.
    columnDirections: { chair: ["down", "right", "up", "left"] },
  },
  {
    source: "/pixel-room/v3/art-v3/furniture-c.png",
    width: 948,
    height: 1659,
    rows: [
      "fridge",
      "dining",
      "sideboard",
      "rug",
      "window",
      "painting",
      "server",
    ],
    rowEdges: [0, 278, 485, 690, 910, 1142, 1355, 1659],
    columnEdges: [
      [0, 256, 467, 721, 948],
      [0, 290, 467, 742, 948],
      [0, 296, 458, 753, 948],
      [0, 310, 452, 765, 948],
      [0, 318, 453, 772, 948],
      [0, 313, 458, 770, 948],
      [0, 261, 485, 724, 948],
    ],
  },
  {
    source: "/pixel-room/v3/art-v3/furniture-d.png",
    width: 948,
    height: 1659,
    rows: [
      "coatstand",
      "coffee",
      "books-low",
      "cushion",
      "bench",
      "flowers",
      "basket",
    ],
    rowEdges: [0, 304, 552, 774, 942, 1148, 1400, 1659],
    columnEdges: [
      [0, 262, 495, 728, 948],
      [0, 285, 470, 759, 948],
      [0, 296, 471, 764, 948],
      [0, 289, 484, 743, 948],
      [0, 302, 481, 748, 948],
      [0, 270, 486, 745, 948],
      [0, 263, 473, 745, 948],
    ],
  },
];

export const FURNITURE_REPLACEMENT_ATLASES: readonly ArtAtlas[] = [
  {
    source: "/pixel-room/v3/art-v3/furniture-orientations.png",
    width: 1214,
    height: 1295,
    rows: ["sofa", "desk", "dining", "kitchen", "bench"],
    rowEdges: [0, 256, 522, 766, 1024, 1295],
    columnEdges: [
      [0, 386, 579, 980, 1214],
      [0, 391, 588, 976, 1214],
      [0, 391, 584, 982, 1214],
      [0, 401, 580, 981, 1214],
      [0, 395, 580, 980, 1214],
    ],
  },
  {
    source: "/pixel-room/v3/art-v3/furniture-corrections.png",
    width: 1448,
    height: 1086,
    rows: ["dining", "bed", "sideboard-open"],
    rowEdges: [0, 359, 770, 1086],
    columnEdges: [
      [0, 444, 700, 1165, 1448],
      [0, 380, 757, 1108, 1448],
      [0, 435, 694, 1171, 1448],
    ],
  },
  {
    source: "/pixel-room/v3/art-v3/cabinet-states.png",
    width: 1536,
    height: 1024,
    rows: ["sideboard", "sideboard-open"],
    rowEdges: [0, 528, 1024],
    columnEdges: [
      [0, 499, 747, 1228, 1536],
      [0, 502, 733, 1242, 1536],
    ],
  },
  {
    source: "/pixel-room/v3/art-v3/window-transparent.png",
    width: 2172,
    height: 724,
    rows: ["window"],
    rowEdges: [0, 724],
    columnEdges: [[0, 744, 1086, 1810, 2172]],
  },
];

const replacementRows: Record<string, { atlas: ArtAtlas; row: number }> =
  Object.fromEntries(
    FURNITURE_REPLACEMENT_ATLASES[0]!.rows.map((key, row) => [
      key,
      { atlas: FURNITURE_REPLACEMENT_ATLASES[0]!, row },
    ]),
  );
replacementRows.bed = { atlas: FURNITURE_REPLACEMENT_ATLASES[1]!, row: 1 };
replacementRows.sideboard = {
  atlas: FURNITURE_REPLACEMENT_ATLASES[2]!,
  row: 0,
};
replacementRows.window = { atlas: FURNITURE_REPLACEMENT_ATLASES[3]!, row: 0 };

export interface FurnitureArtReference {
  key: string;
  direction: Direction;
}

export function furnitureArtAtlas(
  key: string,
): { atlas: ArtAtlas; row: number } | null {
  const normalized = key === "cabinet" ? "sideboard" : key;
  if (replacementRows[normalized]) return replacementRows[normalized];
  for (const atlas of FURNITURE_ATLASES) {
    const row = atlas.rows.indexOf(normalized);
    if (row >= 0) return { atlas, row };
  }
  return null;
}

export function furnitureArtReference(
  key: string,
  direction: Direction,
): string {
  return `art:furniture:${key}:${direction}`;
}

export function parseArtAssetReference(
  value: string,
): FurnitureArtReference | null {
  const parts = value.split(":");
  if (
    parts.length !== 4 ||
    parts[0] !== "art" ||
    parts[1] !== "furniture" ||
    !ART_DIRECTIONS.includes(parts[3] as Direction) ||
    !parts[2] ||
    !furnitureArtAtlas(parts[2])
  )
    return null;
  return { key: parts[2], direction: parts[3] as Direction };
}

export function isArtAssetReference(value: string): boolean {
  return parseArtAssetReference(value) !== null;
}

export function officialFurnitureDirections(
  key: string,
): Record<Direction, string> | undefined {
  if (!furnitureArtAtlas(key)) return undefined;
  return Object.fromEntries(
    ART_DIRECTIONS.map((direction) => [
      direction,
      furnitureArtReference(key, direction),
    ]),
  ) as Record<Direction, string>;
}

export const TERRAIN_ATLAS_SOURCE = "/pixel-room/v3/art-v3/terrain.png";
export const WOOD_TEXTURE_SOURCE = "/pixel-room/v3/art-v3/wood-light.png";

export interface ArtRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Pane bounds measured inside each alpha-cropped official window sprite. */
export const WINDOW_APERTURES: Readonly<Record<Direction, readonly ArtRect[]>> =
  {
    down: [
      { x: 104 / 542, y: 71 / 417, width: 144 / 542, height: 132 / 417 },
      { x: 295 / 542, y: 71 / 417, width: 145 / 542, height: 132 / 417 },
      { x: 103 / 542, y: 225 / 417, width: 145 / 542, height: 125 / 417 },
      { x: 295 / 542, y: 225 / 417, width: 145 / 542, height: 125 / 417 },
    ],
    up: [
      { x: 108 / 544, y: 71 / 417, width: 142 / 544, height: 132 / 417 },
      { x: 296 / 544, y: 71 / 417, width: 145 / 544, height: 132 / 417 },
      { x: 105 / 544, y: 225 / 417, width: 145 / 544, height: 125 / 417 },
      { x: 296 / 544, y: 225 / 417, width: 145 / 544, height: 125 / 417 },
    ],
    left: [],
    right: [],
  };

export const WINDOW_SPRITE_SIZES: Readonly<
  Record<Direction, readonly [number, number]>
> = {
  down: [542, 417],
  left: [118, 424],
  up: [544, 417],
  right: [118, 423],
};

export function officialWindowApertures(
  image: string,
): readonly ArtRect[] | null {
  const art = parseArtAssetReference(image);
  if (art?.key === "window") return WINDOW_APERTURES[art.direction];
  return /^(?:atlas:furniture:|furniture:|builtin:|f:)?window$/.test(image)
    ? WINDOW_APERTURES.down
    : null;
}

const terrainPositions: Partial<Record<TileKind, readonly [number, number]>> = {
  wood: [1, 0],
  stone: [2, 0],
  water: [0, 1],
  flower: [1, 1],
  sand: [2, 1],
};

export function officialTileSource(kind: TileKind): string | undefined {
  if (kind === "wood") return WOOD_TEXTURE_SOURCE;
  return terrainPositions[kind] ? TERRAIN_ATLAS_SOURCE : undefined;
}

export function officialTerrainRect(
  kind: TileKind,
  width: number,
  height: number,
  tileX = 0,
  tileY = 0,
): ArtRect | null {
  if (kind === "wood") {
    const column = ((tileX % 4) + 4) % 4;
    const row = ((tileY % 4) + 4) % 4;
    const x = Math.floor((column * width) / 4);
    const y = Math.floor((row * height) / 4);
    return {
      x,
      y,
      width: Math.floor(((column + 1) * width) / 4) - x,
      height: Math.floor(((row + 1) * height) / 4) - y,
    };
  }
  const position = terrainPositions[kind];
  if (!position) return null;
  const x = Math.floor((position[0] * width) / 3);
  const y = Math.floor((position[1] * height) / 3);
  // Exclude the atlas dividers from repeating floor material.
  return {
    x: x + 2,
    y: y + 2,
    width: Math.floor(width / 3) - 4,
    height: Math.floor(height / 3) - 4,
  };
}

export function officialWallParts(width: number, height: number) {
  const w = width / 3;
  const h = height / 3;
  const y = h * 2;
  return {
    plaster: { x: w * 0.4, y: y + h * 0.34, width: w * 0.18, height: h * 0.18 },
    post: { x: w * 0.305, y: y + h * 0.1, width: w * 0.063, height: h * 0.73 },
    cap: { x: w + 2, y: y + 2, width: w - 4, height: h * 0.21 },
    skirting: { x: w * 2 + 2, y: y + h * 0.73, width: w - 4, height: h * 0.26 },
  };
}
