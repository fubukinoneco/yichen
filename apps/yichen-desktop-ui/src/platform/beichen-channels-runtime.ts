import { invokeDesktopCommand } from "./ipc-client.js";
import type { LlmWorkbenchCommandInvoker, LlmWorkbenchRuntimePort } from "./llm-workbench-runtime.js";

export type SearchChannelId = "local_no_api" | "deepseek_api";
export type SearchChannelConsumer = "beichen" | "workbench";

export type SearchChannelRow = Readonly<{
  channel_id: SearchChannelId;
  enabled: boolean;
  default_limit: number;
  request_timeout_seconds: number;
  credential_present: boolean;
  availability: "available" | "disabled" | "dormant";
}>;

export type BeichenSearchChannels = Readonly<{
  schema_version: "2.0";
  revision: number;
  channels: readonly SearchChannelRow[];
  primary: Readonly<Record<SearchChannelConsumer, SearchChannelId>>;
}>;

export type BeichenSearchMutation =
  | (Pick<SearchChannelRow, "channel_id" | "enabled" | "default_limit" | "request_timeout_seconds"> &
      Readonly<{ mutation_kind: "update_channel"; credential_value?: string }>)
  | Readonly<{ mutation_kind: "clear_channel_credential"; channel_id: "deepseek_api" }>
  | Readonly<{ mutation_kind: "set_primary"; consumer: SearchChannelConsumer; channel_id: SearchChannelId }>
  | Readonly<{ mutation_kind: "replace_policy"; backend: SearchChannelId; default_limit: number; request_timeout_seconds: number }>
  | Readonly<{ mutation_kind: "set_credential"; credential_value: string }>
  | Readonly<{ mutation_kind: "clear_credential" }>;

export type ChannelManagementPort = Pick<LlmWorkbenchRuntimePort,
  "providerManagementSnapshot" | "providerManagementApply" | "providerManagementTest">;
export type BeichenChannelsRuntime = ChannelManagementPort & Readonly<{
  searchSnapshot: () => Promise<BeichenSearchChannels>;
  searchApply: (expectedRevision: number, mutation: BeichenSearchMutation) => Promise<BeichenSearchChannels>;
}>;

export function createBeichenChannelsRuntime(invoke: LlmWorkbenchCommandInvoker): BeichenChannelsRuntime {
  return {
    providerManagementSnapshot: () => invoke("beichen_channels_snapshot", "beichen.channels.snapshot", {}),
    providerManagementApply: (expectedRevision, mutation, callerIdempotencyKey) =>
      invoke("beichen_channels_apply", "beichen.channels.apply", {
        expected_revision: expectedRevision, mutation,
        ...(callerIdempotencyKey === undefined ? {} : { caller_idempotency_key: callerIdempotencyKey }),
      }),
    providerManagementTest: (channelId, modelId) => invoke("beichen_channels_test", "beichen.channels.test", {
      channel_id: channelId, model_id: modelId,
    }),
    searchSnapshot: () => invoke("beichen_search_channels_snapshot", "beichen.search.channels.snapshot", {}),
    searchApply: (expectedRevision, mutation) => invoke("beichen_search_channels_apply", "beichen.search.channels.apply", {
      expected_revision: expectedRevision, ...mutation,
    }),
  };
}

export const beichenChannelsRuntime = createBeichenChannelsRuntime(invokeDesktopCommand);
