export const PIXEL_ROOM_IMAGE_MAX_BYTES = 16 * 1024 * 1024;
export const PIXEL_ROOM_MEDIA_MAX_BYTES = 32 * 1024 * 1024;

export type PixelRoomAssetKind = "image" | "audio" | "video";

export type PixelRoomAssetLocator =
  | Readonly<{ kind: "local_reference"; reference: string }>
  | Readonly<{ kind: "server_resource"; reference: string }>
  | Readonly<{ kind: "url"; url: string }>;

export type PixelRoomAssetMetadata = Readonly<{
  assetRef: string;
  kind: PixelRoomAssetKind;
  mimeType: string;
  displayName: string;
  sizeBytes: number;
}>;

export type PixelRoomEphemeralAsset = PixelRoomAssetMetadata &
  Readonly<{ bytes: Uint8Array }>;

export type PixelRoomEphemeralAssetLease = Readonly<{
  asset: PixelRoomEphemeralAsset;
  release: () => void;
}>;

export type PixelRoomAttachmentSelectionLease = Readonly<{
  asset: PixelRoomAssetMetadata;
  adopt: () => Promise<void>;
  abort: () => Promise<void>;
  release: () => void;
}>;

export type PixelRoomAssetPort = Readonly<{
  open: (
    source: PixelRoomAssetLocator,
    expectedKind: PixelRoomAssetKind,
    signal?: AbortSignal,
  ) => Promise<PixelRoomEphemeralAssetLease | null>;
  selectForAttachment: (
    kind: PixelRoomAssetKind,
    options?: Readonly<{ title?: string; signal?: AbortSignal }>,
  ) => Promise<PixelRoomAttachmentSelectionLease | null>;
}>;
