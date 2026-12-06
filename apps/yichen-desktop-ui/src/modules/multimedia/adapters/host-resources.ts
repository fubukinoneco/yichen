import { RESERVED_MESSAGE, type ResourcePort, type ResourceRef, type ResolveResult } from "../contracts.js";

export interface AuthorizedResourceBridge {
  resolveForPlayback(ref: Exclude<ResourceRef, { kind: "preview" }>, signal: AbortSignal, instanceId: string): Promise<ResolveResult>;
}

// The host supplies the existing resource-use owner adapter, never a fake component runtime.
export function createHostResourcePort(bridge?: AuthorizedResourceBridge): ResourcePort {
  return {
    async resolve(ref, signal, instanceId) {
      if (signal.aborted) return { status: "unavailable", message: "播放请求已取消" };
      if (!bridge || ref.kind === "preview") return { status: "reserved", message: RESERVED_MESSAGE };
      try {
        return await bridge.resolveForPlayback(ref, signal, instanceId);
      } catch {
        return { status: "unavailable", message: "资源服务暂时不可用，请稍后重试" };
      }
    },
  };
}
