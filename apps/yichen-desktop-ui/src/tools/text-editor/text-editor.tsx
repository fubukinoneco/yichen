import { $createCodeNode, $isCodeNode, CodeNode } from "@lexical/code";
import { $generateHtmlFromNodes, $generateNodesFromDOM } from "@lexical/html";
import {
  $createLinkNode,
  $isLinkNode,
  $toggleLink,
  LinkNode,
} from "@lexical/link";
import {
  $isListItemNode,
  $isListNode,
  INSERT_ORDERED_LIST_COMMAND,
  INSERT_UNORDERED_LIST_COMMAND,
  ListItemNode,
  ListNode,
} from "@lexical/list";
import { LexicalComposer } from "@lexical/react/LexicalComposer";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import { ContentEditable } from "@lexical/react/LexicalContentEditable";
import { LexicalErrorBoundary } from "@lexical/react/LexicalErrorBoundary";
import { HistoryPlugin } from "@lexical/react/LexicalHistoryPlugin";
import { LinkPlugin } from "@lexical/react/LexicalLinkPlugin";
import { ListPlugin } from "@lexical/react/LexicalListPlugin";
import { OnChangePlugin } from "@lexical/react/LexicalOnChangePlugin";
import { RichTextPlugin } from "@lexical/react/LexicalRichTextPlugin";
import { TablePlugin } from "@lexical/react/LexicalTablePlugin";
import {
  $createHeadingNode,
  $createQuoteNode,
  $isHeadingNode,
  $isQuoteNode,
  HeadingNode,
  QuoteNode,
} from "@lexical/rich-text";
import { $patchStyleText, $setBlocksType } from "@lexical/selection";
import {
  INSERT_TABLE_COMMAND,
  TableCellNode,
  TableNode,
  TableRowNode,
} from "@lexical/table";
import { mergeRegister } from "@lexical/utils";
import DOMPurify from "dompurify";
import {
  $createParagraphNode,
  $createTextNode,
  $getNodeByKey,
  $getRoot,
  $getSelection,
  $insertNodes,
  $isElementNode,
  $isRangeSelection,
  $isTextNode,
  $setSelection,
  CAN_REDO_COMMAND,
  CAN_UNDO_COMMAND,
  COMMAND_PRIORITY_LOW,
  type EditorState,
  type ElementNode,
  FORMAT_ELEMENT_COMMAND,
  FORMAT_TEXT_COMMAND,
  INDENT_CONTENT_COMMAND,
  type LexicalEditor,
  type LexicalNode,
  OUTDENT_CONTENT_COMMAND,
  type RangeSelection,
  REDO_COMMAND,
  type TextFormatType,
  type TextNode,
  UNDO_COMMAND,
} from "lexical";
import {
  AlignCenter,
  AlignJustify,
  AlignLeft,
  AlignRight,
  AudioLines,
  Bold,
  Check,
  Code2,
  Eraser,
  FileImage,
  Image,
  IndentDecrease,
  IndentIncrease,
  Italic,
  Link2,
  List as ListIcon,
  ListOrdered,
  Palette,
  Pencil,
  Plus,
  Redo2,
  Save,
  Strikethrough,
  Table2,
  Trash2,
  Type,
  Underline,
  Undo2,
  Video,
  X,
} from "lucide-react";
import {
  type ChangeEvent,
  type FormEvent,
  type ForwardedRef,
  forwardRef,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  type RefObject,
  type SyntheticEvent,
  useEffect,
  useImperativeHandle,
  useInsertionEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { effectAttributes } from "../../design/effects.js";
import type {
  TextEditorConfiguration,
  TextEditorContent,
  TextEditorHandle,
  TextEditorSelectionSnapshot,
  TextEditorToolProps,
} from "../standard-tools/text-editor-contract.js";
import {
  $createEditorMediaNode,
  type EditorMediaKind,
  EditorMediaNode,
} from "./media-node.js";
import textEditorCssText from "./text-editor.css?inline";
import {
  serializedContentBytes,
  serializeTextEditorRichDocument,
  validateTextEditorConfiguration,
  validateTextEditorContent,
  wrapTextSelection,
} from "./text-editor-state.js";
import {
  createTextEditorCustomStyle,
  defaultTextEditorStyleLibrary,
  deleteTextEditorStyle,
  readTextEditorStyleLibrary,
  type TextEditorSavedStyle,
  type TextEditorStyleLibrary,
  textEditorFontFamilies,
  textEditorFontSizes,
  updateTextEditorStyle,
  writeTextEditorStyleLibrary,
} from "./text-editor-style-library.js";

const TEXT_EDITOR_STYLE_ATTRIBUTE = "data-yichen-standard-tool-style";
const TEXT_EDITOR_STYLE_ID = "yichen.text_editor";
let textEditorStyleReferences = 0;
let textEditorStyleElement: HTMLStyleElement | null = null;
const sourceBufferLeases = new WeakMap<NonNullable<TextEditorToolProps["buffer"]>, object>();

function assertTextEditorWritable(configuration: TextEditorConfiguration): void {
  if (configuration.read_only) throw new Error("text_editor.read_only");
}

function preventTextEditorWrite(event: SyntheticEvent): void {
  event.preventDefault();
  event.stopPropagation();
}

function preventReadOnlyKey(event: KeyboardEvent<HTMLDivElement>): void {
  const key = event.key.toLowerCase();
  const writes = event.ctrlKey || event.metaKey
    ? ["x", "v", "z", "y", "b", "i", "u", "backspace", "delete", "enter"].includes(key)
    : event.key.length === 1 || ["Backspace", "Delete", "Enter"].includes(event.key);
  if (writes) preventTextEditorWrite(event);
}

function RichEditablePlugin({ readOnly }: Readonly<{ readOnly: boolean }>) {
  const [editor] = useLexicalComposerContext();
  useLayoutEffect(() => { editor.setEditable(!readOnly); }, [editor, readOnly]);
  return null;
}

export const TextEditorTool = forwardRef(function TextEditorTool(
  {
    configuration,
    initialContent,
    label,
    onContentChange,
    onValidationError,
    presentation = "full",
    buffer,
  }: TextEditorToolProps,
  ref: ForwardedRef<TextEditorHandle>,
) {
  useInsertionEffect(() => acquireTextEditorStyleSheet(), []);
  validateTextEditorConfiguration(configuration);
  if(!["read","quick","full"].includes(presentation))throw new Error("text_editor.invalid_presentation");
  if (buffer !== undefined && configuration.format === "rich_text") throw new Error("text_editor.buffer_source_only");
  const effectiveConfiguration = {
    ...configuration,
    read_only: configuration.read_only || presentation === "read",
  };
  if (configuration.format === "rich_text") {
    return (
      <RichTextEditor
        ref={ref}
        configuration={effectiveConfiguration}
        presentation={presentation}
        initialContent={initialContent}
        label={label}
        onContentChange={onContentChange}
        {...(onValidationError === undefined ? {} : { onValidationError })}
      />
    );
  }
  return (
    <SourceTextEditor
      ref={ref}
      configuration={effectiveConfiguration}
      presentation={presentation}
      {...(buffer === undefined ? {} : { buffer })}
      initialContent={initialContent}
      label={label}
      onContentChange={onContentChange}
      {...(onValidationError === undefined ? {} : { onValidationError })}
    />
  );
});

function acquireTextEditorStyleSheet(): () => void {
  if (typeof document === "undefined") return () => undefined;
  let element = textEditorStyleElement;
  if (element === null || !element.isConnected) {
    const adopted = document.head.querySelector<HTMLStyleElement>(
      `style[${TEXT_EDITOR_STYLE_ATTRIBUTE}="${TEXT_EDITOR_STYLE_ID}"]`,
    );
    if (adopted !== null && adopted.textContent !== textEditorCssText) {
      throw new Error("text_editor.style.content_mismatch");
    }
    element = adopted ?? document.createElement("style");
    if (adopted === null) {
      element.setAttribute(TEXT_EDITOR_STYLE_ATTRIBUTE, TEXT_EDITOR_STYLE_ID);
      element.textContent = textEditorCssText;
      document.head.append(element);
    }
    textEditorStyleElement = element;
  }
  textEditorStyleReferences += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    textEditorStyleReferences = Math.max(0, textEditorStyleReferences - 1);
    if (textEditorStyleReferences !== 0) return;
    textEditorStyleElement?.remove();
    textEditorStyleElement = null;
  };
}

const SourceTextEditor = forwardRef(function SourceTextEditor(
  {
    configuration,
    initialContent,
    label,
    onContentChange,
    onValidationError,
    presentation = "full",
    buffer,
  }: TextEditorToolProps,
  ref: ForwardedRef<TextEditorHandle>,
) {
  const [text, setText] = useState(() => {
    validateTextEditorContent(configuration, initialContent);
    const initialText=buffer?.getSnapshot().content.text??initialContent.text;
    validateTextEditorContent(configuration,{format:configuration.format,text:initialText,rich_document:null});
    return initialText;
  });
  const textarea = useRef<HTMLTextAreaElement>(null);
  const contentRef = useRef<TextEditorContent>({...initialContent,text});
  const configurationRef = useRef(configuration);
  configurationRef.current = configuration;
  const bufferLease = useRef<object>({});
  const markdownFormatting = configuration.enabled_features.includes(
    "markdown_formatting",
  );

  useLayoutEffect(() => {
    if (buffer === undefined) return;
    const lease=bufferLease.current;
    sourceBufferLeases.set(buffer,lease);
    const sync = () => {
      const nextText = buffer.getSnapshot().content.text;
      contentRef.current = { format:configurationRef.current.format, text:nextText, rich_document:null };
      setText(nextText);
      queueMicrotask(() => {
        const saved = buffer.getSelection();
        textarea.current?.setSelectionRange(saved.start, saved.end, saved.direction);
      });
    };
    sync();
    const savedScroll=buffer.getScrollPosition();
    if(textarea.current){textarea.current.scrollTop=savedScroll.top;textarea.current.scrollLeft=savedScroll.left;}
    const unsubscribe=buffer.subscribe(sync);
    return()=>{
      if(sourceBufferLeases.get(buffer)!==lease){unsubscribe();return;}
      const element=textarea.current;
      try{
        if(element){
          buffer.setScrollPosition({top:element.scrollTop,left:element.scrollLeft});
          if(element.value===buffer.getSnapshot().content.text){
            buffer.setSelection({start:element.selectionStart,end:element.selectionEnd,direction:element.selectionDirection});
          }
          if(buffer.isComposing()&&!configurationRef.current.read_only&&element.value!==buffer.getSnapshot().content.text){
            buffer.replaceText(element.value,{start:element.selectionStart,end:element.selectionEnd,direction:element.selectionDirection});
          }
        }
      }catch(error){onValidationError?.(error instanceof Error?error.message:String(error));}
      finally{
        buffer.setComposing(false);unsubscribe();sourceBufferLeases.delete(buffer);
      }
    };
  }, [buffer]);
  useLayoutEffect(() => { if(buffer&&sourceBufferLeases.get(buffer)===bufferLease.current)buffer.setReadOnly(configuration.read_only); }, [buffer, configuration.read_only]);

  function publish(nextText: string, selection?: {start:number;end:number;direction?:"forward"|"backward"|"none"}): boolean {
    if (configurationRef.current.read_only) return false;
    if(buffer&&sourceBufferLeases.get(buffer)!==bufferLease.current)throw new Error("text_editor.inactive_projection");
    const content: TextEditorContent = {
      format: configuration.format,
      text: nextText,
      rich_document: null,
    };
    const valid =
      serializedContentBytes(content) <= configuration.max_content_bytes;
    if (!valid) {
      onContentChange(content, false);
      onValidationError?.("内容已达到编辑器容量上限");
      onContentChange(contentRef.current, true);
      return false;
    }
    try{buffer?.replaceText(nextText, selection);}
    catch(error){
      onValidationError?.(error instanceof Error?error.message:String(error));
      onContentChange(contentRef.current,true);return false;
    }
    contentRef.current = content;
    setText(nextText);
    onContentChange(content, true);
    return true;
  }

  function replaceCurrentSelection(value: string) {
    assertTextEditorWritable(configurationRef.current);
    const element = textarea.current;
    const start = element?.selectionStart ?? text.length;
    const end = element?.selectionEnd ?? text.length;
    const nextText = `${text.slice(0, start)}${value}${text.slice(end)}`;
    const position = start + value.length;
    if (!publish(nextText,{start:position,end:position})) return;
    queueMicrotask(() => {
      element?.focus();
      element?.setSelectionRange(position, position);
    });
  }

  function applyMarkdown(prefix: string, suffix = prefix) {
    assertTextEditorWritable(configurationRef.current);
    const element = textarea.current;
    if (element === null) return;
    const result = wrapTextSelection(
      text,
      element.selectionStart,
      element.selectionEnd,
      prefix,
      suffix,
    );
    if (!publish(result.text,{start:result.selectionStart,end:result.selectionEnd})) return;
    queueMicrotask(() => {
      element.focus();
      element.setSelectionRange(result.selectionStart, result.selectionEnd);
    });
  }

  function replaceDocument(content: TextEditorContent) {
    assertTextEditorWritable(configurationRef.current);
    validateTextEditorContent(configuration, content);
    publish(content.text);
  }

  useImperativeHandle(ref, () => ({
    focus: () => textarea.current?.focus(),
    getContent: () => structuredClone(contentRef.current),
    getHtml: () => `<pre>${escapeHtml(contentRef.current.text)}</pre>`,
    getSelection: () => {
      const element = textarea.current;
      if (element === null) return null;
      return {
        collapsed: element.selectionStart === element.selectionEnd,
        end: element.selectionEnd,
        start: element.selectionStart,
        text: element.value.slice(element.selectionStart, element.selectionEnd),
      };
    },
    getSnapshot: () => structuredClone(contentRef.current),
    insertText: replaceCurrentSelection,
    replaceContent: replaceDocument,
    replaceDocument,
    replaceDocumentFromHtml: (html) => {
      assertTextEditorWritable(configurationRef.current);
      const parsed = new DOMParser().parseFromString(html, "text/html");
      replaceDocument({
        format: configuration.format,
        rich_document: null,
        text: parsed.body.textContent ?? "",
      });
    },
    replaceSelection: replaceCurrentSelection,
  }));

  return (
    <div className="standard-text-editor" data-format={configuration.format} data-presentation={presentation}>
      {!configuration.read_only && presentation === "full" && markdownFormatting ? (
        <EditorToolbar>
          <ToolbarButton label="粗体" onClick={() => applyMarkdown("**")}>
            <Bold aria-hidden="true" size={16} />
          </ToolbarButton>
          <ToolbarButton label="斜体" onClick={() => applyMarkdown("_")}>
            <Italic aria-hidden="true" size={16} />
          </ToolbarButton>
          <ToolbarButton label="行内代码" onClick={() => applyMarkdown("`")}>
            <Code2 aria-hidden="true" size={16} />
          </ToolbarButton>
          <ToolbarButton
            label="链接"
            onClick={() => applyMarkdown("[", "](https://)")}
          >
            <Link2 aria-hidden="true" size={16} />
          </ToolbarButton>
          <ToolbarButton
            label="无序列表"
            onClick={() => applyMarkdown("- ", "")}
          >
            <ListIcon aria-hidden="true" size={16} />
          </ToolbarButton>
        </EditorToolbar>
      ) : null}
      <textarea
        ref={textarea}
        className="standard-text-source"
        aria-label={label}
        value={text}
        readOnly={configuration.read_only}
        onScroll={(event)=>{if(buffer&&sourceBufferLeases.get(buffer)===bufferLease.current)buffer.setScrollPosition({top:event.currentTarget.scrollTop,left:event.currentTarget.scrollLeft});}}
        onBeforeInput={() => {
          const element=textarea.current;
          if(buffer&&element&&sourceBufferLeases.get(buffer)===bufferLease.current)buffer.setSelection({start:element.selectionStart,end:element.selectionEnd,direction:element.selectionDirection});
        }}
        onSelect={(event) => {if(buffer&&sourceBufferLeases.get(buffer)===bufferLease.current)buffer.setSelection({start:event.currentTarget.selectionStart,end:event.currentTarget.selectionEnd,direction:event.currentTarget.selectionDirection});}}
        onCompositionStart={() => {if(buffer&&sourceBufferLeases.get(buffer)===bufferLease.current)buffer.setComposing(true);}}
        onCompositionEnd={(event) => {
          if(buffer&&sourceBufferLeases.get(buffer)===bufferLease.current){
            try{publish(event.currentTarget.value,{start:event.currentTarget.selectionStart,end:event.currentTarget.selectionEnd,direction:event.currentTarget.selectionDirection});}
            finally{buffer.setComposing(false);}
          }
        }}
        onKeyDown={(event) => {
          if(!buffer||!(event.ctrlKey||event.metaKey)||!["z","y"].includes(event.key.toLowerCase()))return;
          event.preventDefault();
          if(configurationRef.current.read_only||buffer.isComposing())return;
          const next=event.key.toLowerCase()==="y"||event.shiftKey?buffer.redo():buffer.undo();
          onContentChange({format:configurationRef.current.format,text:next.content.text,rich_document:null},true);
        }}
        onChange={(event: ChangeEvent<HTMLTextAreaElement>) =>
          publish(event.target.value,{start:event.target.selectionStart,end:event.target.selectionEnd,direction:event.target.selectionDirection})
        }
      />
    </div>
  );
});

const RichTextEditor = forwardRef(function RichTextEditor(
  {
    configuration,
    initialContent,
    label,
    onContentChange,
    onValidationError,
    presentation = "full",
  }: TextEditorToolProps,
  ref: ForwardedRef<TextEditorHandle>,
) {
  const [initialEditor] = useState(() => {
    validateTextEditorContent(configuration, initialContent);
    return {
      content: initialContent,
      editorState: serializeRichDocumentContent(initialContent),
      styleLibrary: readTextEditorStyleLibrary(initialContent.rich_document),
    };
  });
  const latestValidContent = useRef(initialEditor.content);
  const validationErrorRef = useRef(onValidationError);
  const [styleLibrary, setStyleLibrary] = useState(initialEditor.styleLibrary);
  const styleLibraryRef = useRef(initialEditor.styleLibrary);

  function replaceStyleLibrary(next: TextEditorStyleLibrary) {
    styleLibraryRef.current = next;
    setStyleLibrary(next);
  }

  useEffect(() => {
    validationErrorRef.current = onValidationError;
  }, [onValidationError]);

  const initialConfig = useMemo(
    () => ({
      namespace: `yichen-${configuration.editor_id}`,
      editable: !configuration.read_only,
      editorState: initialEditor.editorState,
      nodes: [
        CodeNode,
        EditorMediaNode,
        HeadingNode,
        LinkNode,
        ListItemNode,
        ListNode,
        QuoteNode,
        TableCellNode,
        TableNode,
        TableRowNode,
      ],
      onError(_error: Error) {
        validationErrorRef.current?.(
          "富文本编辑器无法处理当前内容，已尝试保留可恢复内容",
        );
      },
      theme: {
        code: "standard-editor-code",
        heading: {
          h1: "standard-editor-heading standard-editor-heading--h1",
          h2: "standard-editor-heading standard-editor-heading--h2",
          h3: "standard-editor-heading standard-editor-heading--h3",
        },
        link: "standard-editor-link",
        list: {
          listitem: "standard-editor-list-item",
          nested: { listitem: "standard-editor-list-item--nested" },
          ol: "standard-editor-list standard-editor-list--ordered",
          ul: "standard-editor-list standard-editor-list--unordered",
        },
        quote: "standard-editor-quote",
        table: "standard-editor-table",
        tableCell: "standard-editor-table-cell",
        tableCellHeader: "standard-editor-table-cell--header",
        tableRow: "standard-editor-table-row",
        text: {
          bold: "standard-editor-text--bold",
          code: "standard-editor-text--code",
          italic: "standard-editor-text--italic",
          strikethrough: "standard-editor-text--strikethrough",
          underline: "standard-editor-text--underline",
        },
      },
    }),
    [
      configuration.editor_id,
      configuration.read_only,
      initialEditor.editorState,
    ],
  );
  const formatting = configuration.enabled_features.includes(
    "rich_text_formatting",
  );
  const history = configuration.enabled_features.includes("undo_redo");

  return (
    <div className="standard-text-editor" data-format="rich_text" data-presentation={presentation}
      onBeforeInputCapture={configuration.read_only ? preventTextEditorWrite : undefined}
      onCutCapture={configuration.read_only ? preventTextEditorWrite : undefined}
      onPasteCapture={configuration.read_only ? preventTextEditorWrite : undefined}
      onDropCapture={configuration.read_only ? preventTextEditorWrite : undefined}
      onKeyDownCapture={configuration.read_only ? preventReadOnlyKey : undefined}>
      <LexicalComposer initialConfig={initialConfig}>
        <RichEditablePlugin readOnly={configuration.read_only} />
        <div hidden={configuration.read_only || presentation !== "full"}>
          <RichToolbar
            configuration={configuration}
            latestValidContent={latestValidContent}
            onContentChange={onContentChange}
            onStyleLibraryChange={replaceStyleLibrary}
            showFormatting={formatting}
            styleLibrary={styleLibrary}
            {...(onValidationError === undefined ? {} : { onValidationError })}
          />
        </div>
        <div className="standard-rich-surface">
          <RichTextPlugin
            contentEditable={
              <ContentEditable
                className="standard-rich-content"
                aria-label={label}
                role="textbox"
                spellCheck="true"
              />
            }
            placeholder={null}
            ErrorBoundary={LexicalErrorBoundary}
          />
        </div>
        {history ? <HistoryPlugin /> : null}
        {configuration.enabled_features.includes("list") ? (
          <ListPlugin hasStrictIndent />
        ) : null}
        {configuration.enabled_features.includes("link") ? (
          <LinkPlugin validateUrl={isSafeLinkUrl} />
        ) : null}
        {configuration.enabled_features.includes("table") ? (
          <TablePlugin
            hasCellBackgroundColor={false}
            hasCellMerge={false}
            hasHorizontalScroll
          />
        ) : null}
        <RichEditorHandlePlugin
          configuration={configuration}
          latestValidContent={latestValidContent}
          onStyleLibraryReplace={replaceStyleLibrary}
          refTarget={ref}
        />
        <BoundedContentPlugin
          configuration={configuration}
          latestValidContent={latestValidContent}
          onContentChange={onContentChange}
          styleLibrary={styleLibraryRef}
          {...(onValidationError === undefined ? {} : { onValidationError })}
        />
      </LexicalComposer>
    </div>
  );
});

function BoundedContentPlugin({
  configuration,
  latestValidContent,
  onContentChange,
  onValidationError,
  styleLibrary,
}: Readonly<{
  configuration: TextEditorConfiguration;
  latestValidContent: RefObject<TextEditorContent>;
  onContentChange: TextEditorToolProps["onContentChange"];
  onValidationError?: NonNullable<TextEditorToolProps["onValidationError"]>;
  styleLibrary: RefObject<TextEditorStyleLibrary>;
}>) {
  const [editor] = useLexicalComposerContext();
  const restoring = useRef(false);
  return (
    <OnChangePlugin
      ignoreSelectionChange
      onChange={(editorState) => {
        if (restoring.current) {
          restoring.current = false;
          return;
        }
        const content = contentFromEditorState(
          editorState,
          styleLibrary.current,
        );
        const valid =
          serializedContentBytes(content) <= configuration.max_content_bytes;
        onContentChange(content, valid);
        if (valid) {
          latestValidContent.current = content;
          return;
        }
        onValidationError?.("内容已达到编辑器容量上限，最后一次编辑已撤销");
        const previous = latestValidContent.current;
        restoring.current = true;
        queueMicrotask(() => {
          editor.setEditorState(
            editor.parseEditorState(serializeRichDocumentContent(previous)),
          );
          onContentChange(previous, true);
        });
      }}
    />
  );
}

function RichEditorHandlePlugin({
  configuration,
  latestValidContent,
  onStyleLibraryReplace,
  refTarget,
}: Readonly<{
  configuration: TextEditorConfiguration;
  latestValidContent: RefObject<TextEditorContent>;
  onStyleLibraryReplace: (styles: TextEditorStyleLibrary) => void;
  refTarget: ForwardedRef<TextEditorHandle>;
}>) {
  const [editor] = useLexicalComposerContext();
  const configurationRef = useRef(configuration);
  configurationRef.current = configuration;

  function replaceDocument(content: TextEditorContent) {
    assertTextEditorWritable(configurationRef.current);
    validateTextEditorContent(configuration, content);
    onStyleLibraryReplace(readTextEditorStyleLibrary(content.rich_document));
    editor.setEditorState(
      editor.parseEditorState(serializeRichDocumentContent(content)),
    );
  }

  function replaceSelection(text: string) {
    assertTextEditorWritable(configurationRef.current);
    editor.update(() => {
      assertTextEditorWritable(configurationRef.current);
      let selection = $getSelection();
      if (!$isRangeSelection(selection)) {
        $getRoot().selectEnd();
        selection = $getSelection();
      }
      if ($isRangeSelection(selection)) selection.insertText(text);
    });
  }

  useImperativeHandle(refTarget, () => ({
    focus: () => editor.focus(),
    getContent: () => structuredClone(latestValidContent.current),
    getHtml: () => {
      let html = "";
      editor.read(() => {
        html = $generateHtmlFromNodes(editor);
      });
      return html;
    },
    getSelection: () => {
      let snapshot: TextEditorSelectionSnapshot | null = null;
      editor.read(() => {
        const selection = $getSelection();
        if ($isRangeSelection(selection)) {
          snapshot = {
            collapsed: selection.isCollapsed(),
            end: null,
            start: null,
            text: selection.getTextContent(),
          };
        }
      });
      return snapshot;
    },
    getSnapshot: () => structuredClone(latestValidContent.current),
    insertText: replaceSelection,
    replaceContent: replaceDocument,
    replaceDocument,
    replaceDocumentFromHtml: (html) => {
      assertTextEditorWritable(configurationRef.current);
      if (
        new TextEncoder().encode(html).byteLength >
        configuration.max_content_bytes
      ) {
        throw new Error("HTML exceeds configured editor byte limit");
      }
      const sanitized = DOMPurify.sanitize(html, {
        ALLOW_DATA_ATTR: true,
        FORBID_TAGS: ["embed", "iframe", "object", "script", "style"],
        USE_PROFILES: { html: true },
      });
      const dom = new DOMParser().parseFromString(sanitized, "text/html");
      onStyleLibraryReplace(defaultTextEditorStyleLibrary());
      editor.update(() => {
        assertTextEditorWritable(configurationRef.current);
        const root = $getRoot();
        const nodes = $generateNodesFromDOM(editor, dom);
        root.clear();
        root.select();
        $insertNodes(nodes);
        if (root.getChildrenSize() === 0) root.append($createParagraphNode());
      });
    },
    replaceSelection,
  }));
  return null;
}

function RichToolbar({
  configuration,
  latestValidContent,
  onContentChange,
  onValidationError,
  onStyleLibraryChange,
  showFormatting,
  styleLibrary,
}: Readonly<{
  configuration: TextEditorConfiguration;
  latestValidContent: RefObject<TextEditorContent>;
  onContentChange: TextEditorToolProps["onContentChange"];
  onValidationError?: NonNullable<TextEditorToolProps["onValidationError"]>;
  onStyleLibraryChange: (styles: TextEditorStyleLibrary) => void;
  showFormatting: boolean;
  styleLibrary: TextEditorStyleLibrary;
}>) {
  const [editor] = useLexicalComposerContext();
  const [activeFormats, setActiveFormats] = useState<Set<TextFormatType>>(
    new Set(),
  );
  const [blockType, setBlockType] = useState("paragraph");
  const [activeStyleId, setActiveStyleId] = useState("body");
  const [selectionStyle, setSelectionStyle] = useState<TextEditorSavedStyle>(
    initialTextEditorStyle,
  );
  const [hasSelectedText, setHasSelectedText] = useState(false);
  const [canRedo, setCanRedo] = useState(false);
  const [canUndo, setCanUndo] = useState(false);
  const [linkActive, setLinkActive] = useState(false);
  const [toolbarPanel, setToolbarPanel] = useState<"link" | "table" | null>(
    null,
  );
  const [linkUrl, setLinkUrl] = useState("https://");
  const [linkError, setLinkError] = useState<string | null>(null);
  const [tableColumns, setTableColumns] = useState("3");
  const [tableRows, setTableRows] = useState("3");
  const [tableHeaders, setTableHeaders] = useState(true);
  const [tableError, setTableError] = useState<string | null>(null);
  const [styleDialogOpen, setStyleDialogOpen] = useState(false);
  const [styleDraft, setStyleDraft] = useState<TextEditorSavedStyle | null>(
    null,
  );
  const [styleDraftIsNew, setStyleDraftIsNew] = useState(false);
  const [styleError, setStyleError] = useState<string | null>(null);
  const lastSelectionRef = useRef<RangeSelection | null>(null);
  const selectedStyleSnapshotRef = useRef<TextEditorSavedStyle | null>(null);
  const pendingSelectionRef = useRef<RangeSelection | null>(null);
  const pendingLinkKeyRef = useRef<string | null>(null);
  const linkInputRef = useRef<HTMLInputElement>(null);
  const tableRowsInputRef = useRef<HTMLInputElement>(null);
  const imageInput = useRef<HTMLInputElement>(null);
  const gifInput = useRef<HTMLInputElement>(null);
  const audioInput = useRef<HTMLInputElement>(null);
  const videoInput = useRef<HTMLInputElement>(null);
  const styleNameInputRef = useRef<HTMLInputElement>(null);
  const toolbarSelectionFingerprintRef = useRef<string | null>(null);

  useEffect(() => {
    if (toolbarPanel === "link") linkInputRef.current?.focus();
    if (toolbarPanel === "table") tableRowsInputRef.current?.focus();
  }, [toolbarPanel]);

  useEffect(() => {
    if (styleDialogOpen) styleNameInputRef.current?.focus();
  }, [styleDialogOpen]);

  useEffect(() => {
    toolbarSelectionFingerprintRef.current = null;
    return mergeRegister(
      editor.registerUpdateListener(({ editorState }) => {
        editorState.read(() => {
          const selection = $getSelection();
          if (!$isRangeSelection(selection)) return;
          lastSelectionRef.current = selection.clone();
          const fingerprint = toolbarSelectionFingerprint(selection);
          if (toolbarSelectionFingerprintRef.current === fingerprint) return;
          toolbarSelectionFingerprintRef.current = fingerprint;
          const nextActiveFormats = new Set(
            (
              [
                "bold",
                "italic",
                "underline",
                "strikethrough",
                "code",
              ] satisfies TextFormatType[]
            ).filter((format) => selection.hasFormat(format)),
          );
          setActiveFormats((current) =>
            textFormatSetsEqual(current, nextActiveFormats)
              ? current
              : nextActiveFormats,
          );
          const anchorNode = selection.anchor.getNode();
          const element =
            anchorNode.getKey() === "root"
              ? anchorNode
              : anchorNode.getTopLevelElementOrThrow();
          const nextBlockType = blockTypeFromElement(element);
          setBlockType(nextBlockType);
          const snapshot = textStyleFromSelection(editor, selection);
          selectedStyleSnapshotRef.current = snapshot;
          setHasSelectedText(!selection.isCollapsed() && snapshot !== null);
          if (snapshot !== null) {
            setSelectionStyle((current) =>
              textEditorSavedStylesEqual(current, snapshot)
                ? current
                : snapshot,
            );
            setActiveStyleId(
              matchingTextStyleId(styleLibrary, snapshot) ??
                defaultStyleIdForBlock(snapshot.blockType),
            );
          }
          setLinkActive(
            $isLinkNode(anchorNode) || $isLinkNode(anchorNode.getParent()),
          );
        });
      }),
      editor.registerCommand(
        CAN_UNDO_COMMAND,
        (available) => {
          setCanUndo(available);
          return false;
        },
        COMMAND_PRIORITY_LOW,
      ),
      editor.registerCommand(
        CAN_REDO_COMMAND,
        (available) => {
          setCanRedo(available);
          return false;
        },
        COMMAND_PRIORITY_LOW,
      ),
    );
  }, [editor, styleLibrary]);

  function format(formatType: TextFormatType) {
    editor.update(() => {
      if (!editor.isEditable()) return;
      restoreToolbarSelection();
      editor.dispatchCommand(FORMAT_TEXT_COMMAND, formatType);
    });
  }

  function captureToolbarSelection() {
    editor.getEditorState().read(() => {
      const selection = $getSelection();
      if ($isRangeSelection(selection)) {
        lastSelectionRef.current = selection.clone();
      }
    });
  }

  function restoreToolbarSelection(): RangeSelection | null {
    const saved = lastSelectionRef.current;
    if (saved !== null) $setSelection(saved.clone());
    const selection = $getSelection();
    return $isRangeSelection(selection) ? selection : null;
  }

  function setBlock(nextBlock: TextEditorSavedStyle["blockType"]) {
    editor.update(() => {
      if (!editor.isEditable()) return;
      const selection = restoreToolbarSelection();
      if (selection === null) return;
      if (nextBlock === "bullet") {
        editor.dispatchCommand(INSERT_UNORDERED_LIST_COMMAND, undefined);
        return;
      }
      if (nextBlock === "number") {
        editor.dispatchCommand(INSERT_ORDERED_LIST_COMMAND, undefined);
        return;
      }
      $setBlocksType(selection, () =>
        nextBlock === "h1" || nextBlock === "h2" || nextBlock === "h3"
          ? $createHeadingNode(nextBlock)
          : nextBlock === "quote"
            ? $createQuoteNode()
            : nextBlock === "code"
              ? $createCodeNode()
              : $createParagraphNode(),
      );
    });
  }

  function patchSelectedText(styles: Record<string, string | null>) {
    editor.update(() => {
      if (!editor.isEditable()) return;
      const selection = restoreToolbarSelection();
      if (selection !== null) $patchStyleText(selection, styles);
    });
  }

  function formatParagraph(alignment: TextEditorSavedStyle["alignment"]) {
    editor.update(() => {
      if (!editor.isEditable()) return;
      if (restoreToolbarSelection() === null) return;
      editor.dispatchCommand(FORMAT_ELEMENT_COMMAND, alignment || "left");
    });
  }

  function changeIndent(direction: "increase" | "decrease") {
    editor.update(() => {
      if (!editor.isEditable()) return;
      if (restoreToolbarSelection() === null) return;
      editor.dispatchCommand(
        direction === "increase"
          ? INDENT_CONTENT_COMMAND
          : OUTDENT_CONTENT_COMMAND,
        undefined,
      );
    });
  }

  function applySavedStyle(styleId: string) {
    if (!editor.isEditable()) return;
    const savedStyle = styleLibrary.find((style) => style.id === styleId);
    if (savedStyle === undefined) return;
    if (!isSupportedStyleBlockType(savedStyle.blockType)) {
      onValidationError?.("当前编辑器未启用此样式所需的段落结构");
      return;
    }
    setActiveStyleId(savedStyle.id);
    editor.update(() => {
      const selection = restoreToolbarSelection();
      if (selection === null) return;
      if (savedStyle.blockType === "bullet") {
        editor.dispatchCommand(INSERT_UNORDERED_LIST_COMMAND, undefined);
      } else if (savedStyle.blockType === "number") {
        editor.dispatchCommand(INSERT_ORDERED_LIST_COMMAND, undefined);
      } else {
        $setBlocksType(selection, () =>
          savedStyle.blockType === "h1" ||
          savedStyle.blockType === "h2" ||
          savedStyle.blockType === "h3"
            ? $createHeadingNode(savedStyle.blockType)
            : savedStyle.blockType === "quote"
              ? $createQuoteNode()
              : savedStyle.blockType === "code"
                ? $createCodeNode()
                : $createParagraphNode(),
        );
      }
      const refreshedSelection = $getSelection();
      if (!$isRangeSelection(refreshedSelection)) return;
      $patchStyleText(refreshedSelection, {
        color: savedStyle.color || null,
        "font-family": savedStyle.fontFamily || null,
        "font-size": savedStyle.fontSize || null,
      });
      applyTextFormat(
        refreshedSelection,
        savedStyle.textFormat & (hasFeature("inline_code") ? 0b1_1111 : 0b1111),
      );
      for (const element of selectedTopLevelElements(refreshedSelection)) {
        element.setFormat(savedStyle.alignment);
        element.setIndent(savedStyle.indent);
      }
    });
  }

  function commitStyleLibrary(next: TextEditorStyleLibrary): boolean {
    if (!editor.isEditable()) return false;
    const content = contentFromEditorState(editor.getEditorState(), next);
    if (serializedContentBytes(content) > configuration.max_content_bytes) {
      onValidationError?.("样式库已达到当前编辑器容量上限");
      return false;
    }
    latestValidContent.current = content;
    onStyleLibraryChange(next);
    onContentChange(content, true);
    return true;
  }

  function saveSelectionToActiveStyle() {
    const current = styleLibrary.find((style) => style.id === activeStyleId);
    const snapshot = selectedStyleSnapshotRef.current;
    if (!hasSelectedText || current === undefined || snapshot === null) return;
    const next = updateTextEditorStyle(styleLibrary, {
      ...snapshot,
      id: current.id,
      name: current.name,
      builtin: current.builtin,
    });
    commitStyleLibrary(next);
  }

  function openStyleDialog() {
    const current =
      styleLibrary.find((style) => style.id === activeStyleId) ??
      styleLibrary[0];
    if (current === undefined) return;
    captureToolbarSelection();
    setStyleDraft({ ...current });
    setStyleDraftIsNew(false);
    setStyleError(null);
    setStyleDialogOpen(true);
  }

  function closeStyleDialog() {
    setStyleDialogOpen(false);
    setStyleDraft(null);
    setStyleDraftIsNew(false);
    setStyleError(null);
    queueMicrotask(() => editor.focus());
  }

  function editStyle(styleId: string) {
    const next = styleLibrary.find((style) => style.id === styleId);
    if (next === undefined) return;
    setStyleDraft({ ...next });
    setStyleDraftIsNew(false);
    setStyleError(null);
  }

  function newStyleDraft() {
    try {
      const source = selectedStyleSnapshotRef.current ?? selectionStyle;
      const created = createTextEditorCustomStyle(styleLibrary, {
        ...source,
        name: "自定义样式",
      });
      setStyleDraft(created.style);
      setStyleDraftIsNew(true);
      setStyleError(null);
    } catch {
      setStyleError("自定义样式数量已达到上限");
    }
  }

  function readSelectionIntoDraft() {
    const snapshot = selectedStyleSnapshotRef.current;
    if (styleDraft === null || snapshot === null || !hasSelectedText) return;
    setStyleDraft({
      ...snapshot,
      id: styleDraft.id,
      name: styleDraft.name,
      builtin: styleDraft.builtin,
    });
    setStyleError(null);
  }

  function saveStyleDraft(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (styleDraft === null) return;
    const name = styleDraft.name.trim();
    if (name.length === 0) {
      setStyleError("样式名称不能为空");
      return;
    }
    if (
      styleLibrary.some(
        (style) =>
          style.id !== styleDraft.id &&
          style.name.trim().toLocaleLowerCase() === name.toLocaleLowerCase(),
      )
    ) {
      setStyleError("样式名称不能重复");
      return;
    }
    try {
      const candidate = { ...styleDraft, name };
      const result = styleDraftIsNew
        ? createTextEditorCustomStyle(styleLibrary, candidate)
        : {
            styles: updateTextEditorStyle(styleLibrary, candidate),
            style: candidate,
          };
      if (!commitStyleLibrary(result.styles)) return;
      setActiveStyleId(result.style.id);
      closeStyleDialog();
    } catch {
      setStyleError("无法保存此样式");
    }
  }

  function removeStyleDraft() {
    if (styleDraft === null || styleDraft.builtin || styleDraftIsNew) return;
    try {
      const next = deleteTextEditorStyle(styleLibrary, styleDraft.id);
      if (!commitStyleLibrary(next)) return;
      setActiveStyleId("body");
      closeStyleDialog();
    } catch {
      setStyleError("内建样式不能删除");
    }
  }

  function capturePendingSelection(): string | null {
    let currentLinkUrl: string | null = null;
    pendingLinkKeyRef.current = null;
    editor.getEditorState().read(() => {
      const selection = $getSelection();
      pendingSelectionRef.current = $isRangeSelection(selection)
        ? selection.clone()
        : null;
      if (!$isRangeSelection(selection)) return;
      const anchor = selection.anchor.getNode();
      const link = $isLinkNode(anchor)
        ? anchor
        : $isLinkNode(anchor.getParent())
          ? anchor.getParent()
          : null;
      if ($isLinkNode(link)) {
        pendingLinkKeyRef.current = link.getKey();
        currentLinkUrl = link.getURL();
      }
    });
    return currentLinkUrl;
  }

  function openLinkPanel() {
    const currentUrl = capturePendingSelection();
    setLinkUrl(currentUrl ?? "https://");
    setLinkError(null);
    setToolbarPanel("link");
  }

  function openTablePanel() {
    capturePendingSelection();
    setTableError(null);
    setToolbarPanel("table");
  }

  function closeToolbarPanel() {
    setToolbarPanel(null);
    pendingSelectionRef.current = null;
    pendingLinkKeyRef.current = null;
    queueMicrotask(() => editor.focus());
  }

  function restorePendingSelection() {
    const saved = pendingSelectionRef.current;
    if (saved !== null) {
      $setSelection(saved.clone());
      return;
    }
    $getRoot().selectEnd();
  }

  function applyLink(event: FormEvent<HTMLFormElement>) {
    if (!editor.isEditable()) return;
    event.preventDefault();
    const url = linkUrl.trim();
    if (url.length > 2_048 || !isSafeLinkUrl(url)) {
      const message =
        "链接地址须在 2048 字符内，并使用 http、https、mailto 或 tel 协议";
      setLinkError(message);
      onValidationError?.(message);
      return;
    }
    editor.update(() => {
      restorePendingSelection();
      const existing = pendingLinkKeyRef.current;
      const linkNode = existing === null ? null : $getNodeByKey(existing);
      if ($isLinkNode(linkNode)) {
        linkNode.setURL(url).setRel("noopener noreferrer").setTarget("_blank");
        return;
      }
      const selection = $getSelection();
      if ($isRangeSelection(selection) && selection.isCollapsed()) {
        const link = $createLinkNode(url, {
          rel: "noopener noreferrer",
          target: "_blank",
        });
        link.append($createTextNode(url));
        selection.insertNodes([link]);
        return;
      }
      $toggleLink({
        rel: "noopener noreferrer",
        target: "_blank",
        url,
      });
    });
    closeToolbarPanel();
  }

  function removeLink() {
    editor.update(() => {
      if (!editor.isEditable()) return;
      restorePendingSelection();
      $toggleLink(null);
    });
    closeToolbarPanel();
  }

  function insertConfiguredTable(event: FormEvent<HTMLFormElement>) {
    if (!editor.isEditable()) return;
    event.preventDefault();
    const rows = Number(tableRows);
    const columns = Number(tableColumns);
    if (
      !Number.isInteger(rows) ||
      !Number.isInteger(columns) ||
      rows < 1 ||
      rows > 20 ||
      columns < 1 ||
      columns > 20
    ) {
      const message = "表格行数和列数必须是 1 到 20 的整数";
      setTableError(message);
      onValidationError?.(message);
      return;
    }
    editor.update(() => {
      restorePendingSelection();
      editor.dispatchCommand(INSERT_TABLE_COMMAND, {
        columns: String(columns),
        includeHeaders: tableHeaders,
        rows: String(rows),
      });
    });
    closeToolbarPanel();
  }

  async function insertMedia(
    event: ChangeEvent<HTMLInputElement>,
    kind: EditorMediaKind,
  ) {
    if (!editor.isEditable()) return;
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (file === undefined) return;
    const estimatedBytes = Math.ceil((file.size * 4) / 3) + 4_096;
    if (estimatedBytes >= configuration.max_content_bytes) {
      onValidationError?.("所选媒体超过当前编辑器容量上限");
      return;
    }
    if (!matchesMediaKind(file, kind)) {
      onValidationError?.("所选文件类型与插入类型不匹配");
      return;
    }
    let src: string;
    try {
      src = await readFileAsDataUrl(file);
    } catch {
      onValidationError?.("无法读取所选媒体文件");
      return;
    }
    editor.update(() => {
      if (!editor.isEditable()) return;
      $insertNodes([
        $createEditorMediaNode({
          altText: kind === "image" || kind === "gif" ? file.name : "",
          kind,
          mimeType: file.type,
          name: file.name,
          src,
        }),
        $createParagraphNode(),
      ]);
    });
  }

  const hasHistory = configuration.enabled_features.includes("undo_redo");
  const hasFeature = (
    feature: TextEditorConfiguration["enabled_features"][number],
  ) => configuration.enabled_features.includes(feature);
  const isSupportedStyleBlockType = (
    nextBlockType: TextEditorSavedStyle["blockType"],
  ) =>
    nextBlockType === "code"
      ? hasFeature("code_block")
      : nextBlockType === "bullet" || nextBlockType === "number"
        ? hasFeature("list")
        : true;
  const supportedStyleBlockTypes = (
    [
      "paragraph",
      "h1",
      "h2",
      "h3",
      "quote",
      "code",
      "bullet",
      "number",
    ] satisfies TextEditorSavedStyle["blockType"][]
  ).filter(isSupportedStyleBlockType);

  return (
    <div className="standard-editor-controls">
      <EditorToolbar>
        {showFormatting ? (
          <>
            <label className="standard-editor-style-picker">
              <span className="visually-hidden">样式</span>
              <select
                aria-label="样式"
                value={activeStyleId}
                onMouseDown={captureToolbarSelection}
                onChange={(event) => applySavedStyle(event.currentTarget.value)}
              >
                {styleLibrary.map((style) => (
                  <option
                    key={style.id}
                    value={style.id}
                    disabled={!isSupportedStyleBlockType(style.blockType)}
                  >
                    {style.name}
                  </option>
                ))}
              </select>
            </label>
            <ToolbarButton
              disabled={!hasSelectedText}
              label="将选区格式保存到当前样式"
              onClick={saveSelectionToActiveStyle}
            >
              <Save aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton label="编辑样式" onClick={openStyleDialog}>
              <Pencil aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarSeparator />
          </>
        ) : null}
        {hasHistory ? (
          <>
            <ToolbarButton
              disabled={!canUndo}
              label="撤销"
              onClick={() => editor.dispatchCommand(UNDO_COMMAND, undefined)}
            >
              <Undo2 aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              disabled={!canRedo}
              label="重做"
              onClick={() => editor.dispatchCommand(REDO_COMMAND, undefined)}
            >
              <Redo2 aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarSeparator />
          </>
        ) : null}
        {showFormatting ? (
          <>
            <label className="standard-editor-font-picker">
              <span className="visually-hidden">字体</span>
              <select
                aria-label="字体"
                value={selectionStyle.fontFamily}
                onMouseDown={captureToolbarSelection}
                onChange={(event) =>
                  patchSelectedText({
                    "font-family": event.currentTarget.value || null,
                  })
                }
              >
                {textEditorFontFamilies.map((option) => (
                  <option key={option.value || "default"} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="standard-editor-size-picker">
              <span className="visually-hidden">字号</span>
              <select
                aria-label="字号"
                value={selectionStyle.fontSize}
                onMouseDown={captureToolbarSelection}
                onChange={(event) =>
                  patchSelectedText({
                    "font-size": event.currentTarget.value || null,
                  })
                }
              >
                {textEditorFontSizes.map((option) => (
                  <option key={option.value || "default"} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </label>
            <span className="standard-editor-color-picker" title="文字颜色">
              <Palette aria-hidden="true" size={15} />
              <CommitOnlyColorInput
                aria-label="文字颜色"
                value={selectionStyle.color || "#20242b"}
                onBeforeOpen={captureToolbarSelection}
                onCommit={(color) => patchSelectedText({ color })}
              />
            </span>
            <ToolbarButton
              label="清除文字颜色"
              onClick={() => patchSelectedText({ color: null })}
            >
              <Eraser aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarSeparator />
            <ToolbarButton
              active={activeFormats.has("bold")}
              label="粗体"
              onClick={() => format("bold")}
            >
              <Bold aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={activeFormats.has("italic")}
              label="斜体"
              onClick={() => format("italic")}
            >
              <Italic aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={activeFormats.has("underline")}
              label="下划线"
              onClick={() => format("underline")}
            >
              <Underline aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={activeFormats.has("strikethrough")}
              label="删除线"
              onClick={() => format("strikethrough")}
            >
              <Strikethrough aria-hidden="true" size={16} />
            </ToolbarButton>
          </>
        ) : null}
        {hasFeature("inline_code") ? (
          <ToolbarButton
            active={activeFormats.has("code")}
            label="行内代码"
            onClick={() => format("code")}
          >
            <Code2 aria-hidden="true" size={16} />
          </ToolbarButton>
        ) : null}
        {showFormatting ? (
          <>
            <ToolbarSeparator />
            <label className="standard-editor-structure-picker">
              <span className="visually-hidden">段落结构</span>
              <select
                aria-label="段落结构"
                value={
                  blockType === "quote" || blockType === "code"
                    ? blockType
                    : "paragraph"
                }
                onMouseDown={captureToolbarSelection}
                onChange={(event) =>
                  setBlock(
                    event.currentTarget
                      .value as TextEditorSavedStyle["blockType"],
                  )
                }
              >
                <option value="paragraph">普通段落</option>
                <option value="quote">引用</option>
                {hasFeature("code_block") ? (
                  <option value="code">代码块</option>
                ) : null}
              </select>
            </label>
            <ToolbarButton
              active={
                selectionStyle.alignment === "" ||
                selectionStyle.alignment === "left"
              }
              label="左对齐"
              onClick={() => formatParagraph("left")}
            >
              <AlignLeft aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={selectionStyle.alignment === "center"}
              label="居中对齐"
              onClick={() => formatParagraph("center")}
            >
              <AlignCenter aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={selectionStyle.alignment === "right"}
              label="右对齐"
              onClick={() => formatParagraph("right")}
            >
              <AlignRight aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={selectionStyle.alignment === "justify"}
              label="两端对齐"
              onClick={() => formatParagraph("justify")}
            >
              <AlignJustify aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              disabled={selectionStyle.indent === 0}
              label="减少缩进"
              onClick={() => changeIndent("decrease")}
            >
              <IndentDecrease aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              disabled={selectionStyle.indent >= 10}
              label="增加缩进"
              onClick={() => changeIndent("increase")}
            >
              <IndentIncrease aria-hidden="true" size={16} />
            </ToolbarButton>
          </>
        ) : null}
        {hasFeature("link") ? (
          <ToolbarButton
            active={linkActive || toolbarPanel === "link"}
            label="链接"
            onClick={openLinkPanel}
          >
            <Link2 aria-hidden="true" size={16} />
          </ToolbarButton>
        ) : null}
        {hasFeature("list") ? (
          <>
            <ToolbarButton
              active={blockType === "bullet"}
              label="无序列表"
              onClick={() => setBlock("bullet")}
            >
              <ListIcon aria-hidden="true" size={16} />
            </ToolbarButton>
            <ToolbarButton
              active={blockType === "number"}
              label="有序列表"
              onClick={() => setBlock("number")}
            >
              <ListOrdered aria-hidden="true" size={16} />
            </ToolbarButton>
          </>
        ) : null}
        {hasFeature("table") ? (
          <ToolbarButton
            active={toolbarPanel === "table"}
            label="插入表格"
            onClick={openTablePanel}
          >
            <Table2 aria-hidden="true" size={16} />
          </ToolbarButton>
        ) : null}
        {hasFeature("media_image") ? (
          <MediaPickerButton
            accept="image/*,.webp,.avif"
            inputRef={imageInput}
            label="插入图片"
            onChange={(event) => void insertMedia(event, "image")}
          >
            <Image aria-hidden="true" size={16} />
          </MediaPickerButton>
        ) : null}
        {hasFeature("media_gif") ? (
          <MediaPickerButton
            accept="image/gif,.gif"
            inputRef={gifInput}
            label="插入 GIF"
            onChange={(event) => void insertMedia(event, "gif")}
          >
            <FileImage aria-hidden="true" size={16} />
          </MediaPickerButton>
        ) : null}
        {hasFeature("media_audio") ? (
          <MediaPickerButton
            accept="audio/*"
            inputRef={audioInput}
            label="插入音频"
            onChange={(event) => void insertMedia(event, "audio")}
          >
            <AudioLines aria-hidden="true" size={16} />
          </MediaPickerButton>
        ) : null}
        {hasFeature("media_video") ? (
          <MediaPickerButton
            accept="video/*"
            inputRef={videoInput}
            label="插入视频"
            onChange={(event) => void insertMedia(event, "video")}
          >
            <Video aria-hidden="true" size={16} />
          </MediaPickerButton>
        ) : null}
      </EditorToolbar>
      {styleDialogOpen && styleDraft !== null ? (
        <TextStyleDialog
          draft={styleDraft}
          error={styleError}
          hasSelectedText={hasSelectedText}
          isNew={styleDraftIsNew}
          nameInputRef={styleNameInputRef}
          supportedBlockTypes={supportedStyleBlockTypes}
          supportsInlineCode={hasFeature("inline_code")}
          styles={styleLibrary}
          onCancel={closeStyleDialog}
          onChange={(next) => {
            setStyleDraft(next);
            setStyleError(null);
          }}
          onCreate={newStyleDraft}
          onDelete={removeStyleDraft}
          onReadSelection={readSelectionIntoDraft}
          onSelect={editStyle}
          onSubmit={saveStyleDraft}
        />
      ) : null}
      {toolbarPanel === "link" ? (
        <form
          className="standard-editor-insert-panel"
          aria-label="链接设置"
          onSubmit={applyLink}
        >
          <label className="standard-editor-insert-field standard-editor-insert-field--wide">
            <span>链接地址</span>
            <input
              ref={linkInputRef}
              type="url"
              value={linkUrl}
              maxLength={2_048}
              aria-invalid={linkError !== null}
              onChange={(event) => {
                setLinkUrl(event.currentTarget.value);
                setLinkError(null);
              }}
            />
          </label>
          {linkError === null ? null : (
            <span className="standard-editor-insert-error" role="alert">
              {linkError}
            </span>
          )}
          <div className="standard-editor-insert-actions">
            {pendingLinkKeyRef.current === null ? null : (
              <button
                type="button"
                onClick={removeLink}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 aria-hidden="true" size={14} />
                移除
              </button>
            )}
            <button type="submit" {...effectAttributes("press_feedback")}>
              <Check aria-hidden="true" size={14} />
              应用
            </button>
            <button
              type="button"
              aria-label="取消链接设置"
              onClick={closeToolbarPanel}
              {...effectAttributes("press_feedback")}
            >
              <X aria-hidden="true" size={14} />
            </button>
          </div>
        </form>
      ) : null}
      {toolbarPanel === "table" ? (
        <form
          className="standard-editor-insert-panel"
          aria-label="表格设置"
          onSubmit={insertConfiguredTable}
        >
          <label className="standard-editor-insert-field">
            <span>行</span>
            <input
              ref={tableRowsInputRef}
              type="number"
              min={1}
              max={20}
              step={1}
              value={tableRows}
              aria-invalid={tableError !== null}
              onChange={(event) => {
                setTableRows(event.currentTarget.value);
                setTableError(null);
              }}
            />
          </label>
          <label className="standard-editor-insert-field">
            <span>列</span>
            <input
              type="number"
              min={1}
              max={20}
              step={1}
              value={tableColumns}
              aria-invalid={tableError !== null}
              onChange={(event) => {
                setTableColumns(event.currentTarget.value);
                setTableError(null);
              }}
            />
          </label>
          <label className="standard-editor-insert-check">
            <input
              type="checkbox"
              checked={tableHeaders}
              onChange={(event) => setTableHeaders(event.currentTarget.checked)}
            />
            首行为表头
          </label>
          {tableError === null ? null : (
            <span className="standard-editor-insert-error" role="alert">
              {tableError}
            </span>
          )}
          <div className="standard-editor-insert-actions">
            <button type="submit" {...effectAttributes("press_feedback")}>
              <Check aria-hidden="true" size={14} />
              插入
            </button>
            <button
              type="button"
              aria-label="取消表格设置"
              onClick={closeToolbarPanel}
              {...effectAttributes("press_feedback")}
            >
              <X aria-hidden="true" size={14} />
            </button>
          </div>
        </form>
      ) : null}
    </div>
  );
}

function TextStyleDialog({
  draft,
  error,
  hasSelectedText,
  isNew,
  nameInputRef,
  onCancel,
  onChange,
  onCreate,
  onDelete,
  onReadSelection,
  onSelect,
  onSubmit,
  styles,
  supportedBlockTypes,
  supportsInlineCode,
}: Readonly<{
  draft: TextEditorSavedStyle;
  error: string | null;
  hasSelectedText: boolean;
  isNew: boolean;
  nameInputRef: RefObject<HTMLInputElement | null>;
  onCancel: () => void;
  onChange: (next: TextEditorSavedStyle) => void;
  onCreate: () => void;
  onDelete: () => void;
  onReadSelection: () => void;
  onSelect: (styleId: string) => void;
  onSubmit: (event: FormEvent<HTMLFormElement>) => void;
  styles: TextEditorStyleLibrary;
  supportedBlockTypes: ReadonlyArray<TextEditorSavedStyle["blockType"]>;
  supportsInlineCode: boolean;
}>) {
  function closeOnEscape(event: KeyboardEvent<HTMLFormElement>) {
    if (event.key !== "Escape") return;
    event.preventDefault();
    onCancel();
  }

  function toggleFormat(bit: number) {
    onChange({ ...draft, textFormat: draft.textFormat ^ bit });
  }

  return (
    <div className="standard-editor-style-dialog-backdrop">
      <form
        className="standard-editor-style-dialog"
        role="dialog"
        aria-modal="true"
        aria-label="编辑文字样式"
        onKeyDown={closeOnEscape}
        onSubmit={onSubmit}
      >
        <header className="standard-editor-style-dialog__header">
          <strong>文字样式</strong>
          <button
            type="button"
            aria-label="关闭样式编辑"
            title="关闭"
            onClick={onCancel}
            {...effectAttributes("press_feedback")}
          >
            <X aria-hidden="true" size={16} />
          </button>
        </header>

        <div className="standard-editor-style-dialog__selector">
          <label>
            <span>编辑样式</span>
            <select
              aria-label="选择要编辑的样式"
              value={draft.id}
              onChange={(event) => onSelect(event.currentTarget.value)}
            >
              {styles.map((style) => (
                <option key={style.id} value={style.id}>
                  {style.name}
                </option>
              ))}
              {isNew ? <option value={draft.id}>{draft.name}</option> : null}
            </select>
          </label>
          <button
            type="button"
            aria-label="添加新样式"
            title="添加新样式"
            onClick={onCreate}
            {...effectAttributes("press_feedback")}
          >
            <Plus aria-hidden="true" size={16} />
          </button>
        </div>

        <div className="standard-editor-style-dialog__fields">
          <label>
            <span>名称</span>
            <input
              ref={nameInputRef}
              aria-label="样式名称"
              value={draft.name}
              maxLength={40}
              onChange={(event) =>
                onChange({ ...draft, name: event.currentTarget.value })
              }
            />
          </label>
          <label>
            <span>结构</span>
            <select
              aria-label="样式段落结构"
              value={draft.blockType}
              onChange={(event) =>
                onChange({
                  ...draft,
                  blockType: event.currentTarget
                    .value as TextEditorSavedStyle["blockType"],
                })
              }
            >
              {supportedBlockTypes.includes(draft.blockType) ? null : (
                <option value={draft.blockType} disabled>
                  {styleBlockTypeLabel(draft.blockType)}（当前不可用）
                </option>
              )}
              {supportedBlockTypes.map((option) => (
                <option key={option} value={option}>
                  {styleBlockTypeLabel(option)}
                </option>
              ))}
            </select>
          </label>
          <label>
            <span>字体</span>
            <select
              aria-label="样式字体"
              value={draft.fontFamily}
              onChange={(event) =>
                onChange({ ...draft, fontFamily: event.currentTarget.value })
              }
            >
              {textEditorFontFamilies.map((option) => (
                <option key={option.value || "default"} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </label>
          <label>
            <span>字号</span>
            <select
              aria-label="样式字号"
              value={draft.fontSize}
              onChange={(event) =>
                onChange({ ...draft, fontSize: event.currentTarget.value })
              }
            >
              {textEditorFontSizes.map((option) => (
                <option key={option.value || "default"} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </label>
          <label>
            <span>颜色</span>
            <span className="standard-editor-style-dialog__color">
              <CommitOnlyColorInput
                aria-label="样式文字颜色"
                value={draft.color || "#20242b"}
                onCommit={(color) => onChange({ ...draft, color })}
              />
              <button
                {...effectAttributes("press_feedback")}
                type="button"
                aria-label="使用默认文字颜色"
                title="使用默认颜色"
                onClick={() => onChange({ ...draft, color: "" })}
              >
                <Eraser aria-hidden="true" size={15} />
              </button>
            </span>
          </label>
          <label>
            <span>对齐</span>
            <select
              aria-label="样式段落对齐"
              value={draft.alignment}
              onChange={(event) =>
                onChange({
                  ...draft,
                  alignment: event.currentTarget
                    .value as TextEditorSavedStyle["alignment"],
                })
              }
            >
              <option value="">默认</option>
              <option value="left">左对齐</option>
              <option value="center">居中</option>
              <option value="right">右对齐</option>
              <option value="justify">两端对齐</option>
            </select>
          </label>
          <label>
            <span>缩进</span>
            <input
              aria-label="样式缩进级别"
              type="number"
              min={0}
              max={10}
              step={1}
              value={draft.indent}
              onChange={(event) =>
                onChange({
                  ...draft,
                  indent: Math.max(
                    0,
                    Math.min(10, Number(event.currentTarget.value) || 0),
                  ),
                })
              }
            />
          </label>
        </div>

        <fieldset className="standard-editor-style-dialog__formats">
          <legend className="visually-hidden">样式字符格式</legend>
          <button
            {...effectAttributes("press_feedback")}
            type="button"
            aria-label="样式粗体"
            aria-pressed={(draft.textFormat & 1) !== 0}
            onClick={() => toggleFormat(1)}
          >
            <Bold aria-hidden="true" size={16} />
          </button>
          <button
            {...effectAttributes("press_feedback")}
            type="button"
            aria-label="样式斜体"
            aria-pressed={(draft.textFormat & 2) !== 0}
            onClick={() => toggleFormat(2)}
          >
            <Italic aria-hidden="true" size={16} />
          </button>
          <button
            {...effectAttributes("press_feedback")}
            type="button"
            aria-label="样式删除线"
            aria-pressed={(draft.textFormat & 4) !== 0}
            onClick={() => toggleFormat(4)}
          >
            <Strikethrough aria-hidden="true" size={16} />
          </button>
          <button
            {...effectAttributes("press_feedback")}
            type="button"
            aria-label="样式下划线"
            aria-pressed={(draft.textFormat & 8) !== 0}
            onClick={() => toggleFormat(8)}
          >
            <Underline aria-hidden="true" size={16} />
          </button>
          {supportsInlineCode ? (
            <button
              {...effectAttributes("press_feedback")}
              type="button"
              aria-label="样式行内代码"
              aria-pressed={(draft.textFormat & 16) !== 0}
              onClick={() => toggleFormat(16)}
            >
              <Code2 aria-hidden="true" size={16} />
            </button>
          ) : null}
        </fieldset>

        {error === null ? null : (
          <span className="standard-editor-style-dialog__error" role="alert">
            {error}
          </span>
        )}

        <footer className="standard-editor-style-dialog__actions">
          <button
            type="button"
            disabled={!hasSelectedText}
            onClick={onReadSelection}
            {...effectAttributes("press_feedback")}
          >
            <Type aria-hidden="true" size={15} />
            读取选区
          </button>
          <button
            type="button"
            disabled={draft.builtin || isNew}
            onClick={onDelete}
            {...effectAttributes("press_feedback")}
          >
            <Trash2 aria-hidden="true" size={15} />
            删除
          </button>
          <span className="standard-editor-style-dialog__action-spacer" />
          <button
            type="button"
            onClick={onCancel}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button type="submit" {...effectAttributes("press_feedback")}>
            <Check aria-hidden="true" size={15} />
            保存
          </button>
        </footer>
      </form>
    </div>
  );
}

function CommitOnlyColorInput({
  "aria-label": ariaLabel,
  onBeforeOpen,
  onCommit,
  value,
}: Readonly<{
  "aria-label": string;
  onBeforeOpen?: () => void;
  onCommit: (value: string) => void;
  value: string;
}>) {
  const inputRef = useRef<HTMLInputElement>(null);
  const cancelTimerRef = useRef<ReturnType<
    typeof globalThis.setTimeout
  > | null>(null);
  const cancelSessionRef = useRef<() => void>(() => undefined);
  const clearCancelTimerRef = useRef<() => void>(() => undefined);
  const scheduleCancelSessionRef = useRef<() => void>(() => undefined);
  const committedValueRef = useRef(value);
  const sessionActiveRef = useRef(false);
  const valueRef = useRef(value);
  const onBeforeOpenRef = useRef(onBeforeOpen);
  const onCommitRef = useRef(onCommit);
  valueRef.current = value;
  onBeforeOpenRef.current = onBeforeOpen;
  onCommitRef.current = onCommit;
  cancelSessionRef.current = cancelSession;
  clearCancelTimerRef.current = clearCancelTimer;
  scheduleCancelSessionRef.current = scheduleCancelSession;

  useEffect(() => {
    const input = inputRef.current;
    if (input === null) return;

    // Native color controls emit many input events while their picker moves.
    // A native change event is the single committed color choice.
    const commit = () => {
      if (!sessionActiveRef.current) return;
      clearCancelTimerRef.current();
      sessionActiveRef.current = false;
      const next = input.value;
      if (next === committedValueRef.current) return;
      committedValueRef.current = next;
      onCommitRef.current(next);
    };
    const cancel = () => cancelSessionRef.current();
    input.addEventListener("change", commit);
    input.addEventListener("cancel", cancel);
    return () => {
      input.removeEventListener("change", commit);
      input.removeEventListener("cancel", cancel);
    };
  }, []);

  useEffect(() => {
    let nativeDialogBlurredWindow = false;
    const markWindowBlurred = () => {
      if (sessionActiveRef.current) nativeDialogBlurredWindow = true;
    };
    const finishNativeDialog = () => {
      if (!nativeDialogBlurredWindow) return;
      nativeDialogBlurredWindow = false;
      scheduleCancelSessionRef.current();
    };
    globalThis.addEventListener("blur", markWindowBlurred);
    globalThis.addEventListener("focus", finishNativeDialog);
    return () => {
      globalThis.removeEventListener("blur", markWindowBlurred);
      globalThis.removeEventListener("focus", finishNativeDialog);
      clearCancelTimerRef.current();
    };
  }, []);

  useEffect(() => {
    const input = inputRef.current;
    if (input === null || sessionActiveRef.current) return;
    input.value = value;
    committedValueRef.current = value;
  }, [value]);

  function beginSession() {
    if (sessionActiveRef.current) return;
    clearCancelTimer();
    sessionActiveRef.current = true;
    onBeforeOpenRef.current?.();
  }

  function clearCancelTimer() {
    if (cancelTimerRef.current === null) return;
    globalThis.clearTimeout(cancelTimerRef.current);
    cancelTimerRef.current = null;
  }

  function scheduleCancelSession() {
    clearCancelTimer();
    cancelTimerRef.current = globalThis.setTimeout(() => {
      cancelTimerRef.current = null;
      cancelSession();
    }, 0);
  }

  function cancelSession() {
    if (!sessionActiveRef.current) return;
    clearCancelTimer();
    sessionActiveRef.current = false;
    const input = inputRef.current;
    if (input === null) return;
    input.value = valueRef.current;
    committedValueRef.current = valueRef.current;
  }

  function preserveKeyboardSelection(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelSession();
      return;
    }
    if (event.key === "Enter" || event.key === " ") beginSession();
  }

  return (
    <input
      ref={inputRef}
      aria-label={ariaLabel}
      type="color"
      defaultValue={value}
      onBlur={scheduleCancelSession}
      onClick={beginSession}
      onFocus={beginSession}
      onKeyDown={preserveKeyboardSelection}
      onMouseDown={beginSession}
      onPointerDown={beginSession}
    />
  );
}

function blockTypeFromElement(
  element: LexicalNode,
): TextEditorSavedStyle["blockType"] {
  if ($isHeadingNode(element)) {
    const tag = element.getTag();
    return tag === "h1" || tag === "h2" || tag === "h3" ? tag : "paragraph";
  }
  if ($isQuoteNode(element)) return "quote";
  if ($isCodeNode(element)) return "code";
  if ($isListNode(element)) {
    return element.getListType() === "number" ? "number" : "bullet";
  }
  return "paragraph";
}

function toolbarSelectionFingerprint(selection: RangeSelection): string {
  const firstText = firstSelectedTextNode(selection);
  const anchorNode = selection.anchor.getNode();
  const referenceNode = firstText ?? anchorNode;
  const topLevel =
    referenceNode.getKey() === "root"
      ? referenceNode
      : referenceNode.getTopLevelElementOrThrow();
  const formattingElement = nearestListItem(referenceNode) ?? topLevel;
  return JSON.stringify([
    selection.isCollapsed(),
    selection.isBackward(),
    selection.anchor.key,
    selection.focus.key,
    selection.format,
    selection.style,
    firstText?.getKey() ?? null,
    firstText?.getFormat() ?? null,
    firstText?.getStyle() ?? null,
    topLevel.getKey(),
    blockTypeFromElement(topLevel),
    $isElementNode(formattingElement) ? formattingElement.getFormatType() : "",
    $isElementNode(formattingElement) ? formattingElement.getIndent() : 0,
    $isLinkNode(anchorNode) || $isLinkNode(anchorNode.getParent()),
  ]);
}

function textFormatSetsEqual(
  left: ReadonlySet<TextFormatType>,
  right: ReadonlySet<TextFormatType>,
): boolean {
  return (
    left.size === right.size && [...left].every((format) => right.has(format))
  );
}

function textEditorSavedStylesEqual(
  left: TextEditorSavedStyle,
  right: TextEditorSavedStyle,
): boolean {
  return (
    left.id === right.id &&
    left.name === right.name &&
    left.builtin === right.builtin &&
    left.blockType === right.blockType &&
    left.textFormat === right.textFormat &&
    left.fontFamily === right.fontFamily &&
    left.fontSize === right.fontSize &&
    left.color === right.color &&
    left.alignment === right.alignment &&
    left.indent === right.indent
  );
}

function initialTextEditorStyle(): TextEditorSavedStyle {
  const style = defaultTextEditorStyleLibrary().at(0);
  if (style === undefined) throw new Error("text_editor.style.missing_default");
  return style;
}

function textStyleFromSelection(
  editor: LexicalEditor,
  selection: RangeSelection,
): TextEditorSavedStyle | null {
  const firstText = firstSelectedTextNode(selection);
  if (firstText === null && !selection.isCollapsed()) return null;
  const referenceNode = firstText ?? selection.anchor.getNode();
  if (referenceNode.getKey() === "root") return null;
  const topLevel = referenceNode.getTopLevelElementOrThrow();
  const formattingElement = nearestListItem(referenceNode) ?? topLevel;
  const dom = editor.getElementByKey(
    firstText?.getKey() ?? formattingElement.getKey(),
  );
  const computed = dom === null ? null : window.getComputedStyle(dom);
  const inline = document.createElement("span").style;
  inline.cssText = selection.isCollapsed()
    ? selection.style
    : (firstText?.getStyle() ?? "");
  const inlineFontFamily = matchFontFamily(inline.fontFamily);
  const inlineFontSize = normalizeComputedFontSize(inline.fontSize);
  const inlineColor = computedColorToHex(inline.color);
  return {
    id: "selection",
    name: "",
    builtin: false,
    blockType: blockTypeFromElement(topLevel),
    textFormat:
      (selection.isCollapsed()
        ? selection.format
        : (firstText?.getFormat() ?? 0)) & 0b1_1111,
    fontFamily: inlineFontFamily || matchFontFamily(computed?.fontFamily ?? ""),
    fontSize:
      inlineFontSize || normalizeComputedFontSize(computed?.fontSize ?? ""),
    color: inlineColor || computedColorToHex(computed?.color ?? ""),
    alignment: normalizeAlignment(formattingElement.getFormatType()),
    indent: Math.max(0, Math.min(10, formattingElement.getIndent())),
  };
}

function firstSelectedTextNode(selection: RangeSelection): TextNode | null {
  const start = selection.isBackward() ? selection.focus : selection.anchor;
  if (selection.isCollapsed()) {
    const startNode = start.getNode();
    if ($isTextNode(startNode) && startNode.getTextContentSize() > 0) {
      return startNode;
    }
    if ($isElementNode(startNode)) {
      const after = startNode.getChildAtIndex(start.offset);
      const before = startNode.getChildAtIndex(start.offset - 1);
      return (
        descendantTextNode(after, false) ?? descendantTextNode(before, true)
      );
    }
  }
  const nodes = selection.getNodes();
  const startIndex = nodes.findIndex((node) => node.getKey() === start.key);
  const candidates = startIndex < 0 ? nodes : nodes.slice(startIndex);
  for (const node of candidates) {
    if (!$isTextNode(node) || node.getTextContentSize() === 0) continue;
    if (
      start.type === "text" &&
      node.getKey() === start.key &&
      start.offset >= node.getTextContentSize()
    ) {
      continue;
    }
    return node;
  }
  return null;
}

function descendantTextNode(
  node: LexicalNode | null,
  backwards: boolean,
): TextNode | null {
  if (node === null) return null;
  if ($isTextNode(node)) {
    return node.getTextContentSize() > 0 ? node : null;
  }
  if (!$isElementNode(node)) return null;
  let child = backwards ? node.getLastChild() : node.getFirstChild();
  while (child !== null) {
    const text = descendantTextNode(child, backwards);
    if (text !== null) return text;
    child = backwards ? child.getPreviousSibling() : child.getNextSibling();
  }
  return null;
}

function nearestListItem(node: LexicalNode): ListItemNode | null {
  let current: LexicalNode | null = node;
  while (current !== null) {
    if ($isListItemNode(current)) return current;
    current = current.getParent();
  }
  return null;
}

function matchingTextStyleId(
  styles: TextEditorStyleLibrary,
  snapshot: TextEditorSavedStyle,
): string | null {
  let best: Readonly<{ id: string; score: number }> | null = null;
  for (const style of styles) {
    if (
      style.blockType !== snapshot.blockType ||
      style.textFormat !== snapshot.textFormat ||
      style.alignment !== snapshot.alignment ||
      style.indent !== snapshot.indent ||
      (style.fontFamily !== "" && style.fontFamily !== snapshot.fontFamily) ||
      (style.fontSize !== "" && style.fontSize !== snapshot.fontSize) ||
      (style.color !== "" && style.color !== snapshot.color)
    ) {
      continue;
    }
    const score =
      Number(style.fontFamily !== "") +
      Number(style.fontSize !== "") +
      Number(style.color !== "") +
      Number(!style.builtin);
    if (best === null || score > best.score) best = { id: style.id, score };
  }
  return best?.id ?? null;
}

function defaultStyleIdForBlock(
  blockType: TextEditorSavedStyle["blockType"],
): string {
  if (blockType === "h1") return "heading1";
  if (blockType === "h2") return "heading2";
  if (blockType === "h3") return "heading3";
  return "body";
}

function selectedTopLevelElements(selection: RangeSelection): ElementNode[] {
  const elements: ElementNode[] = [];
  const keys = new Set<string>();
  for (const node of selection.getNodes()) {
    const listItem = nearestListItem(node);
    const candidate =
      listItem ??
      (node.getKey() === "root"
        ? null
        : $isElementNode(node) && node.getParent()?.getKey() === "root"
          ? node
          : node.getTopLevelElement());
    if (
      candidate === null ||
      !$isElementNode(candidate) ||
      $isListNode(candidate) ||
      keys.has(candidate.getKey())
    ) {
      continue;
    }
    keys.add(candidate.getKey());
    elements.push(candidate);
  }
  return elements;
}

function applyTextFormat(selection: RangeSelection, textFormat: number): void {
  if (!selection.isCollapsed()) {
    for (const node of selection.getNodes()) {
      if ($isTextNode(node)) node.setFormat(textFormat);
    }
    return;
  }
  const formats: ReadonlyArray<readonly [TextFormatType, number]> = [
    ["bold", 1],
    ["italic", 2],
    ["strikethrough", 4],
    ["underline", 8],
    ["code", 16],
  ];
  for (const [formatType, bit] of formats) {
    if (selection.hasFormat(formatType) !== ((textFormat & bit) !== 0)) {
      selection.formatText(formatType);
    }
  }
}

function matchFontFamily(computedFamily: string): string {
  const normalized = computedFamily.replaceAll('"', "").toLocaleLowerCase();
  if (normalized.length === 0) return "";
  const computedParts = normalized.split(",").map((part) => part.trim());
  for (const option of textEditorFontFamilies) {
    if (option.value === "") continue;
    const [firstFamily = ""] = option.value.split(",", 1);
    const primary = firstFamily.replaceAll('"', "").trim().toLocaleLowerCase();
    if (computedParts.includes(primary)) return option.value;
  }
  return "";
}

function normalizeComputedFontSize(value: string): string {
  const match = /^(\d+(?:\.\d+)?)px$/u.exec(value.trim());
  if (match === null) return "";
  const size = Math.round(Number(match[1]));
  return size >= 8 && size <= 96 ? `${size}px` : "";
}

function computedColorToHex(value: string): string {
  if (/^#[0-9a-f]{6}$/iu.test(value)) return value.toLocaleLowerCase();
  const match =
    /^rgba?\(\s*(\d{1,3})[\s,]+(\d{1,3})[\s,]+(\d{1,3})(?:[\s,/]+[\d.]+)?\s*\)$/iu.exec(
      value,
    );
  if (match === null) return "";
  return `#${match
    .slice(1, 4)
    .map((part) =>
      Math.max(0, Math.min(255, Number(part)))
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

function normalizeAlignment(value: string): TextEditorSavedStyle["alignment"] {
  return value === "left" ||
    value === "center" ||
    value === "right" ||
    value === "justify"
    ? value
    : "";
}

function styleBlockTypeLabel(
  blockType: TextEditorSavedStyle["blockType"],
): string {
  switch (blockType) {
    case "h1":
      return "标题 1";
    case "h2":
      return "标题 2";
    case "h3":
      return "标题 3";
    case "quote":
      return "引用";
    case "code":
      return "代码块";
    case "bullet":
      return "无序列表";
    case "number":
      return "有序列表";
    default:
      return "正文";
  }
}

function MediaPickerButton({
  accept,
  children,
  inputRef,
  label,
  onChange,
}: Readonly<{
  accept: string;
  children: ReactNode;
  inputRef: RefObject<HTMLInputElement | null>;
  label: string;
  onChange: (event: ChangeEvent<HTMLInputElement>) => void;
}>) {
  return (
    <>
      <ToolbarButton label={label} onClick={() => inputRef.current?.click()}>
        {children}
      </ToolbarButton>
      <input
        ref={inputRef}
        className="standard-editor-file-input"
        type="file"
        tabIndex={-1}
        accept={accept}
        onChange={onChange}
      />
    </>
  );
}

function ToolbarButton({
  active = false,
  children,
  disabled = false,
  label,
  onClick,
}: Readonly<{
  active?: boolean;
  children: ReactNode;
  disabled?: boolean;
  label: string;
  onClick: () => void;
}>) {
  function preserveEditorSelection(event: MouseEvent<HTMLButtonElement>) {
    event.preventDefault();
  }
  return (
    <button
      type="button"
      aria-label={label}
      aria-pressed={active}
      disabled={disabled}
      title={label}
      onClick={onClick}
      onMouseDown={preserveEditorSelection}
      {...effectAttributes("press_feedback")}
    >
      {children}
    </button>
  );
}

function ToolbarSeparator() {
  return (
    <span className="standard-editor-toolbar-separator" aria-hidden="true" />
  );
}

function EditorToolbar({ children }: Readonly<{ children: ReactNode }>) {
  return (
    <div
      className="standard-text-toolbar"
      role="toolbar"
      aria-label="文字编辑工具栏"
    >
      {children}
    </div>
  );
}

function contentFromEditorState(
  editorState: EditorState,
  styles: TextEditorStyleLibrary = defaultTextEditorStyleLibrary(),
): TextEditorContent {
  let text = "";
  editorState.read(() => {
    text = $getRoot().getTextContent();
  });
  return {
    format: "rich_text",
    text,
    rich_document: writeTextEditorStyleLibrary(
      editorState.toJSON() as unknown as Record<string, unknown>,
      styles,
    ),
  };
}

function serializeRichDocumentContent(content: TextEditorContent): string {
  if (content.rich_document === null) {
    throw new Error("rich text content is missing its document");
  }
  return serializeTextEditorRichDocument(content.rich_document);
}

function isSafeLinkUrl(url: string): boolean {
  const value = url.trim();
  if (value.length === 0 || value.length > 2_048) {
    return false;
  }
  for (const character of value) {
    const code = character.charCodeAt(0);
    if (code <= 31 || code === 127) return false;
  }
  try {
    return ["http:", "https:", "mailto:", "tel:"].includes(
      new URL(value).protocol.toLowerCase(),
    );
  } catch {
    return false;
  }
}

function matchesMediaKind(file: File, kind: EditorMediaKind): boolean {
  if (kind === "gif") {
    return (
      file.type === "image/gif" || file.name.toLowerCase().endsWith(".gif")
    );
  }
  if (kind === "image") {
    return file.type.startsWith("image/") && file.type !== "image/gif";
  }
  return file.type.startsWith(`${kind}/`);
}

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () =>
      reject(reader.error ?? new Error("media read failed"));
    reader.onload = () => {
      if (typeof reader.result === "string") resolve(reader.result);
      else reject(new Error("media read returned an invalid result"));
    };
    reader.readAsDataURL(file);
  });
}

function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#039;");
}
