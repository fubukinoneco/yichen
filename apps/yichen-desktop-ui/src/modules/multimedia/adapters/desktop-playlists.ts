import { invokeDesktopCommand } from "../../../platform/ipc-client.js";
import type { Playlist, PlaylistEntry, PlaylistPersistence } from "../contracts.js";

export interface StoredPlaylistSnapshot { schema_version: 1; revision: number; playlists: Playlist[]; }
export interface PlaylistStoreBridge {
  load(): Promise<StoredPlaylistSnapshot>;
  save(expectedRevision: number, playlists: Playlist[]): Promise<StoredPlaylistSnapshot>;
}
export interface PlaylistStoreOwner { readonly personId: string; readonly workspaceId: string; }

export function createDesktopPlaylistStoreBridge(owner: PlaylistStoreOwner): PlaylistStoreBridge {
  const expected_person_id = owner.personId, expected_workspace_id = owner.workspaceId;
  if (!expected_person_id || !expected_workspace_id) throw new Error("歌单存储需要已认证的本机来源");
  return Object.freeze({
    load: () => invokeDesktopCommand<unknown, StoredPlaylistSnapshot>("multimedia_playlists_load", "multimedia.playlists.load", { expected_person_id, expected_workspace_id }),
    save: (expected_revision: number, playlists: Playlist[]) => invokeDesktopCommand<unknown, StoredPlaylistSnapshot>("multimedia_playlists_save", "multimedia.playlists.save", {
      expected_person_id, expected_workspace_id, expected_revision, playlists,
    }),
  });
}

// Persist only durable virtual references and bounded display snapshots, never source URLs or drafts.
export function durablePlaylists(playlists: Playlist[]): Playlist[] {
  return playlists.map(playlist => ({ id: playlist.id, name: playlist.name, entries: playlist.entries
    .filter(entry => entry.ref.kind !== "preview")
    .map((entry): PlaylistEntry => ({ id: entry.id, ref: { ...entry.ref }, title: entry.title,
      ...(entry.subtitle === undefined ? {} : { subtitle: entry.subtitle }),
      ...(entry.resourceRevision === undefined ? {} : { resourceRevision: entry.resourceRevision }),
      availability: entry.availability })) }));
}

function readSnapshot(snapshot: StoredPlaylistSnapshot): StoredPlaylistSnapshot {
  if (snapshot.schema_version !== 1 || !Number.isSafeInteger(snapshot.revision) || snapshot.revision < 0 || !Array.isArray(snapshot.playlists)) {
    throw new Error("歌单存储版本不可用，未覆盖已有数据");
  }
  return snapshot;
}

export function createDesktopPlaylistPersistence(bridge: PlaylistStoreBridge): PlaylistPersistence {
  let revision: number | null = null;
  return {
    async load() {
      const snapshot = readSnapshot(await bridge.load());
      revision = snapshot.revision;
      return snapshot.playlists;
    },
    async save(playlists) {
      if (revision === null) throw new Error("歌单尚未成功读取，未覆盖已有数据");
      const snapshot = readSnapshot(await bridge.save(revision, durablePlaylists(playlists)));
      if (snapshot.revision <= revision) throw new Error("歌单存储未确认新版本，请重试");
      revision = snapshot.revision;
    },
  };
}
