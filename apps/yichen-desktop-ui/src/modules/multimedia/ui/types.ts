import type { DisplayMode, ModulePort, PlaylistEntry, ResourceRef } from "../contracts.js";
import type { TimedTrackView } from "../adapters/presentation-tools.js";
import type { LyricLine, LyricPresentation } from "../adapters/lyric-presentation.js";
import type { VideoOverlaySettings } from "../../../tools/video-tool/video-overlay.js";
import type { MultimediaResourceDetailsPort } from "../resource-details.js";

export interface ResourceCatalogDirectory {
  id: string;
  title: string;
  subtitle: string;
  cover?: string;
}

export interface ResourceCatalogView {
  entries: ReadonlyArray<PlaylistEntry>;
  directories?: ReadonlyArray<ResourceCatalogDirectory>;
  navigation?: {
    rootLabel: string;
    parent: ResourceCatalogDirectory | null;
    enter(id: string): void | Promise<void>;
    back(): void | Promise<void>;
  };
  loading: boolean;
  message: string | null;
  error?: string | null;
  reload?: () => void | Promise<void>;
  activate?: () => () => void;
  filters?: {
    source: "local" | "external";
    query: string;
    moduleId: string | null;
    providerId: string | null;
    modules: ReadonlyArray<{ id: string; label: string }>;
    providers: ReadonlyArray<{ id: string; label: string }>;
    selectSource(source: "local" | "external"): void | Promise<void>;
    selectModule(id: string): void | Promise<void>;
    selectProvider(id: string | null): void | Promise<void>;
    search(query: string): void | Promise<void>;
  };
  pagination?: {
    page: number;
    totalCount: number | null;
    hasPrevious: boolean;
    hasNext: boolean;
    previous(): void | Promise<void>;
    next(): void | Promise<void>;
  };
}

export interface AppProps {
  module: ModulePort;
  instanceId?: string | undefined;
  displayMode?: DisplayMode | undefined;
  showModuleRail?: boolean | undefined;
  onDisplayModeChange?: ((mode: DisplayMode) => void | Promise<void>) | undefined;
  previewEntries?: PlaylistEntry[] | undefined;
  onOpenFiles?: (() => void) | undefined;
  onPreviewMutation?: (kind: "rename" | "invalidate" | "restore") => void;
  onImportTrack?: (kind: "subtitle" | "lyric" | "danmaku") => void;
  onToggleTracks?: () => void;
  onToggleSubtitles?: () => void;
  onToggleDanmaku?: () => void;
  catalog?: ResourceCatalogView | undefined;
  onUseResource?: ((ref: ResourceRef, instanceId: string) => void | Promise<void>) | undefined;
  tracks?: ReadonlyArray<TimedTrackView> | undefined;
  lyrics?: LyricPresentation | undefined;
  onSeekLyric?: (line: LyricLine, resource: string) => void;
  overlaySettings?: VideoOverlaySettings | undefined;
  onTrackEnabled?: (id: string, enabled: boolean) => void;
  onTrackOffset?: (id: string, offsetMs: number) => void;
  onRemoveTrack?: (id: string) => void;
  onOverlaySettings?: (settings: VideoOverlaySettings) => void;
  onFullscreen?: () => void | Promise<void>;
  resourceDetails?: MultimediaResourceDetailsPort | undefined;
}

export type Action = () => unknown | Promise<unknown>;
export type Perform = (action: Action) => void;
export type BrowserView = "player" | "resources" | "playlists" | "recent" | "details";
export type ResourceInspection = Pick<PlaylistEntry, "ref" | "title" | "subtitle" | "resourceRevision" | "message">;
export type LowerTab = "notes" | "comments" | "controls";
export type ControlTab = "queue" | "preview" | "settings";
