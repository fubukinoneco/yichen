import { DesktopRuntimeError } from "./desktop-runtime-error.js";

const COMPONENT_INSTANCE_CAPACITY_CODE =
  "component.instance_create_capacity_reached";

export function serverAuthorizationManagementErrorText(
  code: string,
): string | null {
  return code === "server.authorization_management_required" ||
    code === "server.authorization_legacy_roles_retired"
    ? "此旧入口不可修改当前共享权限。请到服务器“成员”或“分组与权限”页操作。"
    : null;
}

const RESOURCE_USE_ERROR_TEXT: Readonly<Record<string, string>> = {
  "remote.component_session_closed": "临时使用会话已结束，请重新打开组件。",
  "remote.component_access_denied":
    "临时实例已过期或不属于当前设备，请重新打开组件。",
  "remote.component_instance_unavailable": "临时实例已失效，请重新打开组件。",
  "remote.component_unavailable": "此组件未提供可用的远程执行入口。",
  "remote.component_adapter_unavailable": "对方未提供此组件的远程执行入口。",
  "remote.component_session_capacity_reached":
    "临时实例或会话数量已达上限，请关闭不再使用的实例后重试。",
  "remote.component_instance_capacity_reached":
    "远程临时实例数量已达上限，请关闭不再使用的实例后重试。",
  "remote.idempotency_expired":
    "这次操作的重试记录已过期，请读取最新状态后重新操作。",
  "remote.component_result_too_large":
    "组件内容超出单次网络传输上限，请减少内容后重试。",
  "remote.component_control_unsupported": "临时实例不支持此管理操作。",
  "component.view_instance_revision_conflict":
    "实例状态已经变化，请读取最新状态后重新打开。",
  "component.view_binding_revision_conflict":
    "视窗状态已经变化，请刷新后重试。",
  "component.view_instance_not_found": "实例已不存在，请重新打开组件。",
  "component.view_binding_not_found": "视窗已释放，请重新打开组件。",
  "component.view_access_denied": "此视窗不属于当前使用会话。",
  "remote.request_context_changed":
    "工作区或身份已切换，已忽略之前的操作结果。",
  "resource.use_prepare_expired": "临时准备已过期，请重新打开资源。",
  "resource.use_source_changed": "资源来源已发生变化，请重新打开资源。",
  "resource.use_target_changed": "所选资源已变化，请刷新资源列表后重试。",
  "resource.use_media_folder_queue_limit": "当前目录的媒体超过 1000 项，请缩小目录范围后再打开。",
  "multimedia.instance_capacity": "多媒体实例已达 5 个，请结束一个不再使用的实例后重试。",
  "multimedia.owner_changed": "身份或工作区已切换，请重新打开媒体。",
  "multimedia.instance_busy_or_changed": "媒体实例仍在处理当前操作，或所属工作区已改变，请稍后重试。",
  "multimedia.instance_end_failed": "媒体实例尚未结束，已保留现场，请重试。",
};

const LLM_WORKBENCH_ERROR_TEXT: Readonly<Record<string, string>> = {
  "llm.workbench.providers.models_required":
    "启用服务连接至少需要一个模型。请添加模型，或关闭此连接后再保存。",
  "llm.workbench.providers.model_invalid":
    "服务连接模型配置不正确，请检查模型 ID、服务商模型名、支持的操作及默认参数。",
  "llm.workbench.providers.models_duplicate":
    "服务连接内的模型 ID 重复，请为每个模型填写不同的 ID。",
  "llm.workbench.providers.base_url_invalid":
    "基础地址不正确，请填写 HTTP(S) 地址，且不要包含账号、密码、查询参数或片段。",
  "llm.workbench.providers.base_url_insecure":
    "使用 API 密钥的服务连接必须使用 HTTPS；只有本机回环地址允许 HTTP。",
  "llm.workbench.providers.adapter_unsupported":
    "当前工作台不支持此适配器，请检查适配器名称。",
  "llm.workbench.providers.authentication_invalid":
    "认证方式与适配器不匹配，请检查是否需要 API 密钥（Bearer）。",
  "llm.workbench.providers.concurrency_invalid":
    "每个服务连接的同时请求数上限必须是 1 到 32 之间的整数。",
  "llm.workbench.providers.channel_invalid":
    "服务连接配置不正确，请检查连接 ID、服务商、角色、高级选项和自带的联网搜索设置。",
  "llm.workbench.providers.credential_invalid":
    "API 密钥格式不正确，请填写非空密钥，不要包含空白字符。",
  "llm.workbench.providers.credential_required":
    "启用服务连接需要 API 密钥；请填写密钥，或取消启用后保存。",
  "llm.workbench.providers.credential_not_supported":
    "此服务连接不使用 API 密钥，请检查认证方式，不要提交密钥变更。",
  "llm.workbench.providers.auth_kind_immutable":
    "已有服务连接不能更改认证方式；请使用原认证方式，或新建服务连接。",
  "llm.workbench.providers.system_managed":
    "系统服务连接只读，不能修改或删除；请新建自己的服务连接。",
  "llm.workbench.providers.channel_not_found":
    "此服务连接已不存在，输入已保留，请核对最新服务连接目录后重新载入。",
  "llm.workbench.providers.receipt_capacity_exhausted":
    "服务连接变更记录已达上限，本次未保存；请联系维护人员处理，不要连续重试。",
  "llm.workbench.providers.request_invalid":
    "服务连接保存请求未通过校验，请检查服务连接、模型及密钥设置；输入已保留。",
  "llm.workbench.providers.active_tasks":
    "工作台仍有活动任务，服务连接变更需等待任务结束；请先核对上次保存状态，不要重复创建。",
  "llm.workbench.providers.revision_conflict":
    "服务连接目录版本已变化，输入已保留，请核对最新目录后重新载入。",
  "llm.workbench.providers.credential_conflict":
    "服务连接密钥版本已变化，输入已保留，请核对密钥状态后重新载入。",
  "llm.workbench.providers.settings_conflict":
    "服务连接变更与当前模型设置冲突，请先检查默认模型和允许的子模型。",
  "llm.workbench.providers.nonchat_unsupported":
    "当前环境只支持对话服务，请先关闭其他类型的服务连接再保存。",
  "llm.workbench.providers.partial_commit":
    "服务连接变更可能已部分写入，请核对服务连接与密钥状态，不要重复创建。",
  "llm.workbench.providers.idempotency_conflict":
    "服务连接保存请求与已有记录冲突，请核对最新状态后重新载入。",
  "llm.workbench.providers.rebuild_failed":
    "服务连接定义已写入，但运行时目录未同步；输入已保留，再次保存仅重试同一请求。",
  "llm.workbench.providers.unavailable":
    "服务连接目录或安全存储当前无法读取，请稍后刷新；不要重复提交未确认的保存。",
  settings_revision_conflict:
    "设置版本已变化，修改已保留，请核对最新设置后重试。",
  settings_patch_invalid:
    "设置参数不正确，请检查并发、上下文宽度及模型选择等字段的允许值。",
  settings_model_unavailable:
    "所选模型当前不可用或不支持对应任务，请检查服务连接是否启用并重新选择模型。",
  settings_authority_exceeded:
    "设置超出当前工作台允许的范围，请核对允许的子模型与子任务槽位设置后重试。",
  settings_apply_rejected:
    "设置变更未通过校验，修改已保留，请检查参数与模型是否可用。",
  settings_receipt_capacity_exhausted:
    "设置变更记录已达上限，本次未保存；请联系维护人员处理，不要连续重试。",
  control_idempotency_conflict:
    "设置保存请求与已有记录冲突，请核对最新设置后重新提交。",
  "llm.workbench.settings.request_invalid":
    "设置请求格式或参数不正确，请检查当前输入后重试。",
  "llm.workbench.web.settings_conflict":
    "搜索设置版本已变化，输入已保留，请核对最新设置后重试。",
  "llm.workbench.web.request_invalid":
    "搜索设置不正确，请检查后端、地区、结果数（1 到 20）和超时（2 到 60 秒）。",
  "llm.workbench.web.credential_conflict":
    "搜索凭据版本已变化，输入已保留，请核对最新凭据状态后重试。",
  "llm.workbench.web.credential_not_supported":
    "当前搜索后端无需凭据；请先选择 Brave Search API 再设置密钥。",
  "llm.workbench.web.active_tasks":
    "工作台仍有活动任务，本次搜索设置未保存；请等待任务结束后重试。",
  "llm.workbench.web.rebuild_failed":
    "搜索设置未通过运行时准备，本次未保存；请检查工作台状态后重试。",
  "llm.workbench.web.persisted_rebuild_failed":
    "搜索设置已写入，但运行时未能加载；请先刷新核对已保存设置，不要再次更新密钥。",
  "llm.workbench.web.apply_failed":
    "搜索设置保存失败，结果尚未确认；请先刷新核对设置与凭据状态，不要连续重试。",
  "llm.workbench.web.unavailable":
    "搜索设置服务或安全存储当前不可用，请稍后刷新。",
  "llm.workbench.ocr.settings_conflict":
    "OCR 开关设置版本已变化，修改已保留，请核对最新状态后重试。",
  "llm.workbench.ocr.policy_conflict":
    "文字识别模型（OCR）策略版本已变化，修改已保留，请刷新核对后重试。",
  "llm.workbench.ocr.request_invalid":
    "OCR 参数不正确，请检查超时、输入、输出及内存限制。",
  "llm.workbench.ocr.model_unknown":
    "未找到此 文字识别模型（OCR），请刷新模型目录后重新选择。",
  "llm.workbench.ocr.model_preparing":
    "文字识别模型（OCR）正在准备，请等待准备完成后重新检测。",
  "llm.workbench.ocr.model_preparation_timed_out":
    "文字识别模型（OCR）准备超时，请检查模型文件及磁盘空间后重新检测。",
  "llm.workbench.ocr.probe_required": "文字识别模型（OCR）尚未检测，请点击重新检测。",
  "llm.workbench.ocr.local_model_missing":
    "缺少 本机文字识别模型（OCR）文件，请检查安装包是否完整后重新检测。",
  "llm.workbench.ocr.python_dependency_missing":
    "缺少 文字识别（OCR）所需的运行环境（依赖），请检查安装包是否完整后重新检测。",
  "llm.workbench.ocr.worker_runtime_missing":
    "缺少 OCR 执行环境，请检查安装包是否完整后重新检测。",
  "llm.workbench.ocr.model_snapshot_changed":
    "文字识别模型（OCR）文件已变化，请重新检测以读取当前模型。",
  "llm.workbench.ocr.dependency_snapshot_changed":
    "文字识别（OCR）的运行环境（依赖）已变化，请重新检测以读取当前环境。",
  "llm.workbench.ocr.model_snapshot_disk_full":
    "磁盘空间不足，无法准备 文字识别模型（OCR）；请释放空间后重新检测。",
  "llm.workbench.ocr.model_snapshot_quota_exceeded":
    "文字识别模型（OCR）准备空间已达上限，请联系维护人员清理后重新检测。",
  "llm.workbench.ocr.model_unavailable":
    "文字识别模型（OCR）未通过可用性检测，请检查模型和执行环境后重新检测。",
  "llm.workbench.ocr.worker_unavailable":
    "OCR 执行进程无法启动，请检查执行环境后重新检测。",
  "llm.workbench.ocr.probe_response_invalid":
    "OCR 检测返回格式不正确，请重新检测；持续失败时联系维护人员。",
  "llm.workbench.ocr.probe_identity_mismatch":
    "OCR 检测结果与当前模型身份不一致，请重新检测，不要使用未确认的模型。",
  "llm.workbench.ocr.probe_failed":
    "OCR 检测未通过，请检查模型文件和执行环境后重新检测。",
  "llm.workbench.ocr.operation_failed":
    "OCR 操作失败，结果尚未确认；请刷新核对状态后重试。",
  "llm.workbench.ocr.model_snapshot_unavailable":
    "当前无法读取 文字识别模型（OCR）快照，请检查本地模型文件后重新检测。",
  "llm.workbench.ocr.deepseek_gpu_experimental":
    "此 OCR GPU 模型处于实验支持状态；检测可用后再执行识别。",
  "llm.workbench.ocr.worker_timed_out":
    "OCR 执行超时，请检查超时策略或缩小输入后重试。",
  "llm.workbench.ocr.resource_limit_exceeded":
    "OCR 执行超过资源限制，请缩小输入或检查内存策略后重试。",
  "llm.workbench.ocr.store_unavailable":
    "OCR 状态存储当前不可用，请稍后刷新核对状态。",
  "llm.workbench.ocr.policy_store_unavailable":
    "OCR 策略存储当前不可用，请稍后刷新核对策略。",
  "llm.workbench.ocr.credential_store_unavailable":
    "文字识别模型（OCR）快照存储当前不可用，请稍后重新检测。",
  "llm.workbench.ocr.runtime_not_started":
    "OCR 服务尚未启动，请等待工作台就绪后刷新。",
  "llm.workbench.ocr_runtime_unavailable":
    "OCR 服务当前无法连接，请等待工作台就绪后刷新。",
  "llm.workbench.runtime_not_started":
    "对话工作台尚未启动，请等待初始化完成后刷新。",
  "llm.workbench.runtime_unavailable":
    "当前无法连接 对话工作台，请检查运行状态后刷新。",
  "llm.workbench.chat_unconfigured":
    "对话工作台尚未配置可用的对话服务或默认模型。",
  "llm.workbench.operation_forbidden":
    "当前调用方无权执行此工作台操作，请检查授权。",
  "llm.workbench.request_invalid":
    "工作台请求格式或参数不正确，请检查输入后重试。",
  "llm.workbench.operation_failed":
    "工作台操作失败，结果尚未确认；请核对当前状态后重试。",
  "llm.workbench.not_ready": "工作台尚未就绪，请等待初始化完成后刷新。",
  "llm.workbench.not_running": "工作台当前未运行，请检查运行状态后重新连接。",
  "llm.workbench.identity_changed":
    "工作台身份或会话已变化，请刷新核对当前状态后重试。",
  "llm.workbench.protocol_timed_out":
    "工作台协议响应超时，操作结果尚未确认；请先核对最新状态，不要连续提交。",
  "llm.workbench.protocol_disconnected":
    "工作台连接已中断，操作结果尚未确认；请重新连接并核对状态，不要连续提交。",
  "llm.workbench.startup_failed":
    "工作台启动失败，请检查运行环境，修复后重新启动工作台。",
  "llm.workbench.response_invalid":
    "工作台返回格式不正确，操作结果尚未确认；请先刷新核对状态。",
  "llm.workbench.request_failed":
    "工作台未能完成请求，结果尚未确认；请核对当前状态后重试。",
  "llm.workbench.authentication_failed":
    "工作台认证失败，请检查当前授权及服务连接凭据。",
  "llm.workbench.request_timed_out":
    "工作台响应超时，操作结果尚未确认；请先核对最新状态，不要连续提交。",
  "llm.workbench.permission_denied":
    "当前调用方没有此工作台操作权限，请检查授权。",
  "llm.workbench.unauthorized": "当前调用方未获工作台授权，请检查授权。",
};

export function llmWorkbenchErrorText(
  code: string | null | undefined,
  fallback: string,
): string {
  if (!code) return fallback;
  const text = LLM_WORKBENCH_ERROR_TEXT[code];
  if (typeof text === "string") return text;
  // Codes are useful for diagnosis, but arbitrary exception text is not safe UI.
  return code.length <= 160 && /^[a-z][a-z0-9_.-]+$/u.test(code)
    ? `${fallback}（${code}）`
    : fallback;
}

export function formatComponentInstanceCapacityErrorText(
  maxInstances: unknown,
): string {
  if (
    typeof maxInstances !== "number" ||
    !Number.isSafeInteger(maxInstances) ||
    maxInstances <= 0
  ) {
    return "当前组件可创建实例已达上限，请先清理旧实例。";
  }
  return `当前组件可创建实例上限为${maxInstances}，已满，请先清理旧实例。`;
}

export function componentInstanceCapacityErrorText(
  cause: unknown,
): string | null {
  if (
    !(cause instanceof DesktopRuntimeError) ||
    cause.code !== COMPONENT_INSTANCE_CAPACITY_CODE
  ) {
    return null;
  }
  return formatComponentInstanceCapacityErrorText(
    cause.safeParams?.max_instances,
  );
}

export function runtimeErrorText(cause: unknown, fallback: string): string {
  const capacityText = componentInstanceCapacityErrorText(cause);
  if (capacityText !== null) return capacityText;
  const managementText = serverAuthorizationManagementErrorText(
    cause instanceof DesktopRuntimeError
      ? cause.code
      : cause instanceof Error
        ? cause.message
        : "",
  );
  if (managementText !== null) return managementText;
  if (!(cause instanceof DesktopRuntimeError)) return fallback;
  const resourceText = RESOURCE_USE_ERROR_TEXT[cause.code];
  return typeof resourceText === "string"
    ? resourceText
    : llmWorkbenchErrorText(cause.code, fallback);
}
