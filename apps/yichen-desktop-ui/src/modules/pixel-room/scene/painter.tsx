import {
  Check,
  Download,
  Eraser,
  Grid3X3,
  PaintBucket,
  Paintbrush,
  Pipette,
  Redo2,
  Undo2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import "./painter.css";

type Pixel = string | null;
type PainterTool = "brush" | "erase" | "fill" | "pick";
type GridSize = 16 | 24 | 32;
interface PixelPoint {
  x: number;
  y: number;
}

export interface PixelPainterProps {
  title: string;
  initialImage?: string | undefined;
  onConfirm: (image: string) => void;
  onClose: () => void;
}

const PALETTE = [
  "#253545",
  "#516272",
  "#83909b",
  "#c3ccd0",
  "#ffffff",
  "#e8c5a0",
  "#bd8968",
  "#755540",
  "#ecaaa2",
  "#ba6068",
  "#e1b749",
  "#8f763b",
  "#bdd092",
  "#72905a",
  "#3f6854",
  "#9ccbcc",
  "#609399",
  "#426575",
  "#a8a9d6",
  "#7776ac",
  "#b0a1bf",
  "#826477",
  "#e6ded0",
  "#adaca5",
];

function filledPixels(size: GridSize): Pixel[] {
  return Array<Pixel>(size * size).fill(null);
}

function floodFill(
  pixels: Pixel[],
  size: number,
  point: PixelPoint,
  color: Pixel,
): Pixel[] {
  const start = point.y * size + point.x;
  const target = pixels[start];
  if (target === color) return pixels;
  const next = pixels.slice();
  const pending = [start];
  next[start] = color;
  while (pending.length > 0) {
    const cell = pending.pop()!;
    const x = cell % size;
    const y = Math.floor(cell / size);
    for (const neighbour of [
      x > 0 ? cell - 1 : -1,
      x + 1 < size ? cell + 1 : -1,
      y > 0 ? cell - size : -1,
      y + 1 < size ? cell + size : -1,
    ]) {
      if (neighbour >= 0 && next[neighbour] === target) {
        next[neighbour] = color;
        pending.push(neighbour);
      }
    }
  }
  return next;
}

function toPng(pixels: Pixel[], size: GridSize): string {
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const context = canvas.getContext("2d");
  if (!context) throw new Error("无法创建图片。");
  pixels.forEach((pixel, index) => {
    if (!pixel) return;
    context.fillStyle = pixel;
    context.fillRect(index % size, Math.floor(index / size), 1, 1);
  });
  return canvas.toDataURL("image/png");
}

export function PixelPainter({
  title,
  initialImage,
  onConfirm,
  onClose,
}: PixelPainterProps) {
  const [size, setSize] = useState<GridSize>(32);
  const [pixels, setPixels] = useState<Pixel[]>(() => filledPixels(32));
  const pixelsRef = useRef(pixels);
  const [tool, setTool] = useState<PainterTool>("brush");
  const [color, setColor] = useState(PALETTE[0]!);
  const [grid, setGrid] = useState(true);
  const [past, setPast] = useState<Pixel[][]>([]);
  const [future, setFuture] = useState<Pixel[][]>([]);
  const [cursor, setCursor] = useState<PixelPoint | null>(null);
  const [error, setError] = useState("");
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const strokeRef = useRef<number | null>(null);
  const previewImage = useMemo(() => toPng(pixels, size), [pixels, size]);

  const replacePixels = useCallback((next: Pixel[]) => {
    pixelsRef.current = next;
    setPixels(next);
  }, []);

  useEffect(() => {
    const previousFocus =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    dialogRef.current?.focus();
    return () => previousFocus?.focus();
  }, []);

  useEffect(() => {
    if (!initialImage) return;
    let cancelled = false;
    const image = new Image();
    image.onload = () => {
      if (cancelled) return;
      const canvas = document.createElement("canvas");
      canvas.width = 32;
      canvas.height = 32;
      const context = canvas.getContext("2d", { willReadFrequently: true });
      if (!context) return;
      context.imageSmoothingEnabled = false;
      context.drawImage(image, 0, 0, 32, 32);
      const data = context.getImageData(0, 0, 32, 32).data;
      const imported = filledPixels(32);
      for (let index = 0; index < imported.length; index += 1) {
        if (data[index * 4 + 3]! < 128) continue;
        imported[index] =
          `#${[data[index * 4]!, data[index * 4 + 1]!, data[index * 4 + 2]!].map((value) => value.toString(16).padStart(2, "0")).join("")}`;
      }
      replacePixels(imported);
    };
    image.onerror = () => {
      if (!cancelled) setError("图片无法载入画板。");
    };
    image.src = initialImage;
    return () => {
      cancelled = true;
      image.onload = null;
      image.onerror = null;
    };
  }, [initialImage, replacePixels]);

  useEffect(() => {
    const canvas = canvasRef.current;
    const context = canvas?.getContext("2d");
    if (!canvas || !context) return;
    const cell = canvas.width / size;
    context.clearRect(0, 0, canvas.width, canvas.height);
    for (let y = 0; y < size; y += 1) {
      for (let x = 0; x < size; x += 1) {
        context.fillStyle =
          pixels[y * size + x] ?? ((x + y) % 2 === 0 ? "#f2f3f3" : "#dfe3e3");
        context.fillRect(x * cell, y * cell, cell, cell);
      }
    }
    if (grid) {
      context.strokeStyle = "rgba(55, 72, 78, 0.18)";
      context.lineWidth = 1;
      context.beginPath();
      for (let index = 1; index < size; index += 1) {
        const position = index * cell + 0.5;
        context.moveTo(position, 0);
        context.lineTo(position, canvas.height);
        context.moveTo(0, position);
        context.lineTo(canvas.width, position);
      }
      context.stroke();
    }
    if (cursor) {
      context.strokeStyle = "#ffffff";
      context.lineWidth = 3;
      context.strokeRect(
        cursor.x * cell + 1.5,
        cursor.y * cell + 1.5,
        cell - 3,
        cell - 3,
      );
      context.strokeStyle = "#253545";
      context.lineWidth = 1;
      context.strokeRect(
        cursor.x * cell + 1.5,
        cursor.y * cell + 1.5,
        cell - 3,
        cell - 3,
      );
    }
  }, [pixels, size, grid, cursor]);

  function remember() {
    setPast((current) => [...current.slice(-29), pixelsRef.current.slice()]);
    setFuture([]);
  }

  function apply(point: PixelPoint) {
    const index = point.y * size + point.x;
    const current = pixelsRef.current;
    if (tool === "pick") {
      const sampled = current[index];
      if (sampled) {
        setColor(sampled);
        setTool("brush");
      }
      return;
    }
    if (tool === "fill") {
      replacePixels(floodFill(current, size, point, color));
      return;
    }
    const nextColor = tool === "erase" ? null : color;
    if (current[index] === nextColor) return;
    const next = current.slice();
    next[index] = nextColor ?? null;
    replacePixels(next);
  }

  function pointAt(event: {
    clientX: number;
    clientY: number;
  }): PixelPoint | null {
    const bounds = canvasRef.current?.getBoundingClientRect();
    if (!bounds || bounds.width === 0) return null;
    const x = Math.floor(((event.clientX - bounds.left) / bounds.width) * size);
    const y = Math.floor(((event.clientY - bounds.top) / bounds.height) * size);
    return x >= 0 && y >= 0 && x < size && y < size ? { x, y } : null;
  }

  function undo() {
    if (past.length === 0) return;
    setFuture((current) => [...current, pixelsRef.current.slice()]);
    replacePixels(past[past.length - 1]!);
    setPast((current) => current.slice(0, -1));
  }

  function redo() {
    if (future.length === 0) return;
    setPast((current) => [...current.slice(-29), pixelsRef.current.slice()]);
    replacePixels(future[future.length - 1]!);
    setFuture((current) => current.slice(0, -1));
  }

  function resize(nextSize: GridSize) {
    const next = filledPixels(nextSize);
    for (let y = 0; y < nextSize; y += 1) {
      for (let x = 0; x < nextSize; x += 1) {
        next[y * nextSize + x] =
          pixelsRef.current[
            Math.floor((y / nextSize) * size) * size +
              Math.floor((x / nextSize) * size)
          ] ?? null;
      }
    }
    replacePixels(next);
    setSize(nextSize);
    setCursor(null);
    setPast([]);
    setFuture([]);
  }

  return (
    <div
      className="pixel-scene-painter-backdrop"
      onPointerDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        className="pixel-scene-painter-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={title}
        tabIndex={-1}
        ref={dialogRef}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.stopPropagation();
            onClose();
          }
          if (event.key === "Tab") {
            const controls = Array.from(
              event.currentTarget.querySelectorAll<HTMLElement>(
                "button:not(:disabled), input:not(:disabled), select:not(:disabled), canvas[tabindex]",
              ),
            );
            const first = controls[0];
            const last = controls[controls.length - 1];
            if (
              event.shiftKey &&
              (document.activeElement === first ||
                document.activeElement === event.currentTarget)
            ) {
              event.preventDefault();
              last?.focus();
            }
            if (!event.shiftKey && document.activeElement === last) {
              event.preventDefault();
              first?.focus();
            }
          }
        }}
      >
        <header className="pixel-scene-painter-header">
          <h2>{title}</h2>
          <button
            type="button"
            className="pixel-tools-icon-button"
            title="关闭画板"
            aria-label="关闭画板"
            onClick={onClose}
          >
            <X size={18} />
          </button>
        </header>
        <div className="pixel-scene-painter-layout">
          <div className="pixel-scene-painter-workspace">
            <div
              className="pixel-scene-painter-toolbar"
              role="toolbar"
              aria-label="绘画工具"
            >
              {(
                [
                  ["brush", "画笔", Paintbrush],
                  ["erase", "橡皮", Eraser],
                  ["fill", "填充", PaintBucket],
                  ["pick", "取色", Pipette],
                ] as const
              ).map(([value, label, Icon]) => (
                <button
                  type="button"
                  key={value}
                  className="pixel-tools-icon-button"
                  title={label}
                  aria-label={label}
                  aria-pressed={tool === value}
                  onClick={() => setTool(value)}
                >
                  <Icon size={18} />
                </button>
              ))}
              <span className="pixel-scene-painter-toolbar-divider" />
              <button
                type="button"
                className="pixel-tools-icon-button"
                title="撤销绘画"
                aria-label="撤销绘画"
                disabled={past.length === 0}
                onClick={undo}
              >
                <Undo2 size={18} />
              </button>
              <button
                type="button"
                className="pixel-tools-icon-button"
                title="重做绘画"
                aria-label="重做绘画"
                disabled={future.length === 0}
                onClick={redo}
              >
                <Redo2 size={18} />
              </button>
              <button
                type="button"
                className="pixel-tools-icon-button"
                title="像素网格"
                aria-label="像素网格"
                aria-pressed={grid}
                onClick={() => setGrid((value) => !value)}
              >
                <Grid3X3 size={18} />
              </button>
            </div>
            <div className="pixel-scene-painter-canvas-wrap">
              <canvas
                ref={canvasRef}
                width={384}
                height={384}
                tabIndex={0}
                aria-label={`${size}乘${size}像素画板`}
                className={`pixel-scene-painter-canvas pixel-scene-painter-canvas--${tool}`}
                onPointerDown={(event) => {
                  if (event.button !== 0) return;
                  const point = pointAt(event);
                  if (!point) return;
                  event.preventDefault();
                  event.currentTarget.focus();
                  event.currentTarget.setPointerCapture(event.pointerId);
                  strokeRef.current = event.pointerId;
                  if (tool !== "pick") remember();
                  setCursor(point);
                  apply(point);
                }}
                onPointerMove={(event) => {
                  const point = pointAt(event);
                  setCursor(point);
                  if (
                    point &&
                    strokeRef.current === event.pointerId &&
                    (tool === "brush" || tool === "erase")
                  )
                    apply(point);
                }}
                onPointerUp={(event) => {
                  if (strokeRef.current === event.pointerId)
                    strokeRef.current = null;
                }}
                onPointerCancel={() => {
                  strokeRef.current = null;
                }}
                onLostPointerCapture={() => {
                  strokeRef.current = null;
                }}
                onPointerLeave={() => {
                  if (strokeRef.current === null) setCursor(null);
                }}
                onKeyDown={(event) => {
                  const current = cursor ?? { x: 0, y: 0 };
                  if (event.key.startsWith("Arrow")) {
                    event.preventDefault();
                    const dx =
                      event.key === "ArrowLeft"
                        ? -1
                        : event.key === "ArrowRight"
                          ? 1
                          : 0;
                    const dy =
                      event.key === "ArrowUp"
                        ? -1
                        : event.key === "ArrowDown"
                          ? 1
                          : 0;
                    setCursor({
                      x: Math.max(0, Math.min(size - 1, current.x + dx)),
                      y: Math.max(0, Math.min(size - 1, current.y + dy)),
                    });
                  } else if (event.key === " " || event.key === "Enter") {
                    event.preventDefault();
                    if (tool !== "pick") remember();
                    apply(current);
                  } else if (
                    (event.ctrlKey || event.metaKey) &&
                    event.key.toLowerCase() === "z"
                  ) {
                    event.preventDefault();
                    if (event.shiftKey) redo();
                    else undo();
                  }
                }}
              />
            </div>
          </div>
          <aside className="pixel-scene-painter-options">
            <label className="pixel-tools-field">
              <span>画布</span>
              <select
                value={size}
                onChange={(event) =>
                  resize(Number(event.target.value) as GridSize)
                }
              >
                {[16, 24, 32].map((value) => (
                  <option key={value} value={value}>
                    {value} × {value}
                  </option>
                ))}
              </select>
            </label>
            <label className="pixel-tools-field">
              <span>当前颜色</span>
              <input
                className="pixel-scene-painter-color"
                type="color"
                value={color}
                onChange={(event) => setColor(event.target.value)}
              />
            </label>
            <fieldset
              className="pixel-scene-painter-palette"
              aria-label="调色板"
            >
              {PALETTE.map((value) => (
                <button
                  type="button"
                  key={value}
                  className="pixel-scene-painter-swatch"
                  title={value}
                  aria-label={`颜色 ${value}`}
                  aria-pressed={color === value}
                  style={{ backgroundColor: value }}
                  onClick={() => setColor(value)}
                />
              ))}
            </fieldset>
            <div className="pixel-scene-painter-preview">
              <img src={previewImage} alt="像素预览" draggable={false} />
            </div>
            <button
              type="button"
              className="pixel-tools-button"
              onClick={() => {
                const link = document.createElement("a");
                link.href = toPng(pixelsRef.current, size);
                link.download = `pixel-${size}.png`;
                link.click();
              }}
            >
              <Download size={16} />
              导出 PNG
            </button>
          </aside>
        </div>
        {error && (
          <div className="pixel-tools-inline-error" role="alert">
            {error}
          </div>
        )}
        <footer className="pixel-scene-painter-footer">
          <button
            type="button"
            className="pixel-tools-button"
            onClick={onClose}
          >
            取消
          </button>
          <button
            type="button"
            className="pixel-tools-button pixel-tools-button--primary"
            onClick={() => {
              if (!pixelsRef.current.some(Boolean)) {
                setError("画板还是空的。");
                return;
              }
              onConfirm(toPng(pixelsRef.current, size));
            }}
          >
            <Check size={16} />
            使用这张图
          </button>
        </footer>
      </div>
    </div>
  );
}
