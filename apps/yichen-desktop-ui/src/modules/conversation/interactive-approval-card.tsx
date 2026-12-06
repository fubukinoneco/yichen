import { Check, ShieldAlert, X } from "lucide-react";
import type { InteractiveApproval } from "../../platform/interactive-conversation-runtime.js";
import type { InteractiveApprovalDecisionState } from "./interactive-session-state.js";
import type { InteractiveApprovalRow } from "./interactive-transcript.js";

export type ApprovalDisplayLanguage = "zh" | "en";
type Translate = (zh: string, en: string) => string;
type OperationSummary = Readonly<{ action: string; target?: string | undefined; effect: string }>;

export function InteractiveApprovalCard({ row, allowed, pending, onDecision, language = "zh" }: Readonly<{
  row: InteractiveApprovalRow;
  allowed: boolean;
  pending?: InteractiveApprovalDecisionState | undefined;
  onDecision: (approval: InteractiveApproval, decision: "approve" | "deny") => void;
  language?: ApprovalDisplayLanguage;
}>) {
  const { approval } = row;
  const settlement = row.settlement ?? (pending === "submitting" || pending === "unknown" ? undefined : pending);
  const t = (zh: string, en: string) => language === "zh" ? zh : en;
  const { operation, access, review_risk: classification } = approval.preview;
  const summary = describeOperation(approval.preview, t);
  const consumed = settlement === "consumed";
  const expired = approval.expires_at_unix_ms <= Date.now();
  const status = settlement === "approved" ? t("已批准", "Approved")
    : settlement === "denied" ? t("已拒绝", "Denied")
      : settlement === "expired" ? t("已过期", "Expired")
        : settlement === "invalidated" ? t("已失效", "Invalidated")
          : settlement === "stopped" ? t("轮次已停止", "Turn stopped")
            : settlement === "review_unavailable" ? t("审查不可用", "Review unavailable")
              : pending === "unknown" ? t("决定未确认", "Decision unconfirmed")
                : row.turnEnded ? t("轮次已结束", "Turn ended")
                  : expired ? t("已过期", "Expired")
                    : pending !== undefined ? t("等待回执", "Waiting for confirmation")
                      : approval.mode === "auto_review" ? t("自动审查中", "Under automatic review") : t("待审批", "Awaiting approval");
  const level = classification && typeof classification === "object" && "level" in classification ? classification.level : null;
  const reviewDetail = approvalFailureDetail(approval, t);
  const notices = [
    level === "low" ? t("低风险", "Low risk") : level === "medium" ? t("中风险", "Medium risk")
      : level === "high" ? t("高风险", "High risk") : level === "unknown" ? t("未知风险", "Unknown risk") : null,
    approval.preview.overwrite_safety_copy === "required_and_verified_by_owner_before_write"
      ? t("写入前须核验原件备份", "The original backup must be verified before writing") : null,
    approval.preview.command_writes_have_no_text_backup === true && access !== "read"
      ? t("命令改动的文件不会自动备份", "Files changed by the command are not automatically backed up") : null,
    approval.reason_code === "review_escalated" ? t("自动审查未通过，已转人工", "Automatic review escalated this to you")
      : approval.reason_code === "review_unavailable" ? t("自动审查不可用，已转人工", "Automatic review is unavailable; your decision is needed") : null,
  ].filter(Boolean);
  const settled = settlement !== undefined || row.turnEnded === true || expired;
  const showSummary = !consumed && (!settled || settlement === "review_unavailable" || settlement === "invalidated" || pending === "unknown");
  const disabled = !allowed || pending !== undefined;
  const deadline = settled ? null : new Date(approval.expires_at_unix_ms);
  const deadlineText = deadline === null || Number.isNaN(deadline.getTime()) ? null
    : deadline.toLocaleTimeString(language === "zh" ? "zh-CN" : "en", { hourCycle: "h23" });
  const deadlineNotice = approval.mode === "auto_review"
    ? t("自动审查仅适用于这一次操作。", "Automatic review applies to this operation only.")
    : deadlineText === null
      ? t("只允许这一次操作。人工审批最多等待 30 分钟。", "Permission is for this operation only. Human approval waits up to 30 minutes.")
      : t(`只允许这一次操作。人工审批最多等待 30 分钟，请在 ${deadlineText} 前决定。`,
        `Permission is for this operation only. Human approval waits up to 30 minutes; decide before ${deadlineText}.`);
  const targetLabel = operation === "run_sandboxed_command" || operation === "run_unsandboxed_command"
    ? t("运行位置：", "Runs in: ") : t("对象：", "Target: ");
  const operationText = <>
    <p>{summary.action}</p>
    {summary.target ? <p>{targetLabel}<bdi>{summary.target}</bdi></p> : null}
    <p>{summary.effect}</p>
  </>;
  const preview = <pre>{JSON.stringify({ action: approval.action, ...(approval.ref === null ? {} : { tool: approval.ref }), ...approval.preview,
    ...(approval.review_http_status === undefined ? {} : { http_status: approval.review_http_status }),
    ...(approval.review_provider_code === undefined ? {} : { provider_code: approval.review_provider_code }),
  }, null, 2)}</pre>;
  return <section className="interactive-approval" lang={language} aria-label={t("操作审批", "Operation approval")}
    data-interactive-record={row.key} data-settled={settled} data-consumed={consumed || undefined} tabIndex={-1}>
    {consumed ? null : <>
      <div className="interactive-approval__heading">
        <ShieldAlert size={15} aria-hidden="true" />
        <strong>{t("操作审批", "Operation approval")}</strong><span role="status">{status}</span>
      </div>
      {showSummary ? operationText : null}
      {settled || notices.length === 0 ? null : <small>{notices.join(" · ")}</small>}
      {reviewDetail !== null ? <p>{reviewDetail}</p> : null}
      {!settled ? <small>{deadlineNotice}</small> : null}
    </>}
    <details key={consumed ? "consumed" : "request"} className="interactive-approval__details">
      <summary>{consumed ? <span role="status">{t("已允许这次操作", "Allowed this operation")}</span> : t("操作详情", "Operation details")}</summary>
      {settled && !showSummary ? operationText : null}
      {operation === "beichen.data_chart.design" && typeof approval.preview.chart_session === "string"
        ? <p>{t("制图会话：", "Chart session: ")}<code>{approval.preview.chart_session}</code></p> : null}
      {preview}
    </details>
    {settled || approval.mode !== "user_approval" ? null : <div className="interactive-approval__actions">
      <button type="button" className="interactive-session__control" disabled={disabled} onClick={() => onDecision(approval, "deny")}>
        <X size={14} aria-hidden="true" />{t("拒绝", "Deny")}
      </button>
      <button type="button" className="interactive-session__control interactive-approval__accept" disabled={disabled} onClick={() => onDecision(approval, "approve")}>
        <Check size={14} aria-hidden="true" />{t("允许这次操作", "Allow once")}
      </button>
    </div>}
  </section>;
}

function targetName(value: unknown): string | undefined {
  return typeof value === "string" ? value.split(/[\\/]/u).filter(Boolean).at(-1) : undefined;
}

function serviceName(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  try { return new URL(value).host || undefined; }
  catch { return undefined; }
}

function describeOperation(preview: InteractiveApproval["preview"], t: Translate): OperationSummary {
  const { operation, access, network } = preview;
  const target = targetName(preview.target);
  const folder = targetName(preview.working_directory) ?? targetName(preview.project_root);
  const noNetwork = t("不会联网。", "It will not use the network.");
  const readOnly = t("不会修改文件，也不会联网。", "It will not change files or use the network.");
  switch (operation) {
    case "run_unsandboxed_command":
      return { action: t("在沙盒外运行命令。", "Run a command outside the sandbox."), target: folder,
        effect: t("命令可使用当前 Windows 帐户能访问的文件和网络资源，可能修改文件。", "It can change files and use the network with your Windows account's permissions.") };
    case "run_sandboxed_command":
      return { action: access === "read" ? t("在受限环境中运行只读命令。", "Run a read-only command in a restricted environment.")
        : t("在受限环境中运行命令。", "Run a command in a restricted environment."), target: folder,
      effect: `${access === "read" ? t("不会修改项目文件。", "It will not change project files. ")
        : t("可能修改项目文件。", "It may change project files. ")}${network === "denied" || network === "codex_profile_disabled"
        ? noNetwork : t("能否联网未确认。", "Network use is unconfirmed.")}` };
    case "request_directory":
      return { action: access === "read" ? t("允许此会话读取另一个文件夹。", "Allow this conversation to read another folder.")
        : access === "write" ? t("允许此会话读取和修改另一个文件夹。", "Allow this conversation to read and change another folder.")
          : t("允许此会话访问另一个文件夹。", "Allow this conversation to access another folder."), target,
        effect: t("本次只建立授权，不改文件、不联网。授权只限本会话，可随时撤销。", "This only grants access; it does not change files or use the network. Access applies only to this conversation and can be revoked.") };
    case "present_html":
      return { action: t("在对话中打开网页文件。", "Open a webpage file in the conversation."), target, effect: readOnly };
    case "offer_browser_page":
      return { action: t("提供一个已打开的网页。", "Offer an already-open webpage."), target: t("当前对话的浏览器页面", "This conversation's browser page"),
        effect: t("这一步不会修改文件或发起新的网络访问。打开网页仍由你决定。", "This does not change files or make a new network request. You decide whether to open the page.") };
    case "external_mcp_call": {
      const networkTool = preview.transport === "streamable_http";
      const endpoint = networkTool ? serviceName(preview.target) : undefined;
      return { action: t("调用外部工具。", "Call an external tool."), target: endpoint || (typeof preview.tool === "string" ? preview.tool : target),
        effect: networkTool ? t("会将这次请求发到外部服务，能否修改数据取决于该服务。", "The request will be sent to an external service, which may change data.")
          : t("外部工具可能修改文件或联网。", "The external tool may change files or use the network.") };
    }
    case "beichen.data_chart.design":
      return { action: t("执行制图操作。", "Run a chart design operation."), target: chartStageLabel(preview.chart_stage, t),
        effect: t("工作台无法确认此步骤是否会修改文件或联网。", "This step's file changes and network use are unconfirmed.") };
    case "list_directory": case "search_paths":
      return { action: t("查看文件夹中的文件列表。", "Look up files in a folder."), target, effect: readOnly };
    case "list_zip":
      return { action: t("查看压缩包里的文件列表，不解压。", "List files in an archive without extracting them."), target, effect: readOnly };
    case "read_zip_text":
      return { action: t("阅读压缩包里的文本，不解压到磁盘。", "Read text in an archive without extracting it to disk."), target, effect: readOnly };
    case "read_text": case "search_text": case "list_backups":
      return { action: t("只读查看本机文件。", "Inspect local files without editing them."), target, effect: readOnly };
    case "restore_backup":
      return { action: t("用备份恢复文件。", "Restore a file from its backup."), target,
        effect: t("会替换当前文件内容，不会联网。", "It will replace the file's current contents without using the network.") };
    default:
      return preview.approval_binds_exact_arguments === true
        ? { action: preview.backs_up_existing_file === true ? t("修改现有文件。", "Change an existing file.")
          : t("写入文件。", "Write a file."), target, effect: noNetwork }
        : { action: t("执行一次工具操作。", "Run a tool operation."), target,
          effect: t("工作台无法确认此操作是否会修改文件或联网。", "File changes and network use are unconfirmed.") };
  }
}

function chartStageLabel(stage: unknown, t: Translate): string {
  switch (stage) {
    case "navigate": return t("打开制图流程", "Open chart design");
    case "select": return t("选择图表类型", "Select chart type");
    case "submit": return t("提交生成图表", "Submit chart generation");
    case "exit": return t("退出制图流程", "Exit chart design");
    default: return t("当前对话的图表", "This conversation's chart");
  }
}

function approvalFailureDetail(approval: InteractiveApproval, t: Translate): string | null {
  if (approval.reason_code !== "review_unavailable") return null;
  switch (approval.review_failure_reason) {
    case "model_unavailable": return t("没有可用的审批模型。", "No approval model was available.");
    case "not_dispatched": return t("审批模型请求未发出。", "The approval model request was not sent.");
    case "provider_failed": return t("审批模型供应商返回错误。", "The approval model provider returned an error.");
    case "outcome_unknown": return t("未能确认审批模型的原请求结果。", "The original approval model result could not be confirmed.");
    case "deadline_elapsed": return t("审批模型未在时限内返回可用决定。", "The approval model did not return a usable decision in time.");
    case "deadline_outcome_unknown": return t("自动审查已超时，原模型请求结果未确认。", "Automatic review timed out; the original model result is unconfirmed.");
  }
  switch (approval.review_decoder_reason) {
    case "proof_mismatch": return t("审批模型的回执与本次操作不匹配。", "The approval model's response did not match this operation.");
    case "invalid_completion": return t("审批模型未返回完整的决定。", "The approval model did not return a complete decision.");
    case "invalid_text": case "duplicate_field": case "invalid_json": case "invalid_fields": case "invalid_decision":
      return t("审批模型返回的决定格式无效。", "The approval model returned an invalid decision format.");
    default: return null;
  }
}
