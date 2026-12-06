export type DisplayMode = "page" | "compact" | "audio" | "study";
export type RepeatMode = "sequence" | "all" | "one" | "shuffle";
export type ResourceRef =
  | { kind: "local"; resourceId: string; itemId: string }
  | { kind: "external"; providerId: string; resourceId: string }
  | { kind: "preview"; id: string };

import type { MediaSnapshot, MediaSource } from "../../tools/media-player/persistent-media-player.js";
export type { MediaSource, MediaSnapshot, MediaPort } from "../../tools/media-player/persistent-media-player.js";
export type { MediaPlayerStatus as MediaStatus } from "../../tools/media-player/media-player.js";
export interface ResourceInfo {
  ref: ResourceRef;
  title: string;
  subtitle?: string | undefined;
  cover?: string | undefined;
  revision: string;
  mimeType?: string;
  location?: string;
}
export type ResolveResult =
  | { status: "available"; resource: ResourceInfo; source: MediaSource;
      accept?: (() => void | Promise<void>) | undefined;
      release?: (() => void | Promise<void>) | undefined }
  | { status: "invalid"; message: string }
  | { status: "unavailable"; message: string }
  | { status: "reserved"; message: string };
export interface ResourcePort {
  resolve(ref: ResourceRef, signal: AbortSignal, instanceId: string): Promise<ResolveResult>;
  flush?(): Promise<void>;
}
export interface TextDraft {
  getText(): string;
  replaceText(text: string): string;
}
export interface TextPort { create(instanceId: string): TextDraft; }
export interface PlaylistEntry {
  id: string;
  ref: ResourceRef;
  title: string;
  subtitle?: string | undefined;
  cover?: string | undefined;
  resourceRevision?: string | undefined;
  availability: "unchecked" | "available" | "invalid" | "unavailable";
  message?: string | undefined;
}
export interface Playlist { id: string; name: string; entries: PlaylistEntry[]; }
export interface PlaylistPersistence {
  load(): Promise<Playlist[]>;
  save(playlists: Playlist[]): Promise<void>;
}
export interface ResourceQueue {
  entries: PlaylistEntry[];
  startEntryId?: string;
  context: { kind: "folder" | "resource"; id: string; name: string };
}
export interface PlaybackContext {
  kind: "playlist" | "preview" | "folder" | "resource";
  id: string;
  name: string;
}
export interface InstanceSnapshot {
  id: string;
  generation?: number;
  name: string;
  mode: DisplayMode;
  media: MediaSnapshot;
  current: ResourceInfo | null;
  queue: PlaylistEntry[];
  currentEntryId: string | null;
  context: PlaybackContext | null;
  repeat: RepeatMode;
  note: string;
  loading: boolean;
  switchingSource?: boolean;
  desiredPlaying?: boolean;
  message: string | null;
}
export interface RecentEntry {
  ref: ResourceRef;
  title: string;
  playedAt: number;
  /** Absent/null in older session entries means unknown, never an inferred folder. */
  context?: PlaybackContext | null;
}
export interface ModuleSnapshot {
  instances: InstanceSnapshot[];
  activeInstanceId: string;
  playlists: Playlist[];
  recent: RecentEntry[];
  notice: string | null;
}
export interface ModulePort {
  snapshot(): ModuleSnapshot;
  subscribe(listener: () => void): () => void;
  createInstance(): string | null;
  restoreInstance(instanceId: string): boolean;
  selectInstance(id: string): void;
  destroyInstance(id: string): void;
  setMode(id: string, mode: DisplayMode): void;
  setNote(id: string, text: string): void;
  playPlaylist(instanceId: string, playlistId: string, entryId?: string): Promise<void>;
  playEntries(instanceId: string, entries: PlaylistEntry[], startId?: string): Promise<void>;
  playResourceQueue(instanceId: string, queue: ResourceQueue): Promise<void>;
  playQueueEntry(instanceId: string, entryId: string): Promise<void>;
  togglePlay(instanceId: string): Promise<void>;
  next(instanceId: string): Promise<void>;
  previous(instanceId: string): Promise<void>;
  seek(instanceId: string, seconds: number): void;
  volume(instanceId: string, volume: number): void;
  mute(instanceId: string): void;
  rate(instanceId: string, rate: number): void;
  pictureInPicture?(instanceId: string): Promise<void>;
  subscribeTransport?(listener: (instanceId: string) => void): () => void;
  repeat(instanceId: string, mode: RepeatMode): void;
  attach(instanceId: string, target: HTMLElement | null, visible: boolean, projectionId?: string): void;
  createPlaylist(name: string): string | null;
  renamePlaylist(id: string, name: string): void;
  deletePlaylist(id: string): void;
  addToPlaylist(playlistId: string, entries: PlaylistEntry[]): void;
  removeFromPlaylist(playlistId: string, entryId: string): void;
  movePlaylistEntry(playlistId: string, entryId: string, direction: -1 | 1): void;
  moveQueueEntry(instanceId: string, entryId: string, direction: -1 | 1): void;
  removeQueueEntry(instanceId: string, entryId: string): void;
  clearQueue(instanceId: string): void;
  saveQueueAsPlaylist(instanceId: string, name: string): string | null;
  reserve(): void;
  notify(message: string): void;
  dismissNotice(): void;
  dispose(): void;
}
export const RESERVED_MESSAGE = "预留功能位置，还未接入";
export const RESOURCE_PLACEHOLDER = "以后从资源索引表读取设置为音乐的资源；同一物理文件夹内的可播放资源默认按文件顺序循环，不递归包含子文件夹。资源信息读取对应资源凭证。歌单由多媒体模块独立管理，只保存虚拟资源引用；播放时按资源 ID 重新核对，更新名称等信息，索引不到的条目标红并自动跳过。";
export function resourceKey(ref: ResourceRef): string {
  return JSON.stringify(ref.kind === "local" ? [ref.kind, ref.resourceId, ref.itemId]
    : ref.kind === "external" ? [ref.kind, ref.providerId, ref.resourceId] : [ref.kind, ref.id]);
}
