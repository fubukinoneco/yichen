import type {
  PresentationSettings,
  ReaderPage,
  ReadingMode,
  ReadingPackage,
  ReadingSession,
} from "../domain/types.js";
import type { GenerateSpec } from "../task-draft.js";
import type { AnswerPresentation, QuestionOptions, QuestionRecord } from "../question-state.js";
export type { GenerateSpec } from "../task-draft.js";
export type { QuestionRecord } from "../question-state.js";
import type { PreparedReadingSource } from "../source-reader.js";
import type { DocumentReaderTaskSnapshot } from "../../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/document-reader.js";
import type { ReaderTaskHistoryReference, ReaderTaskOwnerState } from "../task-owner-state.js";
import type { ReaderTaskHistoryPage } from "../task-history.js";
import type { ReaderCorrectionConfirmation } from "../question-correction-reference.js";

export type ReaderViewAction =
  | { type: "advance" }
  | { type: "choose"; choiceId: string }
  | { type: "start_unit"; unitId: string }
  | { type: "rewind"; sceneId: string }
  | { type: "slide"; slideId: string }
  | { type: "slide_step"; direction: 1 | -1 }
  | { type: "answer"; checkpointId: string; optionId: string }
  | { type: "skip_checkpoint"; checkpointId: string }
  | { type: "settings"; patch: Partial<PresentationSettings> }
  | { type: "bookmark"; label: string }
  | { type: "restore_bookmark"; bookmarkId: string }
  | { type: "reveal"; boundary: number };

export interface ResearchReaderViewProps {
  ordinaryChat?: { chat: import("../reading-chat.js").ReadingChat; onAsk(text: string): Promise<void> };
  package: ReadingPackage;
  session: ReadingSession;
  page: ReaderPage;
  busy: boolean;
  error: string | null;
  availability: { generation: boolean; questions: boolean; reason: string | null };
  questions: readonly QuestionRecord[];
  questionDraft: string;
  questionOptions: QuestionOptions;
  answerPresentation: AnswerPresentation | null;
  selectedQuestionId: string | null;
  taskDraft: GenerateSpec;
  selectedEvidence: string | null;
  preparedSource: PreparedReadingSource | null;
  sourceProgress: DocumentReaderTaskSnapshot | null;
  storageState: "saved" | "pending" | "failed";
  lastExportPath: string | null;
  taskHistory?: { owner: ReaderTaskOwnerState; load(reference?: ReaderTaskHistoryReference | null): Promise<ReaderTaskHistoryPage | null>; archive(): Promise<number>;
    exportCorrection?(reference: ReaderTaskHistoryReference, requestRef: string): Promise<void> };
  onLoadCorrection?(id: string): Promise<void>;
  onExportCorrection?(id: string): Promise<void>;
  onAdoptCorrection?(id: string, confirmation: ReaderCorrectionConfirmation): Promise<void>;
  onQuestionDraft(text: string): void;
  onQuestionOptions(options: QuestionOptions): void;
  onSelectQuestion(id: string): void;
  onAnswerPresentation(id: string, kind: AnswerPresentation["kind"]): void;
  onAnswerAction(action: ReaderViewAction): void;
  onTaskDraft(draft: GenerateSpec): void;
  onSelectEvidence(id: string | null): void;
  onPrepareSource(): Promise<void>;
  onCancelSource(): void;
  onClearSource(): void;
  onRetrySave(): Promise<void>;
  onNavigate(page: ReaderPage): void;
  onAction(action: ReaderViewAction): void;
  onImport(): Promise<void>;
  onExport(): Promise<void>;
  onExportCourseware?(): Promise<void>;
  onGenerate(spec: GenerateSpec): Promise<void>;
  onAsk(text: string): Promise<void>;
  onDemo(mode: ReadingMode): void;
}
