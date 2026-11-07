export interface JsonSchema {
  $schema?: string; $id?: string; $ref?: string; $defs?: Record<string, JsonSchema>;
  type?: "object" | "array" | "string" | "number" | "integer" | "boolean" | "null";
  enum?: (string | number | boolean | null)[]; anyOf?: JsonSchema[];
  properties?: Record<string, JsonSchema>; required?: string[]; additionalProperties?: false;
  items?: JsonSchema; minItems?: number; maxItems?: number; minLength?: number; maxLength?: number;
  minimum?: number; maximum?: number; pattern?: string;
}
const text: JsonSchema = { type: "string", maxLength: 20000 };
const short: JsonSchema = { type: "string", maxLength: 1000 };
const id: JsonSchema = { type: "string", pattern: "^[a-zA-Z][a-zA-Z0-9_.:-]{0,127}$", maxLength: 128 };
const integer: JsonSchema = { type: "integer", minimum: 0, maximum: 1000000 };
const positive: JsonSchema = { type: "integer", minimum: 1, maximum: 1000000 };
const boolean: JsonSchema = { type: "boolean" };
const ref = (name: string): JsonSchema => ({ $ref: `#/$defs/${name}` });
const enumeration = (...values: string[]): JsonSchema => ({ type: "string", enum: values });
const nullable = (value: JsonSchema): JsonSchema => ({ anyOf: [value, { type: "null" }] });
const array = (items: JsonSchema, maxItems = 10000): JsonSchema => ({ type: "array", items, maxItems });
const object = (properties: Record<string, JsonSchema>): JsonSchema => ({ type: "object", properties, required: Object.keys(properties), additionalProperties: false });
const ids = array(id);
const texts = array(short, 1000);
const dependency = object({ ref: id, revision: positive });
const visibility = object({ minReveal: integer, placeholderTitle: short, routes: ids });
const base = { id, revision: positive, worldId: id, visibility, semanticDependencies: array(dependency, 1000) };
const blockBase = { id, visibility, semanticDependencies: array(dependency, 1000) };
const row = (properties: Record<string, JsonSchema>): JsonSchema => object({ ...base, ...properties });
const blocks = array(ref("ContentBlock"), 1000);
const level = enumeration("fulltext_checked", "abstract_checked", "metadata_checked", "supplied_only", "unresolved");
const mode = enumeration("academic", "textbook", "novel");
const sourceVersion = object({ sourceRef: id, version: id });
// Keep EPUB package paths in the data schema, not in browser URL-property access.
const epubSpinePath: JsonSchema = { type: "string",
  pattern: String.raw`^(?=[\s\S]{1,512}$)(?!\.{1,2}(?:/|$))[^/\\\u0000-\u001f\u007f]+(?:/(?!\.{1,2}(?:/|$))[^/\\\u0000-\u001f\u007f]+)*$` };
export const sourceReaderLocationSchema = object({ version: { type: "integer", enum: [1] }, coordinateSpace: enumeration("document_reader_text_codepoints"),
  anchor: object({ version: { type: "integer", enum: [1] }, kind: enumeration("page", "section", "offset"), index: integer }), start: integer, end: integer,
  extraction: nullable({ anyOf: [
    object({ version: { type: "integer", enum: [1] }, coordinateSpace: enumeration("unicode_code_points"), rangeConvention: enumeration("half_open"),
      kind: enumeration("pdf"), normalizationVersion: enumeration("pdfjs-normalized-whitespace-v1"), pageIndex: integer, complete: boolean, mappingComplete: boolean,
      runs: array(object({ itemIndex: integer, start: integer, end: integer,
        geometry: nullable(object({ transform: { type: "array", items: { type: "number" }, minItems: 6, maxItems: 6 },
          width: { type: "number", minimum: 0 }, height: { type: "number", minimum: 0 } })) }), 4096) }),
    object({ version: { type: "integer", enum: [1] }, coordinateSpace: enumeration("unicode_code_points"), rangeConvention: enumeration("half_open"),
      kind: enumeration("epub"), normalizationVersion: enumeration("sanitized-markup-text-v1"), spineIndex: integer, idref: short, href: epubSpinePath, sectionIndex: integer }),
  ] }),
});
const sourceBlock = object({ id, ordinal: integer, kind: enumeration("heading", "paragraph", "figure", "table", "formula", "footnote", "reference"), text: { type: "string", maxLength: 1000000 }, section: short, page: nullable(positive), quality: enumeration("text", "ocr", "mixed", "unreadable"), required: boolean, visibility });
sourceBlock.properties!.readerLocation = sourceReaderLocationSchema;
export const readingAssetSchema = object({ id, purpose: enumeration("figure", "character", "background"), mediaType: short,
  license: short, available: boolean, required: boolean, sourceSpanRef: nullable(id) });
readingAssetSchema.properties!.artifactSha256 = { type: "string", pattern: "^[0-9a-f]{64}$", maxLength: 64 };
const defs: Record<string, JsonSchema> = {
  ContentBlock: { anyOf: [
    object({ ...blockBase, kind: enumeration("text"), text, knowledgeIds: ids, evidenceIds: ids }),
    object({ ...blockBase, kind: enumeration("list"), ordered: boolean, items: texts, evidenceIds: ids }),
    object({ ...blockBase, kind: enumeration("quote"), spanRef: id, exactText: text, attribution: short }),
    object({ ...blockBase, kind: enumeration("formula"), latex: short, symbolIds: ids, spokenText: text, evidenceIds: ids }),
    object({ ...blockBase, kind: enumeration("figure"), assetRef: id, caption: short, alt: short, sourceSpanRef: id }),
    object({ ...blockBase, kind: enumeration("table"), columns: texts, rows: array(texts, 1000), units: texts, evidenceIds: ids }),
    object({ ...blockBase, kind: enumeration("comparison"), dimensions: texts, items: array(object({ label: short, values: texts, worldId: id }), 50), conditions: texts, evidenceIds: ids }),
    object({ ...blockBase, kind: enumeration("worked_steps"), steps: array(object({ id, instruction: text, result: text, reason: text, evidenceIds: ids }), 100) }),
  ] },
  Condition: { anyOf: [
    object({ kind: enumeration("always") }),
    object({ kind: enumeration("visited"), sceneId: id }),
    object({ kind: enumeration("chosen"), choiceId: id }),
    object({ kind: enumeration("answer_is"), checkpointId: id, optionId: id }),
    object({ kind: enumeration("spoiler_reached"), boundary: integer }),
    object({ kind: enumeration("all", "any"), conditions: { ...array(ref("Condition"), 16), minItems: 1 } }),
    object({ kind: enumeration("not"), condition: ref("Condition") }),
  ] },
  Source: object({
    id, version: id, title: short, mediaType: short, parserVersion: short, synthetic: boolean,
    blocks: array(sourceBlock),
    spans: array(object({ id, sourceRef: id, sourceVersion: id, blockId: id, start: integer, end: integer, exactQuote: text, prefix: short, suffix: short })),
  }),
  Overview: row({ centralQuestion: text, centralAnswer: text, spine: texts, objectives: array(object({ id, text: short })), mainRoute: ids, coverageStatement: text, openQuestions: texts }),
  Unit: row({ title: short, summary: text, objective: text, order: integer, required: boolean, sourceBlockIds: ids, studyIds: ids, knowledgeIds: ids }),
  Study: row({ level: enumeration("chapter", "section", "paragraph"), parentStudyId: nullable(id), title: short, sourceSpanRefs: ids, unitIds: ids, rhetoricalRole: short, questionAnswered: text, keyPoints: texts, explanationRef: nullable(id), relationIds: ids, knowledgeIds: ids, evidenceIds: ids, difficulty: text, treatment: enumeration("analysed", "excluded", "unreadable", "needs_review"), gapReason: nullable(text) }),
  Knowledge: row({ kind: enumeration("term", "claim", "method", "symbol", "event", "character", "theme"), label: short, aliases: texts, statement: text, body: blocks, epistemicKind: enumeration("source_statement", "interpretation", "analogy", "hypothesis", "adaptation"), conditions: texts, evidenceIds: ids, prerequisiteIds: ids, unitIds: ids }),
  Relation: row({ fromRef: id, toRef: id, kind: enumeration("defines", "requires", "supports", "challenges", "qualifies", "exemplifies", "contrasts", "refers_to", "precedes", "knows", "foreshadows", "resolves"), rationale: text, evidenceIds: ids, direction: enumeration("directed", "bidirectional"), status: enumeration("supported", "proposed") }),
  Evidence: row({ targetRef: id, sourceRef: id, spanRefs: ids, assetRefs: ids, shortQuote: text, supportsWhat: text, relationToTarget: enumeration("supports", "limits", "contradicts", "context", "insufficient"), checkLevel: level, limitations: texts }),
  Explanation: row({ unitId: id, knowledgeIds: ids, purpose: enumeration("intuition", "formal", "worked_example", "counterexample", "limitation", "recap"), audienceLevel: short, depth: enumeration("intuitive", "standard", "rigorous"), title: short, body: blocks, misconceptionIds: ids, analogyBoundary: nullable(text), evidenceIds: ids }),
  Checkpoint: row({ unitId: id, objectiveId: id, kind: enumeration("single_choice", "self_assessment"), question: blocks, options: array(object({ id, label: short, feedback: blocks, explanationRef: id }), 30), correctOptionIds: ids, hints: blocks, solution: blocks, remediationUnitIds: ids, evidenceIds: ids }),
  Reference: row({ title: short, authors: texts, year: nullable({ type: "integer", minimum: 0, maximum: 9999 }), stableIdentifier: nullable(short), canonicalUrl: nullable(short), sourceRef: nullable(id), category: enumeration("source_citation", "prerequisite", "survey", "related_method", "replication", "critique", "follow_up", "literary_context"), relatedUnitIds: ids, reason: text, readFor: text, checkLevel: level, verifiedAt: nullable(short), accessStatus: enumeration("available", "not_retrieved"), limitations: texts }),
  ModeDetail: { anyOf: [] },
  Cast: row({ displayName: short, role: enumeration("guide", "learner", "skeptic", "original_character"), description: text, assetRefs: ids, accent: enumeration("green", "coral", "blue") }),
  Beat: row({ speakerId: nullable(id), emotion: enumeration("neutral", "curious", "thoughtful", "pleased"), body: blocks, knowledgeIds: ids, evidenceIds: ids, nonFactual: boolean }),
  Scene: row({ unitId: id, routeId: id, title: short, kind: enumeration("introduction", "dialogue", "evidence", "example", "checkpoint", "recap", "ending"), stage: enumeration("research_board", "dialogue", "figure_focus", "comparison"), assetRefs: ids, beats: array(ref("Beat"), 1000), focusRefs: ids, entryCondition: ref("Condition"), nextSceneId: nullable(id), choiceGroupId: nullable(id), returnSceneId: nullable(id), ending: nullable(enumeration("complete", "branch_end")), checkpointId: nullable(id) }),
  Choice: row({ groupId: id, fromSceneId: id, label: short, intent: text, condition: ref("Condition"), targetSceneId: id, effects: array({ anyOf: [object({ kind: enumeration("record_choice"), choiceId: id }), object({ kind: enumeration("focus_unit"), unitId: id }), object({ kind: enumeration("mark_read"), sceneId: id })] }, 30), returnSceneId: nullable(id), optional: boolean, evidenceIds: ids }),
  Slide: row({ deckId: id, unitId: id, objectiveId: id, order: integer, kind: enumeration("goal", "problem", "concept", "steps", "figure", "comparison", "example", "question", "recap", "references"), title: short, lead: text, body: blocks, evidenceIds: ids, referenceIds: ids, branchTargetSlideIds: ids, returnSlideId: nullable(id), appendix: boolean }),
  Note: row({ slideId: id, body: blocks, revealSteps: array(ids, 100), explanationRefs: ids, checkpointId: nullable(id), answer: blocks, durationHintSeconds: nullable(integer), transition: text, exportPolicy: enumeration("student_and_presenter", "presenter_only") }),
};

const modeDetail = (analysisMode: string, categories: string[], analysis: Record<string, JsonSchema>) => row({
  mode: enumeration(analysisMode), category: enumeration(...categories), analysis: object(analysis),
  title: short, body: blocks, unitIds: ids, knowledgeIds: ids, evidenceIds: ids, assumptions: texts, conditions: texts,
  uncertainty: nullable(text), correctiveExplanationRef: nullable(id), storyTime: nullable(short), narrativeOrder: nullable(integer),
  beliefVsFact: nullable(enumeration("belief", "fact", "interpretation")), divergenceRef: nullable(id),
});
defs.ModeDetail = { anyOf: [
  modeDetail("academic", ["question"], { priorGap: text, claimedContribution: text, actualEvidenceIds: ids, noveltyCaveat: nullable(text) }),
  modeDetail("academic", ["method"], { inputs: texts, outputs: texts, steps: texts, complexityClaims: texts }),
  modeDetail("academic", ["experiment"], { dataset: short, split: nullable(short), sampleSize: nullable({ type: "integer", minimum: 0, maximum: Number.MAX_SAFE_INTEGER }), baselines: texts,
    metrics: array(object({ name: short, unit: nullable(short), results: array(object({ label: short, value: short }), 1000), uncertainty: nullable(text) }), 100), fairnessConditions: texts }),
  modeDetail("academic", ["source_object"], { sourceObjectRef: id, objectKind: enumeration("figure", "table", "formula"),
    variables: array(object({ symbol: short, meaning: text, unit: nullable(short) }), 1000), axes: array(object({ label: short, unit: nullable(short) }), 20), readingSteps: texts, supportsClaimIds: ids }),
  modeDetail("academic", ["limitation"], { affectedClaimIds: ids, validity: enumeration("internal", "external", "both", "unspecified"), missingEvidence: texts, origin: enumeration("source", "analyst") }),
  modeDetail("academic", ["cross_check"], { earlierRef: id, laterRef: id, agreement: enumeration("agreement", "tension", "unresolved"), explanation: text }),
  modeDetail("textbook", ["reader_support"], { profileRef: id, assumedKnowledge: texts, languageLoad: text, mathLoad: text, supportNeeds: texts }),
  modeDetail("textbook", ["objective"], { objectiveId: id, unitId: id, prerequisiteIds: ids, observableTask: text }),
  modeDetail("textbook", ["misconception"], { typicalWrongIdea: text, whyPlausible: text, correctiveExplanationRef: id }),
  modeDetail("textbook", ["sequence"], { intuitionRef: id, exampleRef: id, guidedPracticeRef: id, independentPracticeRef: id, transferRef: id }),
  modeDetail("textbook", ["analogy"], { analogyRef: id, validCorrespondence: texts, breakdownBoundary: text, transferQuestionRef: id }),
  modeDetail("textbook", ["route"], { routeId: id, targetDurationMinutes: nullable(integer), requiredUnitIds: ids, optionalUnitIds: ids, reviewUnitIds: ids }),
  modeDetail("novel", ["character"], { characterId: id, aliases: texts, traitsAsStated: array(object({ statement: text, evidenceIds: ids })), traitsAsInferred: array(object({ statement: text, evidenceIds: ids })) }),
  modeDetail("novel", ["event"], { eventId: id, participantIds: ids, sourceSpanRefs: ids, causesOrPossibleCauses: array(object({ eventId: id, certainty: enumeration("stated", "possible"), evidenceIds: ids })) }),
  modeDetail("novel", ["perspective"], { characterId: id, eventOrFactId: id, knownSinceRef: id, narratorRef: nullable(id) }),
  modeDetail("novel", ["clue", "theme"], { firstSeenRef: id, possibleInterpretations: texts, resolutionRef: nullable(id), themeIds: ids }),
  modeDetail("novel", ["route"], { canonicalEventIds: ids, sceneMapping: array(object({ eventId: id, sceneId: id })) }),
  modeDetail("novel", ["adaptation"], { divergenceEventId: id, assumptions: texts, alternativeEventIds: ids, endingSceneId: id, canonicalDifference: text }),
] };

const packageShape = object({
    meta: object({ id, revision: positive, schemaVersion: enumeration("reading-package-v1"), mode, title: short, description: text, synthetic: boolean, completionLevel: enumeration("complete", "usable_with_gaps", "incomplete"), sourceVersions: array(sourceVersion), detailBlockIds: ids, overviewBlockIds: ids, allowedGapBlockIds: ids,
      worlds: array(object({ id, kind: enumeration("source", "original", "adaptation"), title: short, entrySceneId: id }), 20),
      assets: array(readingAssetSchema), overview: ref("Overview") }),
    sources: array(ref("Source")), units: array(ref("Unit")), studies: array(ref("Study")), knowledge: array(ref("Knowledge")), relations: array(ref("Relation")), evidence: array(ref("Evidence")), explanations: array(ref("Explanation")), checkpoints: array(ref("Checkpoint")), references: array(ref("Reference")), modeDetails: array(ref("ModeDetail")), cast: array(ref("Cast")), scenes: array(ref("Scene")), choices: array(ref("Choice")), slides: array(ref("Slide")), notes: array(ref("Note")),
  });

export const readingPackageSchema: JsonSchema = {
  $schema: "https://json-schema.org/draft/2020-12/schema", $id: "schema:reading-package-v1", ...packageShape,
  $defs: defs,
};

const outputTargets = { ...array(enumeration("explanation", "interactive_branch", "slides", "references", "correction"), 5), minItems: 1 };
const profile = object({ level: short, priorKnowledge: texts, mathLevel: short, language: short, goal: text });
const questionShape = object({
  schemaVersion: enumeration("reading-question-v1"), requestRef: id, targetRef: id, targetRevision: positive,
  routeId: id, presentation: enumeration("visual_novel", "courseware", "source", "research", "none"),
  questionText: { type: "string", minLength: 1, maxLength: 6000 }, profile, depth: enumeration("intuitive", "standard", "rigorous"),
  selectedPriorAnswerRefs: ids, outputTargets, packageId: id, packageRevision: positive, worldId: id, revealBoundary: integer,
  unitId: nullable(id), sceneId: nullable(id), beatId: nullable(id), slideId: nullable(id), selectedSpanRefs: ids, knowledgeIds: ids,
  evidenceIds: ids, sourceVersions: array(sourceVersion), authorisedBlockIds: ids,
  choices: array(object({ choiceId: id, sceneId: id, worldId: id })),
  readSceneIds: ids, attempts: array(object({ checkpointId: id, optionId: nullable(id), outcome: enumeration("correct", "incorrect", "skipped", "self_assessed") })),
});
export const readingQuestionSchema: JsonSchema = {
  $schema: "https://json-schema.org/draft/2020-12/schema", $id: "schema:reading-question-v1", ...questionShape, $defs: defs,
};
export const readingAnswerSchema: JsonSchema = {
  $schema: "https://json-schema.org/draft/2020-12/schema", $id: "schema:reading-answer-v1",
  ...row({
    schemaVersion: enumeration("reading-answer-v1"), questionRef: id, targetRef: id, packageId: id, packageRevision: positive, completionLevel: enumeration("complete", "usable_with_gaps", "incomplete"),
    answerBlocks: { ...blocks, minItems: 1 }, knowledgeRefs: ids, newEvidenceRows: array(ref("Evidence")), sourceCheckLevel: level,
    assumptions: texts, unresolvedPoints: texts, relatedUnitIds: ids, suggestedNextActions: texts,
    sceneEntryId: nullable(id), optionalSceneRows: array(ref("Scene")), optionalChoiceRows: array(ref("Choice")),
    slideEntryId: nullable(id), optionalSlideRows: array(ref("Slide")), optionalPresenterRows: array(ref("Note")), optionalReferenceRows: array(ref("Reference")),
    correctionProposal: nullable(object({ changes: { ...array(object({ recordRef: id, suggestedReplacement: text, reason: text, evidenceIds: ids })), minItems: 1 } })),
    correctionCandidate: nullable(object({ baselineRevision: positive, changedRefs: ids, updatedRefs: ids, unchangedProofs: array(object({ ref: id, reason: text })), package: ref("ReadingPackage") })),
  }),
  $defs: { ...defs, ReadingPackage: packageShape },
};
