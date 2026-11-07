export function canonicalFileOpenFailure(error: unknown): Readonly<{ message: string; retryable: boolean }> {
  const code = typeof error === "string" ? error : error && typeof error === "object" && "code" in error ? String(error.code)
    : error instanceof Error ? error.message : "";
  if (["local_files.conflict", "local_files.stale_reference", "local_files.not_found", "media_source.reference_invalid", "transfer.conflict"].includes(code))
    return { message: "文件或目录读取位置已失效，请刷新文件列表后重新打开。", retryable: false };
  if (["local_files.denied", "transfer.denied", "transfer.revoked", "transfer.expired", "remote.capability_forbidden"].includes(code))
    return { message: "当前没有下载或使用此播放器的资格，请检查原来源权限。", retryable: false };
  if (["component.port_retired", "component.port_scope_invalid", "remote.request_context_changed", "component.music_player.projection_suspended",
    "component.video_player.projection_stale", "component.video_player.suspended"].includes(code))
    return { message: "原来源或媒体视图已改变，请重新打开文件。", retryable: false };
  if (["transfer.integrity", "media_source.unsupported_format", "media_source.request_invalid", "media_source.response_invalid",
    "transfer.invalid_request", "transfer.invalid_state", "remote.idempotency_conflict"].includes(code))
    return { message: "媒体格式或文件校验不符合要求，请查询原任务。", retryable: false };
  return { message: "原媒体操作尚未完成，请查询原传输任务或重试原请求。", retryable: true };
}
