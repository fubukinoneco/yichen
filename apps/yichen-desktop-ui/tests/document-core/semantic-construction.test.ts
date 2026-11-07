import { requiredFixture } from "./test-assertions.js";
import test from 'node:test';
import assert from 'node:assert/strict';
import { clone, type ElementData } from '../../src/tools/document-core/contracts.js';
import { diagramImage, elementText, makeSemantic, semanticOf } from '../../src/tools/document-core/objects.js';
import { applySemanticLayout, assertSemanticConstruction, compileSemanticConstruction, constructionFromLegacy, constructionSvg, createSemanticNode, mechanicalRule, resizeSemanticSelection, ruleFromText, ruleToText, type SemanticConstruction } from '../../src/tools/document-core/semantic-construction.js';

const construction=(text='Value'):SemanticConstruction=>({version:1,width:320,height:100,nodes:[{...createSemanticNode('text'),id:'node_a',x:12,y:12,width:200,height:50,text}],rule:ruleFromText('{{node_a}}')});

test('editable construction is an explicit conversion and never mutates a legacy instance or source runs',()=>{
  const image=makeSemantic({children:[{id:'source-a',value:'  A',bold:true},{id:'source-b',value:'\nB  ',italic:true}],output:' untouched\n'});
  const legacy=semanticOf(image)!;
  const before=clone(legacy);
  const draft=constructionFromLegacy(legacy,320);
  assert.deepEqual(legacy,before);
  assert.equal(legacy.construction,undefined);
  assert.deepEqual(draft.nodes.filter(node=>node.kind==='source').flatMap(node=>node.sourceIndices),[0,1]);
  assert.equal(compileSemanticConstruction(draft,legacy.children).output,' untouched\n');
});

test('literal whitespace and line breaks are not trimmed or rewritten',()=>{
  const value=construction('  A\nB  ');
  value.rule=ruleFromText('begin\n{{node_a}}\nend ');
  assert.deepEqual(compileSemanticConstruction(value),{output:'begin\n  A\nB  \nend ',diagnostics:[]});
  const element=makeSemantic({construction:value});
  assert.equal(semanticOf(element)!.output,'begin\n  A\nB  \nend ');
  assert.equal(elementText([element]),'begin\n  A\nB  \nend ');
});

test('nested source blocks evaluate inner rules before outer substitution',()=>{
  const inner=makeSemantic({construction:construction('Inside')});
  const outer=constructionFromLegacy({layout:'stack',labels:[],output:'',children:[inner]},320);
  outer.rule=ruleFromText(`Outer [{{${requiredFixture(outer.nodes[0]).id}}}]`);
  const element=makeSemantic({children:[inner],construction:outer});
  assert.equal(elementText([element]),'Outer [Inside]');
  requiredFixture(semanticOf(semanticOf(element)!.children[0])!.construction!.nodes[0]).text='Changed';
  assert.equal(elementText([element]),'Outer [Changed]');
});

test('mechanical rule adds only one newline between original source objects and retains their internals',()=>{
  const originals=[makeSemantic({output:'  A\nA2  '}),makeSemantic({output:'B\n'})];
  const value=constructionFromLegacy({layout:'stack',labels:[],output:'',children:originals},320);
  value.rule=mechanicalRule(value.nodes);
  assert.equal(compileSemanticConstruction(value,originals).output,'  A\nA2  \nB\n');
  assert.deepEqual(originals.map(element=>semanticOf(element)?.output),['  A\nA2  ','B\n']);
});

test('arrows and brackets have no implied logical meaning; a private definition is explicit',()=>{
  const arrow={...createSemanticNode('arrow'),id:'arrow_a',x:12,y:12};
  const value:SemanticConstruction={version:1,width:320,height:100,nodes:[arrow],rule:ruleFromText('{{arrow_a}}')};
  assert.equal(compileSemanticConstruction(value).output,'');
  arrow.definition='not therefore';
  assert.equal(compileSemanticConstruction(value).output,'not therefore');
});

test('unresolved output references are diagnosed and cannot produce a saved semantic object',()=>{
  const value=construction();value.rule=ruleFromText('{{deleted_node}}');
  const result=compileSemanticConstruction(value);
  assert.equal(requiredFixture(result.diagnostics[0]).code,'missing-reference');
  assert.throws(()=>makeSemantic({construction:value}),/deleted_node/);
});

test('each original child is visibly owned exactly once, not kept as an unrendered backup',()=>{
  const children:ElementData[]=[{value:'A'},{value:'B'}];
  const value=constructionFromLegacy({layout:'stack',labels:[],output:'AB',children},320);
  assert.doesNotThrow(()=>assertSemanticConstruction(value,children));
  requiredFixture(value.nodes[0]).sourceIndices=[0];
  assert.throws(()=>assertSemanticConstruction(value,children),/未显示/);
  value.nodes.push({...requiredFixture(value.nodes[0]),id:'duplicate_owner'});
  assert.throws(()=>assertSemanticConstruction(value,children),/重复拥有/);
});

test('image source URLs are retained in constituents and the generated visual, not discarded by label-only rendering',()=>{
  const image:ElementData={id:'original-image',type:'image',value:'data:image/png;base64,aW1hZ2U=',width:80,height:40,hint:'exact image'};
  const value=constructionFromLegacy({layout:'stack',labels:['Ignored surrogate'],output:'exact image',children:[image]},320);
  const svg=constructionSvg(value,[image]);
  assert.match(svg,/<image href="data:image\/png;base64,aW1hZ2U="/);
  assert.deepEqual(requiredFixture(value.nodes[0]).sourceIndices,[0]);
  assert.equal(image.id,'original-image');
  assert.equal(diagramImage({...semanticOf(makeSemantic({children:[image]}))!,construction:value},160).width,160);
});

test('fallback visual retains mixed source run styling instead of flattening to the first run style',()=>{
  const children:ElementData[]=[{value:'Bold',bold:true,color:'#223344'},{value:'Italic',italic:true,color:'#884422',size:20}];
  const value=constructionFromLegacy({layout:'stack',labels:[],output:'BoldItalic',children},320);
  const svg=constructionSvg(value,children);
  assert.match(svg,/font-weight="700"[^>]*>Bold<\/text>/);
  assert.match(svg,/fill="#884422"[^>]*font-size="20"[^>]*font-style="italic"[^>]*>Italic<\/text>/);
  assert.equal(compileSemanticConstruction(value,children).output,'BoldItalic');
});

test('free visual groups and local z changes do not add output semantics',()=>{
  const value=construction('A');
  requiredFixture(value.nodes[0]).groupId='local_group';requiredFixture(value.nodes[0]).z=100;
  assert.equal(compileSemanticConstruction(value).output,'A');
  const old=clone(value);const arranged=applySemanticLayout(value,'timeline');
  assert.deepEqual(value,old);
  assert.equal(compileSemanticConstruction(arranged).output,'A');
});

test('assisted branch, tree, timeline, comparison, and line layout retain IDs and valid bounds',()=>{
  const value=construction('A');
  value.nodes.push({...requiredFixture(value.nodes[0]),id:'node_b',text:'B'},{...requiredFixture(value.nodes[0]),id:'node_c',text:'C'});
  value.rule=mechanicalRule(value.nodes);
  for(const layout of ['branch','tree','timeline','compare','stack'] as const){
    const arranged=applySemanticLayout(value,layout);
    assert.doesNotThrow(()=>assertSemanticConstruction(arranged));
    assert.deepEqual(arranged.nodes.filter(node=>node.kind==='text').map(node=>node.id),['node_a','node_b','node_c']);
    assert.equal(compileSemanticConstruction(arranged).output,'A\nB\nC');
  }
});

test('rule parsing is a finite literal/reference grammar, not an executable expression language',()=>{
  const text='{{node_a}} + {{node_a}}; {{constructor.constructor()}}';
  assert.equal(ruleToText(ruleFromText(text)),text);
  const value=construction('X');value.rule=ruleFromText(text);
  assert.equal(compileSemanticConstruction(value).output,'X + X; {{constructor.constructor()}}');
});

test('assisted reflow keeps connector identities and private meanings so references remain stable',()=>{
  const value=construction('A');value.nodes.push({...requiredFixture(value.nodes[0]),id:'node_b',text:'B'});
  const arranged=applySemanticLayout(value,'branch');
  const brace=arranged.nodes.find(node=>node.kind==='brace')!;brace.definition='user-defined only';
  arranged.rule=ruleFromText(`{{${brace.id}}}`);
  const reflow=applySemanticLayout(arranged,'branch');
  assert.equal(reflow.nodes.find(node=>node.kind==='brace')?.id,brace.id);
  assert.equal(compileSemanticConstruction(reflow).output,'user-defined only');
  assert.deepEqual(compileSemanticConstruction(reflow).diagnostics,[]);
  assert.deepEqual(JSON.parse(JSON.stringify(reflow)),reflow);
});

test('local group resizing scales constituent offsets and dimensions as one visual unit without changing semantics',()=>{
  const value=construction('A');value.nodes[0]={...requiredFixture(value.nodes[0]),x:10,y:10,width:100,height:40,groupId:'group_a'};
  value.nodes.push({...requiredFixture(value.nodes[0]),id:'node_b',x:120,text:'B'});value.rule=mechanicalRule(value.nodes);
  const resized=resizeSemanticSelection(value,['node_a','node_b'],210,40,true);
  assert.equal(requiredFixture(resized.nodes[0]).width,200);assert.equal(requiredFixture(resized.nodes[1]).x,230);
  assert.equal(requiredFixture(resized.nodes[0]).height,80);assert.equal(requiredFixture(resized.nodes[0]).id,'node_a');
  assert.equal(compileSemanticConstruction(resized).output,'A\nB');assert.deepEqual(requiredFixture(value.nodes[0]).width,100);
});

test('malformed geometry, unsafe styles, duplicate IDs, and unsafe new image URLs are rejected',()=>{
  for(const mutate of [(value:SemanticConstruction)=>{requiredFixture(value.nodes[0]).x=-1;},(value:SemanticConstruction)=>{requiredFixture(value.nodes[0]).style={color:'url(javascript:x)'};},(value:SemanticConstruction)=>{value.nodes.push(requiredFixture(clone(value.nodes[0])));},(value:SemanticConstruction)=>{requiredFixture(value.nodes[0]).imageUrl='https://example.com/image.png';}]){
    const value=construction();mutate(value);assert.throws(()=>assertSemanticConstruction(value));
  }
});
