import { FileAudio, FileImage, FileVideo } from "lucide-react";
import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import {
  type AttachmentPreview,
  beichenRuntime,
} from "../platform/beichen-runtime.js";
import type { AiConversationAttachment } from "./ai-floating-state.js";
import { voiceOwnership } from "../speech/voice-ownership.js";

type PreviewState =
  | Readonly<{ kind: "idle" }>
  | Readonly<{ kind: "loading" }>
  | Readonly<{ kind: "failed" }>
  | Readonly<{
      kind: "ready";
      preview: AttachmentPreview;
      attachmentId: string;
      port: AttachmentPreviewPort;
      onError: () => void;
    }>;

export type AttachmentPreviewPort = Readonly<Pick<typeof beichenRuntime,
  "openAttachmentPreview" | "releaseAttachmentPreview">>;

export function AiAttachmentInlinePreview({
  attachment,
  autoPlay = false,
  onPlaybackStart,
  onPlaybackComplete,
  previewPort = beichenRuntime,
  renderImage,
}: Readonly<{
  attachment: AiConversationAttachment;
  autoPlay?: boolean;
  onPlaybackStart?: () => void;
  onPlaybackComplete?: () => void;
  previewPort?: AttachmentPreviewPort;
  renderImage?: (image: ReactNode, status: "ready" | "loading" | "unavailable") => ReactNode;
}>) {
  const { attachmentId, mediaKind, sizeBytes } = attachment;
  const previewable =
    attachment.capabilities.includes("preview") && mediaKind !== "file";
  const [state, setState] = useState<PreviewState>({ kind: "idle" });
  const audioRef = useRef<HTMLAudioElement>(null);
  const autoPlayAttempted = useRef(false);
  const autoPlayCompleted = useRef(false);
  const automaticallyPlaying = useRef(false);
  const playbackActive = useRef(false);
  const playbackPreparing = useRef(false);
  const internalPlaybackPause = useRef(false);
  const playbackEpoch = useRef(0);
  const playbackKey = useId();
  const autoPlayRef = useRef(autoPlay);
  const playbackStartRef = useRef(onPlaybackStart);
  const playbackCompleteRef = useRef(onPlaybackComplete);
  autoPlayRef.current = autoPlay;
  playbackStartRef.current = onPlaybackStart;
  playbackCompleteRef.current = onPlaybackComplete;

  function finishPlayback(consumeAutoPlay = false) {
    playbackEpoch.current += 1;
    playbackPreparing.current = false;
    voiceOwnership.endPlayback(playbackKey);
    if (playbackActive.current || (consumeAutoPlay && autoPlayRef.current && !autoPlayCompleted.current)) {
      playbackActive.current = false;
      autoPlayCompleted.current = true;
      playbackCompleteRef.current?.();
    }
  }

  function startAudioPlayback(audio: HTMLAudioElement) {
    if (playbackActive.current || playbackPreparing.current) return;
    playbackPreparing.current = true;
    const epoch = ++playbackEpoch.current;
    // Native audio controls can fire play before the device owner is released.
    if (!audio.paused) { internalPlaybackPause.current = true; audio.pause(); }
    void voiceOwnership.beginPlayback(playbackKey).then(async () => {
      if (epoch !== playbackEpoch.current) { voiceOwnership.endPlayback(playbackKey); return; }
      playbackPreparing.current = false;
      playbackActive.current = true;
      playbackStartRef.current?.();
      await audio.play();
    }).catch(() => {
      finishPlayback(true);
      automaticallyPlaying.current = false;
    });
  }

  useEffect(() => {
    if (!previewable || (previewPort === beichenRuntime && !("__TAURI_INTERNALS__" in window))) {
      setState({ kind: "idle" });
      finishPlayback(true);
      return;
    }
    let disposed = false;
    let previewId: string | null = null;
    function release() {
      if (previewId === null) return;
      const id = previewId;
      previewId = null;
      releasePreviewLease(id, previewPort);
    }
    setState({ kind: "loading" });
    void previewPort
      .openAttachmentPreview(attachmentId)
      .then((preview) => {
        if (typeof preview?.preview_id === "string" && validPreviewId(preview.preview_id)) previewId = preview.preview_id;
        if (
          disposed ||
          !validAttachmentPreview(preview, { mediaKind, sizeBytes })
        ) {
          release();
          if (!disposed) {
            setState({ kind: "failed" });
            finishPlayback(true);
          }
          return;
        }
        const ready: PreviewState = {
          kind: "ready", preview, attachmentId, port: previewPort,
          onError: () => {
            if (disposed || previewId === null) return;
            release();
            setState((current) => current === ready ? { kind: "failed" } : current);
            if (playbackActive.current || autoPlayRef.current) finishPlayback(true);
          },
        };
        setState(ready);
      })
      .catch(() => {
        release();
        if (!disposed) {
          setState({ kind: "failed" });
          finishPlayback(true);
        }
      });
    return () => {
      disposed = true;
      audioRef.current?.pause();
      finishPlayback();
      release();
    };
  }, [attachmentId, mediaKind, previewable, sizeBytes, previewPort]);

  useEffect(() => {
    if (!autoPlay && automaticallyPlaying.current) {
      automaticallyPlaying.current = false;
      audioRef.current?.pause();
      finishPlayback();
    }
    if (
      autoPlay &&
      (state.kind === "failed" ||
        !previewable ||
        (previewPort === beichenRuntime && !("__TAURI_INTERNALS__" in window)))
    ) {
      finishPlayback(true);
      return;
    }
    if (
      !autoPlay ||
      autoPlayAttempted.current ||
      mediaKind !== "audio" ||
      state.kind !== "ready"
    ) {
      return;
    }
    const audio = audioRef.current;
    if (audio === null) return;
    autoPlayAttempted.current = true;
    automaticallyPlaying.current = true;
    startAudioPlayback(audio);
  }, [autoPlay, mediaKind, previewable, state.kind, previewPort]);

  const decorateImage = mediaKind === "image" ? renderImage : undefined;
  if (!previewable || state.kind === "idle" || state.kind === "failed") {
    return decorateImage === undefined ? <PreviewPlaceholder attachment={attachment} /> : decorateImage(null, "unavailable");
  }
  if (state.kind === "loading" || (state.kind === "ready" && (state.attachmentId !== attachmentId || state.port !== previewPort ||
    state.preview.size_bytes !== sizeBytes || !previewMimeMatches(state.preview.mime_type, mediaKind)))) {
    if (decorateImage !== undefined) return decorateImage(null, "loading");
    return (
      <div className="ai-attachment-preview-placeholder" data-loading="true">
        <span className="ai-progress-pulse" data-active="true" />
      </div>
    );
  }
  const preview = state.preview;
  const common = {
    className: "ai-attachment-preview-media",
    src: preview.url,
    preload: "metadata" as const,
    onError: state.onError,
  };
  if (attachment.mediaKind === "image") {
    const image = (
      <img
        className={common.className}
        src={common.src}
        alt={attachment.displayName}
        loading="lazy"
        draggable={false}
        onError={common.onError}
      />
    );
    return decorateImage === undefined ? image : decorateImage(image, "ready");
  }
  if (attachment.mediaKind === "video") {
    return (
      <video
        {...common}
        controls
        playsInline
        aria-label={attachment.displayName}
      />
    );
  }
  return (
    <audio
      ref={audioRef}
      {...common}
      controls
      aria-label={attachment.displayName}
      onPlay={() => {
        const audio = audioRef.current;
        if (audio !== null) startAudioPlayback(audio);
      }}
      onPause={() => {
        if (internalPlaybackPause.current) { internalPlaybackPause.current = false; return; }
        if (playbackPreparing.current) return;
        automaticallyPlaying.current = false;
        finishPlayback();
      }}
      onEnded={() => {
        automaticallyPlaying.current = false;
        finishPlayback();
      }}
    />
  );
}

function releasePreviewLease(previewId: string, port: AttachmentPreviewPort) {
  void port.releaseAttachmentPreview(previewId).catch(() => {
    // Logout and identity cleanup may revoke the lease before React unmounts.
  });
}

function PreviewPlaceholder({
  attachment,
}: Readonly<{ attachment: AiConversationAttachment }>) {
  const Icon =
    attachment.mediaKind === "image"
      ? FileImage
      : attachment.mediaKind === "audio"
        ? FileAudio
        : FileVideo;
  return (
    <div className="ai-attachment-preview-placeholder">
      <Icon size={22} aria-hidden="true" />
    </div>
  );
}

export function validAttachmentPreview(
  preview: AttachmentPreview,
  attachment: Pick<AiConversationAttachment, "mediaKind" | "sizeBytes">,
): boolean {
  if (
    typeof preview?.preview_id !== "string" || !validPreviewId(preview.preview_id) ||
    preview.size_bytes !== attachment.sizeBytes ||
    typeof preview.mime_type !== "string" || !previewMimeMatches(preview.mime_type, attachment.mediaKind)
  ) {
    return false;
  }
  try {
    const url = new URL(preview.url);
    const controlledOrigin =
      (url.protocol === "yichen-attachment:" && url.hostname === "localhost") ||
      (url.protocol === "http:" &&
        url.hostname === "yichen-attachment.localhost");
    return (
      controlledOrigin &&
      url.pathname === `/${preview.preview_id}` &&
      url.port === "" &&
      url.username === "" &&
      url.password === "" &&
      url.search === "" &&
      url.hash === ""
    );
  } catch {
    return false;
  }
}

function validPreviewId(id: string): boolean {
  return /^preview-[A-Za-z0-9_-]+$/u.test(id);
}

function previewMimeMatches(
  mimeType: string,
  mediaKind: AiConversationAttachment["mediaKind"],
): boolean {
  return (
    (mediaKind === "image" && mimeType.startsWith("image/")) ||
    (mediaKind === "audio" && mimeType.startsWith("audio/")) ||
    (mediaKind === "video" && mimeType.startsWith("video/"))
  );
}
