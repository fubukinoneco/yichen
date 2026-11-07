import type { StandardTextEditorTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/text-editor.js";
import type { ContentBlock, ReadingProjection } from "./domain/types.js";
import { getDeliveredReadingImage, projectDeliveredReadingImages, type DeliveredReadingImages } from "./delivered-images.js";

type DeckTool = Awaited<ReturnType<StandardTextEditorTool["loadOfficeDeck"]>>;
type Deck = ReturnType<DeckTool["createDeckDocument"]>;
type Element = Deck["model"]["pages"][number]["elements"][number];

export function coursewareText(blocks: readonly ContentBlock[]): string {
  return blocks.map(block => {
    switch (block.kind) {
      case "text": return block.text;
      case "list": return block.items.map((item, index) => `${block.ordered ? `${index + 1}.` : "-"} ${item}`).join("\n");
      case "quote": return `${block.exactText}\n${block.attribution}`;
      case "formula": return `${block.spokenText}\n${block.latex}`;
      case "figure": return `${block.caption}\n${block.alt}`;
      case "table": return [block.columns.join(" | "), ...block.rows.map(row => row.join(" | "))].join("\n");
      case "comparison": return block.items.map(item => `${item.label}: ${item.values.join("; ")}`).join("\n");
      case "worked_steps": return block.steps.map(step => `${step.instruction}\n${step.result}\n${step.reason}`).join("\n\n");
    }
  }).join("\n\n");
}

export function createCoursewareDeck(tool: DeckTool, projection: ReadingProjection, deliveredImages: DeliveredReadingImages = {}): Deck {
  const deck = tool.createDeckDocument(`deck-${projection.meta.id}`, projection.meta.title);
  const images = projectDeliveredReadingImages(deliveredImages, projection);
  const used = new Set<string>();
  const text = (id: string, value: string, y: number, height: number, size: number, bold = false): Element => ({ id, type: "text", text: value,
    x: 48, y, width: 864, height, rotation: 0, opacity: 1, fontFamily: "Arial", fontSize: size, color: "#202830", bold, italic: false, underline: false, align: "left", verticalAlign: "top" });
  const pages = projection.slides.slice().sort((a, b) => a.order - b.order).flatMap(slide => {
    const note = projection.notes.find(item => item.slideId === slide.id);
    const figures = slide.body.flatMap(block => block.kind === "figure" && getDeliveredReadingImage(images, block.assetRef)?.status === "available" ? [block] : []);
    const body = `${slide.title.length > 70 ? `${slide.title}\n\n` : ""}${coursewareText(slide.body.filter(block => !figures.includes(block as Extract<ContentBlock, { kind: "figure" }>)))}`;
    // Fixed-capacity continuation pages keep long material out of overlapping text boxes.
    const chunks: string[] = [];
    const lines = body.split("\n").flatMap(line => line.length ? Array.from({ length: Math.ceil(line.length / 46) }, (_, index) => line.slice(index * 46, (index + 1) * 46)) : [""]);
    for (let index = 0; index < lines.length; index += 12) chunks.push(lines.slice(index, index + 12).join("\n"));
    if (!chunks.length) chunks.push("");
    const textPages = chunks.map((chunk, index) => ({ id: `${slide.id}-${index}`, name: `${slide.title}${index ? ` (${index + 1})` : ""}`, background: "#ffffff",
      elements: [text(`${slide.id}-${index}-title`, slide.title.slice(0, 70), 32, 70, slide.title.length > 35 ? 20 : 28, true), text(`${slide.id}-${index}-lead`, slide.lead.slice(0, 100), 112, 66, 18), text(`${slide.id}-${index}-body`, chunk, 190, 310, 18)],
      notes: `${slide.title}\n${slide.lead}\n${note ? `${coursewareText(note.body)}\n${note.transition}\n${coursewareText(note.answer)}` : ""}` }));
    const imagePages = figures.map((figure, index) => {
      used.add(figure.assetRef);
      return { id: `${slide.id}-figure-${index}`, name: figure.caption || slide.title, background: "#ffffff",
        elements: [text(`${slide.id}-figure-${index}-title`, slide.title.slice(0, 70), 25, 65, 24, true),
          { id: `${slide.id}-figure-${index}-image`, type: "image", assetId: figure.assetRef, fit: "contain", x: 48, y: 100, width: 864, height: 340, rotation: 0, opacity: 1 } as Element,
          text(`${slide.id}-figure-${index}-caption`, figure.caption.slice(0, 150), 455, 55, 16)],
        notes: `${figure.caption}\n${figure.alt}\nSource span: ${figure.sourceSpanRef}` };
    });
    return [...textPages, ...imagePages];
  });
  const assets = [...used].flatMap(id => { const image = getDeliveredReadingImage(images, id); return image?.status === "available"
    ? [{ id, mime: "image/png" as const, dataBase64: image.dataBase64, byteLength: image.byteLength }] : []; });
  const result = { ...deck, assets, model: { ...deck.model, pages } };
  tool.validateDeckDocument(result);
  return result;
}
