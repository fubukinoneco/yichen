import type { ReactNode } from "react";

export type Point = { x: number; y: number };
export type Direction = "down" | "left" | "up" | "right";
export type TileKind =
  | "grass"
  | "wood"
  | "stone"
  | "wall"
  | "water"
  | "flower"
  | "sand";
export type ActorId = string;
export type ContentKind = "image" | "link" | "note";
export type ActionKind = "status" | "content" | "module" | "animation";
export const ACTOR_ACTIONS = [
  "idle",
  "walk",
  "sit",
  "lie",
  "work",
  "work-seated",
  "exercise",
] as const;
export type ActorActionId = (typeof ACTOR_ACTIONS)[number];
export const LIGHTING_PHASES = [
  "deep-night",
  "dawn",
  "morning",
  "noon",
  "afternoon",
  "evening",
] as const;
export type LightingPhase = (typeof LIGHTING_PHASES)[number];
export const WEATHER_KINDS = [
  "sunny",
  "partly-cloudy",
  "overcast",
  "light-rain",
  "heavy-rain",
  "light-snow",
  "heavy-snow",
] as const;
export type WeatherKind = (typeof WEATHER_KINDS)[number];
export interface LightingSettings {
  enabled: boolean;
  shadows: boolean;
  mode: "auto" | "manual";
  phase: LightingPhase;
  weather?: WeatherKind | undefined;
  weatherEffects?: boolean | undefined;
}
export interface FurnitureShadow {
  enabled: boolean;
  width: number;
  depth: number;
  opacity: number;
}
export interface FurnitureLight {
  enabled: boolean;
  kind: "lamp" | "window";
  cell?: Point | undefined;
  color: string;
  radius: number;
  intensity: number;
  activeActionIds?: string[] | undefined;
}
export interface AnimationClip {
  frames: string[];
  directions?: Partial<Record<Direction, string[]>> | undefined;
  frameMs: number;
  playback: "loop" | "once";
}
export interface FurnitureCell extends Point {
  blocked: boolean;
  interactive: boolean;
}
export interface FurnitureUsePoint {
  id: string;
  label: string;
  /** Normalized coordinates in the rendered furniture image box; down is required. */
  positions: Partial<Record<Direction, Point>>;
}
export type CharacterContactPoints = Partial<
  Record<ActorActionId, Partial<Record<Direction, Point>>>
>;
export interface FurnitureAction {
  id: string;
  label: string;
  kind: ActionKind;
  status?: string | undefined;
  /** Read-only import compatibility; standard character actions define new poses. */
  pose?: ("standing" | "sitting" | "lying") | undefined;
  module?: string | undefined;
  moduleKind?: ("module" | "component") | undefined;
  animation?: AnimationClip | undefined;
  characterAction?: ActorActionId | undefined;
  characterDirection?: (Direction | "auto") | undefined;
  furnitureInFront?: boolean | undefined;
  usePointIds?: string[] | undefined;
}
export interface FurnitureDefinition {
  id: string;
  name: string;
  image: string;
  directionImages?: Partial<Record<Direction, string>> | undefined;
  defaultAnimationActionId?: string | undefined;
  width: number;
  height: number;
  renderHeight?: number | undefined;
  blocking: boolean;
  capacity?: number | undefined;
  layer?: ("floor" | "object" | "wall") | undefined;
  shadow?: FurnitureShadow | undefined;
  light?: FurnitureLight | undefined;
  cellRules?: FurnitureCell[] | undefined;
  usePoints?: FurnitureUsePoint[] | undefined;
  actions: FurnitureAction[];
  frames: string[];
  frameMs: number;
}
export interface SharedContent {
  id: string;
  kind: ContentKind;
  title: string;
  value: string;
  by: ActorId;
  at: number;
}
export interface Furniture {
  id: string;
  definitionId: string;
  x: number;
  y: number;
  contents: SharedContent[];
  /** Null/undefined inherit the template; [] is an intentional no-action override. */
  actions?: FurnitureAction[] | null | undefined;
  currentContentId?: string | undefined;
  switchedBy?: ActorId | undefined;
  direction?: Direction | undefined;
  stateActionId?: string | undefined;
}
export interface Portal {
  id: string;
  x: number;
  y: number;
  targetMapId: string;
  arrival: Point;
  name: string;
  pairedPortalId?: string | undefined;
}
export interface RoomMap {
  id: string;
  name: string;
  width: number;
  height: number;
  ownerId: "public" | ActorId;
  outdoor: boolean;
  wallHeight?: number | undefined;
  tiles: TileKind[];
  furniture: Furniture[];
  portals: Portal[];
}
export interface AvatarAppearance {
  clothes: string;
  face: string;
  hair: string;
  hat: string;
}
export interface CharacterDefinition {
  id: string;
  name: string;
  image: string;
  canvasSize?: { width: number; height: number } | undefined;
  directionImages?: Partial<Record<Direction, string>> | undefined;
  animations?: Partial<Record<ActorActionId, AnimationClip>> | undefined;
  contactPoints?: CharacterContactPoints | undefined;
}
export interface Avatar {
  id: ActorId;
  name: string;
  appearanceVersion?: string;
  sprite: ActorId;
  customImage?: string | undefined;
  canvasSize?: { width: number; height: number } | undefined;
  directionImages?: Partial<Record<Direction, string>> | undefined;
  animations?: Partial<Record<ActorActionId, AnimationClip>> | undefined;
  contactPoints?: CharacterContactPoints | undefined;
  accent: string;
  ownerLabel?: string | undefined;
  characterId?: string | undefined;
  /** Read-only compatibility for saved previews predating whole characters. */
  appearance?: AvatarAppearance | undefined;
}
export interface SceneSettings {
  animations: boolean;
  weakNetwork: boolean;
  spriteScale: number;
  zoom: number;
  lighting?: LightingSettings | undefined;
}
export interface SceneDocument {
  version: 1;
  maps: RoomMap[];
  definitions: FurnitureDefinition[];
  tileImages?: Partial<Record<TileKind, string>> | undefined;
  avatars: Avatar[];
  characters?: CharacterDefinition[] | undefined;
  library?: import("./library.js").LibraryOrganization | undefined;
  settings: SceneSettings;
}
export interface Actor {
  id: ActorId;
  mapId: string;
  position: Point;
  direction: Direction;
  status: string;
  moving?: boolean | undefined;
  walkStep?:
    | {
        startedAt: number;
        durationMs: number;
      }
    | undefined;
  pose?: ("standing" | "sitting" | "lying") | undefined;
  seatId?: string | undefined;
  usePointId?: string | undefined;
  /** Read-only compatibility for actors created before stable use-point identities. */
  seatIndex?: number | undefined;
  usingFurnitureId?: string | undefined;
  usingActionId?: string | undefined;
  action?: ActorActionId | undefined;
}
/** The host supplies only messages authorized for the current viewer. */
export interface Speech {
  actorId: ActorId;
  text: string;
  channelId?: string | undefined;
}
export type EditorMode = "select" | "paint" | "erase" | "place" | "door";
export interface EditorState {
  enabled: boolean;
  mode: EditorMode;
  tile: TileKind;
  definitionId: string;
  selectedId: string | null;
  pickLayer?: ("all" | "floor" | "object" | "wall") | undefined;
  direction?: Direction | undefined;
}
export interface RoomToolsProps {
  paused?: boolean | undefined;
  characterGuide?: ReactNode;
  document: SceneDocument;
  map: RoomMap;
  actors: Actor[];
  viewerId: ActorId;
  admin: boolean;
  canEdit?: boolean | undefined;
  canCreateMap?: boolean | undefined;
  editableMapIds?: ReadonlyArray<string> | undefined;
  availableShortcuts?:
    | ReadonlyArray<
        Readonly<{
          kind: "module" | "component";
          id: string;
          label: string;
        }>
      >
    | undefined;
  editor: EditorState;
  selected: Furniture | null;
  canUndo: boolean;
  canRedo: boolean;
  onEditor: (patch: Partial<EditorState>) => void;
  onDefinition: (definition: FurnitureDefinition) => void;
  onTileImage: (kind: TileKind, image: string | undefined) => void;
  onWallHeight: (height: number) => void;
  onDirection: (direction: Direction) => void;
  onActorAction: (action: ActorActionId) => void;
  onAvatar: (avatar: Avatar) => void;
  onCharacters: (
    characters: CharacterDefinition[],
    selectedId?: string,
  ) => boolean | Promise<boolean>;
  onLibrary: (library: import("./library.js").LibraryOrganization) => void;
  onSettings: (settings: SceneSettings) => void;
  onStatus: (text: string) => void;
  onUndo: () => void;
  onRedo: () => void;
  onPublish: () => void;
  onDelete: () => void;
  onAddMap: (name: string, outdoor: boolean) => void;
  onMap?: ((map: RoomMap) => void) | undefined;
  onConnectPortal?:
    | ((portal: Portal, targetPortalId?: string) => void)
    | undefined;
  importImage?: ((file: File) => Promise<string>) | undefined;
  adoptImage?: ((dataUrl: string) => Promise<string>) | undefined;
  onNotice: (text: string) => void;
}
export interface SceneProps {
  clock?: import("./room-clock.js").RoomClock | undefined;
  document: SceneDocument;
  map: RoomMap;
  actors: Actor[];
  viewerId: ActorId;
  speech: Speech[];
  editor: EditorState;
  path: Point[];
  highlighted: Point | null;
  paused: boolean;
  activeFurnitureId: string | null;
  animationTriggers?: Record<string, number> | undefined;
  onCell: (point: Point, contextMenu?: boolean, visualPoint?: Point) => void;
  onActor: (id: ActorId) => void;
  onHover: (point: Point | null) => void;
  onZoom?: ((zoom: number) => void) | undefined;
}
