import assert from "node:assert/strict";
import test from "node:test";
import { createCoursewareDeck, coursewareText } from "../../../../components/system/yichen.research_reader/frontend/courseware-export.js";
import { createDemoPackage, createSession, projectReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import type { StandardTextEditorTool } from "../../src/components/component-standard-tools/text-editor.js";

test("courseware uses standard deck DTOs, notes and bounded continuation pages", () => {
  const pkg = createDemoPackage("textbook");
  const projection = projectReadingPackage(pkg, createSession(pkg));
  const slide = projection.slides[0]!;
  const common = { visibility: { minReveal: 0, placeholderTitle: "", routes: [] }, semanticDependencies: [] };
  slide.body = [{ ...common, id: "long.text", kind: "text", text: Array.from({ length: 80 }, (_, index) => `Line ${index}`).join("\n"), evidenceIds: [], knowledgeIds: [] }];
  let validated = false;
  const tool = { createDeckDocument: (id: string, title: string) => ({ id, title, model: { width: 960, height: 540, pages: [] } }), validateDeckDocument: () => { validated = true; } } as unknown as Awaited<ReturnType<StandardTextEditorTool["loadOfficeDeck"]>>;
  const deck = createCoursewareDeck(tool, projection);
  assert.equal(validated, true);
  assert.ok(deck.model.pages.length > projection.slides.length);
  const text = deck.model.pages.flatMap(page => page.elements.filter(element => element.type === "text").map(element => element.text)).join("\n");
  assert.ok(text.includes("Line 79"));
  assert.ok(deck.model.pages.every(page => page.elements.filter(element => element.type === "text" && element.id.endsWith("body")).every(element => element.type !== "text" || element.text.split("\n").length <= 12)));
  assert.ok(deck.model.pages[0]?.notes.includes(slide.title));
  assert.equal(coursewareText([{ ...common, id: "f", kind: "formula", latex: "x^2", spokenText: "x squared", evidenceIds: [], symbolIds: [] }]), "x squared\nx^2");
});
