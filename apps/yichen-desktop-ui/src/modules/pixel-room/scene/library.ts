import type { ActorId } from "./types.js";

export const LIBRARY_PAGE_SIZE = 20;
export const LIBRARY_KINDS = ["terrain", "furniture", "characters"] as const;
export type LibraryKind = (typeof LIBRARY_KINDS)[number];
export interface LibraryFolder {
  id: string;
  name: string;
  itemIds: string[];
}
export interface LibraryCollection {
  favorites: string[];
  folders: LibraryFolder[];
}
export type LibraryOrganization = Partial<
  Record<ActorId, Partial<Record<LibraryKind, LibraryCollection>>>
>;

const ACTORS: ActorId[] = ["me", "lin", "qing", "beichen"];
const MAX_FOLDERS = 64;
const MAX_REFERENCES = 4096;
const EMPTY_COLLECTION: LibraryCollection = { favorites: [], folders: [] };
Object.freeze(EMPTY_COLLECTION.favorites);
Object.freeze(EMPTY_COLLECTION.folders);
Object.freeze(EMPTY_COLLECTION);

function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value))
    throw new Error("素材分类必须是对象");
  return value as Record<string, unknown>;
}

function reference(value: unknown): string {
  if (typeof value !== "string" || !/^[a-zA-Z0-9_.:-]{1,100}$/.test(value))
    throw new Error("素材分类包含无效编号");
  return value;
}

function references(value: unknown): string[] {
  if (!Array.isArray(value) || value.length > MAX_REFERENCES)
    throw new Error("素材分类引用数量无效");
  return [...new Set(value.map(reference))];
}

function folderName(value: unknown): string {
  if (typeof value !== "string" || !value.trim() || value.trim().length > 32)
    throw new Error("分类名称需要 1 至 32 个字符");
  return value.trim();
}

export function normalizeLibraryOrganization(
  input: unknown,
): LibraryOrganization {
  if (input === undefined) return {};
  const source = record(input);
  if (Object.keys(source).some((key) => !ACTORS.includes(key as ActorId)))
    throw new Error("素材分类的用户不存在");
  const result: LibraryOrganization = {};
  for (const actor of ACTORS) {
    if (source[actor] === undefined) continue;
    const collections = record(source[actor]);
    if (
      Object.keys(collections).some(
        (key) => !LIBRARY_KINDS.includes(key as LibraryKind),
      )
    )
      throw new Error("素材分类的类型不存在");
    const normalized: Partial<Record<LibraryKind, LibraryCollection>> = {};
    for (const kind of LIBRARY_KINDS) {
      if (collections[kind] === undefined) continue;
      const collection = record(collections[kind]);
      const favorites = references(collection.favorites ?? []);
      if (
        !Array.isArray(collection.folders) ||
        collection.folders.length > MAX_FOLDERS
      )
        throw new Error("每类素材最多保存 64 个分类");
      const folders = collection.folders.map((value) => {
        const folder = record(value);
        return {
          id: reference(folder.id),
          name: folderName(folder.name),
          itemIds: references(folder.itemIds ?? []),
        };
      });
      if (new Set(folders.map((folder) => folder.id)).size !== folders.length)
        throw new Error("分类编号不能重复");
      if (new Set(folders.map((folder) => folder.name)).size !== folders.length)
        throw new Error("分类名称不能重复");
      if (
        folders.reduce(
          (count, folder) => count + folder.itemIds.length,
          favorites.length,
        ) > MAX_REFERENCES
      )
        throw new Error("每类素材的分类引用总数不能超过 4096");
      normalized[kind] = { favorites, folders };
    }
    result[actor] = normalized;
  }
  return result;
}

export function getLibraryCollection(
  organization: LibraryOrganization | undefined,
  actor: ActorId,
  kind: LibraryKind,
): LibraryCollection {
  return organization?.[actor]?.[kind] ?? EMPTY_COLLECTION;
}

export function withLibraryCollection(
  organization: LibraryOrganization | undefined,
  actor: ActorId,
  kind: LibraryKind,
  collection: LibraryCollection,
): LibraryOrganization {
  return {
    ...organization,
    [actor]: { ...organization?.[actor], [kind]: collection },
  };
}

export function addLibraryFolder(
  collection: LibraryCollection,
  name: string,
  id: string,
): LibraryCollection {
  const cleanName = folderName(name);
  const cleanId = reference(id);
  if (collection.folders.length >= MAX_FOLDERS)
    throw new Error("每类素材最多保存 64 个分类");
  if (
    collection.folders.some(
      (folder) => folder.id === cleanId || folder.name === cleanName,
    )
  )
    throw new Error("分类名称或编号已存在");
  return {
    ...collection,
    folders: [
      ...collection.folders,
      { id: cleanId, name: cleanName, itemIds: [] },
    ],
  };
}

export function renameLibraryFolder(
  collection: LibraryCollection,
  id: string,
  name: string,
): LibraryCollection {
  const cleanName = folderName(name);
  if (!collection.folders.some((folder) => folder.id === id))
    throw new Error("这个分类已不存在");
  if (
    collection.folders.some(
      (folder) => folder.id !== id && folder.name === cleanName,
    )
  )
    throw new Error("分类名称已存在");
  return {
    ...collection,
    folders: collection.folders.map((folder) =>
      folder.id === id ? { ...folder, name: cleanName } : folder,
    ),
  };
}

export function removeLibraryFolder(
  collection: LibraryCollection,
  id: string,
): LibraryCollection {
  return {
    ...collection,
    folders: collection.folders.filter((folder) => folder.id !== id),
  };
}

export function toggleLibraryFavorite(
  collection: LibraryCollection,
  id: string,
): LibraryCollection {
  reference(id);
  return {
    ...collection,
    favorites: collection.favorites.includes(id)
      ? collection.favorites.filter((item) => item !== id)
      : [...collection.favorites, id],
  };
}

export function toggleLibraryFolderItem(
  collection: LibraryCollection,
  folderId: string,
  itemId: string,
): LibraryCollection {
  reference(itemId);
  if (!collection.folders.some((folder) => folder.id === folderId))
    throw new Error("这个分类已不存在");
  return {
    ...collection,
    folders: collection.folders.map((folder) =>
      folder.id !== folderId
        ? folder
        : {
            ...folder,
            itemIds: folder.itemIds.includes(itemId)
              ? folder.itemIds.filter((id) => id !== itemId)
              : [...folder.itemIds, itemId],
          },
    ),
  };
}

export function filterLibraryItems<T extends { id: string }>(
  items: readonly T[],
  collection: LibraryCollection,
  scope: string,
): T[] {
  if (scope === "all") return [...items];
  const ids = new Set(
    scope === "favorites"
      ? collection.favorites
      : (collection.folders.find((folder) => `folder:${folder.id}` === scope)
          ?.itemIds ?? []),
  );
  return items.filter((item) => ids.has(item.id));
}

export function paginateLibraryItems<T>(
  items: readonly T[],
  requestedPage: number,
): { items: T[]; page: number; pageCount: number; total: number } {
  const pageCount = Math.max(1, Math.ceil(items.length / LIBRARY_PAGE_SIZE));
  const page = Number.isFinite(requestedPage)
    ? Math.min(pageCount, Math.max(1, Math.floor(requestedPage)))
    : 1;
  return {
    items: items.slice(
      (page - 1) * LIBRARY_PAGE_SIZE,
      page * LIBRARY_PAGE_SIZE,
    ),
    page,
    pageCount,
    total: items.length,
  };
}
