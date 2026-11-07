import type {
  DOMConversionMap,
  DOMExportOutput,
  EditorConfig,
  LexicalEditor,
  LexicalNode,
  NodeKey,
  SerializedLexicalNode,
  Spread,
} from "lexical";
import { DecoratorNode } from "lexical";
import type { JSX } from "react";

export type EditorMediaKind = "image" | "gif" | "audio" | "video";

export type SerializedEditorMediaNode = Spread<
  {
    altText: string;
    kind: EditorMediaKind;
    mimeType: string;
    name: string;
    src: string;
  },
  SerializedLexicalNode
>;

type EditorMediaNodePayload = Readonly<{
  altText?: string;
  kind: EditorMediaKind;
  mimeType: string;
  name: string;
  src: string;
}>;

export class EditorMediaNode extends DecoratorNode<JSX.Element> {
  __altText: string;
  __kind: EditorMediaKind;
  __mimeType: string;
  __name: string;
  __src: string;

  static getType(): string {
    return "yichen-editor-media";
  }

  static clone(node: EditorMediaNode): EditorMediaNode {
    return new EditorMediaNode(
      {
        altText: node.__altText,
        kind: node.__kind,
        mimeType: node.__mimeType,
        name: node.__name,
        src: node.__src,
      },
      node.__key,
    );
  }

  static importJSON(
    serializedNode: SerializedEditorMediaNode,
  ): EditorMediaNode {
    return new EditorMediaNode({
      altText: serializedNode.altText,
      kind: serializedNode.kind,
      mimeType: serializedNode.mimeType,
      name: serializedNode.name,
      src: serializedNode.src,
    });
  }

  static importDOM(): DOMConversionMap | null {
    return {
      audio: () => ({
        conversion: (element) => convertMediaElement(element, "audio"),
        priority: 2,
      }),
      img: () => ({
        conversion: (element) => {
          const image = element as HTMLImageElement;
          const source = (image.currentSrc || image.src).toLowerCase();
          return convertMediaElement(
            image,
            image.dataset.yichenMediaKind === "gif" ||
              source.includes("image/gif") ||
              source.endsWith(".gif")
              ? "gif"
              : "image",
          );
        },
        priority: 2,
      }),
      video: () => ({
        conversion: (element) => convertMediaElement(element, "video"),
        priority: 2,
      }),
    };
  }

  constructor(payload: EditorMediaNodePayload, key?: NodeKey) {
    super(key);
    this.__altText = payload.altText ?? "";
    this.__kind = payload.kind;
    this.__mimeType = payload.mimeType;
    this.__name = payload.name;
    this.__src = payload.src;
  }

  createDOM(_config: EditorConfig): HTMLElement {
    const element = document.createElement("div");
    element.className = "standard-editor-media-shell";
    return element;
  }

  updateDOM(): false {
    return false;
  }

  exportJSON(): SerializedEditorMediaNode {
    return {
      ...super.exportJSON(),
      altText: this.__altText,
      kind: this.__kind,
      mimeType: this.__mimeType,
      name: this.__name,
      src: this.__src,
      type: EditorMediaNode.getType(),
      version: 1,
    };
  }

  exportDOM(_editor: LexicalEditor): DOMExportOutput {
    const element = document.createElement(
      this.__kind === "audio" || this.__kind === "video" ? this.__kind : "img",
    );
    element.dataset.yichenMediaKind = this.__kind;
    element.dataset.yichenMediaName = this.__name;
    element.dataset.yichenMediaMime = this.__mimeType;
    element.setAttribute("src", this.__src);
    if (element instanceof HTMLImageElement) {
      element.alt = this.__altText;
    } else {
      element.setAttribute("controls", "");
      element.setAttribute("preload", "metadata");
    }
    return { element };
  }

  decorate(): JSX.Element {
    return (
      <figure
        className="standard-editor-media"
        contentEditable={false}
        data-media-kind={this.__kind}
      >
        {this.__kind === "audio" ? (
          <audio controls preload="metadata" src={this.__src}>
            <track kind="captions" />
          </audio>
        ) : this.__kind === "video" ? (
          <video controls preload="metadata" src={this.__src}>
            <track kind="captions" />
          </video>
        ) : (
          <img src={this.__src} alt={this.__altText} />
        )}
        <figcaption>{this.__name}</figcaption>
      </figure>
    );
  }

  isInline(): false {
    return false;
  }
}

export function $createEditorMediaNode(
  payload: EditorMediaNodePayload,
): EditorMediaNode {
  return new EditorMediaNode(payload);
}

export function $isEditorMediaNode(
  node: LexicalNode | null | undefined,
): node is EditorMediaNode {
  return node instanceof EditorMediaNode;
}

function convertMediaElement(
  element: HTMLElement,
  kind: EditorMediaKind,
): Readonly<{ node: EditorMediaNode | null }> {
  const src = element.getAttribute("src") ?? "";
  if (!isSafeMediaSource(src, kind)) return { node: null };
  const name = element.dataset.yichenMediaName ?? "media";
  const mimeType =
    element.dataset.yichenMediaMime ?? inferMimeTypeFromSource(src, kind);
  return {
    node: new EditorMediaNode({
      altText:
        element instanceof HTMLImageElement
          ? element.alt || element.dataset.yichenMediaName || ""
          : "",
      kind,
      mimeType,
      name,
      src,
    }),
  };
}

function isSafeMediaSource(src: string, kind: EditorMediaKind): boolean {
  const normalized = src.trim().toLowerCase();
  if (
    normalized.startsWith("https://") ||
    normalized.startsWith("http://") ||
    normalized.startsWith("blob:")
  ) {
    return true;
  }
  const expectedPrefix =
    kind === "image" || kind === "gif" ? "data:image/" : `data:${kind}/`;
  return normalized.startsWith(expectedPrefix);
}

function inferMimeTypeFromSource(src: string, kind: EditorMediaKind): string {
  const match = /^data:([^;,]+)/i.exec(src);
  return (
    match?.[1] ??
    (kind === "gif" ? "image/gif" : kind === "image" ? "image/*" : `${kind}/*`)
  );
}
