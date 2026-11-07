import { useEffect, useMemo, useState } from "react";
import { officialWallParts, TERRAIN_ATLAS_SOURCE } from "./art-pack.js";
import { useSceneAssets } from "./asset-provider.js";
import { acquireTileImage } from "./assets.js";
import type { WallCell, WallCorner } from "./autotile.js";
import {
  wallCells,
  wallPixelSurfaces,
  wallTopologyKey,
  wallVariantKey,
} from "./autotile.js";
import type { FurnitureOcclusionTarget } from "./spatial.js";
import {
  furnitureOcclusionTarget,
  occludesActor,
  occludesFurniture,
} from "./spatial.js";
import type { Actor, FurnitureDefinition, RoomMap } from "./types.js";
import {
  mapWindowApertures,
  wallApertureClip,
  windowApertureSourceKey,
} from "./window-light.js";

const TILE = 32;
const MAX_MATERIALS = 3;
const MAX_VARIANTS = 256;
const materialCaches = new Map<string, Map<string, string>>();
let mountedLayers = 0;
const diagnostics = { wallDraws: 0 };

export function getWallDiagnostics() {
  return {
    ...diagnostics,
    wallMaterials: materialCaches.size,
    wallVariants: [...materialCaches.values()].reduce(
      (total, cache) => total + cache.size,
      0,
    ),
  };
}

function materialCache(source: string) {
  let result = materialCaches.get(source);
  if (result) materialCaches.delete(source);
  else result = new Map<string, string>();
  materialCaches.set(source, result);
  if (materialCaches.size > MAX_MATERIALS)
    materialCaches.delete(materialCaches.keys().next().value!);
  return result;
}

export function paintWallMaterial(
  c: CanvasRenderingContext2D,
  cell: WallCell,
  image: HTMLImageElement | null,
  official: boolean,
) {
  c.imageSmoothingEnabled = false;
  const rect = (
    x: number,
    y: number,
    width: number,
    height: number,
    color: string,
  ) => {
    c.fillStyle = color;
    c.fillRect(x, y, width, height);
  };
  const { cap, face } = wallPixelSurfaces(cell, TILE);
  const parts =
    image && official
      ? officialWallParts(image.naturalWidth, image.naturalHeight)
      : null;
  const piece = (
    source: { x: number; y: number; width: number; height: number },
    x: number,
    y: number,
    width: number,
    height: number,
  ) => {
    c.drawImage(
      image!,
      source.x,
      source.y,
      source.width,
      source.height,
      x,
      y,
      width,
      height,
    );
  };
  if (parts) {
    // Take the beam's inner wood grain; its outer rim is drawn only at exposed cap edges.
    piece(
      {
        x: parts.cap.x + 4,
        y: parts.cap.y + parts.cap.height * 0.62,
        width: parts.cap.width - 8,
        height: parts.cap.height * 0.2,
      },
      cap.x,
      cap.y,
      cap.width,
      cap.height,
    );
  } else if (image) {
    c.drawImage(
      image,
      0,
      0,
      image.naturalWidth,
      image.naturalHeight,
      cap.x,
      cap.y,
      cap.width,
      cap.height,
    );
    rect(cap.x, cap.y, cap.width, cap.height, "#65533e88");
  } else {
    rect(cap.x, cap.y, cap.width, cap.height, "#977c54");
    rect(5, 9, 13, 1, "#a58a62");
    rect(17, 22, 10, 1, "#8d714d");
  }
  const trim = cell.trims;
  const edge = "#594b39";
  const highlight = "#baa27b";
  if (trim.north) {
    rect(0, 0, TILE, 2, edge);
    rect(0, 2, TILE, 1, highlight);
  }
  if (trim.south) rect(0, TILE - 2, TILE, 2, edge);
  if (trim.west) {
    rect(0, 0, 2, TILE, edge);
    rect(2, 0, 1, TILE, highlight);
  }
  if (trim.east) {
    rect(TILE - 2, 0, 2, TILE, edge);
    rect(TILE - 3, 0, 1, TILE, "#826b4b");
  }
  const points: Record<WallCorner, [number, number]> = {
    northWest: [0, 0],
    northEast: [TILE - 4, 0],
    southEast: [TILE - 4, TILE - 4],
    southWest: [0, TILE - 4],
  };
  for (const corner of cell.innerCorners) {
    const [x, y] = points[corner];
    c.clearRect(x, y, 4, 4);
    rect(x === 0 ? 4 : TILE - 5, y, 1, 4, edge);
    rect(x, y === 0 ? 4 : TILE - 5, 4, 1, edge);
  }
  if (!face) return;
  for (let row = 0; row < cell.faceHeight; row++) {
    const y = face.y + row * TILE;
    if (parts) piece(parts.plaster, 0, y, TILE, TILE);
    else if (image)
      c.drawImage(
        image,
        0,
        0,
        image.naturalWidth,
        image.naturalHeight,
        0,
        y,
        TILE,
        TILE,
      );
    else {
      rect(0, y, TILE, TILE, "#f0eadb");
      rect(row % 2 ? 17 : 5, y + 17, row % 2 ? 7 : 9, 1, "#e0d9c8");
      rect(row % 2 ? 5 : 20, y + 26, 5, 1, "#e4ddcd");
    }
    if (cell.faceEdges.west[row]) {
      if (parts) piece(parts.post, 0, y, 3, TILE);
      else {
        rect(0, y, 2, TILE, edge);
        rect(2, y, 1, TILE, highlight);
      }
    }
    if (cell.faceEdges.east[row]) {
      if (parts) piece(parts.post, TILE - 3, y, 3, TILE);
      else {
        rect(TILE - 2, y, 2, TILE, edge);
        rect(TILE - 3, y, 1, TILE, "#c9c0ad");
      }
    }
  }
  const bottom = face.y + face.height;
  if (parts) piece(parts.skirting, 0, bottom - 10, TILE, 10);
  else {
    rect(0, bottom - 10, TILE, 2, "#c1a17a");
    rect(0, bottom - 8, TILE, 5, "#9c7b54");
    rect(0, bottom - 3, TILE, 1, "#755d44");
    rect(0, bottom - 2, TILE, 2, "#594b39");
  }
}

function wallArt(
  cell: WallCell,
  image: HTMLImageElement | null,
  official: boolean,
) {
  const cache = materialCache(
    `${image?.src ?? "default"}:${official ? "official" : "custom"}`,
  );
  const key = wallVariantKey(cell);
  const cached = cache.get(key);
  if (cached) {
    cache.delete(key);
    cache.set(key, cached);
    return cached;
  }
  const canvas = document.createElement("canvas");
  canvas.width = TILE;
  canvas.height = TILE * cell.renderHeight;
  const c = canvas.getContext("2d");
  if (!c) return "";
  paintWallMaterial(c, cell, image, official);
  const src = canvas.toDataURL("image/png");
  diagnostics.wallDraws += 1;
  cache.set(key, src);
  if (cache.size > MAX_VARIANTS) cache.delete(cache.keys().next().value!);
  return src;
}

function useMaterial(source?: string) {
  const assets = useSceneAssets();
  const [result, setResult] = useState<{
    source: string;
    image: HTMLImageElement | null;
  } | null>(null);
  useEffect(() => {
    if (!source) return;
    let current = true;
    const lease = acquireTileImage(source, assets);
    const update = (image: HTMLImageElement | null) => {
      if (current) setResult({ source, image });
    };
    if (lease.image) update(lease.image);
    else lease.ready.then(update);
    return () => {
      current = false;
      lease.release();
    };
  }, [source, assets]);
  return result && result.source === source ? result.image : null;
}

export interface WallLayerProps {
  map: RoomMap;
  actors: Actor[];
  definitions: ReadonlyMap<string, FurnitureDefinition>;
  spriteHeightTiles: number;
  source?: string | undefined;
  editor?: boolean | undefined;
  cellSize?: number | undefined;
}

export function WallLayer({
  map,
  actors,
  definitions,
  spriteHeightTiles,
  source,
  editor = false,
  cellSize = TILE,
}: WallLayerProps) {
  useEffect(() => {
    mountedLayers += 1;
    return () => {
      mountedLayers -= 1;
      if (mountedLayers === 0) materialCaches.clear();
    };
  }, []);
  const topology = wallTopologyKey(map);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Wall cells depend only on the complete topology signature, not host presence updates.
  const cells = useMemo(() => wallCells(map), [topology]);
  const apertureKey = windowApertureSourceKey(map, definitions);
  // biome-ignore lint/correctness/useExhaustiveDependencies: The aperture signature covers positions, directions and all window geometry.
  const apertures = useMemo(
    () => mapWindowApertures(map, definitions),
    [apertureKey],
  );
  const apertureClips = useMemo(
    () =>
      new Map(
        cells.flatMap((cell) => {
          const clip = wallApertureClip(cell, apertures, cellSize);
          return clip ? [[cell, clip] as const] : [];
        }),
      ),
    [cells, apertures, cellSize],
  );
  const furnitureFades = useMemo(() => {
    const targets: FurnitureOcclusionTarget[] = [];
    for (const item of map.furniture) {
      const definition = definitions.get(item.definitionId);
      const target = definition && furnitureOcclusionTarget(item, definition);
      if (target) targets.push(target);
    }
    const faded = new Set<WallCell>();
    for (const cell of cells) {
      const bounds = {
        x: cell.x,
        y: cell.renderY,
        width: 1,
        height: cell.renderHeight,
      };
      if (
        targets.some((target) => occludesFurniture(bounds, cell.y + 1, target))
      )
        faded.add(cell);
    }
    return faded;
  }, [cells, map.furniture, definitions]);
  const material = useMaterial(source ?? TERRAIN_ATLAS_SOURCE);
  const art = useMemo(() => {
    const variants = new Map<string, string>();
    for (const cell of cells) {
      const key = wallVariantKey(cell);
      if (!variants.has(key))
        variants.set(key, wallArt(cell, material, !source));
    }
    return variants;
  }, [cells, material, source]);
  return (
    <>
      {cells.map((cell) => {
        const bounds = {
          x: cell.x,
          y: cell.renderY,
          width: 1,
          height: cell.renderHeight,
        };
        const faded =
          !editor &&
          (furnitureFades.has(cell) ||
            actors.some(
              (actor) =>
                actor.mapId === map.id &&
                occludesActor(bounds, cell.y + 1, actor, spriteHeightTiles),
            ));
        return (
          <span
            key={`${cell.x}:${cell.y}`}
            className={`pixel-scene-wall ${faded ? "pixel-scene-wall--occluding" : ""}`}
            data-wall={`${cell.x},${cell.y}`}
            data-wall-mask={cell.mask}
            data-wall-diagonals={cell.diagonalMask}
            data-wall-shape={cell.shape}
            data-wall-material={
              material ? (source ? "custom" : "official") : "fallback"
            }
            data-occluding={faded}
            data-wall-apertures={apertureClips.has(cell) || undefined}
            style={{
              left: cell.x * cellSize,
              top: cell.renderY * cellSize,
              width: cellSize,
              height: cell.renderHeight * cellSize,
              zIndex: (cell.y + 1) * 10,
            }}
            aria-hidden="true"
          >
            <img
              src={art.get(wallVariantKey(cell))}
              style={{ clipPath: apertureClips.get(cell) }}
              alt=""
              draggable={false}
            />
            {editor && (
              <span
                className="pixel-scene-wall-base"
                style={{
                  top: (cell.wallHeight - 1) * cellSize,
                  bottom: "auto",
                  height: cellSize,
                }}
              />
            )}
          </span>
        );
      })}
    </>
  );
}
