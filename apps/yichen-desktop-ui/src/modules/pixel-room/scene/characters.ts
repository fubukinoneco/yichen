import { DIRECTIONS } from "./animation.js";
import {
  BUILTIN_CHARACTER_DATA,
  BUILTIN_CHARACTER_PACKAGE_HREFS,
} from "./builtin-character-data.js";
import {
  ACTOR_ACTIONS,
  type ActorActionId,
  type ActorId,
  type AnimationClip,
  type Avatar,
  type CharacterDefinition,
  type Direction,
  type Point,
  type SceneDocument,
} from "./types.js";

export const CHARACTER_PACKAGE_FORMAT = "yichen-pixel-character";
export const MAX_CHARACTER_IMAGE_BYTES = 1_400_000;
export const MAX_CHARACTER_PACKAGE_BYTES = 12 * 1024 * 1024;
export const MAX_CUSTOM_CHARACTERS = 64;
export const DEFAULT_CHARACTER_ID = "builtin:campus-boy-shirt";
export const BUILTIN_CHARACTER_IDS: readonly string[] = Object.freeze([
  ...BUILTIN_CHARACTER_DATA.map((character) => character.id),
]);
const validatedCharacters = new WeakSet<object>();

function freezeCharacter(character: CharacterDefinition): CharacterDefinition {
  if (character.canvasSize) Object.freeze(character.canvasSize);
  for (const directions of Object.values(character.contactPoints ?? {})) {
    for (const point of Object.values(directions)) Object.freeze(point);
    Object.freeze(directions);
  }
  if (character.contactPoints) Object.freeze(character.contactPoints);
  if (character.directionImages) Object.freeze(character.directionImages);
  for (const clip of Object.values(character.animations ?? {})) {
    Object.freeze(clip.frames);
    for (const frames of Object.values(clip.directions ?? {}))
      Object.freeze(frames);
    if (clip.directions) Object.freeze(clip.directions);
    Object.freeze(clip);
  }
  if (character.animations) Object.freeze(character.animations);
  return Object.freeze(character);
}

// Trusted build-time URLs stay out of the portable PNG-only import path and saved maps.
const builtinCharacters = BUILTIN_CHARACTER_DATA.map((character) =>
  freezeCharacter({
    ...character,
    canvasSize: { width: 128, height: 128 },
    contactPoints: builtinContactPoints(character.id),
  }),
);

const builtinCharacterImages = new Set(builtinCharacters.flatMap(character => [
  character.image,
  ...Object.values(character.directionImages ?? {}),
  ...Object.values(character.animations ?? {}).flatMap(clip => [
    ...clip.frames, ...Object.values(clip.directions ?? {}).flat(),
  ]),
]));

export function isBuiltinCharacterImage(source: string): boolean {
  return builtinCharacterImages.has(source);
}

function builtinContactPoints(
  id: string,
): NonNullable<CharacterDefinition["contactPoints"]> {
  const child = id.includes("child-");
  const sitY = child ? 0.859 : 0.828;
  const seated = {
    down: { x: 0.5, y: sitY },
    up: { x: 0.5, y: sitY },
    left: { x: 0.609, y: sitY },
    right: { x: 0.391, y: sitY },
  };
  return {
    idle: Object.fromEntries(
      DIRECTIONS.map((direction) => [direction, { x: 0.5, y: 124 / 128 }]),
    ),
    sit: seated,
    "work-seated": { ...seated },
    lie: {
      down: { x: 0.5, y: 0.75 },
      up: { x: 0.5, y: 0.75 },
      left: { x: 0.54, y: 0.84 },
      right: { x: 0.46, y: 0.84 },
    },
  };
}

const compatibleCharacters = new Map(
  builtinCharacters.map((character) => [character.id, character]),
);
export function defaultCharacterId(_sprite: ActorId): string {
  return DEFAULT_CHARACTER_ID;
}

export function getBuiltinCharacterPackageHref(id: string): string | undefined {
  return Object.hasOwn(BUILTIN_CHARACTER_PACKAGE_HREFS, id)
    ? BUILTIN_CHARACTER_PACKAGE_HREFS[id]
    : undefined;
}

export function getCharacterLibrary(
  document: Pick<SceneDocument, "characters">,
): CharacterDefinition[] {
  return [
    ...new Map(
      [...builtinCharacters, ...(document.characters ?? [])].map(
        (character) => [character.id, character],
      ),
    ).values(),
  ];
}

/** Stored avatars keep only identity and a library reference, never a copy of its frames. */
export function selectCharacter(avatar: Avatar, characterId: string): Avatar {
  const {
    customImage: _image,
    canvasSize: _canvas,
    directionImages: _directions,
    animations: _animations,
    appearance: _appearance,
    contactPoints: _contacts,
    ...identity
  } = avatar;
  return { ...identity, characterId };
}

/** Materialize a rendering view without changing the saved avatar or library. */
export function applyCharacter(
  avatar: Avatar,
  character: CharacterDefinition,
): Avatar {
  const overrides =
    avatar.characterId === character.id ? avatar.contactPoints : undefined;
  const contactPoints = { ...character.contactPoints };
  for (const action of ACTOR_ACTIONS)
    if (overrides?.[action])
      contactPoints[action] = {
        ...contactPoints[action],
        ...overrides[action],
      };
  return {
    ...selectCharacter(avatar, character.id),
    customImage: character.image,
    canvasSize: character.canvasSize ?? { width: 128, height: 128 },
    ...(character.directionImages
      ? { directionImages: character.directionImages }
      : {}),
    ...(character.animations ? { animations: character.animations } : {}),
    ...(Object.keys(contactPoints).length ? { contactPoints } : {}),
  };
}

export function resolveAvatarCharacter(
  avatar: Avatar,
  library: readonly CharacterDefinition[] = builtinCharacters,
): Avatar {
  if (!avatar.characterId) {
    const images = [
      avatar.customImage,
      ...Object.values(avatar.directionImages ?? {}),
      ...Object.values(avatar.animations ?? {}).flatMap((clip) => [
        ...clip.frames,
        ...Object.values(clip.directions ?? {}).flat(),
      ]),
    ];
    // Keep user-authored whole images; retired built-in parts are display-only aliases to the new library.
    if (images.some((source) => source && !source.startsWith("anim:actor:")))
      return avatar;
  }
  const characterId = avatar.characterId ?? defaultCharacterId(avatar.sprite);
  const character =
    library.find((character) => character.id === characterId) ??
    compatibleCharacters.get(characterId) ??
    compatibleCharacters.get(defaultCharacterId(avatar.sprite))!;
  return applyCharacter(avatar, character);
}

/** Character clips never borrow another direction's animated frames. */
export function avatarAnimationClip(
  avatar: Pick<Avatar, "animations">,
  action: ActorActionId,
  direction: Direction,
): AnimationClip | undefined {
  const clip = avatar.animations?.[action];
  if (!clip) return undefined;
  const frames =
    clip.directions?.[direction] ??
    (direction === "down" ? clip.frames : undefined);
  if (!frames?.length) return undefined;
  return { ...clip, frames, directions: undefined };
}

export function avatarStaticImage(
  avatar: Pick<Avatar, "customImage" | "directionImages">,
  direction: Direction,
): string | undefined {
  return avatar.directionImages?.[direction] ?? avatar.customImage;
}

function invalid(message: string): never {
  throw new Error(`角色导入失败：${message}`);
}

export function parseCharacterContactPoints(
  input: unknown,
): CharacterDefinition["contactPoints"] {
  if (input === undefined) return undefined;
  const result: NonNullable<CharacterDefinition["contactPoints"]> = {};
  for (const [action, directions] of Object.entries(record(input, "接触点"))) {
    if (!ACTOR_ACTIONS.includes(action as ActorActionId))
      invalid(`接触点不支持动作 ${action}`);
    const values: Partial<Record<Direction, Point>> = {};
    for (const [direction, value] of Object.entries(
      record(directions, "接触点朝向"),
    )) {
      if (!DIRECTIONS.includes(direction as Direction))
        invalid(`接触点不支持朝向 ${direction}`);
      const point = record(value, "接触点坐标");
      if (
        typeof point.x !== "number" ||
        !Number.isFinite(point.x) ||
        point.x < 0 ||
        point.x > 1 ||
        typeof point.y !== "number" ||
        !Number.isFinite(point.y) ||
        point.y < 0 ||
        point.y > 1
      )
        invalid("接触点坐标应在 0 至 1 之间");
      values[direction as Direction] = { x: point.x, y: point.y };
    }
    result[action as ActorActionId] = values;
  }
  return result;
}

/** Imported PNG canvas dimensions are read from the fixed header, never by scanning pixels. */
export function avatarCanvasSize(
  avatar: Pick<Avatar, "customImage" | "canvasSize">,
): PngSize {
  if (
    avatar.canvasSize &&
    Number.isFinite(avatar.canvasSize.width) &&
    Number.isFinite(avatar.canvasSize.height) &&
    avatar.canvasSize.width > 0 &&
    avatar.canvasSize.height > 0
  )
    return avatar.canvasSize;
  const source = avatar.customImage;
  if (source?.startsWith("data:image/png;base64,")) {
    try {
      const header = atob(source.slice(22, 66));
      const dimension = (offset: number) =>
        [...header.slice(offset, offset + 4)].reduce(
          (value, byte) => value * 256 + byte.charCodeAt(0),
          0,
        );
      const width = dimension(16),
        height = dimension(20);
      if (width > 0 && height > 0 && width <= 512 && height <= 512)
        return { width, height };
    } catch {
      /* Invalid legacy images keep the square static fallback. */
    }
  }
  return { width: 128, height: 128 };
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value))
    invalid(`${label}格式不正确`);
  return value as Record<string, unknown>;
}

function boundedText(value: unknown, label: string, limit: number): string {
  if (
    typeof value !== "string" ||
    !value.trim() ||
    value.length > limit ||
    Array.from(value).some((character) => {
      const code = character.charCodeAt(0);
      return code < 32 && code !== 9 && code !== 10 && code !== 13;
    })
  )
    invalid(`${label}应为不超过 ${limit} 字的有效文字`);
  return value;
}

function documentId(value: unknown): string {
  const result = boundedText(value, "角色编号", 100);
  if (!/^[A-Za-z0-9._:-]+$/.test(result))
    invalid("角色编号只允许字母、数字和 . _ : -");
  if (result.startsWith("builtin:") || BUILTIN_CHARACTER_IDS.includes(result))
    invalid("不能覆盖内置角色编号");
  return result;
}

interface PngSize {
  width: number;
  height: number;
}

function pngSize(source: unknown): PngSize {
  if (
    typeof source !== "string" ||
    source.length > Math.ceil(MAX_CHARACTER_IMAGE_BYTES / 3) * 4 + 22
  )
    invalid("单张角色图片不能超过 1,400,000 字节");
  const match = /^data:image\/png;base64,([A-Za-z0-9+/]+={0,2})$/.exec(source);
  if (!match?.[1] || match[1].length % 4)
    invalid("角色图片只允许嵌入式 PNG 静态图片，不允许网址、SVG 或动画文件");
  let bytes: Uint8Array;
  try {
    bytes = Uint8Array.from(atob(match[1]), (character) =>
      character.charCodeAt(0),
    );
  } catch {
    invalid("PNG 编码损坏");
  }
  if (bytes!.length > MAX_CHARACTER_IMAGE_BYTES)
    invalid("单张角色图片不能超过 1,400,000 字节");
  const signature = [137, 80, 78, 71, 13, 10, 26, 10];
  if (
    bytes!.length < 45 ||
    signature.some((value, index) => bytes![index] !== value)
  )
    invalid("PNG 文件头损坏");
  const view = new DataView(
    bytes!.buffer,
    bytes!.byteOffset,
    bytes!.byteLength,
  );
  let offset = 8,
    header = false,
    pixels = false,
    end = false;
  while (offset + 12 <= bytes!.length) {
    const length = view.getUint32(offset);
    const kind = String.fromCharCode(
      ...bytes!.subarray(offset + 4, offset + 8),
    );
    if (length > bytes!.length - offset - 12) invalid("PNG 数据块损坏");
    if (offset === 8 && (kind !== "IHDR" || length !== 13))
      invalid("PNG 缺少正确的尺寸头");
    if (kind === "IHDR") {
      if (header || offset !== 8) invalid("PNG 尺寸头重复");
      header = true;
    }
    if (kind === "acTL" || kind === "fcTL" || kind === "fdAT")
      invalid("角色帧必须使用静态 PNG，不允许 APNG");
    if (kind === "IDAT" && length) pixels = true;
    offset += length + 12;
    if (kind === "IEND") {
      if (length || offset !== bytes!.length) invalid("PNG 结束数据块损坏");
      end = true;
      break;
    }
  }
  if (!header || !pixels || !end) invalid("PNG 图片数据不完整");
  const size = { width: view.getUint32(16), height: view.getUint32(20) };
  if (
    size.width < 1 ||
    size.height < 1 ||
    size.width > 512 ||
    size.height > 512
  )
    invalid("角色画布每边应为 1 至 512 个像素");
  return size;
}

/** Validate imported assets once, not while rendering frames. */
export function parseCharacterDefinition(input: unknown): CharacterDefinition {
  if (input && typeof input === "object" && validatedCharacters.has(input))
    return input as CharacterDefinition;
  const row = record(input, "角色");
  const sizes = new Map<string, PngSize>();
  let canvas: PngSize | undefined;
  function image(value: unknown): string {
    if (typeof value !== "string") invalid("角色图片必须是 PNG");
    const size = sizes.get(value) ?? pngSize(value);
    sizes.set(value, size);
    canvas ??= size;
    if (canvas.width !== size.width || canvas.height !== size.height)
      invalid("同一角色的全部静态图和动画帧必须使用相同画布尺寸");
    return value;
  }
  function frames(value: unknown): string[] {
    if (!Array.isArray(value) || value.length > 10)
      invalid("每个动作朝向只能包含 0 至 10 帧");
    return value.map(image);
  }
  function direction(key: string): Direction {
    if (!DIRECTIONS.includes(key as Direction)) invalid(`不支持朝向 ${key}`);
    return key as Direction;
  }
  const result: CharacterDefinition = {
    id: documentId(row.id),
    name: boundedText(row.name, "角色名称", 40),
    image: image(row.image),
    canvasSize: canvas!,
  };
  if (row.contactPoints !== undefined)
    result.contactPoints = parseCharacterContactPoints(row.contactPoints);
  if (row.directionImages !== undefined) {
    result.directionImages = {};
    for (const [key, value] of Object.entries(
      record(row.directionImages, "四向静态图片"),
    ))
      result.directionImages[direction(key)] = image(value);
    if (
      result.directionImages.down &&
      result.directionImages.down !== result.image
    )
      invalid("正面静态图必须与基础 image 相同");
  }
  if (row.animations !== undefined) {
    result.animations = {};
    for (const [key, value] of Object.entries(
      record(row.animations, "标准动作组"),
    )) {
      if (!ACTOR_ACTIONS.includes(key as ActorActionId))
        invalid(`不支持标准动作 ${key}`);
      const entry = record(value, `${key} 动作`);
      const frameMs = entry.frameMs ?? 1000;
      if (
        typeof frameMs !== "number" ||
        !Number.isInteger(frameMs) ||
        frameMs < 500 ||
        frameMs > 10_000
      )
        invalid("动作帧间隔应为 500 至 10000 毫秒的整数");
      const playback = entry.playback ?? "loop";
      if (playback !== "loop" && playback !== "once")
        invalid("播放模式只允许 loop 或 once");
      const clip: AnimationClip = {
        frames: frames(entry.frames ?? []),
        frameMs,
        playback,
      };
      if (entry.directions !== undefined) {
        clip.directions = {};
        for (const [key, value] of Object.entries(
          record(entry.directions, "动画朝向"),
        ))
          clip.directions[direction(key)] = frames(value);
        if (
          entry.frames !== undefined &&
          clip.directions.down !== undefined &&
          JSON.stringify(clip.frames) !== JSON.stringify(clip.directions.down)
        )
          invalid("frames 与 directions.down 必须相同，或只填写其中一个");
        if (entry.frames === undefined && clip.directions.down !== undefined)
          clip.frames = clip.directions.down;
      }
      result.animations[key as ActorActionId] = clip;
    }
  }
  const idle = result.animations?.idle;
  for (const direction of DIRECTIONS) {
    const first = (idle?.directions?.[direction] ??
      (direction === "down" ? idle?.frames : undefined))?.[0];
    if (!first) continue;
    const staticImage =
      direction === "down" ? result.image : result.directionImages?.[direction];
    if (staticImage && staticImage !== first)
      invalid(`${direction} 静态图必须是 idle 动作的第 0 帧`);
    if (direction !== "down") {
      result.directionImages ??= {};
      result.directionImages[direction] = first;
    }
  }
  freezeCharacter(result);
  validatedCharacters.add(result);
  return result;
}

function packageSize(value: unknown): void {
  let json: string;
  try {
    json = JSON.stringify(value);
  } catch {
    invalid("角色包无法序列化");
  }
  if (
    !json! ||
    json!.length > MAX_CHARACTER_PACKAGE_BYTES ||
    new TextEncoder().encode(json!).byteLength > MAX_CHARACTER_PACKAGE_BYTES
  )
    invalid("角色包不能超过 12 MiB");
}

export function parseCharacterPackage(input: unknown): CharacterDefinition {
  packageSize(input);
  const row = record(input, "角色包");
  if (row.format !== CHARACTER_PACKAGE_FORMAT || row.version !== 1)
    invalid("只支持 yichen-pixel-character 第 1 版角色包");
  return parseCharacterDefinition(row.character);
}

export function serializeCharacterPackage(
  character: CharacterDefinition,
): string {
  const portable = parseCharacterDefinition(character);
  const result = {
    format: CHARACTER_PACKAGE_FORMAT,
    version: 1,
    character: portable,
  };
  packageSize(result);
  const json = JSON.stringify(result, null, 2);
  if (new TextEncoder().encode(json).byteLength > MAX_CHARACTER_PACKAGE_BYTES)
    invalid("角色包不能超过 12 MiB");
  return json;
}

function characterImages(character: CharacterDefinition): string[] {
  return [
    ...new Set([
      character.image,
      ...Object.values(character.directionImages ?? {}),
      ...Object.values(character.animations ?? {}).flatMap((clip) => [
        ...clip.frames,
        ...Object.values(clip.directions ?? {}).flat(),
      ]),
    ]),
  ];
}

async function decodePng(source: string, timeoutMs: number): Promise<void> {
  if (typeof Image === "undefined") invalid("图片校验需要浏览器环境");
  await new Promise<void>((resolve, reject) => {
    const image = new Image();
    let settled = false;
    const finish = (error?: string) => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      image.onload = null;
      image.onerror = null;
      if (error) {
        image.src = "";
        reject(new Error(`角色导入失败：${error}`));
      } else resolve();
    };
    const timeout = setTimeout(() => finish("PNG 图片解码超时"), timeoutMs);
    image.onload = () =>
      finish(
        image.naturalWidth > 0 && image.naturalHeight > 0
          ? undefined
          : "PNG 图片无法解码",
      );
    image.onerror = () => finish("PNG 图片无法解码");
    image.src = source;
  });
}

export async function validateCharacterImages(
  character: CharacterDefinition,
): Promise<void> {
  const sources = characterImages(character);
  const deadline = performance.now() + 20_000;
  // Two decoders bound peak memory; repeated frame references decode only once.
  let next = 0,
    failed = false;
  async function worker() {
    while (!failed && next < sources.length) {
      const source = sources[next++]!;
      const remaining = deadline - performance.now();
      if (remaining <= 0) {
        failed = true;
        invalid("角色图片校验超过 20 秒，请减少图片");
      }
      try {
        await decodePng(source, Math.min(5000, remaining));
      } catch (error) {
        failed = true;
        throw error;
      }
    }
  }
  await Promise.all([worker(), worker()]);
}

function newCharacterId(): string {
  return `character-${typeof crypto !== "undefined" && crypto.randomUUID ? crypto.randomUUID() : `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`}`;
}

export async function characterFromImage(
  name: string,
  image: string,
): Promise<CharacterDefinition> {
  const character = parseCharacterDefinition({
    id: newCharacterId(),
    name,
    image,
  });
  await validateCharacterImages(character);
  return character;
}

export async function importCharacterFile(
  file: File,
): Promise<CharacterDefinition> {
  if (file.type === "image/png" || /\.png$/i.test(file.name)) {
    if (file.size > MAX_CHARACTER_IMAGE_BYTES)
      invalid("单张角色图片不能超过 1,400,000 字节");
    const bytes = new Uint8Array(await file.arrayBuffer());
    let raw = "";
    for (const byte of bytes) raw += String.fromCharCode(byte);
    return characterFromImage(
      file.name.replace(/\.png$/i, "").slice(0, 40) || "导入角色",
      `data:image/png;base64,${btoa(raw)}`,
    );
  }
  if (file.size > MAX_CHARACTER_PACKAGE_BYTES) invalid("角色包不能超过 12 MiB");
  let value: unknown;
  try {
    value = JSON.parse(await file.text());
  } catch {
    invalid("请选择 PNG 图片或有效 JSON 角色包");
  }
  const character = parseCharacterPackage(value);
  await validateCharacterImages(character);
  return character;
}
