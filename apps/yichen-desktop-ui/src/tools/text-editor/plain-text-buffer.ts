import type { TextEditorContent } from "../../../../../.tmp/yichen-contracts/index.js";

import {
  validateTextEditorConfiguration,
  validateTextEditorContent,
} from "./text-editor-state.js";

export type PlainTextEditorBufferOptions = Readonly<{
  editorId: string;
  initialText?: string;
  maxContentBytes: number;
}>;

export type PlainTextEditorBufferSnapshot = Readonly<{
  content: TextEditorContent;
  dirty: boolean;
  revision: number;
  historyEntryId: number;
  serializedBytes: number;
}>;

export type PlainTextEditorBufferSelection = Readonly<{
  start: number;
  end: number;
  direction?: "forward" | "backward" | "none";
}>;

export type PlainTextEditorBuffer = Readonly<{
  getSnapshot: () => PlainTextEditorBufferSnapshot;
  replaceText: (text: string, selection?: PlainTextEditorBufferSelection) => PlainTextEditorBufferSnapshot;
  undo: () => PlainTextEditorBufferSnapshot;
  redo: () => PlainTextEditorBufferSnapshot;
  canUndo: () => boolean;
  canRedo: () => boolean;
  getSelection: () => PlainTextEditorBufferSelection;
  setSelection: (selection: PlainTextEditorBufferSelection) => void;
  subscribe: (listener: () => void) => () => void;
  setComposing: (composing: boolean) => void;
  isComposing: () => boolean;
  waitForComposition: () => Promise<void>;
  setReadOnly: (readOnly: boolean) => void;
  getHistoryEntryIds: () => ReadonlyArray<number>;
  getScrollPosition: () => Readonly<{top:number;left:number}>;
  setScrollPosition: (position: Readonly<{top:number;left:number}>) => void;
}>;

/** Headless `text.plain` state. Components own the visual editor surface. */
export function createPlainTextEditorBuffer(
  options: PlainTextEditorBufferOptions,
): PlainTextEditorBuffer {
  const initialText = options.initialText ?? "";
  const configuration = Object.freeze({
    contract_version: 2 as const,
    editor_id: options.editorId,
    format: "plain_text" as const,
    read_only: false,
    enabled_features: [],
    max_content_bytes: options.maxContentBytes,
  });
  validateTextEditorConfiguration(configuration);

  const createSnapshot = (
    text: string,
    revision: number,
    historyEntryId: number = revision,
  ): PlainTextEditorBufferSnapshot => {
    if (typeof text !== "string") {
      throw new Error("plain text editor value must be a string");
    }
    const content: TextEditorContent = Object.freeze({
      format: "plain_text",
      text,
      rich_document: null,
    });
    const serializedBytes = validateTextEditorContent(configuration, content);
    return Object.freeze({
      content,
      dirty: text !== initialText,
      revision,
      historyEntryId,
      serializedBytes,
    });
  };

  let snapshot = createSnapshot(initialText, 0);
  type Entry = Readonly<{text:string;selection:PlainTextEditorBufferSelection;historyEntryId:number}>;
  let selection:PlainTextEditorBufferSelection=Object.freeze({start:0,end:0,direction:"none"});
  let scrollPosition:Readonly<{top:number;left:number}>=Object.freeze({top:0,left:0});
  const past:Entry[]=[],future:Entry[]=[];
  const listeners=new Set<()=>void>(),compositionWaiters=new Set<()=>void>();
  let composing=false,compositionRecorded=false,readOnly=false,nextEntryId=1;
  const assertWritable=()=>{if(readOnly)throw new Error("text_editor.read_only");};
  const currentEntry=():Entry=>({text:snapshot.content.text,selection,historyEntryId:snapshot.historyEntryId});
  const validateSelection=(next:PlainTextEditorBufferSelection,length:number)=>{
    if(!Number.isSafeInteger(next.start)||!Number.isSafeInteger(next.end)||next.start<0||next.end<next.start||next.end>length)throw new Error("plain text editor selection is out of range");
    const direction=next.direction??"none";
    if(!["none","forward","backward"].includes(direction))throw new Error("plain text editor selection direction is invalid");
  };
  const setSelection=(next:PlainTextEditorBufferSelection)=>{
    validateSelection(next,snapshot.content.text.length);
    const direction=next.direction??"none";
    selection=Object.freeze({start:next.start,end:next.end,direction});
  };
  const nextSnapshot=(text:string,historyEntryId:number)=>{
    if(snapshot.revision>=Number.MAX_SAFE_INTEGER)throw new Error("plain text editor revision exhausted");
    return createSnapshot(text,snapshot.revision+1,historyEntryId);
  };
  const publish=()=>{for(const listener of listeners)listener();return snapshot;};
  const pruneHistory=()=>{
    let bytes=(snapshot.content.text.length+past.reduce((sum,entry)=>sum+entry.text.length,0)+future.reduce((sum,entry)=>sum+entry.text.length,0))*2;
    while(bytes>64*1024*1024&&past.length>1){const removed=past.shift()!;bytes-=removed.text.length*2;}
    while(bytes>64*1024*1024&&future.length>1){const removed=future.shift()!;bytes-=removed.text.length*2;}
  };
  const restore=(from:Entry[],to:Entry[])=>{
    assertWritable();
    if(composing)throw new Error("plain_text_editor.composition_in_progress");
    const entry=from.at(-1);if(!entry)return snapshot;
    const next=nextSnapshot(entry.text,entry.historyEntryId);
    from.pop();to.push(currentEntry());snapshot=next;selection=entry.selection;
    pruneHistory();return publish();
  };
  return Object.freeze({
    getSnapshot: () => snapshot,
    replaceText: (text: string, nextSelection?:PlainTextEditorBufferSelection) => {
      assertWritable();
      if(text===snapshot.content.text){if(nextSelection)setSelection(nextSelection);return snapshot;}
      if(nextSelection)validateSelection(nextSelection,text.length);
      if(nextEntryId>=Number.MAX_SAFE_INTEGER)throw new Error("plain text editor history identity exhausted");
      const next=nextSnapshot(text,nextEntryId);
      nextEntryId++;
      if(!composing||!compositionRecorded){past.push(currentEntry());if(past.length>100)past.shift();}
      compositionRecorded ||= composing;
      future.length=0;snapshot=next;
      if(nextSelection)setSelection(nextSelection);
      else selection=Object.freeze({start:Math.min(selection.start,text.length),end:Math.min(selection.end,text.length),direction:selection.direction??"none"});
      pruneHistory();return publish();
    },
    undo:()=>restore(past,future),redo:()=>restore(future,past),
    canUndo:()=>past.length>0,canRedo:()=>future.length>0,
    getSelection:()=>selection,setSelection,
    subscribe:(listener:()=>void)=>{listeners.add(listener);return()=>{listeners.delete(listener);};},
    setComposing:(next:boolean)=>{
      if(next===composing)return;
      composing=next;compositionRecorded=false;
      if(!composing){for(const resolve of compositionWaiters)resolve();compositionWaiters.clear();}
    },
    isComposing:()=>composing,
    waitForComposition:()=>composing?new Promise<void>(resolve=>{compositionWaiters.add(resolve);}):Promise.resolve(),
    setReadOnly:(next:boolean)=>{readOnly=next;},
    getHistoryEntryIds:()=>Object.freeze([...new Set([...past,...future].map(entry=>entry.historyEntryId).concat(snapshot.historyEntryId))]),
    getScrollPosition:()=>scrollPosition,
    setScrollPosition:(position:Readonly<{top:number;left:number}>)=>{
      if(!Number.isFinite(position.top)||!Number.isFinite(position.left)||position.top<0||position.left<0)throw new Error("plain text editor scroll position is invalid");
      scrollPosition=Object.freeze({top:position.top,left:position.left});
    },
  });
}
