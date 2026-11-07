import { createRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { flushSync } from 'react-dom';
import { requireStandardTextEditorTool, type TextEditorHandle, type TextEditorPresentation } from '../../src/tools/standard-tools/text-editor.js';
import { defaultPage, type FlowData } from '../../src/tools/document-core/contracts.js';
import { SemanticBuilder, InkEditor, ObjectFieldEditor, CanvasWorkspace, createCanvasWorkspaceInteractionState, type CanvasWorkspaceDraft, type SemanticBuilderDraft, type InkEditorDraft, type ObjectFieldEditorDraft } from '../../src/tools/document-editor/index.js';
import { makeSemantic, semanticOf } from '../../src/tools/document-core/objects.js';

const standard = requireStandardTextEditorTool();
const plain = createRef<TextEditorHandle>();
const rich = createRef<TextEditorHandle>();
const changes: FlowData[] = [];
const sourceBuffer=standard.createBuffer({editorId:'retained-source-buffer',initialText:'one\ntwo\nthree',maxContentBytes:65536});
const canvasInteraction=createCanvasWorkspaceInteractionState();
let canvasDraft:CanvasWorkspaceDraft|undefined;
const host = document.querySelector<HTMLDivElement>('#document')!;
const retained = document.createElement('div');
host.append(retained);
const content: FlowData = { header: [], main: [
  { value: 'alpha ' }, { value: 'bold', bold: true }, { value: '\n' },
  { id: 'opaque-image', type: 'image', value: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', width: 16, height: 16,
    extension: { kind: 'vendor.opaque', version: 7, payload: { keep: ['exact', 42] } } },
], footer: [] };
const editor = standard.createDocumentEditor(retained, { content, page: defaultPage(), looseLeaf: false, onChange: next => changes.push(next), onStatus: () => undefined });
const richContent = { format: 'rich_text' as const, text: 'rich source', rich_document: { root: {
  children: [{ children: [{ detail: 0, format: 0, mode: 'normal', style: '', text: 'rich source', type: 'text', version: 1 }], direction: null, format: '', indent: 0, type: 'paragraph', version: 1, textFormat: 0, textStyle: '' }],
  direction: null, format: '', indent: 0, type: 'root', version: 1,
} } };
let setLegacyState: (next: { permission: boolean; presentation: TextEditorPresentation }) => void = () => undefined;
let remountWidget: (kind: 'semantic'|'ink'|'field'|'source'|'canvas') => void = () => undefined;
let semanticDraft: SemanticBuilderDraft | undefined;
let inkDraft: InkEditorDraft | undefined;
let fieldDraft: ObjectFieldEditorDraft | undefined;
const semantic = semanticOf(makeSemantic({ title: 'Semantic draft', children: [{ value: 'source text' }] }))!;
function Harness() {
  const [state, setState] = useState<{ permission:boolean;presentation:TextEditorPresentation }>({permission:true,presentation:'full'});
  const [generations, setGenerations] = useState({semantic:0,ink:0,field:0,source:0,canvas:0});
  const [canvasNodes,setCanvasNodes]=useState([{id:'canvas-text',x:50,y:50,width:300,height:100,content:{id:'canvas-body',value:'canvas selection'}}]);
  setLegacyState = next => flushSync(() => setState(next));
  remountWidget = kind => flushSync(() => setGenerations(before => ({...before,[kind]:before[kind]+1})));
  const Renderer = standard.renderer;
  return <>
    <section><Renderer ref={plain} configuration={{contract_version:2,editor_id:'host-plain',format:'plain_text',read_only:!state.permission,enabled_features:['selection','undo_redo'],max_content_bytes:65536}} presentation={state.presentation} initialContent={{format:'plain_text',text:'source text',rich_document:null}} label="Legacy source" onContentChange={()=>undefined}/></section>
    <section><Renderer ref={rich} configuration={{contract_version:2,editor_id:'host-rich',format:'rich_text',read_only:!state.permission,enabled_features:['selection','undo_redo','rich_text_formatting'],max_content_bytes:65536}} presentation={state.presentation} initialContent={richContent} label="Legacy rich" onContentChange={()=>undefined}/></section>
    <section id="bound-source"><Renderer key={generations.source} buffer={sourceBuffer} configuration={{contract_version:2,editor_id:'bound-source',format:'plain_text',read_only:!state.permission,enabled_features:['selection','undo_redo'],max_content_bytes:65536}} presentation={state.presentation} initialContent={{format:'plain_text',text:'one\ntwo\nthree',rich_document:null}} label="Bound source" onContentChange={()=>undefined}/></section>
    <section id="canvas"><CanvasWorkspace key={generations.canvas} nodes={canvasNodes} canEdit={state.permission} canUndo={false} canRedo={false} presentation={state.presentation} {...(canvasDraft?{initialDraft:canvasDraft}:{})} onDraftChange={draft=>{canvasDraft=draft;}} interactionState={canvasInteraction} onChange={next=>setCanvasNodes(next as typeof canvasNodes)} onSemantic={()=>undefined} onInk={()=>undefined} onSelectionChange={()=>undefined} onAnnotation={()=>undefined} onLeafOpen={()=>undefined} onObjectDoubleClick={()=>undefined} onInspect={()=>undefined} onUndo={()=>undefined} onRedo={()=>undefined}/></section>
    <section id="semantic"><SemanticBuilder key={generations.semantic} initial={semantic} width={320} block={true} maxWidth={600} {...(semanticDraft?{initialDraft:semanticDraft}:{})} onDraftChange={draft=>{semanticDraft=draft;}} onSave={()=>undefined} onCancel={()=>undefined}/></section>
    <section id="ink"><InkEditor key={generations.ink} maxWidth={500} {...(inkDraft?{initialDraft:inkDraft}:{})} onDraftChange={draft=>{inkDraft=draft;}} onSave={()=>undefined} onCancel={()=>undefined}/></section>
    <section id="field"><ObjectFieldEditor key={generations.field} session={{docId:'doc',flowId:'main',objectId:'object',fingerprint:'before',field:{id:'field',label:'Field',text:'original',x:0,y:0,width:200,height:40},rect:{left:20,top:20,width:300,height:40}}} {...(fieldDraft?{initialDraft:fieldDraft}:{})} onDraftChange={draft=>{fieldDraft=draft;}} onSave={async()=>undefined} onCancel={()=>undefined}/></section>
  </>;
}
createRoot(document.querySelector('#root')!).render(<Harness/>);
Object.assign(window, { standardSurface: { editor, changes, content, page:defaultPage(), plain, rich,
  sourceBuffer,canvasInteraction,
  setLegacy:(permission:boolean,presentation:TextEditorPresentation)=>setLegacyState({permission,presentation}),
  remountWidget:(kind:'semantic'|'ink'|'field'|'source'|'canvas')=>remountWidget(kind),
  drafts:()=>({semantic:semanticDraft,ink:inkDraft,field:fieldDraft}),
} });
