import type { ComponentWorkbenchAssetBinding } from "../../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import type { ModeSpecificDetail } from "./mode-types.js";
import type { DocumentReaderAnchor, DocumentReaderTextExtraction } from "../../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/document-reader.js";
export type { AcademicDetail, TextbookDetail, NovelDetail, ModeSpecificDetail, ReportedMetric } from "./mode-types.js";

export type ReadingMode = "academic" | "textbook" | "novel";
export type ReaderPage = "overview" | "visual_novel" | "courseware" | "source" | "research" | "references" | "questions" | "settings";
export type EpistemicKind = "source_statement" | "interpretation" | "analogy" | "hypothesis" | "adaptation";
export type CheckLevel = "fulltext_checked" | "abstract_checked" | "metadata_checked" | "supplied_only" | "unresolved";
export type CompletionLevel = "complete" | "usable_with_gaps" | "incomplete";

export interface Visibility { minReveal: number; placeholderTitle: string; routes: string[] }
export interface SemanticDependency { ref: string; revision: number }
export interface RecordBase {
  id: string;
  revision: number;
  worldId: string;
  visibility: Visibility;
  semanticDependencies: SemanticDependency[];
}
export interface ContentBase { id: string; visibility: Visibility; semanticDependencies: SemanticDependency[] }
export type ContentBlock = ContentBase & (
  | { kind: "text"; text: string; knowledgeIds: string[]; evidenceIds: string[] }
  | { kind: "list"; ordered: boolean; items: string[]; evidenceIds: string[] }
  | { kind: "quote"; spanRef: string; exactText: string; attribution: string }
  | { kind: "formula"; latex: string; symbolIds: string[]; spokenText: string; evidenceIds: string[] }
  | { kind: "figure"; assetRef: string; caption: string; alt: string; sourceSpanRef: string }
  | { kind: "table"; columns: string[]; rows: string[][]; units: string[]; evidenceIds: string[] }
  | { kind: "comparison"; dimensions: string[]; items: { label: string; values: string[]; worldId: string }[]; conditions: string[]; evidenceIds: string[] }
  | { kind: "worked_steps"; steps: { id: string; instruction: string; result: string; reason: string; evidenceIds: string[] }[] }
);

export interface SourceBlock {
  id: string; ordinal: number; kind: "heading" | "paragraph" | "figure" | "table" | "formula" | "footnote" | "reference";
  text: string; section: string; page: number | null; quality: "text" | "ocr" | "mixed" | "unreadable";
  required: boolean; visibility: Visibility;
  readerLocation?: {
    version: 1; coordinateSpace: "document_reader_text_codepoints";
    anchor: DocumentReaderAnchor; start: number; end: number;
    extraction: DocumentReaderTextExtraction | null;
  };
}
export interface SourceSpan {
  id: string; sourceRef: string; sourceVersion: string; blockId: string;
  start: number; end: number; exactQuote: string; prefix: string; suffix: string;
}
export interface SourceSnapshot {
  id: string; version: string; title: string; mediaType: string; parserVersion: string;
  synthetic: boolean; blocks: SourceBlock[]; spans: SourceSpan[];
}
export interface AssetRecord { id: string; purpose: "figure" | "character" | "background"; mediaType: string; license: string; available: boolean; required: boolean; sourceSpanRef: string | null; artifactSha256?: string }
export interface World { id: string; kind: "source" | "original" | "adaptation"; title: string; entrySceneId: string }
export interface PackageOverview extends RecordBase {
  centralQuestion: string; centralAnswer: string; spine: string[]; objectives: { id: string; text: string }[];
  mainRoute: string[]; coverageStatement: string; openQuestions: string[];
}
export interface PackageMeta {
  id: string; revision: number; schemaVersion: "reading-package-v1"; mode: ReadingMode; title: string; description: string;
  synthetic: boolean; completionLevel: CompletionLevel; sourceVersions: { sourceRef: string; version: string }[];
  detailBlockIds: string[]; overviewBlockIds: string[]; allowedGapBlockIds: string[];
  worlds: World[]; assets: AssetRecord[]; overview: PackageOverview;
}
export interface StudyUnit extends RecordBase {
  title: string; summary: string; objective: string; order: number; required: boolean;
  sourceBlockIds: string[]; studyIds: string[]; knowledgeIds: string[];
}
export interface Study extends RecordBase {
  level: "chapter" | "section" | "paragraph"; parentStudyId: string | null; title: string;
  sourceSpanRefs: string[]; unitIds: string[]; rhetoricalRole: string; questionAnswered: string; keyPoints: string[];
  explanationRef: string | null; relationIds: string[]; knowledgeIds: string[]; evidenceIds: string[];
  difficulty: string; treatment: "analysed" | "excluded" | "unreadable" | "needs_review"; gapReason: string | null;
}
export interface Knowledge extends RecordBase {
  kind: "term" | "claim" | "method" | "symbol" | "event" | "character" | "theme";
  label: string; aliases: string[]; statement: string; body: ContentBlock[]; epistemicKind: EpistemicKind;
  conditions: string[]; evidenceIds: string[]; prerequisiteIds: string[]; unitIds: string[];
}
export interface Relation extends RecordBase {
  fromRef: string; toRef: string; kind: "defines" | "requires" | "supports" | "challenges" | "qualifies" | "exemplifies" | "contrasts" | "refers_to" | "precedes" | "knows" | "foreshadows" | "resolves";
  rationale: string; evidenceIds: string[]; direction: "directed" | "bidirectional"; status: "supported" | "proposed";
}
export interface Evidence extends RecordBase {
  targetRef: string; sourceRef: string; spanRefs: string[]; assetRefs: string[]; shortQuote: string;
  supportsWhat: string; relationToTarget: "supports" | "limits" | "contradicts" | "context" | "insufficient";
  checkLevel: CheckLevel; limitations: string[];
}
export interface Explanation extends RecordBase {
  unitId: string; knowledgeIds: string[]; purpose: "intuition" | "formal" | "worked_example" | "counterexample" | "limitation" | "recap";
  audienceLevel: string; depth: "intuitive" | "standard" | "rigorous"; title: string; body: ContentBlock[];
  misconceptionIds: string[]; analogyBoundary: string | null; evidenceIds: string[];
}
export interface CheckpointOption { id: string; label: string; feedback: ContentBlock[]; explanationRef: string }
export interface Checkpoint extends RecordBase {
  unitId: string; objectiveId: string; kind: "single_choice" | "self_assessment"; question: ContentBlock[];
  options: CheckpointOption[]; correctOptionIds: string[]; hints: ContentBlock[]; solution: ContentBlock[];
  remediationUnitIds: string[]; evidenceIds: string[];
}
export interface Reference extends RecordBase {
  title: string; authors: string[]; year: number | null; stableIdentifier: string | null; canonicalUrl: string | null;
  sourceRef: string | null; category: "source_citation" | "prerequisite" | "survey" | "related_method" | "replication" | "critique" | "follow_up" | "literary_context";
  relatedUnitIds: string[]; reason: string; readFor: string; checkLevel: CheckLevel; verifiedAt: string | null;
  accessStatus: "available" | "not_retrieved"; limitations: string[];
}
export type ModeDetail = RecordBase & ModeSpecificDetail & {
  title: string; body: ContentBlock[]; unitIds: string[]; knowledgeIds: string[]; evidenceIds: string[];
  assumptions: string[]; conditions: string[]; uncertainty: string | null; correctiveExplanationRef: string | null;
  storyTime: string | null; narrativeOrder: number | null; beliefVsFact: "belief" | "fact" | "interpretation" | null;
  divergenceRef: string | null;
};
export interface CastMember extends RecordBase {
  displayName: string; role: "guide" | "learner" | "skeptic" | "original_character"; description: string;
  assetRefs: string[]; accent: "green" | "coral" | "blue";
}
export type Condition = { kind: "always" } | { kind: "visited"; sceneId: string } | { kind: "chosen"; choiceId: string } |
  { kind: "answer_is"; checkpointId: string; optionId: string } | { kind: "spoiler_reached"; boundary: number } |
  { kind: "all" | "any"; conditions: Condition[] } | { kind: "not"; condition: Condition };
export interface Beat extends RecordBase { speakerId: string | null; emotion: "neutral" | "curious" | "thoughtful" | "pleased"; body: ContentBlock[]; knowledgeIds: string[]; evidenceIds: string[]; nonFactual: boolean }
export interface Scene extends RecordBase {
  unitId: string; routeId: string; title: string; kind: "introduction" | "dialogue" | "evidence" | "example" | "checkpoint" | "recap" | "ending";
  stage: "research_board" | "dialogue" | "figure_focus" | "comparison"; assetRefs: string[]; beats: Beat[];
  focusRefs: string[]; entryCondition: Condition; nextSceneId: string | null; choiceGroupId: string | null;
  returnSceneId: string | null; ending: "complete" | "branch_end" | null; checkpointId: string | null;
}
export type ChoiceEffect = { kind: "record_choice"; choiceId: string } | { kind: "focus_unit"; unitId: string } | { kind: "mark_read"; sceneId: string };
export interface Choice extends RecordBase {
  groupId: string; fromSceneId: string; label: string; intent: string; condition: Condition; targetSceneId: string;
  effects: ChoiceEffect[]; returnSceneId: string | null; optional: boolean; evidenceIds: string[];
}
export interface Slide extends RecordBase {
  deckId: string; unitId: string; objectiveId: string; order: number; kind: "goal" | "problem" | "concept" | "steps" | "figure" | "comparison" | "example" | "question" | "recap" | "references";
  title: string; lead: string; body: ContentBlock[]; evidenceIds: string[]; referenceIds: string[];
  branchTargetSlideIds: string[]; returnSlideId: string | null; appendix: boolean;
}
export interface PresenterNote extends RecordBase {
  slideId: string; body: ContentBlock[]; revealSteps: string[][]; explanationRefs: string[]; checkpointId: string | null;
  answer: ContentBlock[]; durationHintSeconds: number | null; transition: string; exportPolicy: "student_and_presenter" | "presenter_only";
}
export interface ReadingPackage {
  meta: PackageMeta; sources: SourceSnapshot[]; units: StudyUnit[]; studies: Study[]; knowledge: Knowledge[];
  relations: Relation[]; evidence: Evidence[]; explanations: Explanation[]; checkpoints: Checkpoint[]; references: Reference[];
  modeDetails: ModeDetail[]; cast: CastMember[]; scenes: Scene[]; choices: Choice[]; slides: Slide[]; notes: PresenterNote[];
}
export interface PresentationSettings {
  fontSize: 16 | 18 | 20 | 22; lineHeight: 1.5 | 1.8 | 2; textSpeed: "instant" | "slow" | "normal" | "fast";
  autoPlay: boolean; skipReadOnly: boolean; reducedMotion: boolean; highContrast: boolean; showCharacters: boolean;
  volume: number; showNotes: boolean;
}
export interface ChoiceRecord { choiceId: string; sceneId: string; worldId: string }
export interface ExerciseAttempt { checkpointId: string; optionId: string | null; outcome: "correct" | "incorrect" | "skipped" | "self_assessed" }
export interface Bookmark { id: string; label: string; sceneId: string; beatIndex: number; slideId: string; worldId: string }
export interface ReadingSession {
  packageId: string; packageRevision: number; worldId: string; routeId: string; revealBoundary: number; unitId: string;
  sceneId: string; beatIndex: number; slideId: string; slideStep: number; choices: ChoiceRecord[]; readSceneIds: string[];
  attempts: ExerciseAttempt[]; settings: PresentationSettings; bookmarks: Bookmark[];
}
export interface ValidationIssue { code: string; fieldRef: string; message: string }
export interface CoverageResult { total: number; analysed: number; excluded: number; unreadable: number; needsReview: number; unaccountedBlockIds: string[]; requiredGapBlockIds: string[]; complete: boolean }
export interface ValidationResult { valid: boolean; issues: ValidationIssue[]; coverage: CoverageResult }
export interface ReadingProjection {
  meta: PackageMeta; sources: SourceSnapshot[]; units: StudyUnit[]; studies: Study[]; knowledge: Knowledge[];
  relations: Relation[]; evidence: Evidence[]; explanations: Explanation[]; checkpoints: Checkpoint[]; references: Reference[];
  modeDetails: ModeDetail[]; cast: CastMember[]; scenes: Scene[]; choices: Choice[]; slides: Slide[]; notes: PresenterNote[];
}
export interface PlayerView { scene: Scene | null; beat: Beat | null; speaker: CastMember | null; choices: Choice[]; atSceneEnd: boolean; ended: boolean }
export interface SlideView { slide: Slide | null; note: PresenterNote | null; index: number; total: number; visibleBody: ContentBlock[] }
export interface NavigationResult { session: ReadingSession; changed: boolean; reason: string | null }

export interface ReaderProfile { level: string; priorKnowledge: string[]; mathLevel: string; language: string; goal: string }
export interface TaskIdentity { requestRef: string; idempotencyKey: string; targetRef: string; targetRevision: number; scopeRef: string; publicationIntentRef: string; expectedHeadRevision: number | null }
export interface ReadingTaskInput {
  assetBindings: ReadonlyArray<ComponentWorkbenchAssetBinding>;
  identity: TaskIdentity; mode: ReadingMode; sourceVersions: { sourceRef: string; version: string }[];
  overviewBlockIds: string[]; detailBlockIds: string[]; allowedGapBlockIds: string[]; profile: ReaderProfile;
  externalResearch: "disabled" | "host_granted"; adaptation: boolean; revealBoundary: number;
}
export interface QuestionTaskInput {
  assetBindings: ReadonlyArray<ComponentWorkbenchAssetBinding>;
  identity: TaskIdentity; package: ReadingPackage; session: ReadingSession; question: string;
  selectedSpanRefs: string[]; includeCurrentContext: boolean; profile: ReaderProfile;
  outputTargets: QuestionOutputTarget[];
  depth?: Explanation["depth"];
  selectedPriorAnswerRefs?: string[];
  presentation?: "visual_novel" | "courseware" | "source" | "research";
}
export type JsonValue = null | boolean | number | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };
export type JsonObject = Readonly<{ [key: string]: JsonValue }>;
export interface WorkbenchTaskRequest {
  caller_idempotency_key: string; external_task_ref: string; goal: string;
  acceptance_contract: { summary: string; criteria: string[]; forbidden_outcomes: string[]; output_schema_ref: string };
  context: JsonObject; asset_bindings: ReadonlyArray<ComponentWorkbenchAssetBinding>; business_input: JsonObject;
}
export interface FrozenQuestionContext {
  schemaVersion: "reading-question-v1"; requestRef: string; targetRef: string; targetRevision: number; questionText: string; routeId: string;
  presentation: "visual_novel" | "courseware" | "source" | "research" | "none";
  profile: ReaderProfile; depth: Explanation["depth"]; selectedPriorAnswerRefs: string[]; outputTargets: QuestionOutputTarget[];
  packageId: string; packageRevision: number; worldId: string; revealBoundary: number; unitId: string | null;
  sceneId: string | null; beatId: string | null; slideId: string | null; selectedSpanRefs: string[];
  knowledgeIds: string[]; evidenceIds: string[]; sourceVersions: { sourceRef: string; version: string }[];
  authorisedBlockIds: string[]; choices: ChoiceRecord[];
  readSceneIds: string[]; attempts: ExerciseAttempt[];
}
export interface BuiltQuestionTask { request: WorkbenchTaskRequest; snapshot: FrozenQuestionContext }

export type QuestionOutputTarget = "explanation" | "interactive_branch" | "slides" | "references" | "correction";
export interface ReadingAnswer extends RecordBase {
  schemaVersion: "reading-answer-v1"; questionRef: string; targetRef: string;
  completionLevel: CompletionLevel;
  packageId: string; packageRevision: number;
  answerBlocks: ContentBlock[]; knowledgeRefs: string[]; newEvidenceRows: Evidence[]; sourceCheckLevel: CheckLevel;
  assumptions: string[]; unresolvedPoints: string[]; relatedUnitIds: string[]; suggestedNextActions: string[];
  sceneEntryId: string | null; optionalSceneRows: Scene[]; optionalChoiceRows: Choice[];
  slideEntryId: string | null; optionalSlideRows: Slide[]; optionalPresenterRows: PresenterNote[]; optionalReferenceRows: Reference[];
  correctionProposal: { changes: { recordRef: string; suggestedReplacement: string; reason: string; evidenceIds: string[] }[] } | null;
  correctionCandidate: (CorrectionCandidate & { package: ReadingPackage }) | null;
}

export interface CorrectionCandidate { baselineRevision: number; changedRefs: string[]; updatedRefs: string[]; unchangedProofs: { ref: string; reason: string }[] }
export interface DeliveryEntry {
  requestRef: string; idempotencyKey: string; targetRef: string; sourceVersions: { sourceRef: string; version: string }[];
  requestSnapshot: WorkbenchTaskRequest;
  expectedHeadRevision: number | null; publicationIntentRef: string; intentValid: boolean; requiresConfirmation: boolean;
  executionRef: string | null; submission: "prepared" | "unknown" | "submitted"; cancelRequested: boolean;
  reportRef: string | null; consumption: "pending" | "accepted" | "quarantined"; ack: "pending" | "ready" | "acked";
  activatedRevision: number | null; reason: string | null;
}
export interface DeliveryLedger { entries: DeliveryEntry[]; activeHead: { packageId: string; revision: number } | null }
export interface TerminalDelivery {
  reportRef: string; executionRef: string; targetRef: string; status: "completed" | "failed" | "blocked" | "cancelled";
  sealed: boolean; publicationIntentRef: string; candidate: ReadingPackage | null; userConfirmed: boolean; correction: CorrectionCandidate | null;
}
export interface DeliveryDecision { ledger: DeliveryLedger; activated: boolean; duplicate: boolean; reason: string | null }
