import { createElement, forwardRef, useImperativeHandle, useRef } from "react";
import type {
  PlainTextEditorBuffer as HostPlainTextEditorBuffer,
  StandardTextEditorTool as HostStandardTextEditorTool,
  HostOfficeTextEditorTool,
  TextEditorConfiguration,
  TextEditorContent,
  TextEditorHandle,
  TextEditorSelectionSnapshot,
  TextEditorToolProps,
} from "../../tools/standard-tools/text-editor.js";
import {
  TEXT_EDITOR_FRONTEND_FEATURE_SLICES,
  TEXT_EDITOR_FRONTEND_PACKAGE_ID,
  TEXT_EDITOR_FRONTEND_TOOL_IDS,
  TEXT_EDITOR_FRONTEND_VERSION,
} from "../../tools/standard-tools/text-editor-metadata.js";
import { createPlainTextEditorBuffer } from "../../tools/text-editor/plain-text-buffer.js";
import { TextEditorTool } from "../../tools/text-editor/text-editor.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  type ComponentStandardToolAuthorization,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";
import { authorizeComponentTextEditorHandle } from "../component-standard-tool-text-editor-handle.js";
import { TextFormula } from "../../tools/text-editor/formula.js";

export type PlainTextEditorBuffer = Pick<HostPlainTextEditorBuffer, "getSnapshot" | "replaceText">;
export type StandardTextEditorTool = Omit<HostStandardTextEditorTool, "createDocumentEditor" | "createBuffer"> & Readonly<{
  createBuffer:(options:Parameters<HostStandardTextEditorTool["createBuffer"]>[0])=>PlainTextEditorBuffer;
  loadOfficeDeck: () => Promise<Pick<Awaited<ReturnType<HostOfficeTextEditorTool["loadOfficeDeck"]>>, "createDeckDocument" | "validateDeckDocument">>;
  loadOfficeExchange: () => Promise<Pick<Awaited<ReturnType<HostOfficeTextEditorTool["loadOfficeExchange"]>>, "exportPptx">>;
  renderFormula: (source: string, displayMode?: boolean) => ReturnType<typeof createElement>;
  renderImage: (source: string, alt: string, className?: string) => ReturnType<typeof createElement>;
}>;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardTextEditorTool
>();

const TEXT_EDITOR_FEATURE_SLICES: Readonly<
  Record<TextEditorConfiguration["enabled_features"][number], string>
> = Object.freeze({
  selection: "text.selection",
  undo_redo: "text.undo_redo",
  markdown_formatting: "text.markdown",
  rich_text_formatting: "text.rich",
  inline_code: "text.inline_code",
  link: "text.link",
  list: "text.list",
  code_block: "text.code_block",
  table: "text.table",
  media_image: "text.media.image",
  media_gif: "text.media.gif",
  media_audio: "text.media.audio",
  media_video: "text.media.video",
});

export function requireStandardTextEditorTool(
  runtime: ComponentAuthorRuntimePort,
): StandardTextEditorTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    TEXT_EDITOR_FRONTEND_PACKAGE_ID,
    TEXT_EDITOR_FRONTEND_FEATURE_SLICES,
  );
  const renderer = forwardRef<TextEditorHandle, TextEditorToolProps>(
    function AuthorizedTextEditorTool(props, forwardedRef) {
      assertTextEditorConfiguration(authorization, props.configuration);
      if (props.presentation !== undefined) {
        assertComponentStandardToolFeature(authorization, "text.presentation");
      }
      if (props.buffer !== undefined) {
        assertComponentStandardToolFeature(authorization, "text.presentation");
        assertComponentStandardToolFeature(authorization, "text.undo_redo");
      }
      const editorRef = useRef<TextEditorHandle>(null);
      useImperativeHandle(
        forwardedRef,
        () =>
          authorizeComponentTextEditorHandle(
            editorRef,
            authorization,
            props.configuration,
          ),
        [props.configuration],
      );
      return createElement(TextEditorTool, { ...props, ref: editorRef });
    },
  );
  const tool: StandardTextEditorTool = Object.freeze({
    kind: "renderer",
    packageId: TEXT_EDITOR_FRONTEND_PACKAGE_ID,
    toolIds: TEXT_EDITOR_FRONTEND_TOOL_IDS,
    version: TEXT_EDITOR_FRONTEND_VERSION,
    featureSlices: authorization.featureSlices,
    renderer,
    renderFormula: (source, displayMode = false) => {
      assertComponentStandardToolFeature(authorization, "text.document");
      return createElement(TextFormula, { source, displayMode });
    },
    renderImage: (source, alt, className) => {
      assertComponentStandardToolFeature(authorization, "text.media.image");
      if (!source.startsWith("data:image/png;base64,")) throw new Error("text_editor.inline_png_required");
      return createElement("img", { src: source, alt, className });
    },
    loadOfficeDeck: async () => {
      assertComponentStandardToolFeature(authorization, "text.document.deck");
      const { createDeckDocument, validateDeckDocument } = await import("../../tools/office/slides/controller.js");
      return Object.freeze({ createDeckDocument, validateDeckDocument });
    },
    loadOfficeExchange: () => {
      assertComponentStandardToolFeature(authorization, "text.document.exchange");
      return import("../../tools/office/exchange/pptx-export-client.js");
    },
    createBuffer: (options) => {
      assertComponentStandardToolFeature(authorization, "text.plain");
      const buffer=createPlainTextEditorBuffer(options);
      return Object.freeze({getSnapshot:buffer.getSnapshot,replaceText:(text:string)=>buffer.replaceText(text)});
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

function assertTextEditorConfiguration(
  authorization: ComponentStandardToolAuthorization,
  configuration: TextEditorConfiguration,
): void {
  assertComponentStandardToolFeature(
    authorization,
    {
      plain_text: "text.plain",
      markdown: "text.markdown",
      rich_text: "text.rich",
    }[configuration.format],
  );
  if (configuration.read_only) {
    assertComponentStandardToolFeature(authorization, "text.read_only");
  }
  for (const feature of configuration.enabled_features) {
    assertComponentStandardToolFeature(
      authorization,
      TEXT_EDITOR_FEATURE_SLICES[feature],
    );
  }
}

export type {
  TextEditorConfiguration,
  TextEditorContent,
  TextEditorHandle,
  TextEditorSelectionSnapshot,
  TextEditorToolProps,
};
