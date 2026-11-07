import type { ForwardRefExoticComponent, RefAttributes } from "react";
import type { PlainTextEditorBuffer } from "../text-editor/plain-text-buffer.js";
import type {
  TextEditorConfiguration,
  TextEditorContent,
} from "../../../../../.tmp/yichen-contracts/index.js";

export type TextEditorSelectionSnapshot = Readonly<{
  collapsed: boolean;
  end: number | null;
  start: number | null;
  text: string;
}>;

export type TextEditorPresentation = "read" | "quick" | "full";

export interface TextEditorHandle {
  focus(): void;
  getContent(): TextEditorContent;
  getHtml(): string;
  getSelection(): TextEditorSelectionSnapshot | null;
  getSnapshot(): TextEditorContent;
  insertText(text: string): void;
  replaceContent(content: TextEditorContent): void;
  replaceDocument(content: TextEditorContent): void;
  replaceDocumentFromHtml(html: string): void;
  replaceSelection(text: string): void;
}

export type TextEditorToolProps = Readonly<{
  configuration: TextEditorConfiguration;
  initialContent: TextEditorContent;
  label: string;
  presentation?: TextEditorPresentation;
  buffer?: PlainTextEditorBuffer;
  onContentChange: (content: TextEditorContent, valid: boolean) => void;
  onValidationError?: (message: string) => void;
}>;

export type TextEditorRenderer = ForwardRefExoticComponent<
  TextEditorToolProps & RefAttributes<TextEditorHandle>
>;

export type { TextEditorConfiguration, TextEditorContent };
