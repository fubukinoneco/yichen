import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type ScheduleTiming =
  | Readonly<{ kind: "once"; at_unix_ms: number }>
  | Readonly<{ kind: "interval"; start_unix_ms: number; interval_seconds: number }>
  | (Readonly<{ kind: "calendar"; timezone: string; local_time: string }> & (
      | Readonly<{ frequency: "daily" }>
      | Readonly<{ frequency: "weekly"; weekdays: readonly number[] }>
      | Readonly<{ frequency: "monthly"; day: number }>
      | Readonly<{ frequency: "yearly"; day: number; month: number }>
    ));
export type OwnerKey = Readonly<{ subject_id: string; workspace_id: string }>;
export type ExistingConversationTarget = Readonly<{
  kind: "existing_conversation"; project_id: string; conversation_id: string;
}>;
export type NewConversationTarget = Readonly<{ kind: "new_conversation"; project_id: string | null }>;
export type ScheduleTarget = ExistingConversationTarget | NewConversationTarget;
export type ScheduleDefinition = Readonly<{
  title: string;
  prompt: string;
  target: ScheduleTarget;
  model_option_ref: string | null;
  timing: ScheduleTiming;
  missed_policy: "skip" | "latest";
  enabled: boolean;
}>;
// These fields have defaults in the supplied Python models. Preserve omission
// in requests rather than choosing defaults or interpreting timing locally.
export type ScheduleDefinitionInput = Omit<ScheduleDefinition,
  "target" | "model_option_ref" | "missed_policy" | "enabled"> & Readonly<{
    target: ExistingConversationTarget | Readonly<{ kind: "new_conversation"; project_id?: string | null }>;
    model_option_ref?: string | null;
    missed_policy?: "skip" | "latest";
    enabled?: boolean;
  }>;
const SCHEDULE_STATES = ["scheduled", "paused", "waiting_for_occurrence", "no_next_run"] as const;
const OCCURRENCE_OUTCOMES = ["claimed", "accepted", "unknown", "rejected", "completed", "failed", "cancelled", "missed"] as const;
const OCCURRENCE_IDS = ["project_id", "conversation_id", "request_id", "mutation_id", "turn_id", "turn_epoch"] as const;
export type SchedulePlanState = typeof SCHEDULE_STATES[number];
export type ScheduleOccurrence = Readonly<{
  occurrence_id: string;
  schedule_revision: number;
  due_unix_ms: number;
  updated_at_unix_ms: number;
  outcome: typeof OCCURRENCE_OUTCOMES[number];
  receipt: Readonly<Partial<Record<typeof OCCURRENCE_IDS[number] | "code", string>>>;
}>;
export type ScheduleRecord = Readonly<{
  schedule_id: string;
  owner: OwnerKey;
  revision: number;
  definition: ScheduleDefinition;
  next_due_unix_ms: number | null;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
  state?: SchedulePlanState;
  latest_occurrence?: ScheduleOccurrence | null;
}>;
export type MutationResult = Readonly<{
  schedule_id: string;
  revision: number;
  changed: boolean;
  removed: boolean;
  next_due_unix_ms: number | null;
}>;
export type ScheduleCreateRequest = Readonly<{ operation_id: string; definition: ScheduleDefinitionInput }>;
type MutationBase = Readonly<{ operation_id: string; schedule_id: string; expected_revision: number }>;
export type ScheduleUpdateRequest = MutationBase & Readonly<{ definition: ScheduleDefinitionInput }>;
export type ScheduleSetEnabledRequest = MutationBase & Readonly<{ enabled: boolean }>;
export type ScheduleRemoveRequest = MutationBase;
export const SCHEDULE_CAPACITY_WARNING = "conversation.framework.schedule_capacity";
type ScheduleDirectory = Readonly<{
  schedules: readonly ScheduleRecord[];
  warning: typeof SCHEDULE_CAPACITY_WARNING | null;
}>;
export type InteractiveScheduleRuntime = Readonly<{
  list: () => Promise<readonly ScheduleRecord[]>;
  directory?: () => Promise<ScheduleDirectory>;
  get: (scheduleId: string) => Promise<ScheduleRecord>;
  create: (request: ScheduleCreateRequest) => Promise<MutationResult>;
  update: (request: ScheduleUpdateRequest) => Promise<MutationResult>;
  setEnabled: (request: ScheduleSetEnabledRequest) => Promise<MutationResult>;
  remove: (request: ScheduleRemoveRequest) => Promise<MutationResult>;
}>;
type Invoke = <Request>(name: string, operation: string, request: Request) => Promise<unknown>;
type Failure = () => never;
type MutationAction = "create" | "update" | "set_enabled" | "remove";
type MutationRequest = ScheduleCreateRequest | ScheduleUpdateRequest | ScheduleSetEnabledRequest | ScheduleRemoveRequest;

const MAX_UNIX_MS = 253402300799999;
const has = (value: Record<string, unknown>, key: string): boolean => Object.prototype.hasOwnProperty.call(value, key);
function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function fields(value: unknown, required: readonly string[], optional: readonly string[] = []): value is Record<string, unknown> {
  return object(value) && required.every((key) => has(value, key)) &&
    Object.keys(value).every((key) => required.includes(key) || optional.includes(key));
}
function integer(value: unknown, minimum: number, maximum = Number.MAX_SAFE_INTEGER): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= minimum && value <= maximum;
}
const id = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{32}$/u.test(value);
const unixMs = (value: unknown): value is number => integer(value, 0, MAX_UNIX_MS);
const nullableUnixMs = (value: unknown): value is number | null => value === null || unixMs(value);
function invalidResponse(): never {
  throw new DesktopRuntimeError("conversation.framework.schedule_response_unconfirmed", "");
}
function invalidRequest(): never {
  throw new DesktopRuntimeError("conversation.framework.schedule_request_invalid", "");
}
function unicode(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const unit = value.charCodeAt(index);
    if (unit >= 0xd800 && unit <= 0xdbff) {
      const next = value.charCodeAt(index + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false;
      index += 1;
    } else if (unit >= 0xdc00 && unit <= 0xdfff) return false;
  }
  return true;
}
// Python str.isspace()/str.strip() whitespace, including U+001C..U+001F.
const blank = /^[\u0009-\u000d\u001c-\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$/u;
function text(value: unknown, maximum = Number.MAX_SAFE_INTEGER, maximumBytes = Number.MAX_SAFE_INTEGER): value is string {
  return typeof value === "string" && !blank.test(value) && !value.includes("\0") && unicode(value) &&
    Array.from(value).length <= maximum && new TextEncoder().encode(value).length <= maximumBytes;
}
const ownerForbidden = /[\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]/u;
function ownerIdentity(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && Array.from(value).length <= 128 && !ownerForbidden.test(value);
}
function zone(value: unknown): value is string {
  // The host's pinned timezone database is authoritative, not browser ICU.
  return typeof value === "string" && value.length > 0 && !value.includes("\0");
}
function readTiming(value: unknown, fail: Failure): ScheduleTiming {
  if (!object(value)) return fail();
  if (value.kind === "once") {
    if (!fields(value, ["kind", "at_unix_ms"]) || !unixMs(value.at_unix_ms)) return fail();
    return { kind: "once", at_unix_ms: value.at_unix_ms };
  }
  if (value.kind === "interval") {
    if (!fields(value, ["kind", "start_unix_ms", "interval_seconds"]) ||
        !unixMs(value.start_unix_ms) || !integer(value.interval_seconds, 60)) return fail();
    return { kind: "interval", start_unix_ms: value.start_unix_ms, interval_seconds: value.interval_seconds };
  }
  if (value.kind !== "calendar" || !zone(value.timezone) || typeof value.local_time !== "string" ||
      !/^(?:[01][0-9]|2[0-3]):[0-5][0-9]$/u.test(value.local_time)) return fail();
  const base = { kind: "calendar" as const, timezone: value.timezone, local_time: value.local_time };
  const keys = ["kind", "timezone", "local_time", "frequency"];
  switch (value.frequency) {
    case "daily":
      if (!fields(value, keys)) return fail();
      return { ...base, frequency: "daily" };
    case "weekly": {
      if (!fields(value, [...keys, "weekdays"]) || !Array.isArray(value.weekdays) ||
          value.weekdays.length < 1 || value.weekdays.length > 7) return fail();
      const weekdays = value.weekdays.map((day: unknown) => {
        if (!integer(day, 0, 6)) return fail();
        return day;
      });
      if (new Set(weekdays).size !== weekdays.length) return fail();
      return { ...base, frequency: "weekly", weekdays };
    }
    case "monthly":
      if (!fields(value, [...keys, "day"]) || !integer(value.day, 1, 31)) return fail();
      return { ...base, frequency: "monthly", day: value.day };
    case "yearly": {
      if (!fields(value, [...keys, "day", "month"]) || !integer(value.day, 1, 31) || !integer(value.month, 1, 12)) return fail();
      // Match date(2000, month, day): selector validation, not due-time math.
      const monthLengths = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
      if (value.day > (monthLengths[value.month - 1] ?? 0)) return fail();
      return { ...base, frequency: "yearly", day: value.day, month: value.month };
    }
    default:
      return fail();
  }
}
function readTarget(value: unknown, complete: boolean, fail: Failure): ScheduleDefinitionInput["target"] {
  if (!object(value)) return fail();
  if (value.kind === "existing_conversation") {
    if (!fields(value, ["kind", "project_id", "conversation_id"]) || !id(value.project_id) || !id(value.conversation_id)) return fail();
    return { kind: "existing_conversation", project_id: value.project_id, conversation_id: value.conversation_id };
  }
  if (value.kind !== "new_conversation" ||
      !fields(value, complete ? ["kind", "project_id"] : ["kind"], complete ? [] : ["project_id"])) return fail();
  if (!has(value, "project_id")) return { kind: "new_conversation" };
  if (!(value.project_id === null || id(value.project_id))) return fail();
  return { kind: "new_conversation", project_id: value.project_id };
}
function readDefinition(value: unknown, complete: boolean, fail: Failure): ScheduleDefinitionInput {
  const required = ["title", "prompt", "target", "timing"];
  const optional = ["model_option_ref", "missed_policy", "enabled"];
  if (!fields(value, complete ? [...required, ...optional] : required, complete ? [] : optional) ||
      !text(value.title, 128) || !text(value.prompt, Number.MAX_SAFE_INTEGER, 24576)) return fail();
  const model = value.model_option_ref;
  const missed = value.missed_policy;
  const enabled = value.enabled;
  if (has(value, "model_option_ref") && !(model === null || text(model, 256))) return fail();
  if (has(value, "missed_policy") && missed !== "skip" && missed !== "latest") return fail();
  if (has(value, "enabled") && typeof enabled !== "boolean") return fail();
  return {
    title: value.title,
    prompt: value.prompt,
    target: readTarget(value.target, complete, fail),
    timing: readTiming(value.timing, fail),
    ...(has(value, "model_option_ref") ? { model_option_ref: model as string | null } : {}),
    ...(has(value, "missed_policy") ? { missed_policy: missed as "skip" | "latest" } : {}),
    ...(has(value, "enabled") ? { enabled: enabled as boolean } : {}),
  };
}
function enumValue<const T extends string>(values: readonly T[], value: unknown): value is T {
  return typeof value === "string" && (values as readonly string[]).includes(value);
}
function readOccurrence(value: unknown, revision: number): ScheduleOccurrence | null {
  if (value === null) return null;
  if (!fields(value, ["occurrence_id", "schedule_revision", "due_unix_ms", "updated_at_unix_ms", "outcome", "receipt"]) ||
      !id(value.occurrence_id) || !integer(value.schedule_revision, 1, revision) ||
      !unixMs(value.due_unix_ms) || !unixMs(value.updated_at_unix_ms) || value.updated_at_unix_ms < value.due_unix_ms ||
      !enumValue(OCCURRENCE_OUTCOMES, value.outcome) || !fields(value.receipt, [], [...OCCURRENCE_IDS, "code"])) return invalidResponse();
  const receipt: Partial<Record<typeof OCCURRENCE_IDS[number] | "code", string>> = {};
  for (const name of OCCURRENCE_IDS) {
    if (!has(value.receipt, name)) continue;
    const reference = value.receipt[name];
    if (!id(reference)) return invalidResponse();
    receipt[name] = reference;
  }
  if (has(value.receipt, "code")) {
    const code = value.receipt.code;
    if (typeof code !== "string" || !/^[a-z][a-z0-9_.-]{0,127}$/u.test(code)) return invalidResponse();
    receipt.code = code;
  }
  return { occurrence_id: value.occurrence_id, schedule_revision: value.schedule_revision,
    due_unix_ms: value.due_unix_ms, updated_at_unix_ms: value.updated_at_unix_ms, outcome: value.outcome, receipt };
}
function readRecord(value: unknown): ScheduleRecord {
  if (!fields(value, ["schedule_id", "owner", "revision", "definition", "next_due_unix_ms", "created_at_unix_ms", "updated_at_unix_ms"],
      ["state", "latest_occurrence"]) ||
      !id(value.schedule_id) || !integer(value.revision, 1) || !nullableUnixMs(value.next_due_unix_ms) ||
      !unixMs(value.created_at_unix_ms) || !unixMs(value.updated_at_unix_ms) || value.updated_at_unix_ms < value.created_at_unix_ms) return invalidResponse();
  const owner = value.owner;
  if (!fields(owner, ["subject_id", "workspace_id"]) || !ownerIdentity(owner.subject_id) || !ownerIdentity(owner.workspace_id)) return invalidResponse();
  const state = value.state;
  if (has(value, "state") && !enumValue(SCHEDULE_STATES, state)) return invalidResponse();
  return {
    schedule_id: value.schedule_id,
    owner: { subject_id: owner.subject_id, workspace_id: owner.workspace_id },
    revision: value.revision,
    // complete=true requires all model-dump fields, including the new target's project_id.
    definition: readDefinition(value.definition, true, invalidResponse) as ScheduleDefinition,
    next_due_unix_ms: value.next_due_unix_ms,
    created_at_unix_ms: value.created_at_unix_ms,
    updated_at_unix_ms: value.updated_at_unix_ms,
    ...(state === undefined ? {} : { state: state as SchedulePlanState }),
    ...(has(value, "latest_occurrence") ? { latest_occurrence: readOccurrence(value.latest_occurrence, value.revision) } : {}),
  };
}
function readMutation(value: unknown, action: MutationAction, request: MutationRequest): MutationResult {
  if (!fields(value, ["result"])) return invalidResponse();
  const result = value.result;
  if (!fields(result, ["schedule_id", "revision", "changed", "removed", "next_due_unix_ms"]) ||
      !id(result.schedule_id) || !integer(result.revision, 1) || typeof result.changed !== "boolean" ||
      typeof result.removed !== "boolean" || !nullableUnixMs(result.next_due_unix_ms)) return invalidResponse();
  if (action === "create") {
    if (result.revision !== 1 || !result.changed || result.removed) return invalidResponse();
  } else {
    if (!("expected_revision" in request) || result.schedule_id !== request.schedule_id ||
        result.revision !== request.expected_revision + (result.changed ? 1 : 0)) return invalidResponse();
    if (action === "remove") {
      if (!result.changed || !result.removed || result.next_due_unix_ms !== null) return invalidResponse();
    } else if (result.removed) return invalidResponse();
  }
  return { schedule_id: result.schedule_id, revision: result.revision, changed: result.changed,
    removed: result.removed, next_due_unix_ms: result.next_due_unix_ms };
}
function operationId(value: unknown): string {
  // operation_key's string constraints were not supplied. Native validates them;
  // never manufacture, replace, or automatically retry an operation identifier.
  if (typeof value !== "string") return invalidRequest();
  return value;
}
function mutationBase(request: MutationBase): MutationBase {
  if (!id(request.schedule_id) || !integer(request.expected_revision, 1)) return invalidRequest();
  return { operation_id: operationId(request.operation_id), schedule_id: request.schedule_id, expected_revision: request.expected_revision };
}
export function createInteractiveScheduleRuntime(invoke: Invoke): InteractiveScheduleRuntime {
  const mutate = async (action: MutationAction, payload: MutationRequest): Promise<MutationResult> => {
    const value = await invoke(`conversation_framework_schedule_${action}`, `conversation.framework.schedule.${action}`, payload);
    // A replay is the original receipt. Do not compare it to a cached/current row,
    // recompute due times, or infer that another execution occurred.
    return readMutation(value, action, payload);
  };
  const directory = async (): Promise<ScheduleDirectory> => {
    const value = await invoke("conversation_framework_schedule_list", "conversation.framework.schedule.list", {});
    if (!fields(value, ["schedules"], ["warning_code"]) || !Array.isArray(value.schedules) || value.schedules.length > 128 ||
      (has(value, "warning_code") && value.warning_code !== SCHEDULE_CAPACITY_WARNING)) return invalidResponse();
    const schedules = value.schedules.map(readRecord);
    for (let index = 1; index < schedules.length; index += 1) {
      const previous = schedules[index - 1];
      const current = schedules[index];
      if (!previous || !current || previous.schedule_id >= current.schedule_id) return invalidResponse();
    }
    return { schedules, warning: value.warning_code === SCHEDULE_CAPACITY_WARNING ? SCHEDULE_CAPACITY_WARNING : null };
  };
  return {
    list: async () => (await directory()).schedules,
    directory,
    get: async (scheduleId) => {
      if (!id(scheduleId)) return invalidRequest();
      const value = await invoke("conversation_framework_schedule_get", "conversation.framework.schedule.get", { schedule_id: scheduleId });
      if (!fields(value, ["schedule"])) return invalidResponse();
      const schedule = readRecord(value.schedule);
      if (schedule.schedule_id !== scheduleId) return invalidResponse();
      return schedule;
    },
    create: async (request) => mutate("create", {
      operation_id: operationId(request.operation_id), definition: readDefinition(request.definition, false, invalidRequest),
    }),
    update: async (request) => mutate("update", {
      ...mutationBase(request), definition: readDefinition(request.definition, false, invalidRequest),
    }),
    setEnabled: async (request) => {
      if (typeof request.enabled !== "boolean") return invalidRequest();
      return mutate("set_enabled", { ...mutationBase(request), enabled: request.enabled });
    },
    remove: async (request) => mutate("remove", mutationBase(request)),
  };
}
export const interactiveScheduleRuntime = createInteractiveScheduleRuntime(invokeDesktopCommand);
