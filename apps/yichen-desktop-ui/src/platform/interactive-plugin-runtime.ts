import { DesktopRuntimeError } from "./ipc-client.js";
import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";

export const INTERACTIVE_PLUGIN_SELECTION_LIMIT = 4;
export const INSPIRATION_PLUGIN_ID = "yichen.inspiration_workbench";
export const OFFICIAL_CLI_PLUGIN_ID = "yichen.official_cli_agents";
type PendingOwner = "not_declared" | "owner_required";
type McpOwner = PendingOwner | "approved" | "unavailable";
type PluginEffectiveState = "available" | "disabled" | "blocked" | "failed";
type PluginEffective = Readonly<{ effective_state: PluginEffectiveState; effective_reason: string | null }>;
export type InteractivePluginDependencyDeclaration = Readonly<{
  dependency_id: string; kind: "plugin" | "component" | "tool_group" | "mcp" | "skill" | "channel";
  ref_id: string; version: string | null; resource_sha256?: string;
}>;
export type InteractivePluginPageContribution = Readonly<{
  page_id: string; slot: "plugin_settings" | "external_channel_control" | "workbench_plugin"; name: string;
  required_features: readonly string[]; dependency_ids: readonly string[];
  presentation_kind: "declarative" | "component" | "legacy_html";
  component_id?: string;
  effective_state: PluginEffectiveState; effective_reason: string | null;
}>;
type PluginExtensionMetadata = Readonly<{
  extension_api_version?: 1; data_schema_version?: number; compatible_host_versions?: readonly string[];
  requested_features?: readonly string[]; dependencies?: readonly InteractivePluginDependencyDeclaration[];
  pages?: readonly InteractivePluginPageContribution[];
  effective_state?: PluginEffectiveState; effective_reason?: string | null;
  lifecycle?: readonly InteractivePluginLifecycle[];
}>;
type InteractivePluginLifecycle = Readonly<{ hook_id: string }> & (
  | Readonly<{ phase: "before_tool"; action: "deny"; descriptor_ref: string }>
  | Readonly<{ phase: "after_tool"; descriptor_ref: string | null; outcome: "succeeded" | "failed" | null; label: string }>
  | Readonly<{ phase: "after_turn"; outcome: "completed" | "failed" | "interrupted" | null; label: string }>
);
export type InteractivePlugin = Readonly<{
  plugin_id: string; version: string; package_digest: string; display_name: string; description: string;
  enabled: boolean; has_page: boolean; has_interactive_page: boolean; skill_count: number; conversation_contribution_count: number;
  tool_package_count: number; mcp_count: number; tool_packages_state: PendingOwner; mcp_state: McpOwner;
  install_source?: "unknown" | "local_directory" | "reviewed_archive" | "built_in";
}> & PluginExtensionMetadata;
export function isOfficialCliPlugin(plugin: InteractivePlugin): boolean {
  return plugin.plugin_id === OFFICIAL_CLI_PLUGIN_ID && plugin.install_source === "built_in";
}
export type InteractivePluginCatalog = Readonly<{
  revision: number; can_manage: boolean; can_create_generic?: boolean; cleanup_pending: boolean; plugins: readonly InteractivePlugin[];
}>;
export type InteractivePluginPreview = Readonly<{ request_id: string; revision: number }> & (
  | Readonly<{ status: "selected"; preview_id: string; plugin: InteractivePlugin }>
  | Readonly<{ status: "cancelled"; preview_id: null; plugin: null }>
);
export type InteractivePluginSelection = Readonly<{ revision: number; plugin_ids: readonly string[] }>;
const pluginFieldKinds = ["text", "textarea", "number", "checkbox", "select"] as const;
export type InteractivePluginField = Readonly<{
  id: string; label: string; kind: typeof pluginFieldKinds[number]; required: boolean;
  options: readonly Readonly<{ value: string; label: string }>[];
}>;
export type InteractivePluginCollection = Readonly<{
  id: string; title: string; item_label: string; fields: readonly InteractivePluginField[];
}>;
export type InteractivePluginPageSpec = Readonly<{
  schema_id: "yichen.llm_workbench.plugin-page.v1"; title: string; description: string;
  collections: readonly InteractivePluginCollection[]; allow_conversation_context: boolean;
}>;
export type InteractivePluginValue = string | number | boolean;
export type InteractivePluginValues = Readonly<Record<string, InteractivePluginValue>>;
export type InteractivePluginRecord = Readonly<{ record_id: string; collection_id: string; values: InteractivePluginValues }>;
type InteractivePluginData = Readonly<{ instance_id: string; page_id?: string; revision: number; records: readonly InteractivePluginRecord[] }>;
export type InteractivePluginInstance = InteractivePluginData & Readonly<{
  plugin_id: string; package_digest: string; page: InteractivePluginPageSpec;
}>;
export type InteractivePluginChange =
  | Readonly<{ kind: "create"; collection_id: string; values: InteractivePluginValues }>
  | Readonly<{ kind: "replace"; record_id: string; values: InteractivePluginValues }>
  | Readonly<{ kind: "remove"; record_id: string }>;
export type InteractivePluginSession = InteractiveConversationRef & Readonly<{
  instance_id: string; title: string; project_title: string | null;
}>;
export type InteractivePluginPageRuntime = Readonly<{
  open: (plugin: InteractivePlugin, pageId?: string) => Promise<InteractivePluginInstance>;
  update: (instance: InteractivePluginInstance, change: InteractivePluginChange) => Promise<InteractivePluginData>;
  session: (instanceId: string, scope: InteractiveConversationRef) => Promise<InteractivePluginSession>;
  close: (instanceId: string) => Promise<void>;
}>;
export type InteractiveComponentProjection = Readonly<{
  projectionId: string; componentId: string; instanceId: string; componentVersion: string; rendererId: string; styleId: string;
}>;
type ComponentPageRuntime = Readonly<{
  open: (plugin: InteractivePlugin, pageId: string, instanceId: string | null) => Promise<InteractiveComponentProjection>;
  current: (plugin: InteractivePlugin, pageId: string, instanceId: string | null, projectionId: string) => Promise<string>;
  observe: (plugin: InteractivePlugin, pageId: string, instanceId: string | null, projectionId: string) => Promise<void>;
  close: (projectionId: string) => Promise<void>;
}>;
type McpTransport = "stdio" | "streamable_http";
type McpTool = Readonly<{ name: string; description: string; input_schema: object; output_schema: object | null }>;
export type InteractiveMcpRoute = Readonly<{
  route_id: string; declaration: string; configuration_sha256: string; transport: McpTransport; target: string;
  executable_sha256: string | null; arguments: readonly string[]; tools: readonly McpTool[];
  conversation_policy_tools: readonly string[];
}>;
export type InteractiveMcpCatalog = Readonly<{
  declarations: readonly Readonly<{ path: string; transport: McpTransport | "invalid" }>[];
  routes: readonly InteractiveMcpRoute[];
}>;
export type InteractivePluginMcpRuntime = Readonly<{
  list: (plugin: InteractivePlugin) => Promise<InteractiveMcpCatalog>;
  probe: (plugin: InteractivePlugin, declaration: string, requestId: string) => Promise<InteractiveMcpRoute | null>;
  commit: (route: InteractiveMcpRoute) => Promise<boolean>;
  revoke: (plugin: InteractivePlugin, route: InteractiveMcpRoute) => Promise<void>;
}>;
type RevisionMutation = Readonly<{ mutation_id: string; expected_revision: number }>;
export type EnvironmentMode = "sandbox_only" | "sandbox_with_host_review";
export type EnvironmentReview = "pending" | "declined" | "noted";
export type PluginEnvironment = Readonly<{
  mode: EnvironmentMode; review: EnvironmentReview; token: string; proposal_invalid: boolean;
  proposal: Readonly<{ kind: "isolated_install" | "computer_environment"; requirement: string; reason: string }> | null;
}>;
export type EnvironmentRuntime = (plugin: InteractivePlugin, change?: Readonly<{
  action: EnvironmentMode | EnvironmentReview; expected_token: string;
}>) => Promise<PluginEnvironment>;
export type InteractivePluginMutation =
  | Readonly<{ action: "create.generic"; request: RevisionMutation & Readonly<{ display_name: string }> }>
  | Readonly<{ action: "import.commit"; packageDigest: string; pluginId: string; request: RevisionMutation & Readonly<{ preview_id: string }> }>
  | Readonly<{ action: "upgrade.commit"; packageDigest: string; pluginId: string; request: RevisionMutation &
    Readonly<{ preview_id: string; expected_digest: string }> }>
  | Readonly<{ action: "enable"; request: RevisionMutation & Readonly<{ plugin_id: string; enabled: boolean }> }>
  | Readonly<{ action: "remove"; request: RevisionMutation & Readonly<{ plugin_id: string; confirm_internal_only: true }> }>
  | Readonly<{ action: "selection.update"; request: RevisionMutation & InteractiveConversationRef & Readonly<{ plugin_ids: readonly string[] }> }>;
export type InteractivePluginRuntime = Readonly<{
  catalog: () => Promise<InteractivePluginCatalog>;
  preview: (requestId: string) => Promise<InteractivePluginPreview>;
  previewBuiltinInspiration?: (requestId: string) => Promise<InteractivePluginPreview>;
  mutate: (operation: InteractivePluginMutation) => Promise<void>;
  readMutationReceipt?: (operation: InteractivePluginMutation) => Promise<"committed" | "unknown">;
  page: (plugin: InteractivePlugin) => Promise<string>;
  selection: (scope: InteractiveConversationRef) => Promise<InteractivePluginSelection>;
  interactive?: InteractivePluginPageRuntime;
  component?: ComponentPageRuntime;
  mcp?: InteractivePluginMcpRuntime;
  environment?: EnvironmentRuntime;
  subscribeCatalog?: (listener: () => void) => () => void;
  readonly canUpgrade?: boolean;
}>;
type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function integer(value: unknown, maximum = Number.MAX_SAFE_INTEGER): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 && value <= maximum;
}
function id(value: unknown): value is string {
  return typeof value === "string" && /^[a-z][a-z0-9_.-]{0,127}$/u.test(value);
}
function objectId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/u.test(value);
}
function digest(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
}
function unconfirmed(): never {
  throw new DesktopRuntimeError("conversation.framework.plugin_response_unconfirmed", "");
}
function manifestVersion(value: unknown): value is string {
  return typeof value === "string" && /^[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}$/u.test(value);
}
function readMetadataStrings(value: unknown, maximum: number, valid: (item: unknown) => item is string): readonly string[] {
  if (!Array.isArray(value) || value.length > maximum || !value.every(valid) ||
    new Set(value).size !== value.length) return unconfirmed();
  return [...value];
}
function readEffective(value: Record<string, unknown>): PluginEffective {
  const state = value.effective_state;
  const reason = value.effective_reason;
  if ((state !== "available" && state !== "disabled" && state !== "blocked" && state !== "failed") ||
    (reason !== null && !pageText(reason, 1024, true)) ||
    (state === "available") !== (reason === null)) return unconfirmed();
  return { effective_state: state, effective_reason: reason as string | null };
}
function readLifecycle(value: unknown): readonly InteractivePluginLifecycle[] {
  if (!Array.isArray(value) || value.length > 16) return unconfirmed();
  const ref = (text: unknown): text is string => typeof text === "string" && text.length > 0 &&
    !/[\s\p{C}]/u.test(text) && new TextEncoder().encode(text).byteLength <= 192 && !/^wb_[a-f0-9]{32}$/u.test(text);
  const hooks = value.map((item: unknown): InteractivePluginLifecycle => {
    if (!record(item) || !id(item.hook_id)) return unconfirmed();
    const { hook_id, phase } = item;
    if (phase === "before_tool" && Object.keys(item).length === 4 && item.action === "deny" && ref(item.descriptor_ref))
      return { hook_id, phase, action: "deny", descriptor_ref: item.descriptor_ref };
    const { label, outcome } = item;
    if (!pageText(label, 160, true) || /[<>\p{C}]/u.test(label) || new TextEncoder().encode(label).byteLength > 512) return unconfirmed();
    if (phase === "after_tool" && Object.keys(item).length === 5 && (item.descriptor_ref === null || ref(item.descriptor_ref)) &&
      (outcome === null || outcome === "succeeded" || outcome === "failed")) return { hook_id, phase, descriptor_ref: item.descriptor_ref, label, outcome };
    if (phase === "after_turn" && Object.keys(item).length === 4 &&
      (outcome === null || outcome === "completed" || outcome === "failed" || outcome === "interrupted")) return { hook_id, phase, label, outcome };
    return unconfirmed();
  });
  if (new Set(hooks.map((item) => item.hook_id)).size !== hooks.length) return unconfirmed();
  return hooks;
}
function readPluginMetadata(value: Record<string, unknown>): PluginExtensionMetadata {
  const keys = ["extension_api_version", "data_schema_version", "compatible_host_versions", "requested_features", "dependencies", "pages", "lifecycle"];
  if (!keys.some((key) => Object.hasOwn(value, key))) {
    return Object.hasOwn(value, "effective_state") || Object.hasOwn(value, "effective_reason") ? readEffective(value) : {};
  }
  if (value.extension_api_version !== 1 || !integer(value.data_schema_version) || value.data_schema_version === 0 ||
    !Array.isArray(value.dependencies) || value.dependencies.length > 32 ||
    !Array.isArray(value.pages) || value.pages.length > 16) return unconfirmed();
  const compatible = readMetadataStrings(value.compatible_host_versions, 16, manifestVersion);
  const requested = readMetadataStrings(value.requested_features, 32, id);
  const dependencies = value.dependencies.map((item: unknown): InteractivePluginDependencyDeclaration => {
    if (!record(item) || !id(item.dependency_id) || !id(item.ref_id) ||
      (item.version !== null && !manifestVersion(item.version))) return unconfirmed();
    const kind = (["plugin", "component", "tool_group", "mcp", "skill", "channel"] as const).find((candidate) => candidate === item.kind);
    if (kind === undefined || (item.resource_sha256 !== undefined && (kind !== "mcp" || !digest(item.resource_sha256)))) return unconfirmed();
    return { dependency_id: item.dependency_id, kind, ref_id: item.ref_id, version: item.version,
      ...(typeof item.resource_sha256 === "string" ? { resource_sha256: item.resource_sha256 } : {}) };
  });
  const pages = value.pages.map((item: unknown): InteractivePluginPageContribution => {
    if (!record(item) || !id(item.page_id) || !pageText(item.name, 80, true) ||
      (item.slot !== "plugin_settings" && item.slot !== "external_channel_control" && item.slot !== "workbench_plugin") ||
      (item.presentation_kind !== "declarative" && item.presentation_kind !== "component" && item.presentation_kind !== "legacy_html") ||
      (item.component_id !== undefined && (item.presentation_kind !== "component" || !id(item.component_id)))) return unconfirmed();
    return { page_id: item.page_id, slot: item.slot, name: item.name,
      required_features: readMetadataStrings(item.required_features, 32, id),
      dependency_ids: readMetadataStrings(item.dependency_ids, 32, id),
      presentation_kind: item.presentation_kind, ...(typeof item.component_id === "string" ? { component_id: item.component_id } : {}),
      ...readEffective(item) };
  });
  if (new Set(dependencies.map((item) => item.dependency_id)).size !== dependencies.length ||
    new Set(pages.map((item) => item.page_id)).size !== pages.length) return unconfirmed();
  // Requirements and component declarations are data, never grants or executable code.
  return { extension_api_version: 1, data_schema_version: value.data_schema_version,
    compatible_host_versions: compatible, requested_features: requested, dependencies, pages,
    ...(value.lifecycle === undefined ? {} : { lifecycle: readLifecycle(value.lifecycle) }), ...readEffective(value) };
}
function matchesInteractivePage(actual: unknown, expected: string | undefined): boolean {
  return expected === undefined ? actual === undefined || actual === "legacy" : actual === expected;
}
function readRow(value: unknown): InteractivePlugin {
  if (!record(value) || !id(value.plugin_id) || typeof value.version !== "string" ||
    !/^[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}$/u.test(value.version) || !digest(value.package_digest) ||
    typeof value.display_name !== "string" || !value.display_name.trim() || value.display_name.length > 160 ||
    typeof value.description !== "string" || value.description.length > 1024 ||
    typeof value.enabled !== "boolean" || typeof value.has_page !== "boolean" ||
    (value.has_interactive_page !== undefined && typeof value.has_interactive_page !== "boolean") ||
    (value.has_interactive_page === true && !value.has_page) ||
    !integer(value.skill_count, 32) || !integer(value.conversation_contribution_count, 32) ||
    !integer(value.tool_package_count, 16) || !integer(value.mcp_count, 16)) return unconfirmed();
  const toolState = value.tool_package_count ? "owner_required" : "not_declared";
  const mcpState = value.mcp_state;
  if (value.tool_packages_state !== toolState ||
    (mcpState !== "owner_required" && mcpState !== "approved" && mcpState !== "unavailable" && mcpState !== "not_declared") ||
    (value.mcp_count > 0) === (mcpState === "not_declared")) return unconfirmed();
  const source = value.install_source;
  if (source !== undefined && source !== "unknown" && source !== "local_directory" && source !== "reviewed_archive" && source !== "built_in") return unconfirmed();
  return {
    plugin_id: value.plugin_id, version: value.version, package_digest: value.package_digest, display_name: value.display_name,
    description: value.description, enabled: value.enabled, has_page: value.has_page, has_interactive_page: value.has_interactive_page ?? false,
    skill_count: value.skill_count,
    conversation_contribution_count: value.conversation_contribution_count, tool_package_count: value.tool_package_count,
    mcp_count: value.mcp_count, tool_packages_state: toolState, mcp_state: mcpState,
    ...(source === undefined ? {} : { install_source: source }),
    ...readPluginMetadata(value),
  };
}
function readSelection(value: unknown): InteractivePluginSelection {
  if (!record(value) || !integer(value.revision) || !Array.isArray(value.plugin_ids) ||
    value.plugin_ids.length > INTERACTIVE_PLUGIN_SELECTION_LIMIT || !value.plugin_ids.every(id) ||
    new Set(value.plugin_ids).size !== value.plugin_ids.length) return unconfirmed();
  return { revision: value.revision, plugin_ids: [...value.plugin_ids] };
}

const pageId = (value: unknown): value is string => typeof value === "string" && /^[a-z][a-z0-9_]{0,31}$/u.test(value);
const blank = (value: string) => /^[\p{White_Space}\u001c-\u001f]*$/u.test(value);
function pageText(value: unknown, maximum: number, nonempty = false): value is string {
  return typeof value === "string" && value.length <= maximum * 2 && !/[\0\uD800-\uDFFF]/u.test(value) &&
    Array.from(value).length <= maximum && (!nonempty || !blank(value));
}

export function validInteractivePluginValue(field: InteractivePluginField, value: unknown): value is InteractivePluginValue {
  switch (field.kind) {
    case "text": case "textarea": return pageText(value, 2048, field.required);
    case "number": return typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= Number.MAX_SAFE_INTEGER;
    case "checkbox": return typeof value === "boolean";
    case "select": return field.options.some((option) => option.value === value);
  }
}

function readInteractivePage(value: unknown): InteractivePluginPageSpec {
  if (!record(value) || value.schema_id !== "yichen.llm_workbench.plugin-page.v1" || !pageText(value.title, 80, true) ||
    !pageText(value.description, 512) || typeof value.allow_conversation_context !== "boolean" ||
    !Array.isArray(value.collections) || value.collections.length > 4) return unconfirmed();
  const collections = value.collections.map((item: unknown): InteractivePluginCollection => {
    if (!record(item) || !pageId(item.id) || !pageText(item.title, 80, true) || !pageText(item.item_label, 80, true) ||
      !Array.isArray(item.fields) || item.fields.length < 1 || item.fields.length > 12) return unconfirmed();
    const fields = item.fields.map((field: unknown): InteractivePluginField => {
      if (!record(field) || !pageId(field.id) || !pageText(field.label, 80, true) || typeof field.required !== "boolean") return unconfirmed();
      const kind = pluginFieldKinds.find((candidate) => candidate === field.kind);
      if (kind === undefined || !Array.isArray(field.options) || (kind === "select" ? field.options.length < 1 || field.options.length > 16
        : field.options.length !== 0)) return unconfirmed();
      const options = field.options.map((option: unknown): InteractivePluginField["options"][number] => {
        if (!record(option) || !pageText(option.value, 128, true) || !pageText(option.label, 80, true)) return unconfirmed();
        return { value: option.value, label: option.label };
      });
      if (new Set(options.map((option) => option.value)).size !== options.length) return unconfirmed();
      return { id: field.id, label: field.label, kind, required: field.required, options };
    });
    if (new Set(fields.map((field) => field.id)).size !== fields.length) return unconfirmed();
    return { id: item.id, title: item.title, item_label: item.item_label, fields };
  });
  if (new Set(collections.map((item) => item.id)).size !== collections.length) return unconfirmed();
  return { schema_id: value.schema_id, title: value.title, description: value.description,
    allow_conversation_context: value.allow_conversation_context, collections };
}

function readInteractiveRecords(value: unknown, page: InteractivePluginPageSpec): readonly InteractivePluginRecord[] {
  if (!Array.isArray(value) || value.length > 128) return unconfirmed();
  const records = value.map((row: unknown): InteractivePluginRecord => {
    if (!record(row) || !objectId(row.record_id) || !record(row.values)) return unconfirmed();
    const collection = page.collections.find((item) => item.id === row.collection_id);
    if (collection === undefined) return unconfirmed();
    const values = row.values;
    const entries = Object.entries(values).map(([key, item]): [string, InteractivePluginValue] => {
      const field = collection.fields.find((candidate) => candidate.id === key);
      if (field === undefined || !validInteractivePluginValue(field, item)) return unconfirmed();
      return [key, item];
    });
    if (collection.fields.some((field) => field.required && !Object.hasOwn(values, field.id))) return unconfirmed();
    return { record_id: row.record_id, collection_id: collection.id, values: Object.fromEntries(entries) };
  });
  // The host enforces 192 KiB in its canonical JSON; decimal notation can be longer in JS.
  if (new Set(records.map((row) => row.record_id)).size !== records.length ||
    new TextEncoder().encode(JSON.stringify(records)).byteLength > 208 * 1024) return unconfirmed();
  return records;
}

function readMcpRoute(value: unknown): InteractiveMcpRoute {
  if (!record(value) || !objectId(value.route_id) || !digest(value.configuration_sha256) ||
    typeof value.declaration !== "string" || value.declaration.length > 240 ||
    (value.transport !== "stdio" && value.transport !== "streamable_http") ||
    typeof value.target !== "string" || !value.target || value.target.length > 2048 ||
    (value.transport === "stdio" ? !digest(value.executable_sha256) : value.executable_sha256 !== null) ||
    !Array.isArray(value.arguments) || value.arguments.length > 16 ||
    !value.arguments.every((item: unknown) => typeof item === "string" && item.length <= 1024) ||
    !Array.isArray(value.tools) || value.tools.length < 1 || value.tools.length > 16 ||
    !Array.isArray(value.conversation_policy_tools) || value.conversation_policy_tools.length > 16) return unconfirmed();
  const tools = value.tools.map((item: unknown): McpTool => {
    if (!record(item) || typeof item.name !== "string" || !/^[A-Za-z0-9_.-]{1,96}$/u.test(item.name) ||
      typeof item.description !== "string" || item.description.length > 2048 || !record(item.input_schema) ||
      (item.output_schema !== null && !record(item.output_schema))) return unconfirmed();
    return { name: item.name, description: item.description, input_schema: item.input_schema, output_schema: item.output_schema };
  });
  const conversationPolicy = value.conversation_policy_tools;
  if (new Set(tools.map((tool) => tool.name)).size !== tools.length ||
    new Set(conversationPolicy).size !== conversationPolicy.length ||
    (value.transport === "stdio" && conversationPolicy.length !== 0) ||
    !conversationPolicy.every((name: unknown) => typeof name === "string" && tools.some((tool) => tool.name === name))) return unconfirmed();
  return { route_id: value.route_id, configuration_sha256: value.configuration_sha256, declaration: value.declaration,
    transport: value.transport, target: value.target, executable_sha256: value.executable_sha256 as string | null,
    arguments: value.arguments, tools, conversation_policy_tools: conversationPolicy };
}

export function createInteractivePluginRuntime(invoke: Invoke, { nativeMcp = false } = {}): InteractivePluginRuntime {
  const catalogChanged = new EventTarget();
  const call = (operation: string, request: object) =>
    invoke(`conversation_framework_plugin_${operation.replaceAll(".", "_")}`, `conversation.framework.plugin.${operation}`, request);
  async function preview(requestId: string, builtin: boolean): Promise<InteractivePluginPreview> {
    const value = await call(builtin ? "builtin.preview" : "import.preview", { request_id: requestId });
    if (!record(value) || !objectId(value.request_id) || value.request_id !== requestId || !integer(value.revision)) return unconfirmed();
    const base = { request_id: value.request_id, revision: value.revision };
    if (!builtin && value.status === "cancelled" && value.preview_id === null && value.plugin === null) {
      return { ...base, status: "cancelled", preview_id: null, plugin: null };
    }
    if (value.status !== "selected" || !objectId(value.preview_id)) return unconfirmed();
    const plugin = readRow(value.plugin);
    if (plugin.enabled || builtin && (plugin.plugin_id !== INSPIRATION_PLUGIN_ID || plugin.install_source !== "built_in")) return unconfirmed();
    return { ...base, status: "selected", preview_id: value.preview_id, plugin };
  }
  const mcpScope = (plugin: InteractivePlugin) => ({ plugin_id: plugin.plugin_id, expected_digest: plugin.package_digest });
  const mapping = (plugin: InteractivePlugin, pageId: string, instanceId: string | null) => ({
    ...mcpScope(plugin), page_id: pageId, component_instance_id: instanceId,
  });
  const component: ComponentPageRuntime = {
    async open(plugin, pageId, instanceId) {
      const result = await call("component.open", mapping(plugin, pageId, instanceId));
      if (!record(result) || typeof result.projection_id !== "string" || !/^[a-f0-9]{48}$/u.test(result.projection_id) || !record(result.binding)) return unconfirmed();
      const value = result.binding;
      const render = value.render_target;
      if (value.logical_desktop_id !== "desktop.workbench_component" || value.state !== "active" || value.view_kind !== "full_page" ||
        !record(render) || render.kind !== "host_builtin" || !id(render.renderer_id) || !id(value.component_id) || !manifestVersion(value.component_version) ||
        typeof value.instance_id !== "string" || !/^instance-[0-9a-f]{32}$/u.test(value.instance_id) ||
        instanceId !== null && value.instance_id !== instanceId || !id(value.viewport_style_id)) return unconfirmed();
      return { projectionId: result.projection_id, componentId: value.component_id, instanceId: value.instance_id,
        componentVersion: value.component_version, rendererId: render.renderer_id, styleId: value.viewport_style_id };
    },
    async current(plugin, pageId, instanceId, projectionId) {
      const value = await call("component.check", { ...mapping(plugin, pageId, instanceId), projection_id: projectionId, issue_proof: true });
      if (!record(value) || value.current !== true || typeof value.admission_proof !== "string" || !/^[a-f0-9]{48}$/u.test(value.admission_proof)) return unconfirmed();
      return value.admission_proof;
    },
    async observe(plugin, pageId, instanceId, projectionId) {
      const value = await call("component.check", { ...mapping(plugin, pageId, instanceId), projection_id: projectionId });
      if (!record(value) || value.current !== true || value.admission_proof !== null) return unconfirmed();
    },
    async close(projectionId) {
      const value = await call("component.close", { projection_id: projectionId });
      if (!record(value) || value.closed !== true) return unconfirmed();
    },
  };
  const interactive: InteractivePluginPageRuntime = {
    async open(plugin, pageId) {
      const requestedPageId = pageId === "legacy" ? undefined : pageId;
      if (requestedPageId !== undefined && !id(requestedPageId)) return unconfirmed();
      const value = await call("interactive.open", { plugin_id: plugin.plugin_id, expected_digest: plugin.package_digest,
        ...(requestedPageId === undefined ? {} : { page_id: requestedPageId }) });
      if (!record(value) || value.plugin_id !== plugin.plugin_id || value.package_digest !== plugin.package_digest ||
        !objectId(value.instance_id) || !integer(value.revision) || !matchesInteractivePage(value.page_id, requestedPageId)) return unconfirmed();
      const page = readInteractivePage(value.page);
      return { plugin_id: plugin.plugin_id, package_digest: plugin.package_digest, instance_id: value.instance_id,
        ...(requestedPageId === undefined ? {} : { page_id: requestedPageId }),
        page, revision: value.revision, records: readInteractiveRecords(value.records, page) };
    },
    async update(instance, change) {
      const expectedPageId = instance.page_id === "legacy" ? undefined : instance.page_id;
      const value = await call("interactive.update", { instance_id: instance.instance_id, expected_revision: instance.revision, change });
      if (!record(value) || value.instance_id !== instance.instance_id || !integer(value.revision) ||
        value.revision !== instance.revision + 1 || !matchesInteractivePage(value.page_id, expectedPageId)) return unconfirmed();
      return { instance_id: instance.instance_id, ...(expectedPageId === undefined ? {} : { page_id: expectedPageId }),
        revision: value.revision, records: readInteractiveRecords(value.records, instance.page) };
    },
    async session(instanceId, scope) {
      const value = await call("interactive.session", { instance_id: instanceId, project_id: scope.project_id, conversation_id: scope.conversation_id });
      if (!record(value) || value.instance_id !== instanceId || value.project_id !== scope.project_id ||
        value.conversation_id !== scope.conversation_id || !pageText(value.title, 128, true) ||
        (value.project_title !== null && !pageText(value.project_title, 128, true))) return unconfirmed();
      return { instance_id: instanceId, project_id: scope.project_id, conversation_id: scope.conversation_id,
        title: value.title, project_title: value.project_title };
    },
    async close(instanceId) {
      const value = await call("interactive.close", { instance_id: instanceId });
      if (!record(value) || value.instance_id !== instanceId || value.closed !== true) return unconfirmed();
    },
  };
  const mcp: InteractivePluginMcpRuntime = {
    async list(plugin) {
      const value = await call("mcp.list", mcpScope(plugin));
      if (!record(value) || value.plugin_id !== plugin.plugin_id || value.package_digest !== plugin.package_digest ||
        !Array.isArray(value.declarations) || value.declarations.length > 16 || !Array.isArray(value.routes) || value.routes.length > 16) return unconfirmed();
      const declarations = value.declarations.map((item: unknown): InteractiveMcpCatalog["declarations"][number] => {
        if (!record(item) || typeof item.path !== "string" || item.path.length > 240 ||
          (item.transport !== "stdio" && item.transport !== "streamable_http" && item.transport !== "invalid")) return unconfirmed();
        return { path: item.path, transport: item.transport };
      });
      const routes = value.routes.map(readMcpRoute);
      if (new Set(routes.map((route) => route.declaration)).size !== routes.length ||
        routes.some((route) => !declarations.some((item) => item.path === route.declaration && item.transport === route.transport))) return unconfirmed();
      return { declarations, routes };
    },
    async probe(plugin, declaration, requestId) {
      const value = await call("mcp.probe", { ...mcpScope(plugin), declaration, request_id: requestId });
      if (!record(value) || value.request_id !== requestId || !objectId(value.preview_id)) return unconfirmed();
      if (value.status === "cancelled" && value.route === null) return null;
      const route = readMcpRoute(value.route);
      if (value.status !== "review" || route.route_id !== value.preview_id || route.declaration !== declaration) return unconfirmed();
      return route;
    },
    async commit(route) {
      const value = await call("mcp.commit", { preview_id: route.route_id, expected_sha256: route.configuration_sha256 });
      if (!record(value) || value.route_id !== route.route_id || value.configuration_sha256 !== route.configuration_sha256 ||
        (value.status !== "approved" && value.status !== "cancelled")) return unconfirmed();
      return value.status === "approved";
    },
    async revoke(plugin, route) {
      const value = await call("mcp.revoke", { ...mcpScope(plugin), route_id: route.route_id,
        expected_sha256: route.configuration_sha256 });
      if (!record(value) || value.route_id !== route.route_id || typeof value.revoked !== "boolean") return unconfirmed();
    },
  };
  const environment: EnvironmentRuntime = async (plugin, change) => {
    const value = await call(change ? "environment.update" : "environment.get", { ...mcpScope(plugin), ...change });
    if (!record(value) || value.plugin_id !== plugin.plugin_id || value.package_digest !== plugin.package_digest ||
      !digest(value.token) || value.execution !== "no_qualified_plugin_runner" ||
      (value.mode !== "sandbox_only" && value.mode !== "sandbox_with_host_review") ||
      (value.review !== "pending" && value.review !== "noted" && value.review !== "declined") ||
      typeof value.proposal_invalid !== "boolean") return unconfirmed();
    const p = value.proposal;
    let proposal: PluginEnvironment["proposal"] = null;
    if (p !== null) {
      if (!record(p) || (p.kind !== "isolated_install" && p.kind !== "computer_environment") ||
        !pageText(p.requirement, 128, true) || !pageText(p.reason, 512, true) || value.proposal_invalid) return unconfirmed();
      proposal = { kind: p.kind, requirement: p.requirement, reason: p.reason };
    }
    if ((p === null && value.review !== "pending") ||
      (change && change.action !== value.mode && change.action !== value.review)) return unconfirmed();
    return { mode: value.mode, review: value.review, token: value.token, proposal_invalid: value.proposal_invalid,
      proposal };
  };
  return {
    canUpgrade: true,
    subscribeCatalog(listener) {
      catalogChanged.addEventListener("change", listener);
      return () => catalogChanged.removeEventListener("change", listener);
    },
    ...(nativeMcp ? { mcp, component, environment, previewBuiltinInspiration: (requestId: string) => preview(requestId, true) } : {}),
    interactive,
    async catalog() {
      const value = await call("list", {});
      if (!record(value) || !integer(value.revision) || typeof value.can_manage !== "boolean" ||
        (value.can_create_generic !== undefined && value.can_create_generic !== true) ||
        typeof value.cleanup_pending !== "boolean" || !Array.isArray(value.plugins) || value.plugins.length > 65) return unconfirmed();
      const plugins = value.plugins.map(readRow);
      const official = plugins.filter(isOfficialCliPlugin).length;
      if (new Set(plugins.map((plugin) => plugin.plugin_id)).size !== plugins.length ||
          plugins.length - official > 64 || (official !== 0 && !value.can_manage)) return unconfirmed();
      return { revision: value.revision, can_manage: value.can_manage, cleanup_pending: value.cleanup_pending, plugins,
        ...(value.can_manage && value.can_create_generic ? { can_create_generic: true } : {}) };
    },
    preview: (requestId) => preview(requestId, false),
    async mutate(operation) {
      const value = await call(operation.action, operation.request);
      const expected = operation.request.expected_revision;
      const canBeUnchanged = operation.action === "enable" || operation.action === "selection.update";
      if (!record(value) || value.mutation_id !== operation.request.mutation_id || !integer(value.revision) ||
        (value.revision !== expected + 1 && !(canBeUnchanged && value.revision === expected))) return unconfirmed();
      if (operation.action === "selection.update") {
        const selected = readSelection(value);
        if (selected.plugin_ids.length !== operation.request.plugin_ids.length ||
          !selected.plugin_ids.every((id, index) => id === operation.request.plugin_ids[index])) return unconfirmed();
        return;
      }
      if (operation.action === "remove") {
        if (value.status !== "removed" || value.plugin !== null) return unconfirmed();
        catalogChanged.dispatchEvent(new Event("change"));
        return;
      }
      const plugin = readRow(value.plugin);
      if (operation.action === "create.generic") {
        if (value.status !== "created" ||
          !/^user\.local_plugin\.[0-9a-f]{32}$/u.test(plugin.plugin_id) || !plugin.enabled || !plugin.has_interactive_page ||
          plugin.display_name !== operation.request.display_name.trim()) return unconfirmed();
        catalogChanged.dispatchEvent(new Event("change"));
        return;
      }
      if (operation.action === "import.commit") {
        if (value.status !== "installed" || plugin.enabled || plugin.plugin_id !== operation.pluginId ||
          plugin.package_digest !== operation.packageDigest) return unconfirmed();
        catalogChanged.dispatchEvent(new Event("change"));
        return;
      }
      if (operation.action === "upgrade.commit") {
        if (value.status !== "upgraded" ||
          plugin.plugin_id !== operation.pluginId || plugin.package_digest !== operation.packageDigest) return unconfirmed();
        catalogChanged.dispatchEvent(new Event("change"));
        return;
      }
      if (value.status !== (operation.request.enabled ? "enabled" : "disabled") ||
        plugin.enabled !== operation.request.enabled || plugin.plugin_id !== operation.request.plugin_id) return unconfirmed();
      catalogChanged.dispatchEvent(new Event("change"));
    },
    async readMutationReceipt(operation) {
      const value = await call("mutation.receipt", { operation: operation.action, request: operation.request });
      if (!record(value) || (value.status !== "committed" && value.status !== "unknown")) return unconfirmed();
      if (value.status === "committed" && operation.action !== "selection.update") catalogChanged.dispatchEvent(new Event("change"));
      return value.status;
    },
    async page(plugin) {
      const value = await call("page", { plugin_id: plugin.plugin_id, expected_digest: plugin.package_digest });
      if (!record(value) || value.plugin_id !== plugin.plugin_id || value.package_digest !== plugin.package_digest ||
        typeof value.content !== "string" || !value.content.startsWith("<!doctype html>") ||
        new TextEncoder().encode(value.content).byteLength > 768 * 1024) return unconfirmed();
      return value.content;
    },
    async selection(scope) {
      return readSelection(await call("selection.read", scope));
    },
  };
}
