import { type AnimationAsset, parseAnimationAsset } from "./animation.js";
import {
  ART_DIRECTIONS,
  type ArtAtlas,
  furnitureArtAtlas,
  parseArtAssetReference,
} from "./art-pack.js";
import type { SceneAssetRuntime } from "./asset-runtime.js";
import { mapCharacterImages } from "./character-assets.js";
import {
  avatarAnimationClip,
  avatarStaticImage,
  BUILTIN_CHARACTER_IDS,
  isBuiltinCharacterImage,
  MAX_CHARACTER_IMAGE_BYTES,
  resolveAvatarCharacter,
  serializeCharacterPackage,
} from "./characters.js";
import type { LayoutBox } from "./screen-space.js";
import type { ActorId, Avatar, CharacterDefinition, Direction } from "./types.js";

export interface SpriteBitmap {
  src: string;
  width: number;
  height: number;
  fallback: boolean;
  visibleBounds?: LayoutBox | undefined;
}

const legacyImageAliases: Readonly<Record<string, string>> = {
  "/assets/lamp-off.png": "anim:furniture:lamp:down:0",
  "/assets/lamp-on.png": "anim:furniture:lamp:down:1",
};
const retiredImageSources = new Set([
  "/assets/characters.png",
  "/assets/cozy-furniture.png",
  "/assets/furniture.png",
  "/assets/visual-reference.png",
  ...[
    "actor-bodies",
    "actor-body-draft",
    "actor-body",
    "actor-faces",
    "actor-hair",
    "actor-hats",
    "actor-wardrobe",
  ].map((key) => `/pixel-room/v3/art-v3/${key}.png`),
]);
const artAtlases = new Map<string, Promise<Map<string, SpriteBitmap>>>();
const sprites = new Map<string, Promise<SpriteBitmap>>();
const decodedBitmaps = new WeakSet<SpriteBitmap>();
const diagnostics = {
  imageLoads: 0,
  pendingImages: 0,
  atlasCrops: 0,
  generatedFrames: 0,
  fallbacks: 0,
  tileImageLeases: 0,
};
const MAX_IMAGES = 96;
const MAX_TILE_IMAGES = 16;

interface TileImageEntry {
  image: HTMLImageElement;
  ready: Promise<HTMLImageElement | null>;
  finish: (image: HTMLImageElement | null) => void;
  leases: number;
  settled: boolean;
  loaded: boolean;
}

export interface TileImageLease {
  image: HTMLImageElement | null;
  ready: Promise<HTMLImageElement | null>;
  release: () => void;
}

const tileImages = new Map<string, TileImageEntry>();
let cacheOwners = 0;
let cacheController = new AbortController();

export function retainSceneAssetCaches(): () => void {
  if (cacheController.signal.aborted) cacheController = new AbortController();
  cacheOwners += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    cacheOwners -= 1;
    if (cacheOwners !== 0) return;
    cacheController.abort();
    for (const entry of tileImages.values()) {
      entry.finish(null);
      entry.image.src = "";
    }
    tileImages.clear();
    artAtlases.clear();
    sprites.clear();
  };
}

export function getAssetDiagnostics() {
  return {
    ...diagnostics,
    cachedSprites: sprites.size,
    loadedAtlases: artAtlases.size,
    cachedTileImages: tileImages.size,
  };
}

function pruneTileImages() {
  for (const [src, entry] of tileImages) {
    if (tileImages.size <= MAX_TILE_IMAGES) return;
    if (!entry.leases) tileImages.delete(src);
  }
}

export function acquireTileImage(
  src: string,
  runtime?: SceneAssetRuntime,
): TileImageLease {
  const key = src.startsWith("asset:")
    ? `${runtime?.cacheId ?? "unbound"}:${src}`
    : src;
  let entry = tileImages.get(key);
  if (entry) {
    tileImages.delete(key);
    tileImages.set(key, entry);
  } else {
    const image = new Image();
    let resolve!: (image: HTMLImageElement | null) => void;
    const ready = new Promise<HTMLImageElement | null>((complete) => {
      resolve = complete;
    });
    const created: TileImageEntry = {
      image,
      ready,
      leases: 0,
      settled: false,
      loaded: false,
      finish: (result) => {
        if (created.settled) return;
        created.settled = true;
        created.loaded = Boolean(result);
        image.onload = null;
        image.onerror = null;
        diagnostics.pendingImages -= 1;
        resolve(result);
        if (!result) image.src = "";
      },
    };
    diagnostics.imageLoads += 1;
    diagnostics.pendingImages += 1;
    image.onload = () =>
      created.finish(
        image.naturalWidth > 0 &&
          image.naturalHeight > 0 &&
          image.naturalWidth * image.naturalHeight <= 16_777_216
          ? image
          : null,
      );
    image.onerror = () => created.finish(null);
    tileImages.set(key, created);
    entry = created;
    if (src.startsWith("asset:")) {
      if (!runtime) created.finish(null);
      else
        void runtime
          .open(src.slice(6))
          .then((lease) => {
            if (!created.settled && !runtime.disposed) image.src = lease.src;
          })
          .catch(() => created.finish(null));
    } else image.src = src;
  }
  const current = entry;
  current.leases += 1;
  diagnostics.tileImageLeases += 1;
  pruneTileImages();
  let released = false;
  return {
    image: current.loaded ? current.image : null,
    ready: current.ready,
    release: () => {
      if (released) return;
      released = true;
      current.leases -= 1;
      diagnostics.tileImageLeases -= 1;
      if (!current.leases && !current.settled) {
        current.finish(null);
        if (tileImages.get(key) === current) tileImages.delete(key);
      }
      pruneTileImages();
    },
  };
}

function imageFromUrl(
  src: string,
  signal: AbortSignal = cacheController.signal,
): Promise<HTMLImageElement> {
  if (signal.aborted) return Promise.reject(signal.reason);
  diagnostics.imageLoads += 1;
  diagnostics.pendingImages += 1;
  return new Promise((resolve, reject) => {
    const image = new Image();
    let settled = false;
    const finish = (error?: Error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      diagnostics.pendingImages -= 1;
      image.onload = null;
      image.onerror = null;
      signal.removeEventListener("abort", abort);
      if (error) {
        image.src = "";
        reject(error);
      } else resolve(image);
    };
    const abort = () => finish(new Error("pixel_room.scene_closed"));
    signal.addEventListener("abort", abort, { once: true });
    const timeout = setTimeout(
      () => finish(new Error("Image timed out")),
      10_000,
    );
    image.onload = () => {
      if (
        !image.naturalWidth ||
        !image.naturalHeight ||
        image.naturalWidth * image.naturalHeight > 16_777_216
      ) {
        finish(new Error("Image dimensions exceed the preview budget"));
      } else {
        image.decode().then(
          () => finish(),
          () => finish(),
        );
      }
    };
    image.onerror = () => finish(new Error("Image unavailable"));
    image.src = src;
  });
}

function canvas(width: number, height: number) {
  const element = document.createElement("canvas");
  element.width = width;
  element.height = height;
  const context = element.getContext("2d", { willReadFrequently: true });
  if (!context) throw new Error("Canvas unavailable");
  context.imageSmoothingEnabled = false;
  return { element, context };
}

function bitmap(element: HTMLCanvasElement, fallback = false): SpriteBitmap {
  return {
    src: element.toDataURL("image/png"),
    width: element.width,
    height: element.height,
    fallback,
  };
}

/** Export through the same scoped image owner and decoder as the scene, never an arbitrary URL. */
export async function exportSceneCharacterImage(source: string, runtime?: SceneAssetRuntime): Promise<string> {
  const signal = runtime?.signal ?? cacheController.signal;
  signal.throwIfAborted();
  const maxEncoded = Math.ceil(MAX_CHARACTER_IMAGE_BYTES / 3) * 4 + 22;
  if (source.startsWith("data:image/png;base64,")) {
    if (source.length > maxEncoded) throw new Error("角色图片超过导出大小限制。");
    return source;
  }
  let src: string;
  if (source.startsWith("asset:") && runtime) src = (await runtime.open(source.slice(6))).src;
  else if (isBuiltinCharacterImage(source)) src = source;
  else throw new Error("角色图片来源不可导出。");
  signal.throwIfAborted();
  const image = await imageFromUrl(src, signal);
  const { element, context } = canvas(image.naturalWidth, image.naturalHeight);
  try {
    context.drawImage(image, 0, 0);
    const encoded = element.toDataURL("image/png");
    signal.throwIfAborted();
    if (!encoded.startsWith("data:image/png;base64,") || encoded.length > maxEncoded) {
      throw new Error("角色图片超过导出大小限制。");
    }
    return encoded;
  } finally {
    element.width = 0;
    element.height = 0;
  }
}

export async function exportSceneCharacterPackage(character: CharacterDefinition, runtime?: SceneAssetRuntime): Promise<string> {
  const portable = await mapCharacterImages({
    ...character,
    // Built-in downloads use the original package ID, never the reserved runtime ID.
    id: BUILTIN_CHARACTER_IDS.includes(character.id) ? character.id.slice("builtin:".length) : character.id,
  }, source => exportSceneCharacterImage(source, runtime));
  runtime?.signal.throwIfAborted();
  return serializeCharacterPackage(portable);
}

function alphaBounds(
  pixels: Uint8ClampedArray,
  atlasWidth: number,
  x: number,
  y: number,
  width: number,
  height: number,
) {
  let left = width;
  let top = height;
  let right = -1;
  let bottom = -1;
  for (let cy = 0; cy < height; cy += 1) {
    for (let cx = 0; cx < width; cx += 1) {
      if ((pixels[((y + cy) * atlasWidth + x + cx) * 4 + 3] ?? 0) <= 12)
        continue;
      left = Math.min(left, cx);
      top = Math.min(top, cy);
      right = Math.max(right, cx);
      bottom = Math.max(bottom, cy);
    }
  }
  if (right < left || bottom < top) return null;
  return {
    x: x + left,
    y: y + top,
    width: right - left + 1,
    height: bottom - top + 1,
  };
}

function artAtlas(definition: ArtAtlas): Promise<Map<string, SpriteBitmap>> {
  const existing = artAtlases.get(definition.source);
  if (existing) return existing;
  const pending = imageFromUrl(definition.source).then((image) => {
    const source = canvas(image.naturalWidth, image.naturalHeight);
    source.context.drawImage(image, 0, 0);
    const pixels = source.context.getImageData(
      0,
      0,
      source.element.width,
      source.element.height,
    ).data;
    const result = new Map<string, SpriteBitmap>();
    for (let row = 0; row < definition.rows.length; row++) {
      const edges = definition.columnEdges[row];
      const rowName = definition.rows[row]!;
      const directions =
        definition.columnDirections?.[rowName] ?? ART_DIRECTIONS;
      const top = definition.rowEdges[row],
        bottom = definition.rowEdges[row + 1];
      if (!edges || top === undefined || bottom === undefined)
        throw new Error("Invalid official atlas bands");
      for (let column = 0; column < directions.length; column++) {
        const left = edges[column],
          right = edges[column + 1];
        if (left === undefined || right === undefined)
          throw new Error("Invalid official atlas columns");
        const x = Math.round((left * image.naturalWidth) / definition.width);
        const endX = Math.round(
          (right * image.naturalWidth) / definition.width,
        );
        const y = Math.round((top * image.naturalHeight) / definition.height);
        const endY = Math.round(
          (bottom * image.naturalHeight) / definition.height,
        );
        const bounds = alphaBounds(
          pixels,
          image.naturalWidth,
          x,
          y,
          endX - x,
          endY - y,
        );
        if (!bounds)
          throw new Error(
            `Empty official sprite: ${definition.rows[row]}:${directions[column]}`,
          );
        const scale = Math.min(1, 144 / Math.max(bounds.width, bounds.height));
        const frame = canvas(
          Math.max(1, Math.round(bounds.width * scale)),
          Math.max(1, Math.round(bounds.height * scale)),
        );
        frame.context.drawImage(
          source.element,
          bounds.x,
          bounds.y,
          bounds.width,
          bounds.height,
          0,
          0,
          frame.element.width,
          frame.element.height,
        );
        result.set(
          `${definition.rows[row]}:${directions[column]}`,
          bitmap(frame.element),
        );
        diagnostics.atlasCrops += 1;
      }
    }
    return result;
  });
  artAtlases.set(definition.source, pending);
  return pending;
}

async function officialFurnitureSprite(
  key: string,
  direction: Direction,
): Promise<SpriteBitmap | null> {
  const definition = furnitureArtAtlas(key);
  if (!definition) return null;
  const normalized = key === "cabinet" ? "sideboard" : key;
  try {
    return (
      (await artAtlas(definition.atlas)).get(`${normalized}:${direction}`) ??
      null
    );
  } catch {
    return null;
  }
}

function cached(
  key: string,
  create: () => Promise<SpriteBitmap>,
  runtime?: SceneAssetRuntime,
) {
  if (runtime) return runtime.cached(key, create);
  const existing = sprites.get(key);
  if (existing) {
    sprites.delete(key);
    sprites.set(key, existing);
    return existing;
  }
  const pending = create().then(async (sprite) => {
    if (!decodedBitmaps.has(sprite)) {
      await imageFromUrl(sprite.src);
      decodedBitmaps.add(sprite);
    }
    return sprite;
  });
  sprites.set(key, pending);
  if (sprites.size > MAX_IMAGES) sprites.delete(sprites.keys().next().value!);
  return pending;
}

function missingSprite(): SpriteBitmap {
  diagnostics.fallbacks += 1;
  const { element, context: c } = canvas(32, 40);
  c.fillStyle = "#6b7280";
  c.fillRect(2, 2, 28, 36);
  c.fillStyle = "#d1d5db";
  c.fillRect(4, 4, 24, 32);
  c.fillStyle = "#b45353";
  c.fillRect(14, 10, 4, 13);
  c.fillRect(14, 27, 4, 4);
  return bitmap(element, true);
}

function furnitureKey(image: string) {
  const value = image.replace(
    /^(?:atlas:furniture:|furniture:|builtin:|f:)/,
    "",
  );
  return furnitureArtAtlas(value) ? value : null;
}

async function importedSprite(src: string): Promise<SpriteBitmap> {
  if (retiredImageSources.has(src)) throw new Error("Retired built-in image");
  const image = await imageFromUrl(src);
  const { element, context } = canvas(image.naturalWidth, image.naturalHeight);
  context.drawImage(image, 0, 0);
  let pixels: Uint8ClampedArray;
  try {
    pixels = context.getImageData(0, 0, element.width, element.height).data;
  } catch {
    // A cross-origin image can be displayed even when canvas pixels are unreadable.
    return {
      src,
      width: image.naturalWidth,
      height: image.naturalHeight,
      fallback: false,
    };
  }
  const bounds = alphaBounds(
    pixels,
    element.width,
    0,
    0,
    element.width,
    element.height,
  );
  if (!bounds) throw new Error("Empty image");
  const crop = canvas(bounds.width, bounds.height);
  crop.context.drawImage(
    element,
    bounds.x,
    bounds.y,
    bounds.width,
    bounds.height,
    0,
    0,
    bounds.width,
    bounds.height,
  );
  return bitmap(crop.element);
}

function renderingAvatar(avatar: Avatar): Avatar {
  const images = [
    avatar.customImage,
    ...Object.values(avatar.directionImages ?? {}),
    ...Object.values(avatar.animations ?? {}).flatMap((clip) => [
      ...clip.frames,
      ...Object.values(clip.directions ?? {}).flat(),
    ]),
  ];
  // Materialized custom library entries must not be resolved against the built-in-only library.
  if (
    avatar.characterId &&
    images.some((source) => source && !source.startsWith("anim:actor:"))
  )
    return avatar;
  return resolveAvatarCharacter(avatar);
}

function actorAnimationSource(
  asset: AnimationAsset,
  avatar: Avatar,
): string | undefined {
  const frames = avatarAnimationClip(
    avatar,
    asset.action ?? "idle",
    asset.direction,
  )?.frames;
  const frame = frames?.[Math.min(asset.frame, frames.length - 1)];
  if (frame && !frame.startsWith("anim:actor:")) return frame;
  return [avatarStaticImage(avatar, asset.direction), avatar.customImage].find(
    (source) => source && !source.startsWith("anim:actor:"),
  );
}

async function frameImage(
  src: string,
  runtime?: SceneAssetRuntime,
  measureBody = false,
): Promise<SpriteBitmap> {
  if (!src || retiredImageSources.has(src))
    throw new Error("Frame unavailable");
  let width: number | undefined;
  let height: number | undefined;
  if (src.startsWith("asset:")) {
    if (!runtime) throw new Error("pixel_room.scene_asset_port_missing");
    const lease = await runtime.open(src.slice(6));
    src = lease.src;
    width = lease.width;
    height = lease.height;
  }
  const image = await imageFromUrl(src, runtime?.signal);
  const sprite: SpriteBitmap = {
    src,
    width: width ?? image.naturalWidth,
    height: height ?? image.naturalHeight,
    fallback: false,
  };
  if (measureBody) {
    try {
      const source = canvas(sprite.width, sprite.height);
      source.context.drawImage(image, 0, 0, sprite.width, sprite.height);
      const bounds = alphaBounds(
        source.context.getImageData(0, 0, sprite.width, sprite.height).data,
        sprite.width,
        0,
        0,
        sprite.width,
        sprite.height,
      );
      if (bounds) sprite.visibleBounds = bounds;
    } catch {
      // Unreadable pixels still render; layout falls back to the fitted image region.
    }
  }
  decodedBitmaps.add(sprite);
  return sprite;
}

async function officialFurnitureAnimationFrame(
  asset: AnimationAsset,
): Promise<SpriteBitmap | null> {
  const base = await officialFurnitureSprite(asset.id, asset.direction);
  if (!base) return null;
  const frame = asset.frame;
  const kind = asset.id;
  // A hidden screen/flame does not change the rear silhouette merely to manufacture motion.
  if (
    kind === "chair" ||
    kind === "cabinet" ||
    (kind === "tv" && asset.direction !== "down") ||
    (kind === "fireplace" && asset.direction !== "down") ||
    (kind !== "lamp" && frame === 1) ||
    (kind === "lamp" && frame === 0)
  )
    return base;
  const image = await imageFromUrl(base.src);
  const target = canvas(base.width, base.height);
  const c = target.context;
  c.drawImage(image, 0, 0);
  const tv = kind === "tv";
  const lamp = kind === "lamp";
  const region = lamp
    ? { x: 0.04, y: 0.02, width: 0.92, height: 0.38 }
    : tv
      ? { x: 0.19, y: 0.075, width: 0.65, height: 0.4 }
      : { x: 0.27, y: 0.6, width: 0.43, height: 0.24 };
  const x = Math.round(base.width * region.x);
  const y = Math.round(base.height * region.y);
  const width = Math.round(base.width * region.width);
  const height = Math.round(base.height * region.height);
  c.save();
  c.globalCompositeOperation = "source-atop";
  c.beginPath();
  c.rect(x, y, width, height);
  c.clip();
  if (lamp) {
    c.fillStyle = "#ffe1a85c";
    c.fillRect(x, y, width, height);
  } else if (frame === 0) {
    c.fillStyle = tv ? "#243134" : "#322823";
    c.fillRect(x, y, width, height);
  } else {
    const shift = frame % 2 ? -2 : 2;
    c.drawImage(
      image,
      x,
      y,
      width,
      height,
      x + (tv ? shift : 0),
      y + (tv ? 0 : shift),
      width,
      height,
    );
  }
  c.restore();
  return bitmap(target.element);
}

async function furnitureAnimationSprite(
  asset: AnimationAsset,
): Promise<SpriteBitmap> {
  diagnostics.generatedFrames += 1;
  return (await officialFurnitureAnimationFrame(asset)) ?? missingSprite();
}

/** Animation imports keep padding; trimming each frame would move the foot anchor. */
export function resolveFrameSprite(
  image: string,
  fallback: "furniture" | "avatar" = "furniture",
  avatar?: Avatar,
  direction: Direction = "down",
  finalFallback = false,
  runtime?: SceneAssetRuntime,
): Promise<SpriteBitmap> {
  image = Object.hasOwn(legacyImageAliases, image)
    ? legacyImageAliases[image]!
    : image;
  const asset = parseAnimationAsset(image);
  const kind = asset?.kind === "actor" ? "avatar" : fallback;
  const current = avatar
    ? renderingAvatar(avatar)
    : asset?.kind === "actor"
      ? renderingAvatar({
          id: asset.id as ActorId,
          sprite: asset.id as ActorId,
          name: "",
          accent: "#557d80",
        })
      : undefined;
  const facing = asset?.kind === "actor" ? asset.direction : direction;
  if (asset?.kind === "actor" && current)
    image = actorAnimationSource(asset, current) ?? "";
  const sources = current
    ? [avatarStaticImage(current, facing), current.customImage]
    : [];
  const actorKey = current
    ? JSON.stringify([current.characterId, current.sprite, facing, ...sources])
    : "";
  return cached(
    `frame:${kind}:${image}:${actorKey}:${finalFallback}`,
    async () => {
      try {
        const art = parseArtAssetReference(image);
        if (art) {
          const official = await officialFurnitureSprite(
            art.key,
            art.direction,
          );
          return official ?? missingSprite();
        }
        if (asset?.kind === "furniture")
          return await furnitureAnimationSprite(asset);
        const key = furnitureKey(image);
        if (key) return await resolveFurnitureSprite(image, runtime);
        return await frameImage(image, runtime, kind === "avatar");
      } catch {
        // Try a finite set of whole static images, never recursively follow legacy frame references.
        if (kind === "avatar" && !finalFallback)
          for (const source of new Set(sources)) {
            if (!source || source === image || source.startsWith("anim:actor:"))
              continue;
            try {
              return await frameImage(source, runtime, true);
            } catch {
              /* Continue to the next static source. */
            }
          }
        return missingSprite();
      }
    },
    runtime,
  );
}

export function resolveFurnitureSprite(
  image: string,
  runtime?: SceneAssetRuntime,
): Promise<SpriteBitmap> {
  if (Object.hasOwn(legacyImageAliases, image))
    return resolveFrameSprite(
      legacyImageAliases[image]!,
      "furniture",
      undefined,
      "down",
      false,
      runtime,
    );
  if (parseArtAssetReference(image))
    return resolveFrameSprite(
      image,
      "furniture",
      undefined,
      "down",
      false,
      runtime,
    );
  if (parseAnimationAsset(image))
    return resolveFrameSprite(
      image,
      "furniture",
      undefined,
      "down",
      false,
      runtime,
    );
  const key = furnitureKey(image);
  return cached(
    `furniture:${image}`,
    async () => {
      try {
        if (key) {
          const official = await officialFurnitureSprite(key, "down");
          return official ?? missingSprite();
        }
        if (image.startsWith("asset:")) return await frameImage(image, runtime);
        if (image) return await importedSprite(image);
      } catch {
        // Static placeholders keep editing possible when an optional bitmap is missing.
      }
      return missingSprite();
    },
    runtime,
  );
}

export function resolveAvatarSprite(
  avatar: Avatar,
  direction: Direction = "down",
  runtime?: SceneAssetRuntime,
): Promise<SpriteBitmap> {
  const current = renderingAvatar(avatar);
  return resolveFrameSprite(
    avatarStaticImage(current, direction) ?? "",
    "avatar",
    current,
    direction,
    false,
    runtime,
  );
}
