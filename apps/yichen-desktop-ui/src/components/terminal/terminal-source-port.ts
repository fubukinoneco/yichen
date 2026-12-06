import type { YichenDiagnosticRecord } from "../../../../../.tmp/yichen-contracts/index.js";
import { readRecentYichenDiagnostics } from "../../diagnostics/yichen-diagnostics.js";
import {
  type LlmWorkbenchTaskListResult,
  type LlmWorkbenchTaskSummary,
  terminalRuntime,
} from "../../platform/terminal-runtime.js";

export const TERMINAL_SOURCE_IDS = [
  "llm_workbench",
  "yichen_architecture",
  "beichen_hub",
] as const;

export type TerminalSourceId = (typeof TERMINAL_SOURCE_IDS)[number];

export type TerminalSourcePort = Readonly<{
  read: (signal: AbortSignal) => Promise<ReadonlyArray<string>>;
}>;

export type TerminalSourceRegistry = Readonly<
  Record<TerminalSourceId, TerminalSourcePort>
>;

const timeFormatter = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});

export function createDefaultTerminalSources(): TerminalSourceRegistry {
  return {
    llm_workbench: {
      async read(signal) {
        ensureActive(signal);
        const result = await terminalRuntime.llmWorkbenchTasks({
          limit: 50,
          cursor: null,
        });
        ensureActive(signal);
        return formatLlmWorkbenchLines(result);
      },
    },
    yichen_architecture: {
      async read(signal) {
        ensureActive(signal);
        const records = await readRecentYichenDiagnostics(100);
        ensureActive(signal);
        return formatYichenDiagnosticLines(records);
      },
    },
    beichen_hub: {
      async read(signal) {
        ensureActive(signal);
        const snapshot = await terminalRuntime.beichenSnapshot();
        ensureActive(signal);
        return snapshot.lines.length === 0
          ? ["[--:--:--] beichen.terminal.empty"]
          : snapshot.lines;
      },
    },
  };
}

export function formatLlmWorkbenchLines(
  result: LlmWorkbenchTaskListResult,
): ReadonlyArray<string> {
  if (result.tasks.length === 0) {
    return ["[--:--:--] llm.task.empty"];
  }
  return result.tasks
    .map(formatTaskEntry)
    .sort(
      (left, right) =>
        left.at - right.at || left.order.localeCompare(right.order),
    )
    .slice(-160)
    .map((entry) => entry.line);
}

function formatTaskEntry(
  task: LlmWorkbenchTaskSummary,
): Readonly<{ at: number; order: string; line: string }> {
  const at = unixMilliseconds(task.updated_at_unix_ms);
  const state = task.terminal_disposition ?? task.phase ?? task.lifecycle_state;
  const error = task.errors[0]?.code;
  return {
    at,
    order: task.execution_ref,
    line: `[${formatTime(at)}] task ${task.execution_ref} state=${state} title=${task.display.display_title}${error === undefined ? "" : ` error=${error}`}`,
  };
}

function formatYichenDiagnosticLines(
  records: ReadonlyArray<YichenDiagnosticRecord>,
): ReadonlyArray<string> {
  if (records.length === 0) {
    return ["[--:--:--] yichen.diagnostics.empty"];
  }
  return [...records]
    .sort(
      (left, right) =>
        left.recorded_at_unix_ms - right.recorded_at_unix_ms ||
        left.sequence - right.sequence,
    )
    .slice(-100)
    .map((record) => {
      const owner = record.component_id ?? record.instance_id;
      const ownerField = owner === null ? "" : ` owner=${owner}`;
      const cause =
        record.cause_code === null ? "" : ` cause=${record.cause_code}`;
      return `[${formatTime(record.recorded_at_unix_ms)}] ${record.severity} ${record.code} subsystem=${record.subsystem} operation=${record.operation} result=${record.result}${ownerField}${cause}`;
    });
}

function unixMilliseconds(value: number | bigint): number {
  return typeof value === "bigint" ? Number(value) : value;
}

function formatTime(unixMs: number | bigint): string {
  const millis = unixMilliseconds(unixMs);
  if (!Number.isFinite(millis) || millis <= 0 || millis > 8.64e15) {
    return "--:--:--";
  }
  return timeFormatter.format(new Date(millis));
}

function ensureActive(signal: AbortSignal): void {
  if (!signal.aborted) return;
  throw new Error("terminal.source_aborted");
}
