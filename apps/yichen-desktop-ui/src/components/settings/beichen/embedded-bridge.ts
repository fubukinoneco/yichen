import { type RefObject, useCallback, useEffect } from "react";

type DecodeResult<Request> =
  | Readonly<{ status: "ignored" }>
  | Readonly<{ status: "rejected"; requestId: string; errorCode: string }>
  | Readonly<{ status: "accepted"; request: Request }>;

export type EmbeddedBridgeProtocol<Request extends { request_id: string }> =
  Readonly<{
    origin(url: string): string;
    decode(data: unknown): DecodeResult<Request>;
    dispatch(request: Request): Promise<unknown>;
    failure(requestId: string, code: string): unknown;
    ready(): unknown;
    busyCode: string;
  }>;

export function useEmbeddedBridge<Request extends { request_id: string }>(
  frame: RefObject<HTMLIFrameElement | null>,
  url: string | null,
  protocol: EmbeddedBridgeProtocol<Request>,
): () => void {
  const publishReady = useCallback(() => {
    if (url === null) return;
    frame.current?.contentWindow?.postMessage(
      protocol.ready(),
      protocol.origin(url),
    );
  }, [frame, protocol, url]);

  useEffect(() => {
    if (url === null) return;
    const origin = protocol.origin(url);
    const pending = new Set<string>();
    let active = true;
    const onMessage = (event: MessageEvent<unknown>) => {
      const child = frame.current?.contentWindow;
      if (!child || event.source !== child || event.origin !== origin) return;
      const decoded = protocol.decode(event.data);
      if (decoded.status === "ignored") return;
      if (decoded.status === "rejected") {
        child.postMessage(
          protocol.failure(decoded.requestId, decoded.errorCode),
          origin,
        );
        return;
      }
      const requestId = decoded.request.request_id;
      if (pending.has(requestId)) {
        child.postMessage(
          protocol.failure(requestId, protocol.busyCode),
          origin,
        );
        return;
      }
      pending.add(requestId);
      void protocol
        .dispatch(decoded.request)
        .then((response) => {
          if (active && frame.current?.contentWindow === child)
            child.postMessage(response, origin);
        })
        .finally(() => pending.delete(requestId));
    };
    window.addEventListener("message", onMessage);
    publishReady();
    return () => {
      active = false;
      pending.clear();
      window.removeEventListener("message", onMessage);
    };
  }, [frame, protocol, publishReady, url]);
  return publishReady;
}
