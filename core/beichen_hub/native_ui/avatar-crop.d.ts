export type AvatarCrop = Readonly<{
  source_width: number;
  source_height: number;
  x: number;
  y: number;
  size: number;
}>;

export type AvatarCropResult = Readonly<{
  crop: AvatarCrop;
  blob?: Blob;
  staticFrame: boolean;
}>;

export type AvatarCropOptions = Readonly<{
  title?: string;
  signal?: AbortSignal;
  isCurrent?: () => boolean;
  encode?: boolean;
  icon?: (name: "minus" | "plus" | "reset" | "close", button: HTMLButtonElement) => void;
}>;

declare global {
  var YichenAvatarCrop: Readonly<{
    open(source: Blob, options?: AvatarCropOptions): Promise<AvatarCropResult | null>;
    squareCrop(width: number, height: number, zoom?: number, centerX?: number, centerY?: number): AvatarCrop;
    imageHeader(buffer: ArrayBuffer): Readonly<{ type: string; width: number; height: number }>;
  }>;
}
