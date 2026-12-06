import { invoke } from "@tauri-apps/api/core";

export function fetchVideoDanmakuPayload(cid: number): Promise<unknown> {
  return invoke<unknown>("video_danmaku_fetch", { cid });
}
