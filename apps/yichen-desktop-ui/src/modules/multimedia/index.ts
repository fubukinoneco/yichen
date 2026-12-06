export * from "./contracts.js";
export { createMultimediaModule, type MultimediaModuleOptions, type MultimediaModule } from "./module/index.js";
export { createMultimediaRuntime, type MultimediaRuntimeOptions, type MultimediaRuntime } from "./runtime.js";
export { MultimediaSurface, type MultimediaSurfaceProps } from "./multimedia-surface.js";
export { createHostResourcePort, type AuthorizedResourceBridge } from "./adapters/host-resources.js";
export { createDesktopPlaylistPersistence, createDesktopPlaylistStoreBridge,
  type PlaylistStoreBridge, type PlaylistStoreOwner } from "./adapters/desktop-playlists.js";
export type { ResourceCatalogView } from "./ui/types.js";
