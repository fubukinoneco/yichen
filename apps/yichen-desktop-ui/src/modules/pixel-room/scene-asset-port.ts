import type { SceneAssetPort } from "./scene/asset-provider.js";
import type { WorldAssetPort } from "./world-assets.js";
import type { ImageRef } from "./world-model.js";

/** Legacy atlas/procedural images are decoded once by the view cache, not by the frame loop. */
export function createSceneAssetPort(
  scope: string,
  assets: WorldAssetPort,
): SceneAssetPort {
  return {
    scope,
    async open(reference, signal) {
      if (!reference.startsWith("world:")) {
        const opened = await assets.open(reference, signal);
        if (!opened) throw new Error("素材暂不可用");
        return { ...opened, src: opened.url };
      }
      const image = JSON.parse(
        decodeURIComponent(reference.slice(6)),
      ) as ImageRef;
      if (image.kind === "asset") {
        const opened = await assets.open(image.assetRef, signal);
        if (!opened) throw new Error("素材暂不可用");
        return { ...opened, src: opened.url };
      }
      const canvas = document.createElement("canvas");
      canvas.width = image.width;
      canvas.height = image.height;
      const context = canvas.getContext("2d");
      if (!context) throw new Error("无法读取房间素材");
      context.imageSmoothingEnabled = false;
      if (image.kind === "builtin") {
        context.fillStyle = image.color;
        context.fillRect(0, 0, canvas.width, canvas.height);
        context.strokeStyle = image.edgeColor;
        context.strokeRect(0.5, 0.5, canvas.width - 1, canvas.height - 1);
        if (image.pattern !== "solid") {
          context.strokeStyle = image.accentColor;
          for (let y = 6; y < canvas.height; y += 6) {
            context.beginPath();
            context.moveTo(0, y);
            context.lineTo(canvas.width, y);
            context.stroke();
          }
        }
      } else {
        if (
          !/^\/pixel-room\/[A-Za-z0-9._/-]+$/.test(image.url) ||
          image.url.includes("..")
        )
          throw new Error("素材路径无效");
        const bitmap = await loadImage(image.url, signal);
        const width = bitmap.naturalWidth / image.columns,
          height = bitmap.naturalHeight / image.rows;
        context.drawImage(
          bitmap,
          image.column * width,
          image.row * height,
          width,
          height,
          0,
          0,
          canvas.width,
          canvas.height,
        );
      }
      signal.throwIfAborted();
      const blob = await new Promise<Blob>((resolve, reject) =>
        canvas.toBlob((value) =>
          value ? resolve(value) : reject(new Error("图片解码失败")),
        ),
      );
      signal.throwIfAborted();
      const src = URL.createObjectURL(blob);
      let released = false;
      return {
        src,
        width: canvas.width,
        height: canvas.height,
        release() {
          if (!released) URL.revokeObjectURL(src);
          released = true;
        },
      };
    },
  };
}

function loadImage(
  source: string,
  signal: AbortSignal,
): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const image = new Image();
    const cleanup = () => {
      image.onload = null;
      image.onerror = null;
      signal.removeEventListener("abort", abort);
    };
    const abort = () => {
      cleanup();
      image.src = "";
      reject(signal.reason ?? new Error("图片加载取消"));
    };
    image.onload = () => {
      cleanup();
      resolve(image);
    };
    image.onerror = () => {
      cleanup();
      reject(new Error("图片暂不可用"));
    };
    signal.addEventListener("abort", abort, { once: true });
    image.src = source;
  });
}
