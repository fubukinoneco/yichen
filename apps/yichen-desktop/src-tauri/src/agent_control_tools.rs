//! YiChen native control tools registered for the Beichen hub.
//!
//! The Beichen hub discovers tools through its progressive-disclosure query
//! capabilities (`yichen_search_tools` / `yichen_describe_tool`), then invokes
//! them through `yichen_invoke_tool`. This package only exposes the bridge
//! endpoint that lives in the desktop process; it is intentionally not
//! advertised as a routine tool.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{
    ConfirmationRisk, ErrorCategory, ErrorEnvelope, ErrorSeverity, ResourceAttentionDisposition,
    ResourceControlPlaneCursor, ResourceControlPlaneListFilter, ResourceControlPlaneListRequest,
    ResourceControlPlaneTaskCursor, ResourceControlPlaneTaskListRequest,
    ResourceIndexReviewSaveRequest, ResourceManagerStage2StartRequest, ResourceReviewCursor,
    ResourceReviewDraftPayload, ResourceReviewEventListFilter, ResourceReviewListFilter,
    ResourceReviewQuarantineRequest, ResourceReviewSlotPredicate, ResourceReviewSlotState,
    ResourceReviewStage, ResourceReviewState, ResourceTaskStage, ResourceTaskState,
    ResourceUseIdRequest, ResourceUsePrepareRequest, Retryability, YichenToolCallStatus,
    YichenToolConfirmationPolicy, YichenToolDefinition, YichenToolExecutionLimits,
    YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage, YichenToolSideEffect,
    YichenToolWorkspaceScope,
};
use yichen_resource::stage3::RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES;
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};

const PACKAGE_ID: &str = "yichen.agent_control";
const PROVIDER_MODULE: &str = "module.agent_control";
const MANUAL_REF: &str = "manual.agent_control";
const VERSION: &str = "0.21.0";
const PACKAGE_SUMMARY: &str = "易辰框架原生接口；page_capture 用于获取易辰主前端当前页面图像，不截电脑屏幕或视觉模块目标。其他原生操作按原有授权开放，先读取具体工具定义。";
const NATIVE_CONTROL_PERMISSION: &str = "agent_control.native";

pub(crate) fn apply_framework_capture_visibility(
    visibility: &mut yichen_tool_registry::YichenToolVisibilityContext,
) {
    visibility
        .granted_permissions
        .remove(NATIVE_CONTROL_PERMISSION);
    if visibility.workspace_scope != YichenToolWorkspaceScope::Personal
        || visibility.identity_kind != YichenToolIdentityKind::FormalDevice
    {
        return;
    }
    let native_was_visible = visibility
        .visible_provider_modules
        .as_ref()
        .is_none_or(|modules| modules.contains(PROVIDER_MODULE));
    if native_was_visible {
        visibility
            .granted_permissions
            .insert(NATIVE_CONTROL_PERMISSION.to_owned());
    }
    if let Some(modules) = visibility.visible_provider_modules.as_mut() {
        modules.insert(PROVIDER_MODULE.to_owned());
    }
}

const COMPUTER_USE_PACKAGE_ID: &str = "yichen.computer_use";
const COMPUTER_USE_PROVIDER: &str = crate::beichen_computer_use::PROVIDER;
const COMPUTER_USE_MANUAL: &str = "manual.computer_use";
const COMPUTER_USE_VERSION: &str = "0.3.0";
const COMPUTER_USE_CAPTURE_TOOL_ID: &str = "yichen.computer_use.capture";
const COMPUTER_USE_ACCESS_TOOL_ID: &str = "yichen.computer_use.request_access";
const COMPUTER_USE_ENTER_TOOL_ID: &str = "yichen.computer_use.enter";
const COMPUTER_USE_STATUS_TOOL_ID: &str = "yichen.computer_use.status";
const COMPUTER_USE_STOP_TOOL_ID: &str = "yichen.computer_use.stop";
const COMPUTER_USE_HOTKEY_TOOL_ID: &str = "yichen.computer_use.hotkey";
const COMPUTER_USE_POINTER_CLICK_TOOL_ID: &str = "yichen.computer_use.pointer_click";
const COMPUTER_USE_POINTER_MOVE_TOOL_ID: &str = "yichen.computer_use.pointer_move";
const COMPUTER_USE_SCROLL_TOOL_ID: &str = "yichen.computer_use.scroll";
const COMPUTER_USE_TEXT_INPUT_TOOL_ID: &str = "yichen.computer_use.text_input";

pub const AGENT_STATUS_TOOL_ID: &str = "yichen.agent_control.status";
pub const AGENT_DIAGNOSTICS_TOOL_ID: &str = "yichen.agent_control.diagnostics";
pub const AGENT_NETWORK_TIMING_CAPTURE_TOOL_ID: &str =
    "yichen.agent_control.network_timing_capture";
pub const AGENT_NETWORK_TIMING_TOOL_ID: &str = "yichen.agent_control.network_timing";
pub const AGENT_COMPONENT_INSTANCES_TOOL_ID: &str = "yichen.agent_control.component_instances";
pub const AGENT_WORKBENCH_TASKS_TOOL_ID: &str = "yichen.agent_control.workbench_tasks";
pub const AGENT_WORKBENCH_TASK_TOOL_ID: &str = "yichen.agent_control.workbench_task";
pub const AGENT_WORKBENCH_TASK_CANCEL_TOOL_ID: &str = "yichen.agent_control.workbench_task_cancel";
pub const AGENT_WORKBENCH_TIMING_CAPTURE_TOOL_ID: &str =
    "yichen.agent_control.workbench_timing_capture";
pub const AGENT_WORKBENCH_TIMING_TOOL_ID: &str = "yichen.agent_control.workbench_timing";
pub const AGENT_BEICHEN_WORKBENCH_DELIVERY_TOOL_ID: &str =
    "yichen.agent_control.beichen_workbench_delivery";
pub const AGENT_WORKBENCH_THREAD_RELEASE_TOOL_ID: &str =
    "yichen.agent_control.workbench_thread_release";
pub const AGENT_CAPABILITY_REGISTRY_DIAGNOSTICS_TOOL_ID: &str =
    "yichen.agent_control.capability_registry_diagnostics";
pub const AGENT_COGNITION_DIAGNOSTICS_TOOL_ID: &str = "yichen.agent_control.cognition_diagnostics";
pub const AGENT_COGNITION_CHAIN_CAPTURE_TOOL_ID: &str =
    "yichen.agent_control.cognition_chain_capture";
pub const AGENT_COGNITION_CHAIN_TOOL_ID: &str = "yichen.agent_control.cognition_chain";
pub const AGENT_XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_TOOL_ID: &str =
    "yichen.agent_control.xingshi_formal_failure_diagnostic";
pub const AGENT_PERSONAL_LINK_DIAGNOSTICS_TOOL_ID: &str =
    "yichen.agent_control.personal_link_diagnostics";
pub const AGENT_BEICHEN_CONVERSATION_DIAGNOSTICS_TOOL_ID: &str =
    "yichen.agent_control.beichen_conversation_diagnostics";
pub const AGENT_WORKBENCH_DIAGNOSTICS_TOOL_ID: &str = "yichen.agent_control.workbench_diagnostics";
pub const AGENT_INDEX_ACTIVITY_TOOL_ID: &str = "yichen.agent_control.resource_index_activity";
pub const AGENT_INDEX_READY_TOOL_ID: &str = "yichen.agent_control.resource_index_ready";
pub const AGENT_INDEX_START_TOOL_ID: &str = "yichen.agent_control.resource_index_start";
pub const AGENT_INDEX_FORCE_TOOL_ID: &str = "yichen.agent_control.resource_index_force";
pub const AGENT_INDEX_CANCEL_TOOL_ID: &str = "yichen.agent_control.resource_index_cancel";
pub const AGENT_PAGE_CAPTURE_TOOL_ID: &str = "yichen.agent_control.page_capture";
pub const AGENT_CONTROL_PLANE_DETAIL_TOOL_ID: &str =
    "yichen.agent_control.resource_control_plane_detail";
pub const AGENT_CONTROL_PLANE_LIST_TOOL_ID: &str =
    "yichen.agent_control.resource_control_plane_list";
pub const AGENT_CONTROL_PLANE_TASK_LIST_TOOL_ID: &str =
    "yichen.agent_control.resource_control_plane_task_list";
pub const AGENT_RESOURCE_FILE_IMPORT_TOOL_ID: &str = "yichen.agent_control.resource_file_import";
pub const AGENT_REVIEW_CLAIM_TOOL_ID: &str = "yichen.agent_control.resource_review_claim";
pub const AGENT_REVIEW_DETAIL_TOOL_ID: &str = "yichen.agent_control.resource_review_detail";
pub const AGENT_REVIEW_DRAFT_SAVE_TOOL_ID: &str = "yichen.agent_control.resource_review_draft_save";
pub const AGENT_REVIEW_EVENTS_TOOL_ID: &str = "yichen.agent_control.resource_review_events";
pub const AGENT_REVIEW_LIST_TOOL_ID: &str = "yichen.agent_control.resource_review_list";
pub const AGENT_REVIEW_PUBLISH_TOOL_ID: &str = "yichen.agent_control.resource_review_publish";
pub const AGENT_REVIEW_QUARANTINE_TOOL_ID: &str = "yichen.agent_control.resource_review_quarantine";
pub const AGENT_REVIEW_RECONCILE_TOOL_ID: &str = "yichen.agent_control.resource_review_reconcile";
pub const AGENT_REVIEW_REJECT_TOOL_ID: &str = "yichen.agent_control.resource_review_reject";
pub const AGENT_REVIEW_RELEASE_TOOL_ID: &str = "yichen.agent_control.resource_review_release";
pub const AGENT_REVIEW_RETURN_TOOL_ID: &str = "yichen.agent_control.resource_review_return";
pub const AGENT_STAGE1_REVIEW_LOAD_TOOL_ID: &str =
    "yichen.agent_control.resource_stage1_review_load";
pub const AGENT_STAGE1_REVIEW_SAVE_TOOL_ID: &str =
    "yichen.agent_control.resource_stage1_review_save";
pub const AGENT_STAGE2_CANCEL_TOOL_ID: &str = "yichen.agent_control.resource_stage2_cancel";
pub const AGENT_STAGE2_PAUSE_TOOL_ID: &str = "yichen.agent_control.resource_stage2_pause";
pub const AGENT_STAGE2_RESUME_TOOL_ID: &str = "yichen.agent_control.resource_stage2_resume";
pub const AGENT_STAGE2_RETRY_TOOL_ID: &str = "yichen.agent_control.resource_stage2_retry";
pub const AGENT_STAGE2_START_TOOL_ID: &str = "yichen.agent_control.resource_stage2_start";
pub const AGENT_STAGE2_STATUS_TOOL_ID: &str = "yichen.agent_control.resource_stage2_status";
pub const AGENT_STAGE3_OCR_CAPABILITIES_TOOL_ID: &str =
    "yichen.agent_control.resource_stage3_ocr_capabilities";
pub const AGENT_STAGE3_SETTINGS_TOOL_ID: &str = "yichen.agent_control.resource_stage3_settings";
pub const AGENT_RESOURCE_USE_STATUS_TOOL_ID: &str = "yichen.agent_control.resource_use_status";
pub const AGENT_RESOURCE_USE_PREPARE_TOOL_ID: &str = "yichen.agent_control.resource_use_prepare";
pub const AGENT_RESOURCE_USE_COMMIT_TOOL_ID: &str = "yichen.agent_control.resource_use_commit";
pub const AGENT_RESOURCE_USE_CANCEL_TOOL_ID: &str = "yichen.agent_control.resource_use_cancel";
pub const AGENT_EXTERNAL_LOGIN_STATUS_TOOL_ID: &str = "yichen.agent_control.external_login_status";
pub const AGENT_EXTERNAL_LOGIN_START_TOOL_ID: &str = "yichen.agent_control.external_login_start";
pub const AGENT_EXTERNAL_LOGIN_POLL_TOOL_ID: &str = "yichen.agent_control.external_login_poll";
pub const AGENT_EXTERNAL_LOGIN_CANCEL_TOOL_ID: &str = "yichen.agent_control.external_login_cancel";

const MAX_RESOURCE_REVIEW_DRAFT_BODY_BYTES: usize = 512 * 1024;
const MAX_STAGE1_REVIEW_SAVE_BODY_BYTES: usize = 512 * 1024;

#[must_use]
pub fn agent_control_tool_package() -> YichenToolPackage {
    let mut package = YichenToolPackage {
        package_id: PACKAGE_ID.to_owned(),
        version: VERSION.to_owned(),
        display_name: "易辰原生控制接口".to_owned(),
        summary: PACKAGE_SUMMARY.to_owned(),
        manual_ref: MANUAL_REF.to_owned(),
        provider_module: PROVIDER_MODULE.to_owned(),
        tools: vec![
            definition(
                AGENT_BEICHEN_CONVERSATION_DIAGNOSTICS_TOOL_ID,
                "北辰会话工具失败诊断",
                "按当前身份和工作区的一条原生会话 request_id 读取 v2 有界诊断，包含浏览器租约类型、同引用匹配和清理回执状态；不返回提示词、参数值、租约或原始 trace。",
                conversation_diagnostics_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_BEICHEN_WORKBENCH_DELIVERY_TOOL_ID,
                "北辰工作台交付诊断",
                "按 execution_ref 读取当前身份的北辰工作台交付闭环安全诊断；不返回调用方身份、任务内容或原始错误。",
                workbench_task_ref_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_WORKBENCH_THREAD_RELEASE_TOOL_ID,
                "工作台最终线程回收诊断",
                "按 execution_ref 对当前身份和工作区做一次实时只读线程状态查询；不触发维护、释放或重试，不返回内部线程、Run 或任务标识。",
                workbench_task_ref_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_PERSONAL_LINK_DIAGNOSTICS_TOOL_ID,
                "个人设备接入诊断",
                "按精确link_id或已知peer工作区引用只读当前身份的接入阶段和本地同人映射，不返回邀请、密钥或对方身份。未知和未完成不算就绪。",
                json!({"type":"object", "additionalProperties":false,
                    "required":["link_ref"], "properties":{"link_ref":{
                        "type":"string", "minLength":1, "maxLength":128,
                        "pattern":"^[A-Za-z0-9][A-Za-z0-9._:-]*$"}}}),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_COGNITION_CHAIN_CAPTURE_TOOL_ID,
                "认知链路定向捕获",
                "显式开启当前身份和工作区一条计划request_id的五分钟内存捕获；可选conversation、formal_commit或recovery_cache；不执行请求、不覆盖活跃捕获。",
                cognition_chain_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_COGNITION_CHAIN_TOOL_ID,
                "认知链路证据读取",
                "按原request_id和target读取显式捕获的会话、正式提交或恢复安全元数据；不启动捕获或恢复，不读取正文或原始账本。",
                cognition_chain_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_COGNITION_DIAGNOSTICS_TOOL_ID,
                "认知运行诊断",
                "只读当前身份和工作区已绑定的认知运行健康及恢复暂存计数；不启动调度器，不返回认知内容，过期或不可读的数据不填零。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_TOOL_ID,
                "行识正式认知失败诊断",
                "按 formal_run_id 只读当前身份和工作区的正式运行、队列修订、失败步骤与有界脱敏错误。模型内调用不会重入北辰 sidecar；typed terminal 未读取不表示错误不存在，本诊断不启动认知链捕获并明确返回 not_captured。",
                xingshi_formal_failure_diagnostic_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_CAPABILITY_REGISTRY_DIAGNOSTICS_TOOL_ID,
                "实时能力目录诊断",
                "读取当前身份和工作区在真实工具网关中的可见目录 generation、hash 与有界计数；不返回权限上下文、工具定义或提示词。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_COMPONENT_INSTANCES_TOOL_ID,
                "组件实例与命令队列",
                "读取当前身份和工作区的组件生命周期、状态投影可用性与脱敏命令队列计数。",
                component_instances_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_DIAGNOSTICS_TOOL_ID,
                "读取诊断日志",
                "按上限、游标和可选错误过滤读取有界组件运行时诊断账本；Workbench 进程与近期运行失败由工作台诊断工具提供。",
                diagnostics_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_EXTERNAL_LOGIN_CANCEL_TOOL_ID,
                "取消外部资源扫码登录",
                "取消指定的身份绑定二维码登录会话，不删除已有渠道凭据。",
                external_login_poll_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_EXTERNAL_LOGIN_POLL_TOOL_ID,
                "轮询外部资源登录",
                "轮询已获授权的二维码登录会话；成功时由易辰安全保存该身份的渠道凭据。",
                external_login_poll_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_EXTERNAL_LOGIN_START_TOOL_ID,
                "启动外部资源扫码登录",
                "为指定外部资源渠道启动身份绑定的二维码登录会话，不接受账号密码。",
                external_login_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_EXTERNAL_LOGIN_STATUS_TOOL_ID,
                "外部资源登录状态",
                "读取指定外部资源渠道的脱敏登录状态。",
                external_login_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_NETWORK_TIMING_TOOL_ID,
                "读取网络设置阶段耗时",
                "按精确 command_id 只读已显式捕获的网络更新阶段和安全错误码，不返回端口、地址、身份、路径或防火墙规则；读取不会开启采集。",
                network_timing_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_NETWORK_TIMING_CAPTURE_TOOL_ID,
                "开启一次网络设置时序捕获",
                "显式捕获当前身份和工作区的下一次网络设置更新，仅十分钟内存留存；不更新设置、不启动监听，已有捕获忙碌时不覆盖。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_PAGE_CAPTURE_TOOL_ID,
                "捕获当前易辰页面",
                "获取易辰主前端当前页面图像的通用辅助工具，与视觉模块无关；仅截固定 main WebView，不截 Windows 屏幕或另选窗口，返回受管图像附件，不接受路径、句柄或坐标。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_CONTROL_PLANE_DETAIL_TOOL_ID,
                "资源三阶段控制详情",
                "按 resource_id 读取当前身份的一项三阶段审核槽与任务详情；身份由桌面注入。",
                resource_control_plane_detail_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_CONTROL_PLANE_LIST_TOOL_ID,
                "资源三阶段控制列表",
                "按三槽状态与任务条件读取当前身份的有界资源控制页；身份由桌面注入。",
                resource_control_plane_list_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_CONTROL_PLANE_TASK_LIST_TOOL_ID,
                "跨资源三阶段任务列表",
                "按阶段、状态和关注级别读取当前身份的有界三阶段任务页；身份由桌面注入。",
                resource_control_plane_task_list_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_RESOURCE_FILE_IMPORT_TOOL_ID,
                "导入收件箱文本文件",
                "将原生控制接口私有收件箱中的一个已围栏文本文件导入当前身份的正式资源目录。",
                resource_file_import_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_INDEX_ACTIVITY_TOOL_ID,
                "资源索引活动",
                "读取资源索引批次活动、控制意图语义，以及终态 Stage1 运行与脱敏工作台错误链的关联。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_INDEX_CANCEL_TOOL_ID,
                "取消资源索引",
                "取消指定批次的资源索引任务。",
                cancel_index_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_INDEX_FORCE_TOOL_ID,
                "强制重索引所选资源",
                "对选中的资源包/资源项强制重新索引（先读取就绪状态获取 entry_id 与修订号）。",
                force_index_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_INDEX_READY_TOOL_ID,
                "资源索引就绪状态",
                "读取目录作用域、方案修订、绑定修订与资源清单，用于构造索引请求。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_INDEX_START_TOOL_ID,
                "启动资源索引",
                "向资源管理器提交一次索引请求（需要完整请求字段，建议先读取活动与绑定信息）。",
                start_index_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_CLAIM_TOOL_ID,
                "领取统一审核项",
                "按 review_id、修订号和有界租约领取审核项；身份和当前时间由桌面注入。",
                review_claim_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_DETAIL_TOOL_ID,
                "统一审核详情",
                "读取当前身份的一项统一审核详情和结构化候选草稿。",
                review_id_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_REVIEW_DRAFT_SAVE_TOOL_ID,
                "保存统一审核草稿",
                "以候选摘要和草稿修订 CAS 保存有界结构化审核草稿；身份和更新时间由桌面注入。",
                review_draft_save_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_EVENTS_TOOL_ID,
                "统一审核事件",
                "按稳定游标读取当前身份的一项审核事件页。",
                review_events_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_REVIEW_LIST_TOOL_ID,
                "统一审核列表",
                "按阶段、状态和资源条件读取当前身份的有界统一审核页。",
                review_list_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_REVIEW_PUBLISH_TOOL_ID,
                "发布统一审核项",
                "使用审核头、草稿、决策和发布四个修订围栏发布审核项；身份和时间由桌面注入。",
                review_publish_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_QUARANTINE_TOOL_ID,
                "隔离异常审核行",
                "按列表返回的来源、记录标签、修订和指纹显式隔离一条异常审核行。",
                review_quarantine_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_RECONCILE_TOOL_ID,
                "调和统一审核项",
                "使用完整审核头修订围栏恢复发布中或完整性阻断的审核项。",
                review_reconcile_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_REJECT_TOOL_ID,
                "拒绝统一审核项",
                "使用完整审核头修订围栏拒绝审核项；身份和时间由桌面注入。",
                review_close_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_RELEASE_TOOL_ID,
                "释放统一审核项",
                "按 review_id 和修订号释放当前身份持有的审核项；身份和当前时间由桌面注入。",
                review_release_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_REVIEW_RETURN_TOOL_ID,
                "退回统一审核项",
                "使用完整审核头修订围栏退回审核项；身份和时间由桌面注入。",
                review_close_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE1_REVIEW_LOAD_TOOL_ID,
                "读取第一阶段正式审核",
                "读取当前身份的有界第一阶段待审核 schema、候选与草稿；可按队列、会话或目标精确筛选。",
                stage1_review_load_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_STAGE1_REVIEW_SAVE_TOOL_ID,
                "提交第一阶段正式审核",
                "将完整且有界的第一阶段审核决定提交给现有 CAS 与发布机制；身份和时间由桌面注入。",
                stage1_review_save_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE2_CANCEL_TOOL_ID,
                "取消第二阶段索引",
                "按数字 session_id 请求取消当前身份的第二阶段索引会话。",
                stage2_session_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE2_PAUSE_TOOL_ID,
                "暂停第二阶段索引",
                "按 session_id 和修订号 CAS 暂停当前身份的第二阶段索引会话。",
                stage2_revision_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE2_RESUME_TOOL_ID,
                "恢复第二阶段索引",
                "按 session_id 和修订号 CAS 恢复当前身份的第二阶段索引会话并继续执行。",
                stage2_revision_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE2_RETRY_TOOL_ID,
                "重试第二阶段失败节点",
                "按 session_id、修订号和 node_id CAS 重试当前身份会话中的确切失败节点。",
                stage2_retry_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE2_START_TOOL_ID,
                "启动第二阶段索引",
                "按调用方从权威资源清单读取的修订号，为一个或多个资源包及其可选资源项启动第二阶段索引。",
                stage2_start_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_STAGE2_STATUS_TOOL_ID,
                "第二阶段索引状态",
                "按数字 session_id 读取当前身份的脱敏第二阶段会话和审核状态。",
                stage2_session_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_STAGE3_OCR_CAPABILITIES_TOOL_ID,
                "数据库索引 OCR 能力",
                "读取本机数据库索引 OCR 引擎的脱敏可用性投影，不返回程序路径。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_STAGE3_SETTINGS_TOOL_ID,
                "数据库解析与切片分类设置",
                "读取当前身份可用的数据库解析器、切片分类选项及默认冻结选择。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_RESOURCE_USE_CANCEL_TOOL_ID,
                "取消资源使用操作",
                "通过统一 Resource Use Coordinator 取消指定 use_id。",
                resource_use_id_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_RESOURCE_USE_COMMIT_TOOL_ID,
                "提交资源使用操作",
                "提交已 prepare 的统一 Resource Use Coordinator 操作。",
                resource_use_id_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_RESOURCE_USE_PREPARE_TOOL_ID,
                "准备资源使用操作",
                "通过统一 Resource Use Coordinator 解析资源与使用管道；返回脱敏快照，组件投影仍由 UI 完成。",
                resource_use_prepare_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_RESOURCE_USE_STATUS_TOOL_ID,
                "资源使用状态",
                "按 use_id 读取当前身份和工作区的统一 Resource Use Coordinator 脱敏快照。",
                resource_use_id_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_STATUS_TOOL_ID,
                "易辰运行状态",
                "读取桌面应用运行状态与受支持的安全投影。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_WORKBENCH_DIAGNOSTICS_TOOL_ID,
                "工作台进程诊断",
                "读取脱敏后的 LLM 工作台进程健康、退出原因，以及最多八项 V2 失败或阻塞任务的状态与错误码。",
                empty_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_WORKBENCH_TASK_TOOL_ID,
                "工作台任务详情",
                "按 execution_ref 读取一个 V2 工作台任务的脱敏状态和终态交付情况，不返回对话或配置。",
                workbench_task_ref_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_WORKBENCH_TASK_CANCEL_TOOL_ID,
                "取消工作台任务",
                "按 execution_ref 和有界理由，通过当前桌面认证身份的标准 Control 端口请求取消一个 V2 工作台任务；取消请求不等于任务已经终态。",
                workbench_task_cancel_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::BeforeExecution,
            ),
            definition(
                AGENT_WORKBENCH_TASKS_TOOL_ID,
                "工作台任务列表",
                "分页列出当前身份的 V2 工作台任务脱敏摘要，不返回对话或配置。",
                workbench_task_list_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_WORKBENCH_TIMING_TOOL_ID,
                "读取任务时序诊断",
                "读取显式测试捕获的同任务阶段时间、循环与重试次数；不触发模型或读取原始账本。",
                workbench_task_ref_input_schema(),
                object_output_schema(),
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
                YichenToolConfirmationPolicy::NotRequired,
            ),
            definition(
                AGENT_WORKBENCH_TIMING_CAPTURE_TOOL_ID,
                "开启任务时序诊断",
                "仅在测试前显式开启一次内存诊断，最多30分钟；可绑定当前身份的 execution_ref，否则捕获下一任务。不会提交模型任务或修改任务状态。",
                json!({"type":"object","properties":{
                    "window_ms":{"type":"integer","minimum":1,"maximum":1800000},
                    "execution_ref":{"type":"string","pattern":"^task:[0-9a-f]{64}$"}
                },"required":["window_ms"],"additionalProperties":false}),
                object_output_schema(),
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
                YichenToolConfirmationPolicy::NotRequired,
            ),
        ],
    };
    package
        .tools
        .sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    package
}

#[must_use]
pub fn computer_use_tool_package() -> YichenToolPackage {
    YichenToolPackage {
        package_id: COMPUTER_USE_PACKAGE_ID.to_owned(),
        version: COMPUTER_USE_VERSION.to_owned(),
        display_name: "Computer Use".to_owned(),
        summary: "在本机北辰对话中查看获准的外部窗口或显示器，并操作获准的前台外部窗口。".to_owned(),
        manual_ref: COMPUTER_USE_MANUAL.to_owned(),
        provider_module: COMPUTER_USE_PROVIDER.to_owned(),
        tools: vec![
            computer_use_definition(
                COMPUTER_USE_CAPTURE_TOOL_ID,
                "查看本次 Computer Use 目标",
                "截取获准的外部窗口或显示器图像。",
                json!({"type":"object","properties":{"target": computer_use_capture_target_schema()},
                    "description":"不传 target 时，仅捕获已进入的当前操作窗口；指定 target 取得只读截图而非操作帧。",
                    "additionalProperties":false}),
            ),
            computer_use_definition(
                COMPUTER_USE_ENTER_TOOL_ID,
                "进入窗口操作",
                "进入本轮已获准且已在前台的窗口。",
                empty_input_schema(),
            ),
            computer_use_definition(
                COMPUTER_USE_HOTKEY_TOOL_ID,
                "发送快捷键",
                "向当前操作窗口发送受限组合键。",
                vision_hotkey_input_schema(),
            ),
            computer_use_definition(
                COMPUTER_USE_POINTER_CLICK_TOOL_ID,
                "点击截图坐标",
                "点击当前操作窗口中指定的位置。",
                vision_pointer_click_input_schema(),
            ),
            computer_use_definition(
                COMPUTER_USE_POINTER_MOVE_TOOL_ID,
                "移动到截图坐标",
                "将指针移到当前操作窗口中的指定位置。",
                vision_pointer_input_schema(),
            ),
            computer_use_definition(
                COMPUTER_USE_ACCESS_TOOL_ID,
                "申请外部目标权限",
                "向本机申请指定目标的只读或操作权限。",
                json!({"type":"object","oneOf":[
                    {"type":"object","properties":{"application":computer_use_application_schema()},
                        "required":["application"], "additionalProperties":false,
                        "description":"申请操作指定程序已处于前台的窗口。"},
                    {"type":"object","properties":{"target":computer_use_capture_target_schema()},
                        "required":["target"], "additionalProperties":false,
                        "description":"仅申请指定窗口或显示器的只读许可，不截图。approval_pending 时等待本人在 90 秒内确认，不重复申请。获准后用相同 target 调用 capture；本轮已结束则等同一本机对话的新消息。"}
                ]}),
            ),
            computer_use_definition(
                COMPUTER_USE_SCROLL_TOOL_ID,
                "滚动截图位置",
                "在当前操作窗口中的指定位置滚动。",
                vision_scroll_input_schema(),
            ),
            computer_use_definition(
                COMPUTER_USE_STATUS_TOOL_ID,
                "读取窗口操作状态",
                "查询许可、停止原因或原回执。read_only_cached 表示同一对话有未过期的只读许可，本轮尚未绑定；用原 target 调用 capture 时复核。idle 表示当前未绑定且没有可用的只读许可。",
                json!({"type":"object","properties":{"call_id":{"type":"string","minLength":1,"maxLength":192}},
                    "additionalProperties":false}),
            ),
            computer_use_definition(
                COMPUTER_USE_STOP_TOOL_ID,
                "停止窗口操作",
                "退出本轮窗口操作，不结束长期观察。",
                empty_input_schema(),
            ),
            computer_use_definition(
                COMPUTER_USE_TEXT_INPUT_TOOL_ID,
                "输入文本",
                "向当前操作窗口直接输入短文本。",
                vision_text_input_schema(),
            ),
        ],
    }
}

fn computer_use_application_schema() -> Value {
    json!({"type":"string", "minLength":5, "maxLength":120,
        "pattern":r"^[A-Za-z0-9][A-Za-z0-9._ -]*\.[eE][xX][eE]$",
        "description":"确切的外部程序文件名（例如 example.exe）。"})
}

fn computer_use_capture_target_schema() -> Value {
    json!({"type":"object","description":"指定只读目标；不切换焦点，也不授权输入。", "oneOf":[
        {"type":"object","properties":{"kind":{"type":"string","const":"window"},
            "application":computer_use_application_schema()},"required":["kind","application"],"additionalProperties":false},
        {"type":"object","properties":{"kind":{"type":"string","const":"display"},
            "display":{"type":"string","pattern":"^(primary|[1-9][0-9]{0,4})$",
                "description":"主显示器指定 primary，其他按明确的 Windows 显示器编号指定。"}},
            "required":["kind","display"],"additionalProperties":false}
    ]})
}

pub fn agent_control_tool_handlers(
    endpoint_dir: PathBuf,
) -> Vec<(&'static str, Box<dyn YichenToolHandler>)> {
    vec![
        (
            AGENT_NETWORK_TIMING_CAPTURE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::NetworkTimingCapture,
            )),
        ),
        (
            AGENT_NETWORK_TIMING_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::NetworkTiming,
            )),
        ),
        (
            AGENT_COMPONENT_INSTANCES_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ComponentInstances,
            )),
        ),
        (
            AGENT_EXTERNAL_LOGIN_CANCEL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ExternalLoginCancel,
            )),
        ),
        (
            AGENT_EXTERNAL_LOGIN_STATUS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ExternalLoginStatus,
            )),
        ),
        (
            AGENT_EXTERNAL_LOGIN_START_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ExternalLoginStart,
            )),
        ),
        (
            AGENT_EXTERNAL_LOGIN_POLL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ExternalLoginPoll,
            )),
        ),
        (
            AGENT_STATUS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Status,
            )),
        ),
        (
            AGENT_RESOURCE_USE_STATUS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceUseStatus,
            )),
        ),
        (
            AGENT_RESOURCE_USE_PREPARE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceUsePrepare,
            )),
        ),
        (
            AGENT_RESOURCE_USE_COMMIT_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceUseCommit,
            )),
        ),
        (
            AGENT_RESOURCE_USE_CANCEL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceUseCancel,
            )),
        ),
        (
            AGENT_DIAGNOSTICS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Diagnostics,
            )),
        ),
        (
            AGENT_WORKBENCH_TASKS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchTasks,
            )),
        ),
        (
            AGENT_WORKBENCH_TASK_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchTask,
            )),
        ),
        (
            AGENT_WORKBENCH_TASK_CANCEL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchTaskCancel,
            )),
        ),
        (
            AGENT_WORKBENCH_TIMING_CAPTURE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchTimingCapture,
            )),
        ),
        (
            AGENT_WORKBENCH_TIMING_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchTiming,
            )),
        ),
        (
            AGENT_BEICHEN_CONVERSATION_DIAGNOSTICS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::BeichenConversationDiagnostics,
            )),
        ),
        (
            AGENT_BEICHEN_WORKBENCH_DELIVERY_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::BeichenWorkbenchDelivery,
            )),
        ),
        (
            AGENT_WORKBENCH_THREAD_RELEASE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchThreadRelease,
            )),
        ),
        (
            AGENT_CAPABILITY_REGISTRY_DIAGNOSTICS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::CapabilityRegistryDiagnostics,
            )),
        ),
        (
            AGENT_COGNITION_DIAGNOSTICS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::CognitionDiagnostics,
            )),
        ),
        (
            AGENT_COGNITION_CHAIN_CAPTURE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::CognitionChainCapture,
            )),
        ),
        (
            AGENT_COGNITION_CHAIN_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::CognitionChainRead,
            )),
        ),
        (
            AGENT_XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::XingshiFormalFailureDiagnostic,
            )),
        ),
        (
            AGENT_PERSONAL_LINK_DIAGNOSTICS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::PersonalLinkDiagnostics,
            )),
        ),
        (
            AGENT_WORKBENCH_DIAGNOSTICS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::WorkbenchDiagnostics,
            )),
        ),
        (
            AGENT_INDEX_ACTIVITY_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::IndexActivity,
            )),
        ),
        (
            AGENT_INDEX_READY_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::IndexReady,
            )),
        ),
        (
            AGENT_CONTROL_PLANE_DETAIL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceControlPlaneDetail,
            )),
        ),
        (
            AGENT_CONTROL_PLANE_LIST_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceControlPlaneList,
            )),
        ),
        (
            AGENT_CONTROL_PLANE_TASK_LIST_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceControlPlaneTaskList,
            )),
        ),
        (
            AGENT_RESOURCE_FILE_IMPORT_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ResourceFileImport,
            )),
        ),
        (
            AGENT_INDEX_START_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::IndexStart,
            )),
        ),
        (
            AGENT_INDEX_FORCE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::IndexForce,
            )),
        ),
        (
            AGENT_INDEX_CANCEL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::IndexCancel,
            )),
        ),
        (
            AGENT_PAGE_CAPTURE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::PageCapture,
            )),
        ),
        (
            AGENT_REVIEW_CLAIM_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewClaim,
            )),
        ),
        (
            AGENT_REVIEW_DETAIL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewDetail,
            )),
        ),
        (
            AGENT_REVIEW_DRAFT_SAVE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewDraftSave,
            )),
        ),
        (
            AGENT_REVIEW_EVENTS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewEvents,
            )),
        ),
        (
            AGENT_REVIEW_LIST_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewList,
            )),
        ),
        (
            AGENT_REVIEW_PUBLISH_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewPublish,
            )),
        ),
        (
            AGENT_REVIEW_QUARANTINE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewQuarantine,
            )),
        ),
        (
            AGENT_REVIEW_RECONCILE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewReconcile,
            )),
        ),
        (
            AGENT_REVIEW_REJECT_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewReject,
            )),
        ),
        (
            AGENT_REVIEW_RELEASE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewRelease,
            )),
        ),
        (
            AGENT_REVIEW_RETURN_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::ReviewReturn,
            )),
        ),
        (
            AGENT_STAGE1_REVIEW_LOAD_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage1ReviewLoad,
            )),
        ),
        (
            AGENT_STAGE1_REVIEW_SAVE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage1ReviewSave,
            )),
        ),
        (
            AGENT_STAGE2_CANCEL_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage2Cancel,
            )),
        ),
        (
            AGENT_STAGE2_PAUSE_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage2Pause,
            )),
        ),
        (
            AGENT_STAGE2_RESUME_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage2Resume,
            )),
        ),
        (
            AGENT_STAGE2_RETRY_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage2Retry,
            )),
        ),
        (
            AGENT_STAGE2_START_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage2Start,
            )),
        ),
        (
            AGENT_STAGE2_STATUS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage2Status,
            )),
        ),
        (
            AGENT_STAGE3_OCR_CAPABILITIES_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir.clone(),
                AgentControlOperation::Stage3OcrCapabilities,
            )),
        ),
        (
            AGENT_STAGE3_SETTINGS_TOOL_ID,
            Box::new(AgentControlToolHandler::new(
                endpoint_dir,
                AgentControlOperation::Stage3Settings,
            )),
        ),
    ]
}

pub fn computer_use_tool_handlers() -> Vec<(&'static str, Box<dyn YichenToolHandler>)> {
    vec![
        (
            COMPUTER_USE_CAPTURE_TOOL_ID,
            Box::new(ComputerUseToolHandler("capture")),
        ),
        (
            COMPUTER_USE_ACCESS_TOOL_ID,
            Box::new(ComputerUseToolHandler("request_access")),
        ),
        (
            COMPUTER_USE_ENTER_TOOL_ID,
            Box::new(ComputerUseToolHandler("enter")),
        ),
        (
            COMPUTER_USE_STATUS_TOOL_ID,
            Box::new(ComputerUseToolHandler("status")),
        ),
        (
            COMPUTER_USE_STOP_TOOL_ID,
            Box::new(ComputerUseToolHandler("stop")),
        ),
        (
            COMPUTER_USE_HOTKEY_TOOL_ID,
            Box::new(ComputerUseToolHandler("hotkey")),
        ),
        (
            COMPUTER_USE_POINTER_CLICK_TOOL_ID,
            Box::new(ComputerUseToolHandler("pointer_click")),
        ),
        (
            COMPUTER_USE_POINTER_MOVE_TOOL_ID,
            Box::new(ComputerUseToolHandler("pointer_move")),
        ),
        (
            COMPUTER_USE_SCROLL_TOOL_ID,
            Box::new(ComputerUseToolHandler("scroll")),
        ),
        (
            COMPUTER_USE_TEXT_INPUT_TOOL_ID,
            Box::new(ComputerUseToolHandler("text_input")),
        ),
    ]
}

fn computer_use_definition(
    tool_id: &str,
    display_name: &str,
    summary: &str,
    input_schema: Value,
) -> YichenToolDefinition {
    let capture = tool_id == COMPUTER_USE_CAPTURE_TOOL_ID;
    let read = capture || tool_id == COMPUTER_USE_STATUS_TOOL_ID;
    let session = capture || matches!(tool_id, COMPUTER_USE_ACCESS_TOOL_ID | COMPUTER_USE_ENTER_TOOL_ID |
        COMPUTER_USE_STATUS_TOOL_ID | COMPUTER_USE_STOP_TOOL_ID);
    let mut required_permissions = vec![if session {
        crate::beichen_computer_use::SESSION_PERMISSION.to_owned()
    } else {
        crate::agent_bridge::VISION_INPUT_PERMISSION.to_owned()
    }];
    if tool_id == COMPUTER_USE_ENTER_TOOL_ID {
        required_permissions.push(crate::beichen_computer_use::INPUT_ENTRY_PERMISSION.to_owned());
    }
    YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: COMPUTER_USE_PACKAGE_ID.to_owned(),
        version: COMPUTER_USE_VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema: object_output_schema(),
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect: if read {
            YichenToolSideEffect::Read
        } else {
            YichenToolSideEffect::Write
        },
        risk: if read {
            ConfirmationRisk::Routine
        } else {
            ConfirmationRisk::Consequential
        },
        // Discovery is not authorization. The native host enforces target grants.
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions,
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: if capture { 30_000 } else { 10_000 },
            max_result_bytes: 16_384,
            max_concurrency: 1,
        }),
        manual_ref: COMPUTER_USE_MANUAL.to_owned(),
        provider_module: COMPUTER_USE_PROVIDER.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn definition(
    tool_id: &str,
    display_name: &str,
    summary: &str,
    input_schema: Value,
    output_schema: Value,
    side_effect: YichenToolSideEffect,
    risk: ConfirmationRisk,
    confirmation_policy: YichenToolConfirmationPolicy,
) -> YichenToolDefinition {
    YichenToolDefinition {
        tool_id: tool_id.to_owned(),
        package_id: PACKAGE_ID.to_owned(),
        version: VERSION.to_owned(),
        display_name: display_name.to_owned(),
        summary: summary.to_owned(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk,
        confirmation_policy,
        workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
        identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: if tool_id == AGENT_PAGE_CAPTURE_TOOL_ID {
            Vec::new()
        } else {
            vec![NATIVE_CONTROL_PERMISSION.to_owned()]
        },
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms: 30_000,
            max_result_bytes: 1_048_576,
            max_concurrency: 4,
        }),
        manual_ref: MANUAL_REF.to_owned(),
        provider_module: PROVIDER_MODULE.to_owned(),
    }
}

#[derive(Clone, Copy)]
enum AgentControlOperation {
    Status,
    NetworkTimingCapture,
    NetworkTiming,
    ComponentInstances,
    ResourceUseStatus,
    ResourceUsePrepare,
    ResourceUseCommit,
    ResourceUseCancel,
    Diagnostics,
    WorkbenchTasks,
    WorkbenchTask,
    WorkbenchTaskCancel,
    WorkbenchTimingCapture,
    WorkbenchTiming,
    BeichenConversationDiagnostics,
    BeichenWorkbenchDelivery,
    WorkbenchThreadRelease,
    CapabilityRegistryDiagnostics,
    CognitionDiagnostics,
    CognitionChainCapture,
    CognitionChainRead,
    XingshiFormalFailureDiagnostic,
    PersonalLinkDiagnostics,
    WorkbenchDiagnostics,
    IndexActivity,
    IndexReady,
    ResourceControlPlaneDetail,
    ResourceControlPlaneList,
    ResourceControlPlaneTaskList,
    ResourceFileImport,
    IndexStart,
    IndexForce,
    IndexCancel,
    ExternalLoginStatus,
    ExternalLoginStart,
    ExternalLoginPoll,
    ExternalLoginCancel,
    ReviewList,
    ReviewDetail,
    ReviewEvents,
    ReviewClaim,
    ReviewRelease,
    ReviewDraftSave,
    ReviewReturn,
    ReviewReject,
    ReviewPublish,
    ReviewQuarantine,
    ReviewReconcile,
    Stage1ReviewLoad,
    Stage1ReviewSave,
    Stage2Start,
    Stage2Status,
    Stage2Cancel,
    Stage2Pause,
    Stage2Resume,
    Stage2Retry,
    Stage3Settings,
    Stage3OcrCapabilities,
    PageCapture,
}

struct AgentControlToolHandler {
    endpoint_dir: PathBuf,
    operation: AgentControlOperation,
}

struct ComputerUseToolHandler(&'static str);

impl YichenToolHandler for ComputerUseToolHandler {
    fn execute(&self, context: &YichenToolExecutionContext, arguments: &Value) -> YichenToolHandlerOutcome {
        crate::beichen_computer_use::dispatch(self.0, context, arguments)
    }
}

impl AgentControlToolHandler {
    const fn new(endpoint_dir: PathBuf, operation: AgentControlOperation) -> Self {
        Self {
            endpoint_dir,
            operation,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTaskRefArguments {
    execution_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationDiagnosticsArguments {
    request_id: String,
    flow: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiFormalFailureDiagnosticArguments {
    formal_run_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTaskCancelArguments {
    execution_ref: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTimingArguments {
    window_ms: u32,
    execution_ref: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticsArguments {
    limit: Option<u16>,
    cursor: Option<u64>,
    code: Option<String>,
    severity: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkbenchTaskListArguments {
    limit: Option<u16>,
    cursor: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentInstancesArguments {
    instance_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelIndexArguments {
    batch_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResourceControlPlaneCursorArguments {
    updated_at_unix_ms: u64,
    resource_id: u64,
    projection_revision: u64,
}

impl ResourceControlPlaneCursorArguments {
    fn to_contract(&self, owner_id: &str) -> ResourceControlPlaneCursor {
        ResourceControlPlaneCursor {
            owner_id: owner_id.to_owned(),
            updated_at_unix_ms: self.updated_at_unix_ms,
            resource_id: self.resource_id,
            projection_revision: self.projection_revision,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResourceControlPlaneListArguments {
    resource_id: Option<u64>,
    complete: Option<bool>,
    action_required: Option<bool>,
    review_states: Vec<ResourceReviewSlotState>,
    review_slots: Vec<ResourceReviewSlotPredicate>,
    task_states: Vec<ResourceTaskState>,
    task_stages: Vec<ResourceTaskStage>,
    page_size: u16,
    before: Option<ResourceControlPlaneCursorArguments>,
}

impl ResourceControlPlaneListArguments {
    fn to_contract(&self, owner_id: &str) -> ResourceControlPlaneListRequest {
        ResourceControlPlaneListRequest {
            owner_id: owner_id.to_owned(),
            filter: ResourceControlPlaneListFilter {
                resource_id: self.resource_id,
                complete: self.complete,
                action_required: self.action_required,
                review_states: self.review_states.clone(),
                review_slots: self.review_slots.clone(),
                task_states: self.task_states.clone(),
                task_stages: self.task_stages.clone(),
                page_size: self.page_size,
                before: self
                    .before
                    .as_ref()
                    .map(|cursor| cursor.to_contract(owner_id)),
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceControlPlaneDetailArguments {
    resource_id: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResourceControlPlaneTaskCursorArguments {
    updated_at_unix_ms: u64,
    resource_id: u64,
    task_id: String,
}

impl ResourceControlPlaneTaskCursorArguments {
    fn to_contract(&self, owner_id: &str) -> ResourceControlPlaneTaskCursor {
        ResourceControlPlaneTaskCursor {
            owner_id: owner_id.to_owned(),
            updated_at_unix_ms: self.updated_at_unix_ms,
            resource_id: self.resource_id,
            task_id: self.task_id.clone(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResourceControlPlaneTaskListArguments {
    resource_id: Option<u64>,
    states: Vec<ResourceTaskState>,
    stages: Vec<ResourceTaskStage>,
    attention: Vec<ResourceAttentionDisposition>,
    page_size: u16,
    before: Option<ResourceControlPlaneTaskCursorArguments>,
}

impl ResourceControlPlaneTaskListArguments {
    fn to_contract(&self, owner_id: &str) -> ResourceControlPlaneTaskListRequest {
        ResourceControlPlaneTaskListRequest {
            owner_id: owner_id.to_owned(),
            resource_id: self.resource_id,
            states: self.states.clone(),
            stages: self.stages.clone(),
            attention: self.attention.clone(),
            page_size: self.page_size,
            before: self
                .before
                .as_ref()
                .map(|cursor| cursor.to_contract(owner_id)),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResourceFileImportArguments {
    inbox_file_name: String,
    expected_size_bytes: u64,
    expected_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stage1ReviewLoadArguments {
    entry_id: Option<String>,
    unit_id: Option<String>,
    session_id: Option<String>,
    target_id: Option<String>,
    limit: Option<u16>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExternalLoginArguments {
    module_id: String,
    provider: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExternalLoginPollArguments {
    module_id: String,
    provider: Option<String>,
    login_session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForceIndexArguments {
    selections: Vec<ForceSelectionArguments>,
    execution_mode: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ForceSelectionArguments {
    entry_id: String,
    expected_revision: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewListArguments {
    stages: Vec<ResourceReviewStage>,
    states: Vec<ResourceReviewState>,
    resource_id: Option<u64>,
    item_id: Option<String>,
    classification_id: Option<String>,
    pipeline_id: Option<String>,
    has_anomaly: Option<bool>,
    page_size: u16,
    before: Option<ResourceReviewCursor>,
}

impl ReviewListArguments {
    fn to_filter(&self) -> ResourceReviewListFilter {
        ResourceReviewListFilter {
            stages: self.stages.clone(),
            states: self.states.clone(),
            resource_id: self.resource_id,
            item_id: self.item_id.clone(),
            classification_id: self.classification_id.clone(),
            pipeline_id: self.pipeline_id.clone(),
            claimed_by: None,
            has_anomaly: self.has_anomaly,
            page_size: self.page_size,
            before: self.before.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewIdArguments {
    review_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewClaimArguments {
    review_id: String,
    expected_revision: u64,
    lease_duration_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewReleaseArguments {
    review_id: String,
    expected_revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewDraftSaveArguments {
    review_id: String,
    candidate_sha256: String,
    expected_draft_revision: u64,
    draft_revision: u64,
    payload: ResourceReviewDraftPayload,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewCloseArguments {
    review_id: String,
    expected_revision: u64,
    expected_draft_revision: u64,
    expected_decision_revision: u64,
    expected_publication_revision: u64,
    reason_code: String,
    note: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewPublishArguments {
    review_id: String,
    expected_revision: u64,
    expected_draft_revision: u64,
    expected_decision_revision: u64,
    expected_publication_revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewReconcileArguments {
    review_id: String,
    expected_revision: u64,
    expected_draft_revision: u64,
    expected_decision_revision: u64,
    expected_publication_revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stage2SessionArguments {
    session_id: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stage2RevisionArguments {
    session_id: u64,
    expected_revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stage2RetryArguments {
    session_id: u64,
    expected_revision: u64,
    node_id: String,
}

impl YichenToolHandler for AgentControlToolHandler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        let (method, path, body) = match self.operation {
            AgentControlOperation::Status => ("GET", "/api/agent/v1/status".to_owned(), None),
            AgentControlOperation::PageCapture => {
                if arguments.as_object().is_none_or(|value| !value.is_empty()) {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/page/capture".to_owned(),
                    Some(json!({
                        "owner_person_id": context.actor_id.clone(),
                        "workspace_id": context.workspace_id.clone(),
                        "trace_id": context.trace_id.clone(),
                    })),
                )
            }
            AgentControlOperation::NetworkTimingCapture => {
                if serde_json::from_value::<
                    crate::interconnect_network_timing::NetworkTimingArmRequest,
                >(arguments.clone())
                .is_err()
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/interconnect/network-timing-capture".to_owned(),
                    Some(json!({})),
                )
            }
            AgentControlOperation::NetworkTiming => {
                let parsed = match serde_json::from_value::<
                    crate::interconnect_network_timing::NetworkTimingReadRequest,
                >(arguments.clone())
                {
                    Ok(value)
                        if crate::interconnect_network_timing::valid_network_timing_command_id(
                            &value.command_id,
                        ) =>
                    {
                        value
                    }
                    _ => return failure(context, "yichen.agent_control_request_invalid"),
                };
                (
                    "GET",
                    query_path(
                        "/api/agent/v1/interconnect/network-timing",
                        &[("command_id", parsed.command_id)],
                    ),
                    None,
                )
            }
            AgentControlOperation::ComponentInstances => {
                let parsed: ComponentInstancesArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                let query = parsed
                    .instance_id
                    .map(|instance_id| vec![("instance_id", instance_id)])
                    .unwrap_or_default();
                (
                    "GET",
                    query_path("/api/agent/v1/components/instances", &query),
                    None,
                )
            }
            AgentControlOperation::ResourceUseStatus => {
                let parsed: ResourceUseIdRequest = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                (
                    "GET",
                    format!(
                        "/api/agent/v1/resource/use/{}",
                        percent_encode(&parsed.use_id)
                    ),
                    None,
                )
            }
            AgentControlOperation::ResourceUsePrepare => {
                let parsed: ResourceUsePrepareRequest =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                (
                    "POST",
                    "/api/agent/v1/resource/use/prepare".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable resource use prepare")),
                )
            }
            AgentControlOperation::ResourceUseCommit | AgentControlOperation::ResourceUseCancel => {
                let parsed: ResourceUseIdRequest = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                let action = if matches!(self.operation, AgentControlOperation::ResourceUseCommit) {
                    "commit"
                } else {
                    "cancel"
                };
                (
                    "POST",
                    format!("/api/agent/v1/resource/use/{action}"),
                    Some(serde_json::to_value(parsed).expect("serializable resource use id")),
                )
            }
            AgentControlOperation::Diagnostics => {
                let parsed: DiagnosticsArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                let mut query = Vec::new();
                if let Some(limit) = parsed.limit {
                    query.push(("limit", limit.to_string()));
                }
                if let Some(cursor) = parsed.cursor {
                    query.push(("cursor", cursor.to_string()));
                }
                if let Some(code) = parsed.code {
                    query.push(("code", code));
                }
                if let Some(severity) = parsed.severity {
                    query.push(("severity", severity));
                }
                ("GET", query_path("/api/agent/v1/diagnostics", &query), None)
            }
            AgentControlOperation::WorkbenchTasks => {
                let parsed: WorkbenchTaskListArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                let mut query = Vec::new();
                if let Some(limit) = parsed.limit {
                    query.push(("limit", limit.to_string()));
                }
                if let Some(cursor) = parsed.cursor {
                    query.push(("cursor", cursor));
                }
                (
                    "GET",
                    query_path("/api/agent/v1/workbench/tasks", &query),
                    None,
                )
            }
            AgentControlOperation::WorkbenchTask | AgentControlOperation::WorkbenchTiming => {
                let parsed: WorkbenchTaskRefArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                    };
                (
                    "GET",
                    format!(
                        "/api/agent/v1/workbench/{}?execution_ref={}",
                        if matches!(self.operation, AgentControlOperation::WorkbenchTiming) {
                            "timing"
                        } else {
                            "task"
                        },
                        percent_encode(&parsed.execution_ref)
                    ),
                    None,
                )
            }
            AgentControlOperation::WorkbenchTaskCancel => {
                let parsed: WorkbenchTaskCancelArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                    };
                let body = match serde_json::to_value(parsed) {
                    Ok(value) => value,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                (
                    "POST",
                    "/api/agent/v1/workbench/task-cancel".to_owned(),
                    Some(body),
                )
            }
            AgentControlOperation::WorkbenchTimingCapture => {
                let parsed: WorkbenchTimingArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                    };
                (
                    "POST",
                    "/api/agent/v1/workbench/timing-capture".to_owned(),
                    Some(json!({
                        "action": if parsed.execution_ref.is_some() { "arm-task" } else { "arm-next-task" },
                        "window_ms": parsed.window_ms, "execution_ref": parsed.execution_ref,
                        "profile_mode": "timing",
                    })),
                )
            }
            AgentControlOperation::BeichenConversationDiagnostics => {
                let parsed: ConversationDiagnosticsArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                    };
                if !valid_conversation_request_id(&parsed.request_id)
                    || !matches!(parsed.flow.as_str(), "message" | "interaction")
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "GET",
                    query_path(
                        "/api/agent/v1/beichen/conversation-diagnostics",
                        &[("request_id", parsed.request_id), ("flow", parsed.flow)],
                    ),
                    None,
                )
            }
            AgentControlOperation::BeichenWorkbenchDelivery => {
                let parsed: WorkbenchTaskRefArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                    };
                (
                    "GET",
                    format!(
                        "/api/agent/v1/beichen/workbench-delivery?execution_ref={}",
                        percent_encode(&parsed.execution_ref)
                    ),
                    None,
                )
            }
            AgentControlOperation::WorkbenchThreadRelease => {
                let parsed: WorkbenchTaskRefArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                    };
                (
                    "GET",
                    format!(
                        "/api/agent/v1/workbench/thread-release?execution_ref={}",
                        percent_encode(&parsed.execution_ref)
                    ),
                    None,
                )
            }
            AgentControlOperation::CapabilityRegistryDiagnostics => (
                "GET",
                "/api/agent/v1/capability-registry/diagnostics".to_owned(),
                None,
            ),
            AgentControlOperation::CognitionDiagnostics => (
                "GET",
                "/api/agent/v1/cognition/diagnostics".to_owned(),
                None,
            ),
            AgentControlOperation::CognitionChainCapture
            | AgentControlOperation::CognitionChainRead => {
                match cognition_chain_http_request(
                    arguments,
                    matches!(self.operation, AgentControlOperation::CognitionChainCapture),
                ) {
                    Ok(request) => request,
                    Err(code) => return failure(context, code),
                }
            }
            AgentControlOperation::XingshiFormalFailureDiagnostic => {
                match xingshi_formal_failure_diagnostic_http_request(arguments) {
                    Ok(request) => request,
                    Err(code) => return failure(context, code),
                }
            }
            AgentControlOperation::PersonalLinkDiagnostics => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Arguments {
                    link_ref: String,
                }
                let parsed: Arguments = match serde_json::from_value(arguments.clone()) {
                    Ok(parsed) => parsed,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                (
                    "GET",
                    format!(
                        "/api/agent/v1/interconnect/personal-link-diagnostics?link_ref={}",
                        percent_encode(&parsed.link_ref)
                    ),
                    None,
                )
            }
            AgentControlOperation::WorkbenchDiagnostics => (
                "GET",
                "/api/agent/v1/workbench/diagnostics".to_owned(),
                None,
            ),
            AgentControlOperation::IndexActivity => (
                "GET",
                "/api/agent/v1/resource/index/activity".to_owned(),
                None,
            ),
            AgentControlOperation::IndexReady => {
                ("GET", "/api/agent/v1/resource/index/ready".to_owned(), None)
            }
            AgentControlOperation::ResourceControlPlaneDetail => {
                let parsed: ResourceControlPlaneDetailArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.resource_id == 0 {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "GET",
                    query_path(
                        "/api/agent/v1/resource/control-plane/detail",
                        &[("resource_id", parsed.resource_id.to_string())],
                    ),
                    None,
                )
            }
            AgentControlOperation::ResourceControlPlaneList => {
                let parsed: ResourceControlPlaneListArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.to_contract("agent-control").validate().is_err() {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/control-plane/list".to_owned(),
                    Some(
                        serde_json::to_value(parsed)
                            .expect("serializable resource control-plane list"),
                    ),
                )
            }
            AgentControlOperation::ResourceControlPlaneTaskList => {
                let parsed: ResourceControlPlaneTaskListArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.to_contract("agent-control").validate().is_err() {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/control-plane/tasks".to_owned(),
                    Some(
                        serde_json::to_value(parsed)
                            .expect("serializable resource control-plane task list"),
                    ),
                )
            }
            AgentControlOperation::ResourceFileImport => {
                let parsed: ResourceFileImportArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if !valid_import_inbox_file_name(&parsed.inbox_file_name)
                    || parsed.expected_size_bytes == 0
                    || parsed.expected_size_bytes > RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES as u64
                    || !valid_sha256(&parsed.expected_sha256)
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/file/import".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable file import")),
                )
            }
            AgentControlOperation::IndexStart => {
                let mut parsed: Value = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                let Some(request) = parsed.as_object_mut() else {
                    return failure(context, "yichen.agent_control_request_invalid");
                };
                request.insert("prompt".to_owned(), Value::String(String::new()));
                (
                    "POST",
                    "/api/agent/v1/resource/index/start".to_owned(),
                    Some(json!({ "request": parsed })),
                )
            }
            AgentControlOperation::IndexForce => {
                let parsed: ForceIndexArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                (
                    "POST",
                    "/api/agent/v1/resource/index/force".to_owned(),
                    Some(json!({
                        "selections": parsed.selections,
                        "execution_mode": parsed.execution_mode,
                        "prompt": null,
                    })),
                )
            }
            AgentControlOperation::IndexCancel => {
                let parsed: CancelIndexArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                (
                    "POST",
                    "/api/agent/v1/resource/index/cancel".to_owned(),
                    Some(json!({ "batch_id": parsed.batch_id })),
                )
            }
            AgentControlOperation::ReviewList => {
                let parsed: ReviewListArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                let filter = parsed.to_filter();
                if filter.validate().is_err()
                    || filter.stages.contains(&ResourceReviewStage::Stage3)
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/list".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review list filter")),
                )
            }
            AgentControlOperation::ReviewDetail => {
                let parsed: ReviewIdArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                if !valid_control_identifier(&parsed.review_id) {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "GET",
                    query_path(
                        "/api/agent/v1/resource/review/detail",
                        &[("review_id", parsed.review_id)],
                    ),
                    None,
                )
            }
            AgentControlOperation::ReviewEvents => {
                let parsed: ResourceReviewEventListFilter =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.validate().is_err() {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/events".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review event filter")),
                )
            }
            AgentControlOperation::ReviewClaim => {
                let parsed: ReviewClaimArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if !valid_control_identifier(&parsed.review_id)
                    || parsed.expected_revision == 0
                    || parsed.lease_duration_ms == 0
                    || parsed.lease_duration_ms > 86_400_000
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/claim".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review claim")),
                )
            }
            AgentControlOperation::ReviewRelease => {
                let parsed: ReviewReleaseArguments = match serde_json::from_value(arguments.clone())
                {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if !valid_control_identifier(&parsed.review_id) || parsed.expected_revision == 0 {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/release".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review release")),
                )
            }
            AgentControlOperation::ReviewDraftSave => {
                let parsed: ReviewDraftSaveArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                let encoded = match serde_json::to_vec(&parsed) {
                    Ok(encoded) => encoded,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                if !valid_control_identifier(&parsed.review_id)
                    || !valid_sha256(&parsed.candidate_sha256)
                    || parsed.draft_revision != parsed.expected_draft_revision.saturating_add(1)
                    || parsed.payload.validate().is_err()
                    || !matches!(
                        parsed.payload,
                        ResourceReviewDraftPayload::Stage2Information(_)
                    )
                    || encoded.len() > MAX_RESOURCE_REVIEW_DRAFT_BODY_BYTES
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/draft-save".to_owned(),
                    Some(serde_json::from_slice(&encoded).expect("encoded review draft")),
                )
            }
            AgentControlOperation::ReviewReturn | AgentControlOperation::ReviewReject => {
                let parsed: ReviewCloseArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if !valid_review_header_fence(
                    &parsed.review_id,
                    parsed.expected_revision,
                    parsed.expected_draft_revision,
                    parsed.expected_decision_revision,
                    parsed.expected_publication_revision,
                ) || !valid_control_identifier(&parsed.reason_code)
                    || parsed.note.chars().count() > 8_192
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                let action = if matches!(self.operation, AgentControlOperation::ReviewReturn) {
                    "return"
                } else {
                    "reject"
                };
                (
                    "POST",
                    format!("/api/agent/v1/resource/review/{action}"),
                    Some(serde_json::to_value(parsed).expect("serializable review close")),
                )
            }
            AgentControlOperation::ReviewPublish => {
                let parsed: ReviewPublishArguments = match serde_json::from_value(arguments.clone())
                {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if !valid_review_header_fence(
                    &parsed.review_id,
                    parsed.expected_revision,
                    parsed.expected_draft_revision,
                    parsed.expected_decision_revision,
                    parsed.expected_publication_revision,
                ) {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/publish".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review publish")),
                )
            }
            AgentControlOperation::ReviewReconcile => {
                let parsed: ReviewReconcileArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if !valid_review_header_fence(
                    &parsed.review_id,
                    parsed.expected_revision,
                    parsed.expected_draft_revision,
                    parsed.expected_decision_revision,
                    parsed.expected_publication_revision,
                ) {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/reconcile".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review reconcile")),
                )
            }
            AgentControlOperation::ReviewQuarantine => {
                let parsed: ResourceReviewQuarantineRequest =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.validate().is_err() {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/review/quarantine".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable review quarantine")),
                )
            }
            AgentControlOperation::Stage1ReviewLoad => {
                let parsed: Stage1ReviewLoadArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                let identifiers_valid = [
                    parsed.entry_id.as_deref(),
                    parsed.unit_id.as_deref(),
                    parsed.session_id.as_deref(),
                    parsed.target_id.as_deref(),
                ]
                .into_iter()
                .flatten()
                .all(valid_control_identifier);
                if !identifiers_valid || parsed.limit.is_some_and(|limit| limit == 0 || limit > 256)
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage1/review/load".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable Stage 1 review load")),
                )
            }
            AgentControlOperation::Stage1ReviewSave => {
                if stage1_review_input_has_protected_key(arguments) {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                let parsed: ResourceIndexReviewSaveRequest =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                let encoded = match serde_json::to_vec(&parsed) {
                    Ok(encoded) => encoded,
                    Err(_) => return failure(context, "yichen.agent_control_request_invalid"),
                };
                if parsed.validate().is_err() || encoded.len() > MAX_STAGE1_REVIEW_SAVE_BODY_BYTES {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage1/review/save".to_owned(),
                    Some(serde_json::from_slice(&encoded).expect("encoded Stage 1 review save")),
                )
            }
            AgentControlOperation::Stage2Start => {
                let parsed: ResourceManagerStage2StartRequest =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.validate().is_err() {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage2/start".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable Stage 2 start")),
                )
            }
            AgentControlOperation::Stage2Status => {
                let parsed: Stage2SessionArguments = match serde_json::from_value(arguments.clone())
                {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if parsed.session_id == 0 {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "GET",
                    query_path(
                        "/api/agent/v1/resource/stage2/status",
                        &[("session_id", parsed.session_id.to_string())],
                    ),
                    None,
                )
            }
            AgentControlOperation::Stage2Cancel => {
                let parsed: Stage2SessionArguments = match serde_json::from_value(arguments.clone())
                {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if parsed.session_id == 0 {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage2/cancel".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable Stage 2 cancel")),
                )
            }
            AgentControlOperation::Stage2Pause => {
                let parsed: Stage2RevisionArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.session_id == 0 || parsed.expected_revision == 0 {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage2/pause".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable Stage 2 pause")),
                )
            }
            AgentControlOperation::Stage2Resume => {
                let parsed: Stage2RevisionArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                if parsed.session_id == 0 || parsed.expected_revision == 0 {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage2/resume".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable Stage 2 resume")),
                )
            }
            AgentControlOperation::Stage2Retry => {
                let parsed: Stage2RetryArguments = match serde_json::from_value(arguments.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                if parsed.session_id == 0
                    || parsed.expected_revision == 0
                    || !valid_control_identifier(&parsed.node_id)
                {
                    return failure(context, "yichen.agent_control_request_invalid");
                }
                (
                    "POST",
                    "/api/agent/v1/resource/stage2/retry".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable Stage 2 retry")),
                )
            }
            AgentControlOperation::Stage3Settings => (
                "GET",
                "/api/agent/v1/resource/stage3/settings".to_owned(),
                None,
            ),
            AgentControlOperation::Stage3OcrCapabilities => (
                "GET",
                "/api/agent/v1/resource/stage3/ocr-capabilities".to_owned(),
                None,
            ),
            AgentControlOperation::ExternalLoginStatus => {
                let parsed: ExternalLoginArguments = match serde_json::from_value(arguments.clone())
                {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                let mut query = vec![("module_id", parsed.module_id)];
                if let Some(provider) = parsed.provider {
                    query.push(("provider", provider));
                }
                (
                    "GET",
                    query_path("/api/agent/v1/resource/external/login/status", &query),
                    None,
                )
            }
            AgentControlOperation::ExternalLoginStart => {
                let parsed: ExternalLoginArguments = match serde_json::from_value(arguments.clone())
                {
                    Ok(value) => value,
                    Err(_) => {
                        return failure(context, "yichen.agent_control_request_invalid");
                    }
                };
                (
                    "POST",
                    "/api/agent/v1/resource/external/login/start".to_owned(),
                    Some(json!({
                        "module_id": parsed.module_id,
                        "provider": parsed.provider,
                        "login_method": "qr",
                    })),
                )
            }
            AgentControlOperation::ExternalLoginPoll => {
                let parsed: ExternalLoginPollArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                (
                    "POST",
                    "/api/agent/v1/resource/external/login/poll".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable login poll")),
                )
            }
            AgentControlOperation::ExternalLoginCancel => {
                let parsed: ExternalLoginPollArguments =
                    match serde_json::from_value(arguments.clone()) {
                        Ok(value) => value,
                        Err(_) => {
                            return failure(context, "yichen.agent_control_request_invalid");
                        }
                    };
                (
                    "POST",
                    "/api/agent/v1/resource/external/login/cancel".to_owned(),
                    Some(serde_json::to_value(parsed).expect("serializable login cancel")),
                )
            }
        };
        match bridge_call(&self.endpoint_dir, method, &path, body.as_ref()) {
            Ok(value) if matches!(self.operation, AgentControlOperation::PageCapture) => {
                match project_page_capture_response(value) {
                    Ok(value) => YichenToolHandlerOutcome::Succeeded(value),
                    Err(code) => failure(context, code),
                }
            }
            Ok(value) => YichenToolHandlerOutcome::Succeeded(value),
            Err(code) => failure(context, &code),
        }
    }
}

fn project_page_capture_response(value: Value) -> Result<Value, &'static str> {
    let data = value
        .get("data")
        .and_then(Value::as_object)
        .ok_or("yichen.agent_control_response_invalid")?;
    if data.len() != 2
        || !data.contains_key("artifact")
        || !data.contains_key("_response_attachments")
    {
        return Err("yichen.agent_control_response_invalid");
    }
    Ok(json!({
        "artifact": data["artifact"].clone(),
        "_response_attachments": data["_response_attachments"].clone(),
    }))
}

fn bridge_call(
    endpoint_dir: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let endpoint_file = endpoint_dir.join("endpoint.json");
    let raw = std::fs::read_to_string(&endpoint_file)
        .map_err(|_| "yichen.agent_control_endpoint_unavailable".to_owned())?;
    let endpoint: EndpointFile = serde_json::from_str(&raw)
        .map_err(|_| "yichen.agent_control_endpoint_invalid".to_owned())?;
    if endpoint.port == 0
        || endpoint.token.len() != 64
        || !endpoint
            .token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err("yichen.agent_control_endpoint_invalid".to_owned());
    }
    if method != "GET" && method != "POST" {
        return Err("yichen.agent_control_request_invalid".to_owned());
    }
    let body_bytes = match body {
        Some(value) => serde_json::to_vec(value)
            .map_err(|_| "yichen.agent_control_request_invalid".to_owned())?,
        None => Vec::new(),
    };
    let mut stream = TcpStream::connect(("127.0.0.1", endpoint.port))
        .map_err(|_| "yichen.agent_control_bridge_unavailable".to_owned())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|_| "yichen.agent_control_bridge_unavailable".to_owned())?;
    let request_head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.port,
        endpoint.token,
        body_bytes.len()
    );
    stream
        .write_all(request_head.as_bytes())
        .and_then(|_| stream.write_all(&body_bytes))
        .and_then(|_| stream.flush())
        .map_err(|_| "yichen.agent_control_bridge_unavailable".to_owned())?;
    let mut response_bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = stream
            .read(&mut chunk)
            .map_err(|_| "yichen.agent_control_bridge_unavailable".to_owned())?;
        if read == 0 {
            break;
        }
        response_bytes.extend_from_slice(&chunk[..read]);
        if response_bytes.len() > 4 * 1024 * 1024 {
            return Err("yichen.agent_control_response_invalid".to_owned());
        }
    }
    let text = String::from_utf8_lossy(&response_bytes).into_owned();
    let Some(body_start) = text.find("\r\n\r\n") else {
        return Err("yichen.agent_control_response_invalid".to_owned());
    };
    let header_block = &text[..body_start];
    let status_line = header_block
        .lines()
        .next()
        .ok_or_else(|| "yichen.agent_control_response_invalid".to_owned())?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "yichen.agent_control_response_invalid".to_owned())?;
    let body_text = &text[body_start + 4..];
    let value: Value = serde_json::from_str(body_text)
        .map_err(|_| "yichen.agent_control_response_invalid".to_owned())?;
    if status_code == 200 && value.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(value)
    } else {
        let code = value
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("yichen.agent_control_bridge_rejected");
        Err(code.to_owned())
    }
}

#[derive(Deserialize)]
struct EndpointFile {
    port: u16,
    token: String,
}

fn failure(context: &YichenToolExecutionContext, code: &str) -> YichenToolHandlerOutcome {
    let category = if code.ends_with("request_invalid") {
        ErrorCategory::Validation
    } else {
        ErrorCategory::DependencyUnavailable
    };
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        Retryability::Manual,
        ErrorSeverity::Error,
        context.trace_id.clone(),
    )
    .expect("agent control tool error must be valid");
    YichenToolHandlerOutcome::Failed {
        status: YichenToolCallStatus::Failed,
        error,
    }
}

fn network_timing_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["command_id"],
        "properties": {
            "command_id": {"type": "string", "minLength": 1, "maxLength": 128,
                "pattern": "^[A-Za-z0-9_][A-Za-z0-9_.:-]*$"}
        }
    })
}

fn cognition_chain_http_request(
    arguments: &Value,
    capture: bool,
) -> Result<(&'static str, String, Option<Value>), &'static str> {
    use crate::cognition_chain_diagnostics::CognitionChainCaptureTarget;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        request_id: String,
        #[serde(default)]
        target: CognitionChainCaptureTarget,
    }
    let parsed: Arguments = serde_json::from_value(arguments.clone())
        .map_err(|_| "yichen.agent_control_request_invalid")?;
    if !valid_conversation_request_id(&parsed.request_id) {
        return Err("yichen.agent_control_request_invalid");
    }
    let target = match parsed.target {
        CognitionChainCaptureTarget::Conversation => "conversation",
        CognitionChainCaptureTarget::FormalCommit => "formal_commit",
        CognitionChainCaptureTarget::RecoveryCache => "recovery_cache",
    };
    if capture {
        Ok((
            "POST",
            "/api/agent/v1/cognition/chain-capture".to_owned(),
            Some(json!({"request_id":parsed.request_id,"target":target})),
        ))
    } else {
        Ok((
            "GET",
            format!(
                "/api/agent/v1/cognition/chain?request_id={}&target={target}",
                percent_encode(&parsed.request_id)
            ),
            None,
        ))
    }
}

fn cognition_chain_input_schema() -> Value {
    json!({"type":"object", "additionalProperties":false, "required":["request_id"],
        "properties":{"request_id":{"type":"string", "minLength":1, "maxLength":128,
            "pattern":"^[A-Za-z0-9][A-Za-z0-9._:-]*$"},
            "target":{"type":"string", "enum":["conversation","formal_commit","recovery_cache"],
                "default":"conversation"}}})
}

fn xingshi_formal_failure_diagnostic_http_request(
    arguments: &Value,
) -> Result<(&'static str, String, Option<Value>), &'static str> {
    let parsed: XingshiFormalFailureDiagnosticArguments = serde_json::from_value(arguments.clone())
        .map_err(|_| "yichen.agent_control_request_invalid")?;
    if parsed.formal_run_id.is_empty()
        || parsed.formal_run_id.len() > 160
        || !parsed
            .formal_run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        return Err("yichen.agent_control_request_invalid");
    }
    Ok((
        "GET",
        format!(
            "/api/agent/v1/xingshi/formal/failure-diagnostic?run_id={}&include_typed_terminal=false",
            percent_encode(&parsed.formal_run_id)
        ),
        None,
    ))
}

fn xingshi_formal_failure_diagnostic_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["formal_run_id"],
        "properties": {
            "formal_run_id": {
                "type": "string",
                "minLength": 1,
                "maxLength": 160,
                "pattern": "^[A-Za-z0-9][A-Za-z0-9._:-]{0,159}$"
            }
        }
    })
}

fn empty_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

fn vision_pointer_coordinates_schema() -> Value {
    json!({
        "frame_ref": vision_frame_ref_schema(),
        "x": {"type": "integer", "minimum": 0, "maximum": 16384, "description": "当前引用帧内的横坐标；使用送图像素，或指定 1000x1000 坐标系后使用 0..999。"},
        "y": {"type": "integer", "minimum": 0, "maximum": 16384, "description": "当前引用帧内的纵坐标；使用送图像素，或指定 1000x1000 坐标系后使用 0..999。"},
        "frame_width": {"type": "integer", "minimum": 1, "maximum": 16384, "description": "坐标系宽度；归一化调用使用 1000。"},
        "frame_height": {"type": "integer", "minimum": 1, "maximum": 16384, "description": "坐标系高度；归一化调用使用 1000。"}
    })
}

fn vision_frame_ref_schema() -> Value {
    json!({"type": "string", "pattern": "^frame:[0-9a-f]{32}$", "maxLength": 38,
        "description": "本次受信截图回执的 frame_ref；引用不能代替操作授权。"})
}

fn vision_pointer_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": vision_pointer_coordinates_schema(),
        "required": ["frame_ref", "x", "y", "frame_width", "frame_height"],
        "additionalProperties": false
    })
}

fn vision_pointer_click_input_schema() -> Value {
    let mut properties = vision_pointer_coordinates_schema()
        .as_object()
        .cloned()
        .expect("static pointer properties");
    properties.insert(
        "button".to_owned(),
        json!({"type": "string", "enum": ["left", "right", "middle"]}),
    );
    properties.insert(
        "clicks".to_owned(),
        json!({"type": "integer", "minimum": 1, "maximum": 2}),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": ["frame_ref", "x", "y", "frame_width", "frame_height"],
        "additionalProperties": false
    })
}

fn vision_scroll_input_schema() -> Value {
    let mut properties = vision_pointer_coordinates_schema()
        .as_object()
        .cloned()
        .expect("static pointer properties");
    properties.insert(
        "delta".to_owned(),
        json!({"type": "integer", "minimum": -20, "maximum": 20, "not": {"const": 0}}),
    );
    json!({
        "type": "object",
        "properties": properties,
        "required": ["frame_ref", "x", "y", "frame_width", "frame_height", "delta"],
        "additionalProperties": false
    })
}

fn vision_text_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "frame_ref": vision_frame_ref_schema(),
            "text": {"type": "string", "minLength": 1, "maxLength": 2048, "pattern": "^[^\\u0000\\r\\n]+$"}
        },
        "required": ["frame_ref", "text"],
        "additionalProperties": false
    })
}

fn vision_hotkey_input_schema() -> Value {
    let mut keys = [
        "ctrl",
        "shift",
        "alt",
        "enter",
        "tab",
        "space",
        "backspace",
        "delete",
        "home",
        "end",
        "page_up",
        "page_down",
        "arrow_left",
        "arrow_up",
        "arrow_right",
        "arrow_down",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    keys.extend((b'a'..=b'z').map(|value| (value as char).to_string()));
    keys.extend((b'0'..=b'9').map(|value| (value as char).to_string()));
    keys.extend((1..=12).map(|value| format!("f{value}")));
    json!({
        "type": "object",
        "properties": {
            "frame_ref": vision_frame_ref_schema(),
            "keys": {
                "type": "array",
                "items": {"type": "string", "enum": keys},
                "minItems": 1,
                "maxItems": 4,
                "uniqueItems": true
            }
        },
        "required": ["frame_ref", "keys"],
        "additionalProperties": false
    })
}

fn resource_control_plane_detail_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "resource_id": {"type": "integer", "minimum": 1}
        },
        "required": ["resource_id"],
        "additionalProperties": false
    })
}

fn resource_control_plane_cursor_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "updated_at_unix_ms": {"type": "integer", "minimum": 1},
            "resource_id": {"type": "integer", "minimum": 1},
            "projection_revision": {"type": "integer", "minimum": 1}
        },
        "required": ["updated_at_unix_ms", "resource_id", "projection_revision"],
        "additionalProperties": false
    })
}

fn resource_control_plane_task_cursor_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "updated_at_unix_ms": {"type": "integer", "minimum": 1},
            "resource_id": {"type": "integer", "minimum": 1},
            "task_id": {"type": "string", "minLength": 1, "maxLength": 512}
        },
        "required": ["updated_at_unix_ms", "resource_id", "task_id"],
        "additionalProperties": false
    })
}

fn resource_review_slot_state_schema() -> Value {
    json!({
        "type": "string",
        "enum": [
            "missing", "queued", "running", "waiting", "review", "publishing",
            "published", "returned", "rejected", "stale", "integrity_blocked",
            "failed", "cancelled", "not_applicable"
        ]
    })
}

fn resource_task_state_schema() -> Value {
    json!({
        "type": "string",
        "enum": [
            "queued", "running", "waiting", "review", "publishing", "published",
            "failed", "cancelled", "stale"
        ]
    })
}

fn resource_task_stage_schema() -> Value {
    json!({"type": "string", "enum": ["stage1", "stage2", "stage3"]})
}

fn resource_control_plane_list_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "resource_id": {"type": ["integer", "null"], "minimum": 1},
            "complete": {"type": ["boolean", "null"]},
            "action_required": {"type": ["boolean", "null"]},
            "review_states": {
                "type": "array",
                "items": resource_review_slot_state_schema(),
                "maxItems": 14,
                "uniqueItems": true
            },
            "review_slots": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "slot": {"type": "string", "enum": ["facts", "information", "knowledge"]},
                        "states": {
                            "type": "array",
                            "items": resource_review_slot_state_schema(),
                            "minItems": 1,
                            "maxItems": 14,
                            "uniqueItems": true
                        }
                    },
                    "required": ["slot", "states"],
                    "additionalProperties": false
                },
                "maxItems": 3,
                "uniqueItems": true
            },
            "task_states": {
                "type": "array",
                "items": resource_task_state_schema(),
                "maxItems": 9,
                "uniqueItems": true
            },
            "task_stages": {
                "type": "array",
                "items": resource_task_stage_schema(),
                "maxItems": 3,
                "uniqueItems": true
            },
            "page_size": {"type": "integer", "minimum": 1, "maximum": 200},
            "before": {
                "oneOf": [
                    {"type": "null"},
                    resource_control_plane_cursor_schema()
                ]
            }
        },
        "required": [
            "review_states", "review_slots", "task_states", "task_stages", "page_size"
        ],
        "additionalProperties": false
    })
}

fn resource_control_plane_task_list_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "resource_id": {"type": ["integer", "null"], "minimum": 1},
            "states": {
                "type": "array",
                "items": resource_task_state_schema(),
                "maxItems": 9,
                "uniqueItems": true
            },
            "stages": {
                "type": "array",
                "items": resource_task_stage_schema(),
                "maxItems": 3,
                "uniqueItems": true
            },
            "attention": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": ["none", "automatic_retry", "dependency", "user_action", "terminal"]
                },
                "maxItems": 5,
                "uniqueItems": true
            },
            "page_size": {"type": "integer", "minimum": 1, "maximum": 200},
            "before": {
                "oneOf": [
                    {"type": "null"},
                    resource_control_plane_task_cursor_schema()
                ]
            }
        },
        "required": ["states", "stages", "attention", "page_size"],
        "additionalProperties": false
    })
}

fn resource_file_import_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "inbox_file_name": {
                "type": "string",
                "minLength": 1,
                "maxLength": 255,
                "pattern": "^[^\\\\/:\\u0000-\\u001f\\u007f]+$"
            },
            "expected_size_bytes": {
                "type": "integer",
                "minimum": 1,
                "maximum": RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES
            },
            "expected_sha256": {
                "type": "string",
                "pattern": "^[0-9a-f]{64}$"
            }
        },
        "required": ["inbox_file_name", "expected_size_bytes", "expected_sha256"],
        "additionalProperties": false
    })
}

fn diagnostics_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "limit": {"type": "integer", "minimum": 1, "maximum": 200},
            "cursor": {"type": "integer", "minimum": 0},
            "code": {"type": "string", "minLength": 1, "maxLength": 128},
            "severity": {"type": "string", "enum": ["info", "warning", "error"]}
        },
        "additionalProperties": false
    })
}

fn component_instances_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "instance_id": {"type": "string", "minLength": 1, "maxLength": 128}
        },
        "additionalProperties": false
    })
}

fn resource_use_id_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "use_id": {"type": "string", "minLength": 1, "maxLength": 128}
        },
        "required": ["use_id"],
        "additionalProperties": false
    })
}

fn resource_use_prepare_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "target": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": {
                            "kind": {"const": "local"},
                            "resource_id": {"type": "integer", "minimum": 1},
                            "item_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 128}
                        },
                        "required": ["kind", "resource_id"],
                        "additionalProperties": false
                    },
                    {
                        "type": "object",
                        "properties": {
                            "kind": {"const": "external"},
                            "module_id": {"type": "string", "minLength": 1, "maxLength": 128},
                            "module_resource_id": {"type": "integer", "minimum": 1}
                        },
                        "required": ["kind", "module_id", "module_resource_id"],
                        "additionalProperties": false
                    }
                ]
            },
            "idempotency_key": {"type": "string", "minLength": 1, "maxLength": 128},
            "instance_policy": {"type": "string", "enum": ["reuse_or_create", "always_create", "existing"]},
            "requested_instance_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 128}
        },
        "required": ["target", "idempotency_key"],
        "additionalProperties": false
    })
}

fn external_login_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "module_id": {"type": "string", "minLength": 1, "maxLength": 64},
            "provider": {"type": ["string", "null"], "minLength": 1, "maxLength": 64}
        },
        "required": ["module_id"],
        "additionalProperties": false
    })
}

fn external_login_poll_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "module_id": {"type": "string", "minLength": 1, "maxLength": 64},
            "provider": {"type": ["string", "null"], "minLength": 1, "maxLength": 64},
            "login_session_id": {"type": "string", "minLength": 1, "maxLength": 128}
        },
        "required": ["module_id", "login_session_id"],
        "additionalProperties": false
    })
}

fn workbench_task_list_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "limit": {"type": "integer", "minimum": 1, "maximum": 50},
            "cursor": {"type": "string", "minLength": 1, "maxLength": 256}
        },
        "additionalProperties": false
    })
}

fn workbench_task_ref_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"execution_ref": {"type": "string", "pattern": "^task:[0-9a-f]{64}$"}},
        "required": ["execution_ref"],
        "additionalProperties": false
    })
}

fn conversation_diagnostics_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "request_id": {
                "type": "string",
                "minLength": 1,
                "maxLength": 128,
                "pattern": "^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"
            },
            "flow": {"type": "string", "enum": ["message", "interaction"]}
        },
        "required": ["request_id", "flow"],
        "additionalProperties": false
    })
}

fn workbench_task_cancel_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "execution_ref": {"type": "string", "pattern": "^task:[0-9a-f]{64}$"},
            "reason": {"type": "string", "minLength": 1, "maxLength": 2048}
        },
        "required": ["execution_ref", "reason"],
        "additionalProperties": false
    })
}

fn start_index_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "scan_scope_id": {"type": "string", "minLength": 1, "maxLength": 256},
            "expected_generation": {"type": "integer", "minimum": 1},
            "execution_mode": {"type": "string", "enum": ["automatic", "facts_only", "classification_pipeline"]},
            "expected_scheme_revision": {"type": "integer", "minimum": 1},
            "expected_binding_revision": {"type": "integer", "minimum": 1}
        },
        "required": ["scan_scope_id", "expected_generation", "execution_mode", "expected_scheme_revision", "expected_binding_revision"],
        "additionalProperties": false
    })
}

fn cancel_index_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"batch_id": {"type": "string", "minLength": 1, "maxLength": 128}},
        "required": ["batch_id"],
        "additionalProperties": false
    })
}

fn force_index_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "selections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "entry_id": {"type": "string", "minLength": 1, "maxLength": 256},
                        "expected_revision": {"type": "integer", "minimum": 1}
                    },
                    "required": ["entry_id", "expected_revision"],
                    "additionalProperties": false
                },
                "minItems": 1,
                "maxItems": 512
            },
            "execution_mode": {"type": "string", "enum": ["automatic", "facts_only", "classification_pipeline"]}
        },
        "required": ["selections", "execution_mode"],
        "additionalProperties": false
    })
}

fn review_list_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "stages": {
                "type": "array",
                "items": {"type": "string", "enum": ["stage2"]},
                "maxItems": 1,
                "uniqueItems": true
            },
            "states": {
                "type": "array",
                "items": {"type": "string", "enum": ["pending", "publishing", "published", "returned", "rejected", "stale", "integrity_blocked"]},
                "maxItems": 7,
                "uniqueItems": true
            },
            "resource_id": {"type": ["integer", "null"], "minimum": 1},
            "item_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "classification_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "pipeline_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "has_anomaly": {"type": ["boolean", "null"]},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 200},
            "before": {
                "oneOf": [
                    {"type": "null"},
                    {
                        "type": "object",
                        "properties": {
                            "updated_at_unix_ms": {"type": "integer", "minimum": 1},
                            "review_id": {"type": "string", "minLength": 1, "maxLength": 512}
                        },
                        "required": ["updated_at_unix_ms", "review_id"],
                        "additionalProperties": false
                    }
                ]
            }
        },
        "required": ["stages", "states", "page_size"],
        "additionalProperties": false
    })
}

fn review_id_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512}
        },
        "required": ["review_id"],
        "additionalProperties": false
    })
}

fn review_events_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 200},
            "after": {
                "oneOf": [
                    {"type": "null"},
                    {
                        "type": "object",
                        "properties": {
                            "created_at_unix_ms": {"type": "integer", "minimum": 1},
                            "event_id": {"type": "string", "minLength": 1, "maxLength": 512}
                        },
                        "required": ["created_at_unix_ms", "event_id"],
                        "additionalProperties": false
                    }
                ]
            }
        },
        "required": ["review_id", "page_size"],
        "additionalProperties": false
    })
}

fn review_claim_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "expected_revision": {"type": "integer", "minimum": 1},
            "lease_duration_ms": {"type": "integer", "minimum": 1, "maximum": 86400000}
        },
        "required": ["review_id", "expected_revision", "lease_duration_ms"],
        "additionalProperties": false
    })
}

fn review_release_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "expected_revision": {"type": "integer", "minimum": 1}
        },
        "required": ["review_id", "expected_revision"],
        "additionalProperties": false
    })
}

fn review_close_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "expected_revision": {"type": "integer", "minimum": 1},
            "expected_draft_revision": {"type": "integer", "minimum": 0},
            "expected_decision_revision": {"type": "integer", "minimum": 0},
            "expected_publication_revision": {"type": "integer", "minimum": 0},
            "reason_code": {"type": "string", "minLength": 1, "maxLength": 512},
            "note": {"type": "string", "maxLength": 8192}
        },
        "required": [
            "review_id",
            "expected_revision",
            "expected_draft_revision",
            "expected_decision_revision",
            "expected_publication_revision",
            "reason_code",
            "note"
        ],
        "additionalProperties": false
    })
}

fn review_header_fence_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "expected_revision": {"type": "integer", "minimum": 1},
            "expected_draft_revision": {"type": "integer", "minimum": 0},
            "expected_decision_revision": {"type": "integer", "minimum": 0},
            "expected_publication_revision": {"type": "integer", "minimum": 0}
        },
        "required": [
            "review_id",
            "expected_revision",
            "expected_draft_revision",
            "expected_decision_revision",
            "expected_publication_revision"
        ],
        "additionalProperties": false
    })
}

fn review_publish_input_schema() -> Value {
    review_header_fence_input_schema()
}

fn review_reconcile_input_schema() -> Value {
    review_header_fence_input_schema()
}

fn review_quarantine_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "source": {
                "type": "string",
                "enum": ["stage1_legacy", "stage1_direct", "unified"]
            },
            "invalid_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "record_label": {"type": "string", "minLength": 1, "maxLength": 512},
            "expected_revision": {"type": "integer", "minimum": 1},
            "record_fingerprint_sha256": {
                "type": "string",
                "pattern": "^[0-9a-f]{64}$"
            }
        },
        "required": [
            "source",
            "invalid_id",
            "record_label",
            "expected_revision",
            "record_fingerprint_sha256"
        ],
        "additionalProperties": false
    })
}

fn review_draft_save_input_schema() -> Value {
    let stage2_payload = json!({
        "type": "object",
        "properties": {
            "kind": {"const": "stage2_information"},
            "payload": {
                "type": "object",
                "properties": {
                    "pending_id": {"type": "string", "minLength": 1, "maxLength": 512},
                    "expected_pending_revision": {"type": "integer", "minimum": 1},
                    "draft_revision": {"type": "integer", "minimum": 1},
                    "classification_id": {"type": "string", "minLength": 1, "maxLength": 512},
                    "classification_explanation": {"type": "string", "minLength": 1, "maxLength": 65536},
                    "field_decisions": {
                        "type": "array",
                        "maxItems": 1024,
                        "items": {
                            "type": "object",
                            "properties": {
                                "field_id": {"type": "string", "minLength": 1, "maxLength": 512},
                                "decision": {"type": "string", "enum": ["accept_candidate", "replace", "accept_unknown", "not_applicable"]},
                                "replacement_values": {"type": "array", "maxItems": 128},
                                "reason": {"type": "string", "maxLength": 8192}
                            },
                            "required": ["field_id", "decision", "replacement_values", "reason"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["pending_id", "expected_pending_revision", "draft_revision", "classification_id", "classification_explanation", "field_decisions"],
                "additionalProperties": false
            }
        },
        "required": ["kind", "payload"],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "properties": {
            "review_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "candidate_sha256": {"type": "string", "minLength": 64, "maxLength": 64},
            "expected_draft_revision": {"type": "integer", "minimum": 0},
            "draft_revision": {"type": "integer", "minimum": 1},
            "payload": stage2_payload
        },
        "required": ["review_id", "candidate_sha256", "expected_draft_revision", "draft_revision", "payload"],
        "additionalProperties": false
    })
}

fn stage1_review_load_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "entry_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "unit_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "session_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "target_id": {"type": ["string", "null"], "minLength": 1, "maxLength": 512},
            "limit": {"type": ["integer", "null"], "minimum": 1, "maximum": 256}
        },
        "additionalProperties": false
    })
}

fn stage1_review_save_input_schema() -> Value {
    let queue_decision = json!({
        "type": "object",
        "properties": {
            "entry_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "unit_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "payload_sha256": {"type": "string", "minLength": 64, "maxLength": 64},
            "decision": {"type": "object"}
        },
        "required": ["entry_id", "unit_id", "payload_sha256", "decision"],
        "additionalProperties": false
    });
    let direct_decision = json!({
        "type": "object",
        "properties": {
            "entry_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "unit_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "payload_sha256": {"type": "string", "minLength": 64, "maxLength": 64},
            "session_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "generation": {"type": "integer", "minimum": 1},
            "target_id": {"type": "string", "minLength": 1, "maxLength": 512},
            "decision": {"type": "object"}
        },
        "required": [
            "entry_id", "unit_id", "payload_sha256", "session_id", "generation",
            "target_id", "decision"
        ],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "properties": {
            "units": {"type": "array", "maxItems": 256, "items": queue_decision},
            "stage1_direct_decisions": {
                "type": "array",
                "maxItems": 256,
                "items": direct_decision
            }
        },
        "required": ["units"],
        "additionalProperties": false
    })
}

fn stage2_start_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "selections": {
                "type": "array",
                "minItems": 1,
                "maxItems": 512,
                "items": {
                    "type": "object",
                    "properties": {
                        "entry_id": {"type": "string", "minLength": 1, "maxLength": 128},
                        "expected_revision": {"type": "integer", "minimum": 1},
                        "target_item_ids": {
                            "type": "array",
                            "maxItems": 16384,
                            "uniqueItems": true,
                            "items": {"type": "string", "minLength": 1, "maxLength": 128}
                        }
                    },
                    "required": ["entry_id", "expected_revision", "target_item_ids"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["selections"],
        "additionalProperties": false
    })
}

fn stage2_session_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "integer", "minimum": 1}
        },
        "required": ["session_id"],
        "additionalProperties": false
    })
}

fn stage2_revision_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1}
        },
        "required": ["session_id", "expected_revision"],
        "additionalProperties": false
    })
}

fn stage2_retry_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "session_id": {"type": "integer", "minimum": 1},
            "expected_revision": {"type": "integer", "minimum": 1},
            "node_id": {"type": "string", "minLength": 1, "maxLength": 512}
        },
        "required": ["session_id", "expected_revision", "node_id"],
        "additionalProperties": false
    })
}

fn object_output_schema() -> Value {
    json!({"type": "object"})
}

fn valid_control_identifier(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn valid_conversation_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || (index > 0 && matches!(byte, b'.' | b'_' | b':' | b'-'))
        })
}

fn stage1_review_input_key_is_protected(key: &str) -> bool {
    matches!(
        key,
        "owner_id"
            | "actor_id"
            | "person_id"
            | "claimed_by"
            | "reviewed_by"
            | "published_by"
            | "decided_by"
            | "now_unix_ms"
            | "current_time_unix_ms"
            | "requested_at_unix_ms"
            | "path"
            | "absolute_path"
            | "controlled_file_reference_id"
            | "managed_ref"
            | "credential"
            | "password"
            | "secret"
            | "token"
            | "api_key"
            | "authorization"
    ) || key.starts_with("credential_")
        || key.starts_with("absolute_")
        || key.ends_with("_absolute_path")
        || key.ends_with("_at_unix_ms")
}

fn stage1_review_input_has_protected_key(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, child)| {
            stage1_review_input_key_is_protected(key)
                || stage1_review_input_has_protected_key(child)
        }),
        Value::Array(items) => items.iter().any(stage1_review_input_has_protected_key),
        _ => false,
    }
}

fn valid_import_inbox_file_name(value: &str) -> bool {
    let path = Path::new(value);
    let mut components = path.components();
    !value.is_empty()
        && value.len() <= 255
        && matches!(components.next(), Some(Component::Normal(component)) if component == std::ffi::OsStr::new(value))
        && components.next().is_none()
        && !path.is_absolute()
        && !value.contains(['/', '\\', ':'])
        && !value.chars().any(char::is_control)
}

fn valid_review_header_fence(
    review_id: &str,
    expected_revision: u64,
    _expected_draft_revision: u64,
    _expected_decision_revision: u64,
    _expected_publication_revision: u64,
) -> bool {
    valid_control_identifier(review_id) && expected_revision > 0
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn percent_encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn query_path(base: &str, pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        return base.to_owned();
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}?{query}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_capture_is_a_path_free_read_tool_with_a_registered_handler() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let capture = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_PAGE_CAPTURE_TOOL_ID)
            .expect("page capture tool");
        assert_eq!(capture.side_effect, YichenToolSideEffect::Read);
        assert_eq!(capture.risk, ConfirmationRisk::Routine);
        assert_eq!(
            capture.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert_eq!(capture.input_schema["properties"], json!({}));
        let schema = capture.input_schema.to_string();
        for forbidden in [
            "path",
            "person_id",
            "owner_id",
            "workspace_id",
            "window",
            "coordinate",
            "generation",
        ] {
            assert!(
                !schema.contains(forbidden),
                "caller authority leaked: {forbidden}"
            );
        }
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_PAGE_CAPTURE_TOOL_ID)
        );
    }

    #[test]
    fn framework_capture_is_the_only_native_tool_opened_for_page_only_visibility() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        for tool in &package.tools {
            if tool.tool_id == AGENT_PAGE_CAPTURE_TOOL_ID {
                assert!(tool.required_permissions.is_empty());
            } else {
                assert_eq!(tool.required_permissions, vec![NATIVE_CONTROL_PERMISSION]);
            }
            assert!(!tool.tool_id.ends_with(".screen_capture"));
        }
    }

    #[test]
    fn computer_use_tools_are_bounded_session_gated_and_use_separate_authority() {
        let package = computer_use_tool_package();
        package.validate().expect("computer use package");
        assert_eq!(package.provider_module, COMPUTER_USE_PROVIDER);
        let handlers = computer_use_tool_handlers();
        let tool_ids = package
            .tools
            .iter()
            .map(|tool| tool.tool_id.as_str())
            .collect::<Vec<_>>();
        let mut sorted = tool_ids.clone();
        sorted.sort_unstable();
        assert_eq!(tool_ids, sorted);
        assert_eq!(handlers.len(), package.tools.len());
        assert_eq!(package.tools.len(), 10);
        // Search results include summaries, before the caller inspects any method.
        for summary in std::iter::once(&package.summary).chain(package.tools.iter().map(|t| &t.summary)) {
            for detail in ["frame_ref", "call_id", "1000x1000", "example.exe"] {
                assert!(!summary.contains(detail), "CU invocation detail in discovery: {detail}");
            }
        }

        for tool in &package.tools {
            let capture = tool.tool_id == COMPUTER_USE_CAPTURE_TOOL_ID;
            let read = capture || tool.tool_id == COMPUTER_USE_STATUS_TOOL_ID;
            let session = capture || matches!(tool.tool_id.as_str(), COMPUTER_USE_ACCESS_TOOL_ID | COMPUTER_USE_ENTER_TOOL_ID |
                COMPUTER_USE_STATUS_TOOL_ID | COMPUTER_USE_STOP_TOOL_ID);
            assert_eq!(
                tool.side_effect,
                if read {
                    YichenToolSideEffect::Read
                } else {
                    YichenToolSideEffect::Write
                }
            );
            assert_eq!(
                tool.risk,
                if read {
                    ConfirmationRisk::Routine
                } else {
                    ConfirmationRisk::Consequential
                }
            );
            let mut required = vec![if session {
                crate::beichen_computer_use::SESSION_PERMISSION
            } else {
                crate::agent_bridge::VISION_INPUT_PERMISSION
            }];
            if tool.tool_id == COMPUTER_USE_ENTER_TOOL_ID {
                required.push(crate::beichen_computer_use::INPUT_ENTRY_PERMISSION);
            }
            assert_eq!(tool.required_permissions, required);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::NotRequired
            );
            assert!(handlers.iter().any(|(tool_id, _)| *tool_id == tool.tool_id));
            let schema = tool.input_schema.to_string();
            for forbidden in [
                "target_id",
                "handle",
                "path",
                "global_x",
                "global_y",
                "workspace_id",
                "person_id",
            ] {
                assert!(!schema.contains(forbidden), "authority leaked: {forbidden}");
            }
        }

        let click = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == COMPUTER_USE_POINTER_CLICK_TOOL_ID)
            .expect("click tool");
        assert_eq!(click.input_schema["properties"]["x"]["maximum"], 16384);
        assert_eq!(
            click.input_schema["required"],
            json!(["frame_ref", "x", "y", "frame_width", "frame_height"])
        );
        let text = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == COMPUTER_USE_TEXT_INPUT_TOOL_ID)
            .expect("text input tool");
        assert_eq!(text.input_schema["properties"]["text"]["maxLength"], 2048);
    }

    #[test]
    fn computer_use_capture_schemas_select_one_bounded_target_and_keep_input_separate() {
        use yichen_contracts::{
            YichenToolAuditRecord, YichenToolGatewayDescribeRequest, YichenToolGatewayPrepareRequest,
            YichenToolPreparationStatus::{ConfirmationRequired, Ready},
        };
        use yichen_tool_executor::{SystemToolClock, ToolAuditWriteError, YichenToolAuditPort};
        use yichen_tool_gateway::{EmptyTaskQueryPort, ToolGatewayErrorKind, YichenToolGateway};
        use yichen_tool_registry::{YichenToolCallerPrincipal, YichenToolVisibilityContext};
        struct NoAudit;
        impl YichenToolAuditPort for NoAudit {
            fn append(&mut self, _: YichenToolAuditRecord) -> Result<(), ToolAuditWriteError> { Ok(()) }
        }
        let mut gateway = YichenToolGateway::new(NoAudit, SystemToolClock, EmptyTaskQueryPort);
        gateway.replace_packages(vec![computer_use_tool_package()]).unwrap();
        let mut scope = YichenToolVisibilityContext {
            actor_id: "person-fixture".to_owned(), workspace_id: "workspace-fixture".to_owned(),
            caller_principal: YichenToolCallerPrincipal::module("module.beichen.local", "workspace-fixture").unwrap(),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: [crate::beichen_computer_use::SESSION_PERMISSION.to_owned()].into(),
        };
        let read_only_catalog = gateway.visible_catalog(&scope).unwrap();
        assert_eq!(read_only_catalog.tools.iter().map(|tool| tool.tool_id.as_str()).collect::<Vec<_>>(),
            [COMPUTER_USE_CAPTURE_TOOL_ID, COMPUTER_USE_ACCESS_TOOL_ID,
                COMPUTER_USE_STATUS_TOOL_ID, COMPUTER_USE_STOP_TOOL_ID]);
        scope.granted_permissions.insert(crate::beichen_computer_use::INPUT_ENTRY_PERMISSION.to_owned());
        let catalog = gateway.visible_catalog(&scope).unwrap().catalog;
        let mut prepare_status = |id: &str, arguments: Value| {
            let disclosure = gateway.describe(&scope, &YichenToolGatewayDescribeRequest {
                catalog: catalog.clone(), tool_id: id.to_owned(),
            }).unwrap();
            match gateway.prepare(&scope, &YichenToolGatewayPrepareRequest {
                invocation_id: "capture-contract".to_owned(), tool_id: id.to_owned(),
                catalog: catalog.clone(), disclosure: disclosure.receipt, arguments, idempotency: None,
            }, &"a".repeat(32)) {
                Ok(prepared) => Some(prepared.status),
                Err(error) if error.kind() == ToolGatewayErrorKind::SchemaRejected => None,
                Err(error) => panic!("unexpected preparation error: {error:?}"),
            }
        };
        for target in [json!({"kind":"window","application":"Example.EXE"}),
            json!({"kind":"display","display":"primary"}), json!({"kind":"display","display":"2"})] {
            let arguments = json!({"target":target});
            assert_eq!(prepare_status(COMPUTER_USE_CAPTURE_TOOL_ID, arguments.clone()), Some(Ready));
            assert_eq!(prepare_status(COMPUTER_USE_ACCESS_TOOL_ID, arguments.clone()), Some(Ready));
            assert_eq!(prepare_status(COMPUTER_USE_ENTER_TOOL_ID, arguments), None);
        }
        assert_eq!(prepare_status(COMPUTER_USE_CAPTURE_TOOL_ID, json!({})), Some(Ready));
        assert_eq!(prepare_status(COMPUTER_USE_ACCESS_TOOL_ID, json!({})), None);
        let input_access = json!({"application":"Example.EXE"});
        assert_eq!(prepare_status(COMPUTER_USE_ACCESS_TOOL_ID, input_access.clone()), Some(ConfirmationRequired));
        assert_eq!(prepare_status(COMPUTER_USE_CAPTURE_TOOL_ID, input_access), None);
        assert_eq!(prepare_status(COMPUTER_USE_ENTER_TOOL_ID, json!({})), Some(ConfirmationRequired));
        assert_eq!(prepare_status(COMPUTER_USE_STOP_TOOL_ID, json!({})), Some(ConfirmationRequired));
        for arguments in [json!({"target":null}),
            json!({"target":{"kind":"window","application":"C:\\Example.EXE"}}),
            json!({"target":{"kind":"window","application":"Example.EXE","target_id":"window:123"}}),
            json!({"target":{"kind":"display","display":"02"}}),
            json!({"target":{"kind":"display","display":"all"}}),
            json!({"target":{"kind":"display","display":2}}),
            json!({"target":{"kind":"display","display":"2"},"application":"Example.EXE"})] {
            assert_eq!(prepare_status(COMPUTER_USE_CAPTURE_TOOL_ID, arguments.clone()), None, "{arguments}");
            assert_eq!(prepare_status(COMPUTER_USE_ACCESS_TOOL_ID, arguments), None, "invalid approval target");
        }
    }

    #[test]
    fn resource_control_plane_tools_are_read_only_bounded_identity_injected_and_sorted() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        assert_eq!(package.version, "0.21.0");

        let tool_ids = package
            .tools
            .iter()
            .map(|tool| tool.tool_id.as_str())
            .collect::<Vec<_>>();
        let mut sorted_tool_ids = tool_ids.clone();
        sorted_tool_ids.sort_unstable();
        assert_eq!(
            tool_ids, sorted_tool_ids,
            "tool IDs must remain dictionary sorted"
        );

        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        for tool_id in [
            AGENT_CONTROL_PLANE_DETAIL_TOOL_ID,
            AGENT_CONTROL_PLANE_LIST_TOOL_ID,
            AGENT_CONTROL_PLANE_TASK_LIST_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("resource control-plane tool");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Read);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::NotRequired
            );
            assert!(
                handlers
                    .iter()
                    .any(|(registered, _)| *registered == tool_id),
                "missing control-plane handler: {tool_id}"
            );
            let schema = serde_json::to_string(&tool.input_schema).expect("schema");
            for forbidden in [
                "owner_id",
                "actor_id",
                "workspace_id",
                "now_unix_ms",
                "current_time",
            ] {
                assert!(
                    !schema.contains(forbidden),
                    "caller authority leaked: {forbidden}"
                );
            }
        }

        let list = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_CONTROL_PLANE_LIST_TOOL_ID)
            .expect("control-plane list");
        assert_eq!(list.input_schema["properties"]["page_size"]["maximum"], 200);
        assert_eq!(
            list.input_schema["properties"]["review_slots"]["items"]["properties"]["slot"]["enum"],
            json!(["facts", "information", "knowledge"])
        );
        assert_eq!(
            list.input_schema["properties"]["task_stages"]["items"]["enum"],
            json!(["stage1", "stage2", "stage3"])
        );
        assert!(
            list.input_schema["properties"]["before"]["oneOf"][1]["properties"]
                .get("owner_id")
                .is_none()
        );

        let task_list = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_CONTROL_PLANE_TASK_LIST_TOOL_ID)
            .expect("control-plane task list");
        assert_eq!(
            task_list.input_schema["properties"]["page_size"]["maximum"],
            200
        );
        assert_eq!(
            task_list.input_schema["properties"]["attention"]["items"]["enum"],
            json!([
                "none",
                "automatic_retry",
                "dependency",
                "user_action",
                "terminal"
            ])
        );

        let parsed = serde_json::from_value::<ResourceControlPlaneListArguments>(json!({
            "review_states": [],
            "review_slots": [],
            "task_states": [],
            "task_stages": [],
            "page_size": 20,
            "before": {
                "updated_at_unix_ms": 10,
                "resource_id": 7,
                "projection_revision": 2
            }
        }))
        .expect("agent list arguments");
        let contract = parsed.to_contract("person-current");
        contract.validate().expect("injected contract");
        assert_eq!(contract.owner_id, "person-current");
        assert_eq!(
            contract
                .filter
                .before
                .as_ref()
                .map(|cursor| cursor.owner_id.as_str()),
            Some("person-current")
        );
        assert!(
            serde_json::from_value::<ResourceControlPlaneTaskListArguments>(json!({
                "owner_id": "caller-owned",
                "states": [],
                "stages": [],
                "attention": [],
                "page_size": 20
            }))
            .is_err()
        );
    }

    #[test]
    fn stage1_review_tools_are_bounded_identity_free_and_use_confirmation_for_publish() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        let load = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_STAGE1_REVIEW_LOAD_TOOL_ID)
            .expect("Stage 1 review load");
        assert_eq!(load.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            load.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert_eq!(load.input_schema["properties"]["limit"]["maximum"], 256);
        let save = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_STAGE1_REVIEW_SAVE_TOOL_ID)
            .expect("Stage 1 review save");
        assert_eq!(save.side_effect, YichenToolSideEffect::Write);
        assert_eq!(save.risk, ConfirmationRisk::Consequential);
        assert_eq!(
            save.confirmation_policy,
            YichenToolConfirmationPolicy::BeforeExecution
        );
        for tool in [load, save] {
            assert!(handlers.iter().any(|(tool_id, _)| *tool_id == tool.tool_id));
            let schema = serde_json::to_string(&tool.input_schema).expect("schema");
            for forbidden in ["owner_id", "actor_id", "path", "credential", "now_unix_ms"] {
                assert!(!schema.contains(forbidden), "authority leaked: {forbidden}");
            }
        }
        assert!(
            serde_json::from_value::<Stage1ReviewLoadArguments>(json!({
                "owner_id": "caller-owned"
            }))
            .is_err()
        );
        assert!(stage1_review_input_has_protected_key(&json!({
            "units": [],
            "stage1_direct_decisions": [{"decision": {"value": {"path": "C:/secret"}}}]
        })));
        assert_eq!(MAX_STAGE1_REVIEW_SAVE_BODY_BYTES, 524_288);
    }

    #[test]
    fn resource_file_import_tool_is_bounded_consequential_and_registered() {
        let package = agent_control_tool_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_RESOURCE_FILE_IMPORT_TOOL_ID)
            .expect("resource file import tool");
        assert_eq!(tool.side_effect, YichenToolSideEffect::Write);
        assert_eq!(tool.risk, ConfirmationRisk::Consequential);
        assert_eq!(
            tool.confirmation_policy,
            YichenToolConfirmationPolicy::BeforeExecution
        );
        assert_eq!(
            tool.input_schema["required"],
            json!(["inbox_file_name", "expected_size_bytes", "expected_sha256"])
        );
        assert!(tool.input_schema["properties"].get("path").is_none());
        assert!(tool.input_schema["properties"].get("owner_id").is_none());
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_RESOURCE_FILE_IMPORT_TOOL_ID)
        );
        assert!(valid_import_inbox_file_name("book.txt"));
        assert!(!valid_import_inbox_file_name("../book.txt"));
        assert!(!valid_import_inbox_file_name("C:\\book.txt"));
    }

    #[test]
    fn workbench_task_cancel_is_explicit_bounded_and_cannot_select_authority() {
        let package = agent_control_tool_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_WORKBENCH_TASK_CANCEL_TOOL_ID)
            .expect("workbench task cancel tool");
        assert_eq!(tool.side_effect, YichenToolSideEffect::Write);
        assert_eq!(tool.risk, ConfirmationRisk::Consequential);
        assert_eq!(
            tool.confirmation_policy,
            YichenToolConfirmationPolicy::BeforeExecution
        );
        assert_eq!(
            tool.input_schema["required"],
            json!(["execution_ref", "reason"])
        );
        assert_eq!(
            tool.input_schema["properties"]["reason"]["maxLength"],
            2_048
        );
        let schema = tool.input_schema.to_string();
        for forbidden in ["caller", "person", "workspace", "component", "owner"] {
            assert!(!schema.contains(forbidden), "authority leaked: {forbidden}");
        }
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_WORKBENCH_TASK_CANCEL_TOOL_ID)
        );
        assert!(
            serde_json::from_value::<WorkbenchTaskCancelArguments>(json!({
                "execution_ref": format!("task:{}", "a".repeat(64)),
                "reason": "explicit test cleanup",
                "person_id": "forged",
            }))
            .is_err()
        );
    }

    #[test]
    fn network_timing_tools_separate_explicit_capture_from_exact_scoped_read() {
        let package = agent_control_tool_package();
        package
            .validate()
            .expect("network timing must preserve sorted unique package registration");
        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        for (id, side_effect, risk) in [
            (
                AGENT_NETWORK_TIMING_CAPTURE_TOOL_ID,
                YichenToolSideEffect::Write,
                ConfirmationRisk::Consequential,
            ),
            (
                AGENT_NETWORK_TIMING_TOOL_ID,
                YichenToolSideEffect::Read,
                ConfirmationRisk::Routine,
            ),
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == id)
                .expect("expected a value in test network timing tools separate explicit capture from exact scoped read");
            assert_eq!(tool.side_effect, side_effect);
            assert_eq!(tool.risk, risk);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::NotRequired
            );
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert!(handlers.iter().any(|(registered, _)| *registered == id));
            let mut isolated = package.clone();
            isolated.tools = vec![tool.clone()];
            yichen_tool_registry::YichenToolRegistry::default()
                .replace_all(vec![isolated])
                .expect("network timing schemas must be accepted by the real gateway");
        }
        let read = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_NETWORK_TIMING_TOOL_ID)
            .expect("expected a value in test network timing tools separate explicit capture from exact scoped read");
        assert_eq!(read.input_schema["required"], json!(["command_id"]));
        assert_eq!(
            read.input_schema["properties"].as_object().expect("expected a value in test network timing tools separate explicit capture from exact scoped read").len(),
            1
        );
        assert_eq!(
            read.input_schema["properties"]["command_id"]["maxLength"],
            128
        );
        let capture = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_NETWORK_TIMING_CAPTURE_TOOL_ID)
            .expect("expected a value in test network timing tools separate explicit capture from exact scoped read");
        assert!(
            capture.input_schema["properties"]
                .as_object()
                .expect("expected a value in test network timing tools separate explicit capture from exact scoped read")
                .is_empty()
        );
    }

    #[test]
    fn timing_tools_register_bounded_capture_and_task_bound_read() {
        let package = agent_control_tool_package();
        package.validate().expect("valid timing tool package");
        for id in [
            AGENT_WORKBENCH_TIMING_CAPTURE_TOOL_ID,
            AGENT_WORKBENCH_TIMING_TOOL_ID,
        ] {
            assert!(package.tools.iter().any(|tool| tool.tool_id == id));
        }
        let capture = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_WORKBENCH_TIMING_CAPTURE_TOOL_ID)
            .expect("expected a value in test timing tools register bounded capture and task bound read");
        assert_eq!(
            capture.input_schema["properties"]["window_ms"]["maximum"],
            1_800_000
        );
        assert_eq!(capture.input_schema["additionalProperties"], false);
        assert_eq!(capture.side_effect, YichenToolSideEffect::Write);
        assert_eq!(capture.risk, ConfirmationRisk::Consequential);
        assert_eq!(
            capture.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert!(
            serde_json::from_value::<WorkbenchTimingArguments>(json!({
                "window_ms": 120000, "person_id":"other",
            }))
            .is_err()
        );
    }

    #[test]
    fn package_schemas_are_accepted_by_the_gateway_registry() {
        let package = agent_control_tool_package();
        for tool in &package.tools {
            let mut isolated = package.clone();
            isolated.tools = vec![tool.clone()];
            yichen_tool_registry::YichenToolRegistry::default()
                .replace_all(vec![isolated])
                .unwrap_or_else(|error| {
                    panic!("gateway rejected schemas for {}: {error}", tool.tool_id)
                });
        }
    }

    #[test]
    fn package_replaces_retired_workbench_runs_with_typed_v2_tasks() {
        let package = agent_control_tool_package();
        package.validate().expect("valid package");
        assert_eq!(package.version, "0.21.0");
        for tool_id in [
            AGENT_WORKBENCH_TASKS_TOOL_ID,
            AGENT_WORKBENCH_TASK_TOOL_ID,
            AGENT_BEICHEN_WORKBENCH_DELIVERY_TOOL_ID,
            AGENT_WORKBENCH_THREAD_RELEASE_TOOL_ID,
            AGENT_CAPABILITY_REGISTRY_DIAGNOSTICS_TOOL_ID,
        ] {
            assert!(package.tools.iter().any(|tool| tool.tool_id == tool_id));
            assert!(
                agent_control_tool_handlers(PathBuf::from("endpoint"))
                    .iter()
                    .any(|(id, _)| *id == tool_id)
            );
        }
        assert!(
            !package
                .tools
                .iter()
                .any(|tool| tool.tool_id.ends_with("workbench_run")
                    || tool.tool_id.ends_with("workbench_runs"))
        );
        assert_eq!(
            workbench_task_ref_input_schema()["required"],
            json!(["execution_ref"])
        );
        assert_eq!(
            workbench_task_ref_input_schema()["properties"]["execution_ref"]["pattern"],
            "^task:[0-9a-f]{64}$"
        );
    }

    #[test]
    fn package_registers_read_only_beichen_workbench_delivery_diagnostics() {
        let package = agent_control_tool_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_BEICHEN_WORKBENCH_DELIVERY_TOOL_ID)
            .expect("beichen workbench delivery tool");
        assert_eq!(tool.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            tool.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert_eq!(tool.input_schema["required"], json!(["execution_ref"]));
        assert_eq!(
            tool.input_schema["properties"]["execution_ref"]["pattern"],
            "^task:[0-9a-f]{64}$"
        );
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_BEICHEN_WORKBENCH_DELIVERY_TOOL_ID)
        );
    }

    #[test]
    fn cognition_chain_http_request_preserves_target_and_rejects_open_scope() {
        for target in ["conversation", "formal_commit", "recovery_cache"] {
            let input = json!({"request_id":"r17:planned", "target":target});
            assert_eq!(
                cognition_chain_http_request(&input, true).expect("expected a value in test cognition chain http request preserves target and rejects open scope"),
                (
                    "POST",
                    "/api/agent/v1/cognition/chain-capture".to_owned(),
                    Some(input.clone())
                )
            );
            assert_eq!(
                cognition_chain_http_request(&input, false).expect("expected a value in test cognition chain http request preserves target and rejects open scope"),
                (
                    "GET",
                    format!(
                        "/api/agent/v1/cognition/chain?request_id=r17%3Aplanned&target={target}"
                    ),
                    None
                )
            );
        }
        assert_eq!(
            cognition_chain_http_request(&json!({"request_id":"r17:planned"}), true)
                .expect("expected a value in test cognition chain http request preserves target and rejects open scope")
                .2
                .expect("expected a value in test cognition chain http request preserves target and rejects open scope")["target"],
            "conversation"
        );
        for invalid in [
            json!({"request_id":"../foreign"}),
            json!({"request_id":"r17:planned", "target":"repair_admin"}),
            json!({"request_id":"r17:planned", "target":null}),
            json!({"request_id":"r17:planned", "person_id":"foreign"}),
        ] {
            assert!(cognition_chain_http_request(&invalid, true).is_err());
            assert!(cognition_chain_http_request(&invalid, false).is_err());
        }
    }

    #[test]
    fn cognition_chain_capture_is_explicit_write_and_request_scope_is_closed() {
        let package = agent_control_tool_package();
        for (tool_id, side_effect) in [
            (
                AGENT_COGNITION_CHAIN_CAPTURE_TOOL_ID,
                YichenToolSideEffect::Write,
            ),
            (AGENT_COGNITION_CHAIN_TOOL_ID, YichenToolSideEffect::Read),
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("expected a value in test cognition chain capture is explicit write and request scope is closed");
            assert_eq!(tool.side_effect, side_effect);
            assert_eq!(tool.input_schema["required"], json!(["request_id"]));
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert_eq!(
                tool.input_schema["properties"].as_object().expect("expected a value in test cognition chain capture is explicit write and request scope is closed").len(),
                2
            );
            assert_eq!(
                tool.input_schema["properties"]["target"]["enum"],
                json!(["conversation", "formal_commit", "recovery_cache"])
            );
            assert_eq!(
                tool.input_schema["properties"]["target"]["default"],
                "conversation"
            );
            assert!(
                agent_control_tool_handlers(PathBuf::from("endpoint"))
                    .iter()
                    .any(|(registered, _)| *registered == tool_id)
            );
        }
    }

    #[test]
    fn xingshi_notice_failure_diagnostic_is_read_only_registered_and_run_bound() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_TOOL_ID)
            .expect("formal failure diagnostic tool");
        assert_eq!(tool.side_effect, YichenToolSideEffect::Read);
        assert_eq!(tool.risk, ConfirmationRisk::Routine);
        assert_eq!(
            tool.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert_eq!(tool.input_schema["required"], json!(["formal_run_id"]));
        assert_eq!(
            tool.input_schema["properties"].as_object().expect("expected a value in test xingshi notice failure diagnostic is read only registered and run bound").len(),
            1
        );
        for forbidden in ["person_id", "owner_id", "workspace_id", "queue_job_id"] {
            assert!(tool.input_schema["properties"].get(forbidden).is_none());
        }
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(registered, _)| {
                    *registered == AGENT_XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_TOOL_ID
                })
        );
    }

    #[test]
    fn xingshi_notice_failure_diagnostic_dispatch_skips_reentrant_sidecar_read() {
        assert_eq!(
            xingshi_formal_failure_diagnostic_http_request(&json!({
                "formal_run_id": "xrun:formal-01"
            }))
            .expect("expected a value in test xingshi notice failure diagnostic dispatch skips reentrant sidecar read"),
            (
                "GET",
                "/api/agent/v1/xingshi/formal/failure-diagnostic?run_id=xrun%3Aformal-01&include_typed_terminal=false".to_owned(),
                None,
            )
        );
        for invalid in [
            json!({"formal_run_id":"../foreign"}),
            json!({"formal_run_id":"xrun:formal-01", "person_id":"foreign"}),
            json!({"formal_run_id":"xrun:formal-01", "workspace_id":"foreign"}),
            json!({"formal_run_id":"xrun:formal-01", "include_typed_terminal":true}),
            json!({"formal_run_id":""}),
        ] {
            assert!(xingshi_formal_failure_diagnostic_http_request(&invalid).is_err());
        }
    }

    #[test]
    fn package_registers_live_read_only_thread_and_registry_diagnostics() {
        let package = agent_control_tool_package();
        for tool_id in [
            AGENT_WORKBENCH_THREAD_RELEASE_TOOL_ID,
            AGENT_CAPABILITY_REGISTRY_DIAGNOSTICS_TOOL_ID,
            AGENT_COGNITION_DIAGNOSTICS_TOOL_ID,
            AGENT_COGNITION_CHAIN_TOOL_ID,
            AGENT_PERSONAL_LINK_DIAGNOSTICS_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("live diagnostic tool");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Read);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::NotRequired
            );
            assert!(
                agent_control_tool_handlers(PathBuf::from("endpoint"))
                    .iter()
                    .any(|(registered, _)| *registered == tool_id)
            );
        }
        let thread = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_WORKBENCH_THREAD_RELEASE_TOOL_ID)
            .expect("expected a value in test package registers live read only thread and registry diagnostics");
        assert_eq!(thread.input_schema["required"], json!(["execution_ref"]));
        let registry = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_CAPABILITY_REGISTRY_DIAGNOSTICS_TOOL_ID)
            .expect("expected a value in test package registers live read only thread and registry diagnostics");
        assert!(
            registry.input_schema["properties"]
                .as_object()
                .expect("expected a value in test package registers live read only thread and registry diagnostics")
                .is_empty()
        );
        assert!(registry.input_schema.get("required").is_none());
    }

    #[test]
    fn package_registers_redacted_workbench_process_diagnostics() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let diagnostic = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_WORKBENCH_DIAGNOSTICS_TOOL_ID)
            .expect("workbench diagnostics tool");
        assert_eq!(diagnostic.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            diagnostic.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_WORKBENCH_DIAGNOSTICS_TOOL_ID)
        );

        let login_status = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_EXTERNAL_LOGIN_STATUS_TOOL_ID)
            .expect("external login status tool");
        assert_eq!(login_status.side_effect, YichenToolSideEffect::Read);
        let login_start = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_EXTERNAL_LOGIN_START_TOOL_ID)
            .expect("external login start tool");
        assert_eq!(
            login_start.confirmation_policy,
            YichenToolConfirmationPolicy::BeforeExecution
        );
    }

    #[test]
    fn package_registers_conversation_diagnostics_without_identity_selectors() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let diagnostic = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_BEICHEN_CONVERSATION_DIAGNOSTICS_TOOL_ID)
            .expect("conversation diagnostics tool");
        assert_eq!(diagnostic.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            diagnostic.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert_eq!(
            diagnostic.input_schema["required"],
            json!(["request_id", "flow"])
        );
        assert_eq!(
            diagnostic.input_schema["properties"]["flow"]["enum"],
            json!(["message", "interaction"])
        );
        for forbidden in ["person_id", "owner_id", "workspace_id", "run_id"] {
            assert!(
                diagnostic.input_schema["properties"]
                    .get(forbidden)
                    .is_none()
            );
        }
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_BEICHEN_CONVERSATION_DIAGNOSTICS_TOOL_ID)
        );
    }

    #[test]
    fn agent_component_observation_tool_is_read_only_and_registered() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let component_instances = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_COMPONENT_INSTANCES_TOOL_ID)
            .expect("component instances tool");
        assert_eq!(component_instances.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            component_instances.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        assert!(
            agent_control_tool_handlers(PathBuf::from("endpoint"))
                .iter()
                .any(|(tool_id, _)| *tool_id == AGENT_COMPONENT_INSTANCES_TOOL_ID)
        );
    }

    #[test]
    fn agent_resource_use_tools_preserve_read_and_write_confirmation_boundaries() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let status = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_RESOURCE_USE_STATUS_TOOL_ID)
            .expect("resource use status tool");
        assert_eq!(status.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            status.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        for tool_id in [
            AGENT_RESOURCE_USE_PREPARE_TOOL_ID,
            AGENT_RESOURCE_USE_COMMIT_TOOL_ID,
            AGENT_RESOURCE_USE_CANCEL_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("resource use action tool");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Write);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::BeforeExecution
            );
        }
        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        for tool_id in [
            AGENT_RESOURCE_USE_STATUS_TOOL_ID,
            AGENT_RESOURCE_USE_PREPARE_TOOL_ID,
            AGENT_RESOURCE_USE_COMMIT_TOOL_ID,
            AGENT_RESOURCE_USE_CANCEL_TOOL_ID,
        ] {
            assert!(
                handlers
                    .iter()
                    .any(|(registered, _)| *registered == tool_id)
            );
        }
    }

    #[test]
    fn stage3_agent_tools_expose_only_non_execution_configuration_reads() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        assert_eq!(package.version, "0.21.0");

        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        for tool_id in [
            AGENT_STAGE3_OCR_CAPABILITIES_TOOL_ID,
            AGENT_STAGE3_SETTINGS_TOOL_ID,
        ] {
            assert!(
                handlers
                    .iter()
                    .any(|(registered, _)| *registered == tool_id),
                "missing Stage 3 handler: {tool_id}"
            );
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("Stage 3 read tool");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Read);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::NotRequired
            );
        }
        let encoded = serde_json::to_string(&package).expect("agent control package json");
        for removed in [
            "resource_stage3_start",
            "resource_stage3_status",
            "resource_stage3_cancel",
            "resource_stage3_review_detail",
            "resource_stage3_test_query",
            "stage3_corpus",
        ] {
            assert!(
                !encoded.contains(removed),
                "legacy Stage 3 surface remained: {removed}"
            );
        }
    }

    #[test]
    fn unified_review_tools_are_bounded_registered_and_do_not_accept_identity_or_clock() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        for tool_id in [
            AGENT_REVIEW_CLAIM_TOOL_ID,
            AGENT_REVIEW_DETAIL_TOOL_ID,
            AGENT_REVIEW_DRAFT_SAVE_TOOL_ID,
            AGENT_REVIEW_EVENTS_TOOL_ID,
            AGENT_REVIEW_LIST_TOOL_ID,
            AGENT_REVIEW_PUBLISH_TOOL_ID,
            AGENT_REVIEW_QUARANTINE_TOOL_ID,
            AGENT_REVIEW_RECONCILE_TOOL_ID,
            AGENT_REVIEW_REJECT_TOOL_ID,
            AGENT_REVIEW_RELEASE_TOOL_ID,
            AGENT_REVIEW_RETURN_TOOL_ID,
        ] {
            assert!(
                handlers
                    .iter()
                    .any(|(registered, _)| *registered == tool_id),
                "missing review handler: {tool_id}"
            );
        }
        for tool_id in [
            AGENT_REVIEW_DETAIL_TOOL_ID,
            AGENT_REVIEW_EVENTS_TOOL_ID,
            AGENT_REVIEW_LIST_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("review read tool");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Read);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::NotRequired
            );
        }
        for tool_id in [
            AGENT_REVIEW_CLAIM_TOOL_ID,
            AGENT_REVIEW_DRAFT_SAVE_TOOL_ID,
            AGENT_REVIEW_PUBLISH_TOOL_ID,
            AGENT_REVIEW_QUARANTINE_TOOL_ID,
            AGENT_REVIEW_RECONCILE_TOOL_ID,
            AGENT_REVIEW_REJECT_TOOL_ID,
            AGENT_REVIEW_RELEASE_TOOL_ID,
            AGENT_REVIEW_RETURN_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("review write tool");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Write);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::BeforeExecution
            );
            for forbidden in [
                "owner_id",
                "actor_id",
                "claimed_at_unix_ms",
                "released_at_unix_ms",
                "updated_at_unix_ms",
            ] {
                assert!(
                    tool.input_schema["properties"].get(forbidden).is_none(),
                    "client-controlled field leaked into schema: {forbidden}"
                );
            }
        }
        let list = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_REVIEW_LIST_TOOL_ID)
            .expect("review list tool");
        assert_eq!(list.input_schema["properties"]["page_size"]["maximum"], 200);
        assert!(list.input_schema["properties"].get("claimed_by").is_none());
        let safe_list_arguments: ReviewListArguments = serde_json::from_value(json!({
            "stages": [],
            "states": [],
            "page_size": 20
        }))
        .expect("safe list arguments");
        assert!(
            serde_json::to_value(safe_list_arguments)
                .expect("serialized list arguments")
                .get("claimed_by")
                .is_none()
        );
        assert!(
            serde_json::from_value::<ReviewListArguments>(json!({
                "stages": [],
                "states": [],
                "page_size": 20,
                "claimed_by": "forged-actor"
            }))
            .is_err()
        );
        for tool_id in [
            AGENT_REVIEW_RETURN_TOOL_ID,
            AGENT_REVIEW_REJECT_TOOL_ID,
            AGENT_REVIEW_PUBLISH_TOOL_ID,
            AGENT_REVIEW_RECONCILE_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("review full-fence tool");
            let required = tool.input_schema["required"]
                .as_array()
                .expect("required fields");
            for field in [
                "review_id",
                "expected_revision",
                "expected_draft_revision",
                "expected_decision_revision",
                "expected_publication_revision",
            ] {
                assert!(
                    required.iter().any(|value| value == field),
                    "missing full-header fence field {field} on {tool_id}"
                );
            }
        }
        assert_eq!(MAX_RESOURCE_REVIEW_DRAFT_BODY_BYTES, 524_288);
    }

    #[test]
    fn stage2_native_tools_are_bounded_registered_and_identity_free() {
        let package = agent_control_tool_package();
        package.validate().expect("agent control package");
        let handlers = agent_control_tool_handlers(PathBuf::from("endpoint"));
        for tool_id in [
            AGENT_STAGE2_START_TOOL_ID,
            AGENT_STAGE2_STATUS_TOOL_ID,
            AGENT_STAGE2_CANCEL_TOOL_ID,
            AGENT_STAGE2_PAUSE_TOOL_ID,
            AGENT_STAGE2_RESUME_TOOL_ID,
            AGENT_STAGE2_RETRY_TOOL_ID,
        ] {
            assert!(
                handlers
                    .iter()
                    .any(|(registered, _)| *registered == tool_id),
                "missing Stage 2 handler: {tool_id}"
            );
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("Stage 2 tool");
            assert!(tool.input_schema["properties"].get("owner_id").is_none());
            assert!(tool.input_schema["properties"].get("actor_id").is_none());
        }
        let start = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_STAGE2_START_TOOL_ID)
            .expect("Stage 2 start");
        assert_eq!(
            start.input_schema["properties"]["selections"]["maxItems"],
            512
        );
        assert_eq!(
            start.input_schema["properties"]["selections"]["items"]["properties"]["expected_revision"]
                ["minimum"],
            1
        );
        assert_eq!(
            start.input_schema["properties"]["selections"]["items"]["required"],
            json!(["entry_id", "expected_revision", "target_item_ids"])
        );
        assert!(start.input_schema["properties"].get("force").is_none());
        assert!(start.input_schema["properties"].get("item_id").is_none());
        let status = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_STAGE2_STATUS_TOOL_ID)
            .expect("Stage 2 status");
        assert_eq!(status.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            status.confirmation_policy,
            YichenToolConfirmationPolicy::NotRequired
        );
        for tool_id in [
            AGENT_STAGE2_START_TOOL_ID,
            AGENT_STAGE2_CANCEL_TOOL_ID,
            AGENT_STAGE2_PAUSE_TOOL_ID,
            AGENT_STAGE2_RESUME_TOOL_ID,
            AGENT_STAGE2_RETRY_TOOL_ID,
        ] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("Stage 2 write");
            assert_eq!(tool.side_effect, YichenToolSideEffect::Write);
            assert_eq!(
                tool.confirmation_policy,
                YichenToolConfirmationPolicy::BeforeExecution
            );
        }
        for tool_id in [AGENT_STAGE2_PAUSE_TOOL_ID, AGENT_STAGE2_RESUME_TOOL_ID] {
            let tool = package
                .tools
                .iter()
                .find(|tool| tool.tool_id == tool_id)
                .expect("Stage 2 revision control");
            assert_eq!(
                tool.input_schema["required"],
                json!(["session_id", "expected_revision"])
            );
        }
        let retry = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == AGENT_STAGE2_RETRY_TOOL_ID)
            .expect("Stage 2 retry");
        assert_eq!(
            retry.input_schema["properties"]["node_id"]["maxLength"],
            512
        );
    }
}
