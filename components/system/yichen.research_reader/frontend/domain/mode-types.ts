export interface ReportedMetric {
  name: string;
  unit: string | null;
  results: { label: string; value: string }[];
  uncertainty: string | null;
}

export type AcademicDetail =
  | { mode: "academic"; category: "question"; analysis: { priorGap: string; claimedContribution: string; actualEvidenceIds: string[]; noveltyCaveat: string | null } }
  | { mode: "academic"; category: "method"; analysis: { inputs: string[]; outputs: string[]; steps: string[]; complexityClaims: string[] } }
  | { mode: "academic"; category: "experiment"; analysis: { dataset: string; split: string | null; sampleSize: number | null; baselines: string[]; metrics: ReportedMetric[]; fairnessConditions: string[] } }
  | { mode: "academic"; category: "source_object"; analysis: { sourceObjectRef: string; objectKind: "figure" | "table" | "formula"; variables: { symbol: string; meaning: string; unit: string | null }[]; axes: { label: string; unit: string | null }[]; readingSteps: string[]; supportsClaimIds: string[] } }
  | { mode: "academic"; category: "limitation"; analysis: { affectedClaimIds: string[]; validity: "internal" | "external" | "both" | "unspecified"; missingEvidence: string[]; origin: "source" | "analyst" } }
  | { mode: "academic"; category: "cross_check"; analysis: { earlierRef: string; laterRef: string; agreement: "agreement" | "tension" | "unresolved"; explanation: string } };

export type TextbookDetail =
  | { mode: "textbook"; category: "reader_support"; analysis: { profileRef: string; assumedKnowledge: string[]; languageLoad: string; mathLoad: string; supportNeeds: string[] } }
  | { mode: "textbook"; category: "objective"; analysis: { objectiveId: string; unitId: string; prerequisiteIds: string[]; observableTask: string } }
  | { mode: "textbook"; category: "misconception"; analysis: { typicalWrongIdea: string; whyPlausible: string; correctiveExplanationRef: string } }
  | { mode: "textbook"; category: "sequence"; analysis: { intuitionRef: string; exampleRef: string; guidedPracticeRef: string; independentPracticeRef: string; transferRef: string } }
  | { mode: "textbook"; category: "analogy"; analysis: { analogyRef: string; validCorrespondence: string[]; breakdownBoundary: string; transferQuestionRef: string } }
  | { mode: "textbook"; category: "route"; analysis: { routeId: string; targetDurationMinutes: number | null; requiredUnitIds: string[]; optionalUnitIds: string[]; reviewUnitIds: string[] } };

export type NovelDetail =
  | { mode: "novel"; category: "character"; analysis: { characterId: string; aliases: string[]; traitsAsStated: { statement: string; evidenceIds: string[] }[]; traitsAsInferred: { statement: string; evidenceIds: string[] }[] } }
  | { mode: "novel"; category: "event"; analysis: { eventId: string; participantIds: string[]; sourceSpanRefs: string[]; causesOrPossibleCauses: { eventId: string; certainty: "stated" | "possible"; evidenceIds: string[] }[] } }
  | { mode: "novel"; category: "perspective"; analysis: { characterId: string; eventOrFactId: string; knownSinceRef: string; narratorRef: string | null } }
  | { mode: "novel"; category: "clue" | "theme"; analysis: { firstSeenRef: string; possibleInterpretations: string[]; resolutionRef: string | null; themeIds: string[] } }
  | { mode: "novel"; category: "route"; analysis: { canonicalEventIds: string[]; sceneMapping: { eventId: string; sceneId: string }[] } }
  | { mode: "novel"; category: "adaptation"; analysis: { divergenceEventId: string; assumptions: string[]; alternativeEventIds: string[]; endingSceneId: string; canonicalDifference: string } };

export type ModeSpecificDetail = AcademicDetail | TextbookDetail | NovelDetail;
