import type { CSSProperties } from "react";
import { useEffect, useState } from "react";
import type { WorldAssetPort } from "./world-assets.js";
import type { ImageRef } from "./world-model.js";
import type { WorldRoomSession } from "./world-session.js";

export function WorldSprite({
  image,
  assets,
  session,
  label,
}: Readonly<{
  image: ImageRef;
  assets: WorldAssetPort;
  session: WorldRoomSession;
  label: string;
}>) {
  const [url, setUrl] = useState<string | null>(null);
  const assetRef = image.kind === "asset" ? image.assetRef : null;
  useEffect(() => {
    if (assetRef === null) return;
    let active = true;
    const controller = new AbortController();
    let release: (() => void) | undefined;
    setUrl(null);
    void assets
      .open(assetRef, controller.signal)
      .then((lease) => {
        if (!lease) return;
        if (!active) {
          lease.release();
          return;
        }
        release = session.registerResource("lease", lease.release);
        setUrl(lease.url);
      })
      .catch(() => {
        // The shared-content panel remains usable when an image is unavailable.
      });
    return () => {
      active = false;
      controller.abort();
      release?.();
    };
  }, [assetRef, assets, session]);
  let style: CSSProperties;
  if (image.kind === "atlas") {
    style = {
      backgroundImage: `url(${JSON.stringify(image.url)})`,
      backgroundSize: `${image.columns * 100}% ${image.rows * 100}%`,
      backgroundPosition: `${image.columns === 1 ? 0 : (image.column * 100) / (image.columns - 1)}% ${image.rows === 1 ? 0 : (image.row * 100) / (image.rows - 1)}%`,
    };
  } else if (image.kind === "asset" && url !== null) {
    style = {
      backgroundImage: `url(${JSON.stringify(url)})`,
      backgroundSize: "contain",
      backgroundPosition: "center",
    };
  } else {
    style = {
      backgroundColor: image.kind === "builtin" ? image.color : "#899498",
    };
  }
  return (
    <span
      className="world-sprite"
      style={style}
      role="img"
      aria-label={label}
    />
  );
}
