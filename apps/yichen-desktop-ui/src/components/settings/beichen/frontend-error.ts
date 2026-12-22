type EmbeddedFrontendSurface = "beichen_settings";

const beichenFrontendFailureDetails: Readonly<Record<string, string>> = {
  "beichen.authentication_failed": "北辰中枢设置页面未通过身份验证",
  "beichen.data_root_unavailable": "北辰中枢的数据目录不可用",
  "beichen.frontend_response_invalid": "北辰中枢返回的设置页面地址无效",
  "beichen.frontend_unavailable": "北辰中枢的设置页面未启动，或暂时无法连接本机页面服务",
  "beichen.health_failed": "北辰中枢运行状态检查未通过",
  "beichen.not_running": "北辰中枢进程尚未运行",
  "beichen.personal_mode_required": "当前运行模式未开放个人北辰中枢",
  "beichen.protocol_disconnected": "桌面端与北辰中枢的连接已中断",
  "beichen.protocol_timed_out": "桌面端等待北辰中枢响应超时",
  "beichen.runtime_unavailable": "北辰中枢运行环境不可用",
  "beichen.spawn_failed": "北辰中枢进程创建失败",
  "beichen.startup_failed": "北辰中枢启动失败",
  "identity.authentication_required": "当前身份尚未登录",
};

function stableFrontendErrorCode(cause: unknown): string | null {
  let candidate: unknown = cause;
  if (cause instanceof Error) {
    candidate =
      "code" in cause && typeof cause.code === "string"
        ? cause.code
        : cause.message;
  } else if (cause !== null && typeof cause === "object" && "code" in cause) {
    candidate = cause.code;
  }
  if (
    typeof candidate !== "string" ||
    candidate.length > 128 ||
    !/^[a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+$/.test(candidate)
  ) {
    return null;
  }
  return candidate;
}

export function embeddedFrontendFailureMessage(
  surface: EmbeddedFrontendSurface,
  cause: unknown,
): string {
  void surface;
  const label = "北辰中枢设置";
  const code = stableFrontendErrorCode(cause);
  if (code === null) {
    return `${label}暂时不可用：未收到可诊断错误码`;
  }
  const detail = beichenFrontendFailureDetails[code] ?? "未能完成设置页面请求";
  return `${label}暂时不可用：${detail}（错误码：${code}）`;
}
