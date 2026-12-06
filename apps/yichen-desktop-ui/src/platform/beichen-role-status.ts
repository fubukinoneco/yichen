export type BeichenModelRoleStatus = Readonly<{
  enabled: boolean;
  channel_id: string | null;
  model_id: string | null;
  availability: "ready" | "disabled" | "unconfigured" | "unavailable";
  loaded: boolean | null;
  last_invoked_at: string | null;
  last_succeeded_at: string | null;
  last_failed_at: string | null;
  last_error_code: string | null;
}>;

export type BeichenLlmRoleStatus = Readonly<{
  schema_version: "1.0";
  captured_at: string;
  runtime: Readonly<{ status: string; generation: number | null }>;
  activity: Readonly<{
    state: "idle" | "running" | "failed";
    role:
      | "primary_chat"
      | "vision"
      | "tts"
      | "stt"
      | "embedding"
      | "rerank"
      | null;
    operation: string | null;
    channel_id: string | null;
    model_id: string | null;
    started_at: string | null;
  }>;
  roles: Readonly<
    Record<
      "primary_chat" | "vision" | "tts" | "stt" | "embedding" | "rerank",
      BeichenModelRoleStatus
    >
  >;
}>;
