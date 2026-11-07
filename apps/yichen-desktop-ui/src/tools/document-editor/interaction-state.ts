import { useEffect, useState } from 'react';
import { uid } from '../document-core/contracts.js';

export interface DocumentEditorInteractionState {
  setComposing:(surfaceId:string,composing:boolean)=>void;
  isComposing:()=>boolean;
  waitForComposition:()=>Promise<void>;
  registerProjectionCapture:(capture:()=>void)=>()=>void;
}

export function createDocumentEditorInteractionState():DocumentEditorInteractionState {
  const surfaces=new Map<string,number>(),waiters=new Set<()=>void>(),captures=new Set<()=>void>();
  let generation=0;
  return Object.freeze({
    setComposing:(surfaceId:string,composing:boolean)=>{
      if(composing){surfaces.set(surfaceId,++generation);return;}
      const expected=surfaces.get(surfaceId);
      const finish=()=>{
        if(surfaces.get(surfaceId)!==expected)return;
        surfaces.delete(surfaceId);
        if(!surfaces.size){for(const resolve of waiters)resolve();waiters.clear();}
      };
      if(typeof requestAnimationFrame==='function')requestAnimationFrame(finish);else queueMicrotask(finish);
    },
    isComposing:()=>surfaces.size>0,
    waitForComposition:async()=>{
      if(surfaces.size)await new Promise<void>(resolve=>{waiters.add(resolve);});
      for(const capture of captures)capture();
    },
    registerProjectionCapture:(capture:()=>void)=>{captures.add(capture);return()=>{captures.delete(capture);};},
  });
}

export function useDocumentEditorComposition(state?:DocumentEditorInteractionState) {
  const [surfaceId]=useState(()=>uid('editor-input'));
  useEffect(()=>()=>state?.setComposing(surfaceId,false),[state,surfaceId]);
  return {
    onCompositionStartCapture:()=>state?.setComposing(surfaceId,true),
    onCompositionEndCapture:()=>state?.setComposing(surfaceId,false),
  };
}
