import { clone, type ElementData } from '../document-core/contracts.js';
import { diagramImage, semanticOf } from '../document-core/objects.js';
import { inkOf } from '../document-core/ink-object.js';
import { rasterInk } from './ink-raster.js';

async function raster(svg: string, width: number, height: number): Promise<string> {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width<=0 || height<=0 || width*height>8_000_000) throw new Error('图形超过测试版可保存尺寸，请缩小或拆分。');
  const image = new Image();
  await new Promise<void>((resolve,reject)=>{
    const timer=setTimeout(()=>{image.src='';reject(new Error('语义图形渲染超时，未写入文档。'));},10000);
    image.onload=()=>{clearTimeout(timer);resolve();};
    image.onerror=()=>{clearTimeout(timer);reject(new Error('语义图形无法渲染，未写入文档。'));};
    image.src=svg;
  });
  const canvas=document.createElement('canvas');
  const scale=Math.min(2,Math.sqrt(8_000_000/(width*height)));
  canvas.width=Math.ceil(width*scale);canvas.height=Math.ceil(height*scale);
  const context=canvas.getContext('2d');
  if(!context)throw new Error('无法创建图形回退。');
  context.drawImage(image,0,0,canvas.width,canvas.height);
  return canvas.toDataURL('image/png');
}

// Only locally constructed known semantic trees pass through here. Unknown
// payloads remain opaque; the native validator still checks every source image.
export async function rasterSemantic(source: ElementData): Promise<ElementData> {
  const element=clone(source), semantic=semanticOf(element);
  if(semantic){
    if(semantic.construction&&(semantic.construction as {version:unknown}).version!==1)return element;
    semantic.children=await Promise.all(semantic.children.map(rasterSemantic));
    const image=diagramImage(semantic,Number(element.width)||320);
    element.value=await raster(image.url,image.width,image.height);
    element.width=image.width;element.height=image.height;
  }
  if(inkOf(element))element.value=(await rasterInk(element)).value;
  if(Array.isArray(element.valueList))element.valueList=await Promise.all((element.valueList as ElementData[]).map(rasterSemantic));
  const control=element.control as {value?:ElementData[]}|undefined;
  if(Array.isArray(control?.value))control.value=await Promise.all(control.value.map(rasterSemantic));
  if(Array.isArray(element.trList))for(const row of element.trList as {tdList:{value:ElementData[]}[]}[])for(const cell of row.tdList)cell.value=await Promise.all(cell.value.map(rasterSemantic));
  return element;
}
