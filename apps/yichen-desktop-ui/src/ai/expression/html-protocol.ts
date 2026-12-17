// Same structured-clone boundary in both local conversation views. Validate at each receiver.
export type HtmlEvent = {
  id: number; type: string; value?: string; checked?: boolean; key?: string;
  x?: number; y?: number; buttons?: number;
};
export type HtmlNode = string | {
  id: number; tag: string; attrs: Record<string, string>; children: HtmlNode[];
  value?: string; checked?: boolean; canvas?: (string | number | boolean)[][];
};
export type HtmlFrame = { root: HtmlNode; styles: string[] };
export type HtmlInput = { type: "start"; html: string } | { type: "event"; event: HtmlEvent } | { type: "stop" };
export type HtmlOutput = { type: "frame"; frame: HtmlFrame } | { type: "error"; code: string } | { type: "heartbeat" };
