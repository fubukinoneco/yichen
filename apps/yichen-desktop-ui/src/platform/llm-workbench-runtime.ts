import type {
  LlmWorkbenchOcrCatalogSnapshot as GeneratedOcrCatalogSnapshot,
  LlmWorkbenchOcrExecutionPolicy as GeneratedOcrExecutionPolicy,
  LlmWorkbenchOcrModelDescriptor as GeneratedOcrModelDescriptor,
  LlmWorkbenchOcrSettingsSnapshot as GeneratedOcrSettingsSnapshot,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type LlmWorkbenchModelOption = Readonly<{
  model_option_ref: string;
  display_name: string;
  operations: ReadonlyArray<string>;
  capabilities: ReadonlyArray<string>;
  enabled: boolean;
  health: "healthy" | "degraded" | "unknown" | "unavailable";
  selectable: boolean;
}>;

export type LlmWorkbenchRoleModelDefaults = Readonly<{
  chat: string | null;
  vision: string | null;
  embedding: string | null;
  rerank: string | null;
  image_generation: string | null;
  video_generation: string | null;
  speech_to_text: string | null;
  text_to_speech: string | null;
}>;

export type LlmWorkbenchControlSnapshot = Readonly<{
  schema_version: "2.0";
  operation: "llm.control.snapshot.result";
  settings: Readonly<{
    settings_revision: number;
    active_main_slots: number;
    child_slots_per_main: number;
    compression_target_tokens: number;
    agent_name_display_locale: "zh-CN" | "en";
  }>;
  model_settings: Readonly<{
    default_main_model_ref: string | null;
    default_approval_model_ref?: string | null;
    role_default_model_refs: LlmWorkbenchRoleModelDefaults;
    allowed_child_model_refs: ReadonlyArray<string>;
    child_model_selection_policy:
      | "main-agent-choice"
      | "controller-preferred-order";
    default_reasoning_option_ref: string;
  }> | null;
  model_options: Readonly<{
    schema_version: "2.0";
    settings_revision: number;
    catalog_revision: number;
    options: ReadonlyArray<LlmWorkbenchModelOption>;
  }> | null;
  name_catalog: Readonly<{
    catalog_revision: string;
    default_locale: "zh-CN" | "en";
    available_main_names: number;
    available_child_names: number;
    status: "healthy" | "main-exhausted" | "child-exhausted" | "exhausted";
  }>;
}>;

export type LlmWorkbenchControlSettingsPatch = Readonly<{
  default_main_model_ref?: string | null;
  default_approval_model_ref?: string | null;
  role_default_model_refs?: LlmWorkbenchRoleModelDefaults;
  allowed_child_model_refs?: ReadonlyArray<string>;
  child_model_selection_policy?:
    | "main-agent-choice"
    | "controller-preferred-order";
  default_reasoning_option_ref?: string;
  active_main_slots?: number;
  child_slots_per_main?: number;
  compression_target_tokens?: number;
  agent_name_display_locale?: "zh-CN" | "en";
}>;

export type LlmWorkbenchControlApplyResult = Readonly<{
  schema_version: "2.0";
  operation: "llm.control.apply.result";
  disposition: "applied" | "no-change" | "replayed" | "rejected";
  expected_settings_revision: number;
  previous_settings_revision: number | null;
  settings_revision: number;
  changes: ReadonlyArray<
    Readonly<{
      field_name: string;
      effect_boundary:
        | "none"
        | "next-task"
        | "next-acquisition"
        | "next-call"
        | "immediate-revoke"
        | "projection-only"
        | "zero-active-rebuild";
    }>
  >;
  receipt: Readonly<{
    command_id: string;
    request_sha256: string;
    domain_receipt_ref: string;
    replayed: boolean;
    recorded_at_unix_ms: number | null;
    committed_sequence: number | null;
    resulting_generation: number | null;
  }> | null;
  error: Readonly<{
    code: string;
    message: string;
    retryable: boolean;
  }> | null;
}>;

export type LlmWorkbenchProviderModel = Readonly<{
  model_id: string;
  provider_model: string;
  operations: ReadonlyArray<string>;
  capabilities: ReadonlyArray<string>;
  default_parameters: Readonly<Record<string, unknown>>;
}>;

export type LlmWorkbenchProviderChannel = Readonly<{
  channel_id: string;
  provider_id: string;
  adapter: string;
  channel_role: string;
  system_managed: boolean;
  enabled: boolean;
  native_web_search_enabled: boolean;
  base_url: string;
  auth_kind: "none" | "bearer";
  max_concurrent: number;
  headers: Readonly<Record<string, string>>;
  models: ReadonlyArray<LlmWorkbenchProviderModel>;
  options: Readonly<Record<string, unknown>>;
}>;

export type LlmWorkbenchProviderCredentialProjection = Readonly<{
  credential_ref: string;
  credential_present: boolean;
  masked_tail: string | null;
  generation: number;
}>;

export type LlmWorkbenchProviderChannelProjection = Readonly<{
  channel: LlmWorkbenchProviderChannel;
  credential: LlmWorkbenchProviderCredentialProjection | null;
  routable: boolean;
  unavailable_reason: string | null;
}>;

export type LlmWorkbenchProviderCatalogSnapshot = Readonly<{
  schema_version: "2.0";
  catalog_revision: number;
  channels: ReadonlyArray<LlmWorkbenchProviderChannelProjection>;
  catalog_sha256: string;
}>;

export type LlmWorkbenchProviderMutation =
  | Readonly<{
      mutation_kind: "put_channel";
      channel: LlmWorkbenchProviderChannel;
      credential_action?: "keep" | "set" | "clear";
      expected_credential_generation?: number;
      credential_value?: string;
    }>
  | Readonly<{
      mutation_kind: "set_enabled";
      channel_id: string;
      enabled: boolean;
    }>
  | Readonly<{
      mutation_kind: "remove_channel";
      channel_id: string;
    }>
  | Readonly<{
      mutation_kind: "set_credential";
      channel_id: string;
      expected_credential_generation: number;
      credential_value: string;
    }>
  | Readonly<{
      mutation_kind: "clear_credential";
      channel_id: string;
      expected_credential_generation: number;
    }>;

export type LlmWorkbenchProviderManagementApplyResult = Readonly<{
  catalog: Readonly<{
    disposition: "applied" | "no-change" | "replayed";
    snapshot: LlmWorkbenchProviderCatalogSnapshot;
    receipt: Readonly<Record<string, unknown>>;
  }>;
  runtime: Readonly<{
    state: "applied";
    catalog_revision: number;
  }>;
}>;

export type LlmWorkbenchManagedCatalogEntry = Readonly<{
  entry_kind: "tool_package" | "skill" | "mcp";
  entry_ref: string;
  desired_enabled: boolean;
  package_id?: string;
  package_version?: number;
  display_name?: string;
  description?: string;
  server_ref?: string;
}>;

export type LlmWorkbenchManagedRuntimeEntry = Readonly<{
  entry_ref: string;
  entry_kind: "tool_package" | "skill" | "mcp";
  desired_enabled: boolean;
  runtime_state: "available" | "degraded" | "unavailable" | "dormant";
  verification_state: string;
  reason_code: string | null;
  descriptor_refs: ReadonlyArray<string>;
  task_authorizable_descriptor_refs: ReadonlyArray<string>;
}>;

export type LlmWorkbenchToolDescriptor = Readonly<{
  descriptor_ref: string;
  descriptor_version: number;
  display_name: string;
  description: string;
  origin: Readonly<{
    source_kind: "common" | "skill" | "mcp" | "tool_package";
    origin_ref: string;
    package_id: string | null;
    package_version: number | null;
    mcp_server_ref: string | null;
  }>;
  input_schema: Readonly<Record<string, unknown>>;
  security: Readonly<{
    authorization_policy_ref: string;
    permission_refs: ReadonlyArray<string>;
    sandbox_policy_ref: string;
    network_policy_ref: string;
    secret_material_visible_to_model: false;
  }>;
  effect_class: "read_only" | "workbench_state" | "external_effect";
  timeout_ms: number;
  health: Readonly<{
    state: "available" | "degraded" | "unavailable" | "dormant";
    reason_code: string | null;
  }>;
}>;

export type LlmWorkbenchManagedCatalogSnapshot = Readonly<{
  schema_version: "2.0";
  operation: "llm.management.catalog.snapshot.result";
  catalog: Readonly<{
    schema_version: "1.0";
    catalog_revision: number;
    entries: ReadonlyArray<LlmWorkbenchManagedCatalogEntry>;
    catalog_sha256: string;
  }>;
  effective_runtime: Readonly<{
    schema_version: "1.0";
    catalog_revision: number;
    catalog_sha256: string;
    entries: ReadonlyArray<LlmWorkbenchManagedRuntimeEntry>;
    task_authorizable_descriptor_refs: ReadonlyArray<string>;
    runtime_sha256: string;
  }>;
  runtime_registry_sha256: string;
  descriptors: ReadonlyArray<LlmWorkbenchToolDescriptor>;
}>;

export type LlmWorkbenchWebManagementSnapshot = Readonly<{
  schema_version: "1.0";
  revision: number;
  backend: "local_no_api" | "deepseek_api";
  default_limit: number;
  default_region: string;
  default_safesearch: "off" | "moderate" | "strict";
  default_time_range: "day" | "week" | "month" | "year" | null;
  request_timeout_seconds: number;
  credential_ref: string | null;
  credential_present: boolean;
  credential_generation: number;
  credential_state: "no-credential" | "present" | "missing";
  availability: "available" | "dormant";
  unavailable_reason: "required-credential-missing" | null;
  snapshot_sha256: string;
}>;

export type LlmWorkbenchWebManagementMutation =
  | Readonly<{
      mutation_kind: "replace_policy";
      backend: "local_no_api" | "deepseek_api";
      default_limit: number;
      default_region: string;
      default_safesearch: "off" | "moderate" | "strict";
      default_time_range: "day" | "week" | "month" | "year" | null;
      request_timeout_seconds: number;
    }>
  | Readonly<{
      mutation_kind: "set_credential";
      expected_credential_generation: number;
      credential_value: string;
    }>
  | Readonly<{
      mutation_kind: "clear_credential";
      expected_credential_generation: number;
    }>;

export type LlmWorkbenchWebManagementApplyResult = Readonly<{
  schema_version: "1.0";
  operation: "llm.management.web.apply.result";
  disposition: "applied" | "no-change";
  snapshot: LlmWorkbenchWebManagementSnapshot;
  effect_boundary: "zero-active-rebuild";
}>;

export type LlmWorkbenchOcrSettings = Readonly<GeneratedOcrSettingsSnapshot>;
export type LlmWorkbenchOcrPolicy = Readonly<GeneratedOcrExecutionPolicy>;
export type LlmWorkbenchOcrModelDescriptor =
  Readonly<GeneratedOcrModelDescriptor>;
export type LlmWorkbenchOcrCatalogSnapshot =
  Readonly<GeneratedOcrCatalogSnapshot>;

export type ModelConnectionTestResult = Readonly<{
  status: "success" | "failed" | "unsupported" | "busy" | "timeout";
  code: string;
  operation: string | null;
  elapsed_ms: number;
}>;

export type LlmWorkbenchRuntimePort = Readonly<{
  snapshot: () => Promise<LlmWorkbenchControlSnapshot>;
  apply: (
    expectedSettingsRevision: number,
    patch: LlmWorkbenchControlSettingsPatch,
  ) => Promise<LlmWorkbenchControlApplyResult>;
  providerManagementSnapshot: () => Promise<LlmWorkbenchProviderCatalogSnapshot>;
  providerManagementTest?: (
    channelId: string,
    modelId: string,
  ) => Promise<ModelConnectionTestResult>;
  providerManagementApply: (
    expectedCatalogRevision: number,
    mutation: LlmWorkbenchProviderMutation,
    callerIdempotencyKey?: string,
  ) => Promise<LlmWorkbenchProviderManagementApplyResult>;
  managedCatalogSnapshot: () => Promise<LlmWorkbenchManagedCatalogSnapshot>;
  webManagementSnapshot: () => Promise<LlmWorkbenchWebManagementSnapshot>;
  webManagementApply: (
    expectedRevision: number,
    mutation: LlmWorkbenchWebManagementMutation,
  ) => Promise<LlmWorkbenchWebManagementApplyResult>;
  ocrSettings: () => Promise<LlmWorkbenchOcrSettings>;
  updateOcrSettings: (
    expectedRevision: number,
    enabled: boolean,
  ) => Promise<LlmWorkbenchOcrSettings>;
  ocrCatalog: () => Promise<LlmWorkbenchOcrCatalogSnapshot>;
  ocrDefault: (modelId?: string) => Promise<Readonly<{ default_engine_id: string }>>;
  updateOcrPolicy: (
    request: Readonly<{
      model_id: string;
      expected_revision: number;
      timeout_ms: number;
      max_input_bytes: number;
      max_output_bytes: number;
      max_rss_bytes: number;
    }>,
  ) => Promise<LlmWorkbenchOcrModelDescriptor>;
}>;

export type LlmWorkbenchCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createLlmWorkbenchRuntime(
  invokeCommand: LlmWorkbenchCommandInvoker,
) {
  return {
    snapshot(): Promise<LlmWorkbenchControlSnapshot> {
      return invokeCommand(
        "llm_workbench_control_snapshot",
        "llm.control.snapshot",
        {},
      );
    },

    apply(
      expectedSettingsRevision: number,
      patch: LlmWorkbenchControlSettingsPatch,
    ): Promise<LlmWorkbenchControlApplyResult> {
      return invokeCommand("llm_workbench_control_apply", "llm.control.apply", {
        expected_settings_revision: expectedSettingsRevision,
        patch,
      });
    },

    providerManagementSnapshot(): Promise<LlmWorkbenchProviderCatalogSnapshot> {
      return invokeCommand(
        "llm_workbench_provider_management_snapshot",
        "llm.management.providers.snapshot",
        {},
      );
    },

    providerManagementTest(channelId: string, modelId: string): Promise<ModelConnectionTestResult> {
      return invokeCommand("llm_workbench_provider_management_test", "llm.management.providers.test", {
        channel_id: channelId, model_id: modelId,
      });
    },

    providerManagementApply(
      expectedCatalogRevision: number,
      mutation: LlmWorkbenchProviderMutation,
      callerIdempotencyKey?: string,
    ): Promise<LlmWorkbenchProviderManagementApplyResult> {
      return invokeCommand(
        "llm_workbench_provider_management_apply",
        "llm.management.providers.apply",
        {
          expected_revision: expectedCatalogRevision,
          mutation,
          ...(callerIdempotencyKey === undefined
            ? {}
            : { caller_idempotency_key: callerIdempotencyKey }),
        },
      );
    },

    managedCatalogSnapshot(): Promise<LlmWorkbenchManagedCatalogSnapshot> {
      return invokeCommand(
        "llm_workbench_managed_catalog_snapshot",
        "llm.management.catalog.snapshot",
        {},
      );
    },

    webManagementSnapshot(): Promise<LlmWorkbenchWebManagementSnapshot> {
      return invokeCommand(
        "llm_workbench_web_management_snapshot",
        "llm.management.web.snapshot",
        {},
      );
    },

    webManagementApply(
      expectedRevision: number,
      mutation: LlmWorkbenchWebManagementMutation,
    ): Promise<LlmWorkbenchWebManagementApplyResult> {
      return invokeCommand(
        "llm_workbench_web_management_apply",
        "llm.management.web.apply",
        { expected_revision: expectedRevision, mutation },
      );
    },

    ocrSettings(): Promise<LlmWorkbenchOcrSettings> {
      return invokeCommand(
        "llm_workbench_ocr_settings_get",
        "llm.ocr.settings.get",
        {},
      );
    },

    updateOcrSettings(
      expectedRevision: number,
      enabled: boolean,
    ): Promise<LlmWorkbenchOcrSettings> {
      return invokeCommand(
        "llm_workbench_ocr_settings_update",
        "llm.ocr.settings.update",
        { expected_revision: expectedRevision, enabled },
      );
    },

    ocrCatalog(): Promise<LlmWorkbenchOcrCatalogSnapshot> {
      return invokeCommand("llm_workbench_ocr_catalog", "llm.ocr.catalog", {});
    },

    ocrDefault(modelId?: string): Promise<Readonly<{ default_engine_id: string }>> {
      return invokeCommand("llm_workbench_ocr_default", "desktop.llm_workbench.ocr_default",
        modelId === undefined ? {} : { model_id: modelId });
    },

    updateOcrPolicy(request: {
      model_id: string;
      expected_revision: number;
      timeout_ms: number;
      max_input_bytes: number;
      max_output_bytes: number;
      max_rss_bytes: number;
    }): Promise<LlmWorkbenchOcrModelDescriptor> {
      return invokeCommand(
        "llm_workbench_ocr_policy_update",
        "llm.ocr.policy.update",
        request,
      );
    },
  };
}

export const llmWorkbenchRuntime =
  createLlmWorkbenchRuntime(invokeDesktopCommand);
