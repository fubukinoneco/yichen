import type {
  TextEditorConfiguration,
  TextEditorContent,
  TextEditorHandle,
} from "../tools/standard-tools/text-editor.js";
import {
  assertComponentStandardToolFeature,
  type ComponentStandardToolAuthorization,
} from "./component-standard-tool-authority.js";

/** Builds the imperative half of the text-editor facade without exposing the host handle. */
export function authorizeComponentTextEditorHandle(
  editorRef: Readonly<{ current: TextEditorHandle | null }>,
  authorization: ComponentStandardToolAuthorization,
  configuration: TextEditorConfiguration,
): TextEditorHandle {
  const editor = () => {
    if (editorRef.current === null) {
      throw new Error("component.standard_tool_text_editor_not_ready");
    }
    return editorRef.current;
  };
  const assertWritable = () => {
    if (configuration.read_only) {
      throw new Error("component.standard_tool_text_editor_read_only");
    }
  };
  const assertSelection = () =>
    assertComponentStandardToolFeature(authorization, "text.selection");
  const handle: TextEditorHandle = Object.freeze({
    focus: () => editor().focus(),
    getContent: () => editor().getContent(),
    getHtml: () => {
      assertComponentStandardToolFeature(authorization, "text.rich");
      return editor().getHtml();
    },
    getSelection: () => {
      assertSelection();
      return editor().getSelection();
    },
    getSnapshot: () => editor().getSnapshot(),
    insertText: (text: string) => {
      assertWritable();
      assertSelection();
      editor().insertText(text);
    },
    replaceContent: (content: TextEditorContent) => {
      assertWritable();
      editor().replaceContent(content);
    },
    replaceDocument: (content: TextEditorContent) => {
      assertWritable();
      editor().replaceDocument(content);
    },
    replaceDocumentFromHtml: (html: string) => {
      assertComponentStandardToolFeature(authorization, "text.rich");
      assertWritable();
      editor().replaceDocumentFromHtml(html);
    },
    replaceSelection: (text: string) => {
      assertWritable();
      assertSelection();
      editor().replaceSelection(text);
    },
  });
  return handle;
}
