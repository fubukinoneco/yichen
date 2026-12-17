import { XMLBuilder, XMLParser } from "fast-xml-parser";
import JSZip from "jszip";
import { copyError } from "./design-export-errors.js";
import { type CopyVideo, copyVideoFile, designCopyVideoMime } from "./design-export-material.js";

export type CopyXmlNode = Record<string, unknown>;
type Attributes = Record<string, string>;
const settings = { preserveOrder: true, ignoreAttributes: false, trimValues: false, processEntities: false };
export const copyXmlParser = new XMLParser({ ...settings, parseTagValue: false });
export const copyXmlBuilder = new XMLBuilder({ ...settings, suppressEmptyNode: true });

const fileVideoRelationship = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/video";
const pptMediaRelationship = "http://schemas.microsoft.com/office/2007/relationships/media";
const contentTypesPath = "[Content_Types].xml";

export const wordVideoPath = (video: CopyVideo) => `word/media/${copyVideoFile(video)}`;
const pptVideoPath = (video: CopyVideo) => `ppt/media/${copyVideoFile(video)}`;
const failedMediaPackage = () => copyError("mediaPackage");

function node(tag: string, children: CopyXmlNode[] = [], attributes?: Attributes): CopyXmlNode {
  const xml: CopyXmlNode = { [tag]: children };
  if (attributes) xml[":@"] = Object.fromEntries(Object.entries(attributes).map(([key, value]) => [`@_${key}`, value]));
  return xml;
}

export function copyXmlChild(nodes: readonly CopyXmlNode[] | undefined, tag: string): CopyXmlNode[] | undefined {
  const value = nodes?.find(item => tag in item)?.[tag];
  return Array.isArray(value) ? value as CopyXmlNode[] : undefined;
}

function attributesOf(nodes: readonly CopyXmlNode[] | undefined, tag: string) {
  return nodes?.find(item => tag in item)?.[":@"] as Attributes | undefined;
}

function largestShapeId(nodes: readonly CopyXmlNode[]): number {
  let largest = 0;
  for (const item of nodes) {
    const id = Number(attributesOf([item], "p:cNvPr")?.["@_id"]);
    if (Number.isSafeInteger(id)) largest = Math.max(largest, id);
    for (const children of Object.values(item)) {
      if (Array.isArray(children)) largest = Math.max(largest, largestShapeId(children));
    }
  }
  return largest;
}

async function readPart(archive: JSZip, path: string): Promise<CopyXmlNode[]> {
  const part = archive.file(path);
  if (!part) throw failedMediaPackage();
  return copyXmlParser.parse(await part.async("string")) as CopyXmlNode[];
}

export async function addDocxVideoParts(bytes: Uint8Array, videos: readonly CopyVideo[]): Promise<Uint8Array> {
  const archive = await JSZip.loadAsync(bytes);
  const relationshipsPath = "word/_rels/document.xml.rels";
  const contentTypes = await readPart(archive, contentTypesPath);
  const relationships = await readPart(archive, relationshipsPath);
  const types = copyXmlChild(contentTypes, "Types");
  const rels = copyXmlChild(relationships, "Relationships");
  if (!types || !rels) throw failedMediaPackage();
  const ids = new Set(rels.map(rel => (rel[":@"] as Attributes | undefined)?.["@_Id"]));
  // Word ignores native w:movie. Retain a passive Video Part in the original
  // export without an online control, an OLE object, or an activation action.
  for (const video of videos) {
    const path = wordVideoPath(video);
    const id = `rIdYichenVideo${video.index}`;
    if (archive.file(path) || ids.has(id)) throw failedMediaPackage();
    archive.file(path, video.bytes, { compression: "STORE" });
    types.push(node("Override", [], { PartName: `/${path}`, ContentType: designCopyVideoMime }));
    rels.push(node("Relationship", [], { Id: id, Type: fileVideoRelationship, Target: `media/${copyVideoFile(video)}` }));
  }
  archive.file(contentTypesPath, copyXmlBuilder.build(contentTypes));
  archive.file(relationshipsPath, copyXmlBuilder.build(relationships));
  return archive.generateAsync({ type: "uint8array", compression: "DEFLATE" });
}

export function addPptxVideoParts(archive: JSZip, videos: readonly CopyVideo[]): void {
  for (const video of videos) {
    const path = pptVideoPath(video);
    if (archive.file(path)) throw failedMediaPackage();
    archive.file(path, video.bytes, { compression: "STORE" });
  }
}

function videoTiming(shapeIds: readonly number[]): CopyXmlNode {
  // The picture's ppaction://media starts playback on click. Keep the native
  // timing node inactive at slide load, rather than scheduling a play command.
  const actors = shapeIds.map((id, index) => node("p:video", [node("p:cMediaNode", [
    node("p:cTn", [node("p:stCondLst", [node("p:cond", [], { delay: "indefinite" })])],
      { id: String(index + 2), fill: "hold", display: "0" }),
    node("p:tgtEl", [node("p:spTgt", [], { spid: String(id) })]),
  ])]));
  return node("p:timing", [node("p:tnLst", [node("p:par", [node("p:cTn", [node("p:childTnLst", actors)],
    { id: "1", dur: "indefinite", restart: "never", nodeType: "tmRoot" })])])]);
}

export async function bindPptxSlideVideos(archive: JSZip, slide: number, tree: readonly CopyXmlNode[],
  clips: readonly CopyVideo[]): Promise<void> {
  const slideXml = copyXmlChild(tree, "p:sld");
  const shapes = copyXmlChild(copyXmlChild(slideXml, "p:cSld"), "p:spTree");
  if (!slideXml || !shapes || copyXmlChild(slideXml, "p:timing")) throw failedMediaPackage();
  const pictures = shapes.flatMap(item => {
    const properties = copyXmlChild(copyXmlChild([item], "p:pic"), "p:nvPicPr");
    const media = copyXmlChild(properties, "p:nvPr");
    const video = attributesOf(media, "a:videoFile");
    if (!video) return [];
    const metadata = attributesOf(properties, "p:cNvPr");
    const extension = copyXmlChild(copyXmlChild(media, "p:extLst"), "p:ext");
    return [{ videoId: video["@_r:link"], mediaId: attributesOf(extension, "p14:media")?.["@_r:embed"], metadata }];
  });
  if (pictures.length !== clips.length) throw failedMediaPackage();
  const relationshipsPath = `ppt/slides/_rels/slide${slide}.xml.rels`;
  const relationships = await readPart(archive, relationshipsPath);
  const rels = copyXmlChild(relationships, "Relationships");
  if (!rels) throw failedMediaPackage();
  const byId = new Map<string, Attributes>();
  for (const item of rels) {
    const attrs = item[":@"] as Attributes | undefined;
    if (attrs?.["@_Id"]) byId.set(attrs["@_Id"], attrs);
  }

  // The library can reuse a relationship ID as a shape ID when it emits the
  // video picture. Keep the relationship IDs, but allocate fresh timing targets.
  let nextShapeId = largestShapeId(shapes);
  const shapeIds: number[] = [];
  for (const [index, picture] of pictures.entries()) {
    const videoRel = picture.videoId ? byId.get(picture.videoId) : undefined;
    const mediaRel = picture.mediaId ? byId.get(picture.mediaId) : undefined;
    const old = videoRel?.["@_Target"];
    if (!picture.metadata || !old || !videoRel || !mediaRel ||
        videoRel["@_Type"] !== fileVideoRelationship || mediaRel["@_Type"] !== pptMediaRelationship ||
        mediaRel["@_Target"] !== old || !/^\.\.\/media\/media-\d+-\d+\.mp4$/u.test(old) ||
        [videoRel, mediaRel].some(rel => rel["@_TargetMode"] && rel["@_TargetMode"] !== "Internal")) throw failedMediaPackage();
    const placeholder = `ppt/${old.slice(3)}`;
    if (!archive.file(placeholder)) throw failedMediaPackage();
    archive.remove(placeholder);
    videoRel["@_Target"] = mediaRel["@_Target"] = `../media/${copyVideoFile(clips[index]!)}`;
    const shapeId = ++nextShapeId;
    picture.metadata["@_id"] = String(shapeId);
    shapeIds.push(shapeId);
  }
  const extension = slideXml.findIndex(item => "p:extLst" in item);
  slideXml.splice(extension < 0 ? slideXml.length : extension, 0, videoTiming(shapeIds));
  archive.file(relationshipsPath, copyXmlBuilder.build(relationships));
}
