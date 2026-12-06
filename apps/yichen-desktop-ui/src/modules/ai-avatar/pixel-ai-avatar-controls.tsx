import { Upload } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import { createPersonalWorldRuntime } from "../../platform/personal-pixel-room-world-runtime.js";
import {
  hasNativePixelAiAvatarRuntime,
  PIXEL_AI_AVATAR_CHANGED_EVENT,
  type PixelAiAvatarSnapshot,
  readNativePixelAiAvatar,
} from "../../platform/pixel-ai-avatar-runtime.js";
import { importCharacterFile } from "../pixel-room/scene/characters.js";
import { createWorldAssetPort } from "../pixel-room/world-assets.js";
import { storePixelAiAvatarCharacter } from "./pixel-ai-avatar-import.js";

export function PixelAiAvatarControls({
  personId,
}: Readonly<{ personId: string }>) {
  const [snapshot, setSnapshot] = useState<PixelAiAvatarSnapshot | null>(null);
  const [preview, setPreview] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const activeImport = useRef<AbortController | null>(null);
  const native = hasNativePixelAiAvatarRuntime();
  const workspaceId = snapshot?.workspaceId;

  useEffect(() => {
    let active = true;
    let generation = 0;
    setSnapshot(null);
    setError(null);
    setBusy(false);
    const load = () => {
      if (!native) return;
      const requestGeneration = ++generation;
      void readNativePixelAiAvatar(personId).then(
        (value) => {
          if (active && requestGeneration === generation) setSnapshot(value);
        },
        (cause: unknown) => {
          if (active && requestGeneration === generation)
            setError(message(cause));
        },
      );
    };
    const changed = (event: Event) => {
      if (
        (event as CustomEvent<{ personId: string }>).detail?.personId ===
        personId
      )
        load();
    };
    load();
    globalThis.addEventListener(PIXEL_AI_AVATAR_CHANGED_EVENT, changed);
    return () => {
      active = false;
      activeImport.current?.abort();
      globalThis.removeEventListener(PIXEL_AI_AVATAR_CHANGED_EVENT, changed);
    };
  }, [personId, native]);

  const resources = useMemo(() => {
    if (!workspaceId) return null;
    const runtime = createPersonalWorldRuntime(workspaceId, {
      mode: "personal",
    });
    const assets = createWorldAssetPort(personId, {
      mode: "personal",
      backend: runtime.assetBackend,
    });
    return { runtime, assets };
  }, [personId, workspaceId]);

  useEffect(
    () => () => {
      resources?.assets.dispose();
      resources?.runtime.dispose();
    },
    [resources],
  );

  useEffect(() => {
    setPreview(null);
    const image = snapshot?.character.image;
    if (!resources || !image || image.kind !== "asset") return;
    const controller = new AbortController();
    let active = true;
    let release: () => void = () => undefined;
    void resources.assets
      .open(image.assetRef, controller.signal)
      .then((lease) => {
        if (!lease) throw new Error("pixel_room.ai_avatar_image_unavailable");
        if (!active) {
          lease.release();
          return;
        }
        release = lease.release;
        setPreview(lease.url);
      })
      .catch((cause: unknown) => {
        if (active) setError(message(cause));
      });
    return () => {
      active = false;
      controller.abort();
      release();
    };
  }, [resources, snapshot]);

  async function upload(file: File): Promise<void> {
    if (!snapshot || !resources || busy) return;
    const controller = new AbortController();
    activeImport.current = controller;
    setBusy(true);
    setError(null);
    try {
      const character = await importCharacterFile(file);
      const next = await storePixelAiAvatarCharacter(
        snapshot,
        character,
        resources.assets,
        controller.signal,
      );
      if (!controller.signal.aborted) setSnapshot(next);
    } catch (cause) {
      if (!controller.signal.aborted) setError(message(cause));
    } finally {
      if (activeImport.current === controller) {
        activeImport.current = null;
        if (!controller.signal.aborted) setBusy(false);
      }
    }
  }

  return (
    <section className="pixel-ai-avatar-settings settings-group" aria-label="像素房间 AI 标准形象"
      data-settings-pending={busy}>
      <h3>像素房间 AI 标准形象</h3>
      <div className="pixel-ai-avatar-selection">
        <div className="pixel-ai-avatar-preview">
          {preview ? (
            <img src={preview} alt="北辰中枢的像素房间形象" />
          ) : (
            <span role="status">{error ? "预览不可用" : !native ? "本机形象不可用" : snapshot === null ? "正在读取" : "未取得预览"}</span>
          )}
        </div>
        <div className="pixel-ai-avatar-description">
          <strong>北辰中枢</strong>
          <span>
            {snapshot?.character.name ?? (error ? "形象暂不可用" : "未读取")}
          </span>
          <button
            type="button"
            className="settings-button"
            disabled={!snapshot || !resources || busy}
            onClick={() => input.current?.click()}
            {...effectAttributes("press_feedback")}
          >
            <Upload size={15} aria-hidden="true" />
            {busy ? "上传中" : "上传形象"}
          </button>
          <input
            ref={input}
            type="file"
            className="visually-hidden"
            aria-label="上传像素房间 AI 标准形象"
            accept="image/png,.png,application/json,.json"
            disabled={!snapshot || busy}
            onChange={(event) => {
              const file = event.currentTarget.files?.[0];
              event.currentTarget.value = "";
              if (file) void upload(file);
            }}
          />
        </div>
      </div>
      <p className="settings-status">文件格式：PNG 像素图或角色 JSON 动作组。</p>
      {error ? (
        <p className="live2d-setting-error" role="alert">
          {error}
        </p>
      ) : null}
    </section>
  );
}

function message(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}
