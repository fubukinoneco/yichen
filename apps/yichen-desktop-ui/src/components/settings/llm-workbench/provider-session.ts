import { llmWorkbenchErrorText } from "../../../core/runtime-error-text.js";
import type { ChannelManagementPort } from "../../../platform/beichen-channels-runtime.js";
import type { LlmWorkbenchProviderCatalogSnapshot, LlmWorkbenchProviderChannelProjection, LlmWorkbenchProviderMutation } from "../../../platform/llm-workbench-runtime.js";
import { settingsDiagnosticCode } from "../settings-diagnostic.js";
import { ROLE_DEFINITIONS, modelRoleDefinition, providerSupportsRole } from "./shared.js";
import { ProviderDraftValidationError, emptyProviderChannelDraft, providerChannelDraft, providerChannelPayload, providerErrorText, validateProviderChannelInput, type ProviderChannelDraft, type ProviderChannelRole, type ProviderProfile } from "./provider-draft.js";

const PROVIDER_INPUT_REJECTION_CODES = new Set(
  [
    "models_required",
    "model_invalid",
    "models_duplicate",
    "base_url_invalid",
    "base_url_insecure",
    "adapter_unsupported",
    "authentication_invalid",
    "concurrency_invalid",
    "channel_invalid",
    "credential_invalid",
    "credential_required",
    "credential_not_supported",
    "auth_kind_immutable",
    "system_managed",
    "channel_not_found",
    "receipt_capacity_exhausted",
  ].map((suffix) => `llm.workbench.providers.${suffix}`),
);
const BEICHEN_INPUT_REJECTION_CODES = new Set([
  "catalog_limit", "channel_invalid", "channel_operation_unsupported", "channel_not_found",
  "credential_invalid", "credential_not_supported", "management_unavailable", "system_channel_read_only",
].map((suffix) => `beichen.channels.${suffix}`));

export function beichenRoleChannels(catalog: LlmWorkbenchProviderCatalogSnapshot | null, role: ProviderChannelRole) {
  return catalog?.channels.filter((item) => item.channel.channel_role === role) ?? [];
}

export class ProviderChannelEditSession {
  private listeners = new Set<() => void>();
  private readEpoch = 0;
  private pending: {
    revision: number;
    mutation: Extract<LlmWorkbenchProviderMutation, {
      mutation_kind: "put_channel" | "remove_channel";
    }>;
    key: string;
  } | null = null;
  private state: {
    catalog: LlmWorkbenchProviderCatalogSnapshot | null;
    role: ProviderChannelRole;
    projection: LlmWorkbenchProviderChannelProjection | null;
    draft: ProviderChannelDraft | null;
    baselineRevision: number;
    editingNew: boolean;
    credentialValue: string;
    clearCredential: boolean;
    dirty: boolean;
    busy: boolean;
    locked: boolean;
    reconciliationRequired: boolean;
    error: string | null;
    diagnosticCode: string | null;
    notice: string | null;
  };

  constructor(catalog?: LlmWorkbenchProviderCatalogSnapshot, private readonly profile: ProviderProfile = "workbench", role: ProviderChannelRole = "chat") {
    this.state = {
      catalog: catalog ?? null,
      role,
      projection: null,
      draft: null,
      baselineRevision: catalog?.catalog_revision ?? 0,
      editingNew: false,
      credentialValue: "",
      clearCredential: false,
      dirty: false,
      busy: false,
      locked: false,
      reconciliationRequired: false,
      error: null,
      diagnosticCode: null,
      notice: null,
    };
    if (catalog) this.refresh(catalog);
  }

  getSnapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  private update(patch: Partial<typeof this.state>) {
    this.state = {
      ...this.state,
      ...(patch.error === null ? { diagnosticCode: null } : {}),
      ...patch,
    };
    for (const listener of this.listeners) listener();
  }
  private projectionFor(
    role: ProviderChannelRole,
    channelId?: string,
    catalog = this.state.catalog,
  ) {
    const channels = this.profile === "beichen" || role === "ocr"
      ? beichenRoleChannels(catalog, role)
      : catalog?.channels.filter((item) => providerSupportsRole(item, modelRoleDefinition(role))) ?? [];
    return (
      channels.find((item) => item.channel.channel_id === channelId) ??
      channels[0] ??
      null
    );
  }
  async load(runtime: ChannelManagementPort, { afterSave = false } = {}) {
    if (this.state.busy || this.pending !== null) return;
    const committed = afterSave ? this.state : undefined;
    const epoch = ++this.readEpoch;
    try {
      const catalog = await runtime.providerManagementSnapshot();
      if (epoch === this.readEpoch) this.refresh(catalog, committed);
    } catch (error) {
      if (epoch !== this.readEpoch) return;
      if (committed === undefined) this.fail(error);
      else if (committed === this.state)
        this.update({ notice: "服务连接已保存，暂时未能读取最新的连接列表。" });
    }
  }
  refresh(catalog: LlmWorkbenchProviderCatalogSnapshot, committed?: typeof this.state) {
    // A read racing a command must not undo its commit or reopen its draft.
    if (this.state.busy || this.pending !== null) return;
    if (catalog.catalog_revision < (this.state.catalog?.catalog_revision ?? 0))
      return;
    if (committed !== undefined) {
      const channelId = committed.projection?.channel.channel_id;
      this.update({
        catalog,
        ...(this.state === committed && channelId !== undefined
          ? this.committedSelection(catalog, channelId)
          : {}),
      });
      return;
    }
    this.update({ catalog });
    if (this.state.dirty || this.state.editingNew) return;
    this.select(this.state.role, this.state.projection?.channel.channel_id);
  }
  private selection(
    role: ProviderChannelRole,
    projection: LlmWorkbenchProviderChannelProjection | null,
    catalog = this.state.catalog,
  ) {
    return {
      role,
      projection,
      draft: projection ? providerChannelDraft(projection, this.profile) : null,
      baselineRevision: catalog?.catalog_revision ?? 0,
      editingNew: false,
      credentialValue: "",
      clearCredential: false,
      dirty: false,
      error: null,
      notice: null,
    };
  }
  private committedSelection(catalog: LlmWorkbenchProviderCatalogSnapshot, channelId: string) {
    const projection = catalog.channels.find(
      (item) => item.channel.channel_id === channelId,
    ) ?? null;
    let role = this.state.role;
    if (this.profile === "workbench" && projection && role !== "ocr" &&
      !providerSupportsRole(projection, modelRoleDefinition(role))) {
      role = ROLE_DEFINITIONS.find(
        (item) => item.key === projection.channel.channel_role,
      )?.key ?? role;
    }
    return {
      ...this.selection(role, projection, catalog),
      // Replay can confirm the old write against a newer catalog without this channel.
      notice: projection ? "服务连接已保存" : "已确认上次保存成功，但当前列表已没有此连接",
    };
  }
  select(role: ProviderChannelRole, channelId?: string) {
    if (this.state.busy || this.state.locked) return;
    this.update(this.selection(role, this.projectionFor(role, channelId)));
  }
  create() {
    if (this.state.busy || this.state.locked || this.state.role === "ocr") return;
    const draft = emptyProviderChannelDraft(this.state.role);
    this.update({
      projection: null,
      draft: this.profile === "beichen" && this.state.role === "video_generation" ? { ...draft, adapter: "glm" } : draft,
      baselineRevision: this.state.catalog?.catalog_revision ?? 0,
      editingNew: true,
      credentialValue: "",
      clearCredential: false,
      dirty: true,
      error: null,
      notice: null,
    });
  }
  edit(draft: ProviderChannelDraft) {
    if (this.state.busy || this.state.locked) return;
    this.update({
      draft,
      dirty: true,
      error: null,
      notice: null,
      ...(draft.auth_kind === "none"
        ? { credentialValue: "", clearCredential: false }
        : {}),
    });
  }
  editCredential(value: string) {
    if (this.state.busy || this.state.locked) return;
    this.update({
      credentialValue: value,
      clearCredential: false,
      dirty: true,
      error: null,
      notice: null,
    });
  }
  toggleClearCredential() {
    if (this.state.busy || this.state.locked) return;
    this.update({
      clearCredential: !this.state.clearCredential,
      credentialValue: "",
      dirty: true,
      error: null,
      notice: null,
    });
  }
  fail(error: unknown) {
    this.update({
      error: providerErrorText(error),
      diagnosticCode: settingsDiagnosticCode(error),
    });
  }
  reload(catalog: LlmWorkbenchProviderCatalogSnapshot) {
    if (this.state.busy) return;
    this.pending = null;
    this.update({
      catalog,
      locked: false,
      reconciliationRequired: false,
      dirty: false,
      editingNew: false,
    });
    this.select(this.state.role, this.state.projection?.channel.channel_id);
  }
  async discardAndReload(runtime: ChannelManagementPort) {
    if (this.state.busy) return;
    this.readEpoch += 1;
    this.update({ busy: true });
    try {
      const catalog = await runtime.providerManagementSnapshot();
      if (
        catalog.catalog_revision < (this.state.catalog?.catalog_revision ?? 0)
      )
        throw new ProviderDraftValidationError(
          "读取到较旧的连接列表，草稿已保留，请稍后重试。",
        );
      this.update({ busy: false });
      this.reload(catalog);
    } catch (error) {
      this.update({ busy: false });
      this.fail(error);
    }
  }
  async save(runtime: ChannelManagementPort): Promise<boolean> {
    if (
      this.state.busy ||
      this.state.reconciliationRequired ||
      !this.state.draft ||
      this.state.projection?.channel.system_managed ||
      this.state.role === "ocr"
    )
      return false;
    if (this.pending === null) {
      try {
        const channel = providerChannelPayload(this.state.draft, this.profile, this.state.projection?.channel.models);
        if (this.profile === "workbench") validateProviderChannelInput(channel);
        else if (this.state.editingNew && this.state.catalog?.channels.some((item) => item.channel.channel_id === channel.channel_id)) {
          throw new ProviderDraftValidationError("此连接 ID 已存在，请选择现有连接或更换 ID。");
        }
        const action = this.state.clearCredential
          ? "clear"
          : this.state.credentialValue.length > 0
            ? "set"
            : "keep";
        if (
          this.profile === "workbench" && channel.enabled &&
          channel.auth_kind === "bearer" &&
          (action === "clear" ||
            (action === "keep" &&
              !this.state.projection?.credential?.credential_present))
        ) {
          throw new ProviderDraftValidationError(
            "此连接的模型需要 API 密钥。请填写密钥，或先移除模型，再只保存连接信息。",
          );
        }
        if (
          action === "set" &&
          (/\s/u.test(this.state.credentialValue) ||
            Array.from(this.state.credentialValue).length > 8192)
        ) {
          throw new ProviderDraftValidationError(
            "API 密钥不能包含空白字符，且长度不能超过 8192 个字符。",
          );
        }
        this.pending = {
          revision: this.state.baselineRevision,
          key: `provider-save-${globalThis.crypto.randomUUID()}`,
          mutation: {
            mutation_kind: "put_channel",
            channel,
            credential_action: action,
            ...(action === "keep"
              ? {}
              : {
                  expected_credential_generation:
                    this.state.projection?.credential?.generation ?? 0,
                }),
            ...(action === "set"
              ? { credential_value: this.state.credentialValue }
              : {}),
          },
        };
      } catch (error) {
        this.fail(error);
        return false;
      }
    }
    return this.commit(runtime);
  }
  async remove(runtime: ChannelManagementPort): Promise<boolean> {
    if (
      this.state.busy ||
      this.state.locked ||
      !this.state.projection ||
      this.state.projection.channel.system_managed
    )
      return false;
    this.pending = {
      revision: this.state.baselineRevision,
      key: `provider-remove-${globalThis.crypto.randomUUID()}`,
      mutation: {
        mutation_kind: "remove_channel",
        channel_id: this.state.projection.channel.channel_id,
      },
    };
    return this.commit(runtime);
  }
  private async commit(runtime: ChannelManagementPort): Promise<boolean> {
    const request = this.pending;
    if (request === null) return false;
    this.readEpoch += 1;
    this.update({ busy: true, locked: true, error: null, notice: null });
    try {
      const result = await runtime.providerManagementApply(
        request.revision,
        request.mutation,
        request.key,
      );
      this.readEpoch += 1;
      const catalog = result.catalog.snapshot;
      const mutation = request.mutation;
      if (this.profile === "beichen") {
        const { receipt, disposition } = result.catalog;
        const id = mutation.mutation_kind === "put_channel" ? mutation.channel.channel_id : mutation.channel_id;
        if (!["applied", "no-change", "replayed"].includes(disposition) ||
          receipt.mutation_kind !== mutation.mutation_kind || receipt.channel_id !== id ||
          receipt.expected_revision !== request.revision || typeof receipt.catalog_revision !== "number" ||
          receipt.catalog_revision < request.revision || catalog.catalog_revision < receipt.catalog_revision ||
          result.runtime.catalog_revision !== catalog.catalog_revision) {
          throw new Error("beichen.channels.response_unconfirmed");
        }
      }
      const role = this.state.role;
      const selection = mutation.mutation_kind === "put_channel"
        ? this.committedSelection(catalog, mutation.channel.channel_id)
        : {
            ...this.selection(role, this.projectionFor(role, undefined, catalog), catalog),
            notice: "服务连接已删除",
          };
      this.pending = null;
      this.update({
        ...selection,
        catalog,
        busy: false,
        locked: false,
        reconciliationRequired: false,
      });
      // The immediate receipt can predate normalization of the persisted channel fields.
      if (mutation.mutation_kind === "put_channel" && selection.projection !== null
          && result.catalog.disposition !== "replayed") {
        void this.load(runtime, { afterSave: true });
      }
      return true;
    } catch (error) {
      this.readEpoch += 1;
      const code =
        typeof error === "object" && error !== null && "code" in error
          ? String(error.code)
          : "";
      const replayConflict = code.endsWith(".idempotency_conflict");
      const reconciliationRequired =
        code.endsWith(".partial_commit") || replayConflict;
      // Only an explicit pre-commit rejection permits a new command. Lost replies
      // and publication failures must replay the exact same request and key.
      const rejected =
        /\.(revision_conflict|credential_conflict|settings_conflict|nonchat_unsupported|request_invalid|permission_denied|unauthorized)$/.test(
          code,
        ) || PROVIDER_INPUT_REJECTION_CODES.has(code) || BEICHEN_INPUT_REJECTION_CODES.has(code);
      if (rejected) this.pending = null;
      this.update({
        busy: false,
        locked: !rejected,
        reconciliationRequired,
        diagnosticCode: settingsDiagnosticCode(error),
        error: replayConflict
          ? "保存请求与已提交记录或密钥版本冲突。输入已保留，请核对最新状态后重新载入。"
          : reconciliationRequired
            ? "可能已保存部分内容，但还不能确认是否全部保存。输入已保留。请核对服务连接和密钥的状态，不要重复创建。"
            : rejected
              ? providerErrorText(error)
              : code === "llm.workbench.providers.rebuild_failed"
                ? llmWorkbenchErrorText(code, "服务连接配置未能启用")
                : code === "llm.workbench.providers.active_tasks"
                  ? "工作台仍有活动任务，保存结果尚未确认，输入已保留。任务结束后再次保存只会重试同一请求，请勿重复创建。"
                  : "保存结果尚未确认，输入已保留。再次保存只会重试同一请求，不会重复更新密钥。",
      });
      return false;
    }
  }
}
