import type { PrivateToolModuleReadonlyWorkerContext } from "../../../../apps/yichen-desktop-ui/src/platform/private-tool-worker-contract.js";
import type { PrivateToolDomainOutcome } from "../../../../apps/yichen-desktop-ui/src/tools/standard-tools/private-tool-result-adapter.js";
import type { PrivateToolJson } from "../../../../apps/yichen-desktop-ui/src/platform/private-tool-host-runtime.js";

type Context = PrivateToolModuleReadonlyWorkerContext;
const record = (value: PrivateToolJson): value is { [key: string]: PrivateToolJson } =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const argumentsOf = (context: Context, names: readonly string[]) => {
  const value = context.arguments;
  return record(value) && Object.keys(value).length === names.length &&
    names.every(name => Object.hasOwn(value, name)) ? value : null;
};
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
const invalid = (): PrivateToolDomainOutcome => ({
  status: "failed", disposition: "validation_failed", retryable: false, retry_after_unix_ms: null,
  result: null, error: { code: "modstore.review.invalid_arguments", message: "Invalid review input arguments.", retryable: false, details: {}, cause_ref: null },
});
const result = (value: PrivateToolJson): PrivateToolDomainOutcome => ({
  status: "succeeded", disposition: "applied", retryable: false, retry_after_unix_ms: null, result: value, error: null,
});
const unavailableHandbook = (): PrivateToolDomainOutcome => ({
  status: "failed", disposition: "unavailable", retryable: false, retry_after_unix_ms: null,
  result: null, error: { code: "modstore.review.handbook_binding_unavailable", message: "The original review has no single supported handbook binding.", retryable: false, details: {}, cause_ref: null },
});
const page = (value: ReturnType<typeof argumentsOf>, maximum: number) => value !== null &&
  natural(value.offset) && natural(value.limit) && value.limit > 0 && value.limit <= maximum
  ? { offset: value.offset, limit: value.limit } : null;

export async function describeReviewSubject(context: Context): Promise<PrivateToolDomainOutcome> {
  if (argumentsOf(context, []) === null) return invalid();
  return result(await context.describeInput("review.package"));
}

export async function listReviewMembers(context: Context): Promise<PrivateToolDomainOutcome> {
  const input = page(argumentsOf(context, ["offset", "limit"]), 100);
  if (input === null) return invalid();
  return result(await context.listInput("review.package", input));
}

export async function readReviewMemberPage(context: Context): Promise<PrivateToolDomainOutcome> {
  const value = argumentsOf(context, ["path", "offset", "limit"]);
  const input = page(value, 8192);
  if (input === null || value === null || typeof value.path !== "string" || value.path.length < 1 ||
    value.path.length > 1024 || /[\\\x00-\x1f\x7f-\x9f]/u.test(value.path)) return invalid();
  return result(await context.readInputTextPage("review.package", { entry_ref: value.path, ...input }));
}

export async function readReviewHandbookPage(context: Context): Promise<PrivateToolDomainOutcome> {
  const input = page(argumentsOf(context, ["offset", "limit"]), 8192);
  if (input === null) return invalid();
  const handbooks = context.resources.filter(({ resource_ref }) =>
    resource_ref === "review.handbook" || resource_ref.startsWith("review.handbook."));
  if (handbooks.length !== 1) return unavailableHandbook();
  const resource = handbooks[0]?.resource_ref;
  let entry: string;
  switch (resource) {
    case "review.handbook": entry = "handbooks/component_install.md"; break;
    case "review.handbook.conversation_plugin": entry = "handbooks/conversation_plugin_install.md"; break;
    case "review.handbook.beichen_capability_protocol": entry = "handbooks/beichen_capability_protocol_install.md"; break;
    default: return unavailableHandbook();
  }
  return result(await context.readInputTextPage(resource, { entry_ref: entry, ...input }));
}
