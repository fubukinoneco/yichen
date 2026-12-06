import { clone, type ElementData } from '../document-core/contracts.js';
import { assertInkObject, inkOf, inkSvg } from '../document-core/ink-object.js';

export async function rasterInk(source: ElementData): Promise<ElementData> {
  const element = clone(source);
  const object = inkOf(element);
  if (!object) throw new Error('当前版本不能重新生成此手写对象。');
  assertInkObject(object);
  const width = Number(element.width) || object.width;
  const height = Number(element.height) || object.height;
  if (!Number.isFinite(width) || width < 1 || width > 4096 || !Number.isFinite(height) || height < 1 || height > 8192 || width * height > 8_000_000) {
    throw new Error('手写图超出可保存尺寸，请缩小或拆分。');
  }
  const image = new Image();
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => { image.src = ''; reject(new Error('手写图形渲染超时，未保存。')); }, 10_000);
    image.onload = () => { clearTimeout(timer); resolve(); };
    image.onerror = () => { clearTimeout(timer); reject(new Error('手写图形无法渲染，未保存。')); };
    image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(inkSvg(object))}`;
  });
  const canvas = document.createElement('canvas');
  const ratio = Math.min(2, Math.sqrt(8_000_000 / (width * height)));
  canvas.width = Math.ceil(width * ratio);
  canvas.height = Math.ceil(height * ratio);
  const context = canvas.getContext('2d');
  if (!context) throw new Error('无法生成手写图回退。');
  context.drawImage(image, 0, 0, canvas.width, canvas.height);
  element.value = canvas.toDataURL('image/png');
  element.hint = object.fallbackText || '手写图';
  return element;
}
