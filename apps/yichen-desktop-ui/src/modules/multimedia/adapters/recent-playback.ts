import { resourceKey, type Playlist, type RecentEntry } from "../contracts.js";

/** A remembered context is descriptive, not a source grant or an old queue. */
export function recentPlaylistEntry(playlists: ReadonlyArray<Playlist>, recent: RecentEntry) {
  const context = recent.context;
  if (context?.kind !== "playlist") return null;
  const playlist = playlists.find(item => item.id === context.id);
  const entry = playlist?.entries.find(item => resourceKey(item.ref) === resourceKey(recent.ref));
  return playlist && entry ? { playlistId: playlist.id, entryId: entry.id } : null;
}
