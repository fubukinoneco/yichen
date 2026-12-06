import type { InteractiveTranscript } from "./interactive-transcript.js";
import type { InteractivePlan } from "./interactive-plan.js";
import type { InteractiveContextMetrics } from "./interactive-context-metrics.js";

export type InteractiveInspectorProjection = Pick<InteractiveTranscript, "turns" | "usage" | "timing" | "toolNames" | "context" | "inspectorIncomplete"> & Readonly<{
  coverage: "loading" | "current" | "partial" | "unavailable";
  contextMetrics?: InteractiveContextMetrics;
  requestDurations?: InteractiveTranscript["requestDurations"];
  compact?: Readonly<{ allowed: boolean; invoke: () => void }>;
  plan?: InteractivePlan;
  openRecord: (key: string) => boolean;
}>;
