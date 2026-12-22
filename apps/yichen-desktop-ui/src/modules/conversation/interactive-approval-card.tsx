import { Check, ShieldAlert, X } from "lucide-react";
import { useId, useState } from "react";
import { interactiveApprovalTextLimit, type InteractiveApproval, type InteractiveApprovalChoice } from "../../platform/interactive-conversation-runtime.js";
import { interactiveAgentToolRef } from "./interactive-agents.js";
import type { InteractiveApprovalDecisionState } from "./interactive-session-state.js";
import type { InteractiveApprovalRow } from "./interactive-transcript.js";

export type ApprovalDisplayLanguage = "zh" | "en";
type Translate = (zh: string, en: string) => string;
type OperationSummary = Readonly<{ action: string; target?: string | undefined; effect: string }>;
type AgentOperationSummary = OperationSummary & Readonly<{
  modelText?: Readonly<{ label: string; excerpt: string | undefined }>;
  permissions?: string;
}>;
const DIRECTORY_REQUEST_TOOL = "workbench.common.conversation-engineering.request-directory.v1";
const PUBLIC_WEB_SEARCH = "workbench.common.web.search.v1";
const PUBLIC_WEB_OPEN = "workbench.common.web.open.v1";
const PUBLIC_MEDIA = "workbench.common.public-media.v1";

export function InteractiveApprovalCard({ row, allowed, pending, onDecision, language = "zh" }: Readonly<{
  row: InteractiveApprovalRow;
  allowed: boolean;
  pending?: InteractiveApprovalDecisionState | undefined;
  onDecision: (approval: InteractiveApproval, choice: InteractiveApprovalChoice) => void;
  language?: ApprovalDisplayLanguage;
}>) {
  const pickerHintId = useId();
  const { approval } = row;
  const settlement = row.settlement ?? (pending === "submitting" || pending === "unknown" ? undefined
    : pending === "approved_with_feedback" ? "approved" : pending);
  const feedbackPending = settlement === "approved" && (row.feedbackPending === true ||
    row.settlement === undefined && pending === "approved_with_feedback");
  const t = (zh: string, en: string) => language === "zh" ? zh : en;
  const { operation, access, review_risk: classification } = approval.preview;
  const directoryRequest = approval.action === "tool" && approval.ref === DIRECTORY_REQUEST_TOOL && operation === "request_directory";
  const publicMediaDownload = approval.action === "tool" && approval.mode === "user_approval" &&
    approval.ref === PUBLIC_MEDIA && operation === "public_media_download";
  const webScope = approval.action === "tool" && approval.mode === "user_approval" && (
    (approval.ref === PUBLIC_WEB_SEARCH && operation === "public_search") ||
    (approval.ref === PUBLIC_WEB_OPEN && operation === "public_read") ||
    (approval.ref === PUBLIC_MEDIA && operation === "public_media_discover")) &&
    (approval.preview.public_web_consent === "conversation" || approval.preview.public_web_consent === "design_project")
    ? approval.preview.public_web_consent : undefined;
  const agentTool = approval.action === "tool" && approval.ref === interactiveAgentToolRef;
  const agentOperation = agentTool ? describeAgentOperation(approval.preview, t) : undefined;
  const approvalLabel = directoryRequest ? t("目录访问审批", "Folder access approval")
    : publicMediaDownload ? t("下载公开素材审批", "Public media download approval")
    : webScope ? t("搜索与公开网页审批", "Search and public webpage approval")
    : agentOperation ? t("智能体操作审批", "Agent action approval") : t("操作审批", "Operation approval");
  const summary = directoryRequest ? describeDirectoryRequest(approval.preview, t)
    : publicMediaDownload ? describePublicMediaDownload(approval.preview, t)
    : webScope ? describePublicWebRequest(approval.preview, webScope, t)
      : agentOperation ?? (agentTool ? unknownOperation(t) : describeOperation(approval.preview, t));
  const hasPreview = Object.keys(approval.preview).length > 0;
  const explanation = shortText(approval.preview.model_explanation) ?? (directoryRequest ? shortText(approval.preview.reason) : undefined);
  const consumed = settlement === "consumed";
  const byBeichen = row.decisionSource === "beichen";
  const approved = byBeichen ? t("北辰中枢（AI）批准", "Approved by Beichen") : t("已批准", "Approved");
  const expired = approval.expires_at_unix_ms <= Date.now();
  const status = feedbackPending ? approved + (row.turnEnded ? t("并附指示，未执行", " with instructions; not executed")
    : t("并附执行指示", " with instructions"))
    : settlement === "approved" ? (directoryRequest
    ? (byBeichen ? t("北辰中枢（AI）批准打开选择框（不代表目录已授权）", "Beichen approved opening the picker; this is not a folder grant")
      : t("已批准打开选择框（不代表目录已授权）", "Opening the picker was approved; this is not a folder grant")) : approved)
    : settlement === "denied" ? (byBeichen ? t("北辰中枢（AI）拒绝", "Denied by Beichen") : t("已拒绝", "Denied"))
      : settlement === "expired" ? t("已过期", "Expired")
        : settlement === "invalidated" ? t("已失效", "Invalidated")
          : settlement === "stopped" ? t("轮次已停止", "Turn stopped")
            : settlement === "review_unavailable" ? t("审查不可用", "Review unavailable")
              : pending === "unknown" ? (directoryRequest ? t("审批回执未确认", "Approval receipt unconfirmed") : t("决定未确认", "Decision unconfirmed"))
                : row.turnEnded ? t("轮次已结束", "Turn ended")
                  : expired ? t("已过期", "Expired")
                    : pending !== undefined ? (directoryRequest ? t("正在提交审批决定", "Submitting the approval decision")
                      : t("等待回执", "Waiting for confirmation"))
                      : approval.mode === "auto_review" ? t("自动审查中", "Under automatic review") : t("待审批", "Awaiting approval");
  const level = classification && typeof classification === "object" && "level" in classification ? classification.level : null;
  const reviewDetail = approvalFailureDetail(approval, t);
  const reviewerReason = row.reviewerReason ?? approval.reviewer_reason;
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
  const showSummary = hasPreview && !consumed && (!settled || settlement === "review_unavailable" || settlement === "invalidated" || pending === "unknown");
  const showActions = hasPreview && !settled && approval.mode === "user_approval";
  const showPickerHint = directoryRequest && showActions && pending !== "unknown";
  const disabled = !allowed || pending !== undefined;
  const deadline = settled ? null : new Date(approval.expires_at_unix_ms);
  const deadlineText = deadline === null || Number.isNaN(deadline.getTime()) ? null
    : deadline.toLocaleTimeString(language === "zh" ? "zh-CN" : "en", { hourCycle: "h23" });
  const manualDeadline = deadlineText === null
    ? t("人工审批最多等待 30 分钟。", "Human approval waits up to 30 minutes.")
    : t(`人工审批最多等待 30 分钟，请在 ${deadlineText} 前决定。`,
      `Human approval waits up to 30 minutes; decide before ${deadlineText}.`);
  const deadlineNotice = approval.mode === "auto_review"
    ? t("自动审查仅适用于这一次操作。", "Automatic review applies to this operation only.")
    : `${directoryRequest || webScope ? "" : t("只允许这一次操作。", "Permission is for this operation only. ")}${manualDeadline}`;
  const targetLabel = !agentTool && (operation === "run_sandboxed_command" || operation === "run_unsandboxed_command")
    ? t("运行位置：", "Runs in: ") : directoryRequest ? t("文件夹：", "Folder: ")
      : publicMediaDownload ? t("下载地址：", "Download address: ")
      : webScope ? (operation === "public_search" ? t("当前搜索词：", "Current query: ") : t("当前站点：", "Current site: "))
        : t("对象：", "Target: ");
  const pickerRequestId = `${pickerHintId}-request`;
  const pickerTargetId = `${pickerHintId}-target`;
  const modelText = agentOperation?.modelText;
  const operationText = <>
    <p id={showPickerHint ? pickerRequestId : undefined}><strong>{t("操作：", "Operation: ")}</strong>{summary.action}</p>
    {summary.target ? <p id={showPickerHint || publicMediaDownload ? pickerTargetId : undefined}>{targetLabel}<bdi>{summary.target}</bdi></p> : null}
    {modelText ? <p><strong>{modelText.label}</strong>{modelText.excerpt === undefined
      ? t("预览未提供文字。", "No text is shown in this preview.") : <bdi>{modelText.excerpt}</bdi>}</p> : null}
    <p id={webScope ? `${pickerHintId}-web-scope` : publicMediaDownload ? `${pickerHintId}-media-download` : undefined}>
      <strong>{t("影响：", "Impact: ")}</strong>{summary.effect}</p>
    {agentOperation?.permissions ? <p><strong>{t("权限范围：", "Permissions: ")}</strong>{agentOperation.permissions}</p> : null}
    <p><strong>{agentOperation ? t("模型给出的理由：", "Model's reason: ") : t("模型说明：", "Model explanation: ")}</strong>
      {explanation !== undefined ? <bdi>{explanation}</bdi> : agentOperation
        ? t("预览未提供单独的理由。", "This preview contains no separate reason.")
        : t("模型未说明为何需要这项操作。", "The model did not explain why this operation is needed.")}</p>
    {reviewerReason === undefined ? null : <p><strong>{t("审批模型意见：", "Reviewer's reason: ")}</strong><bdi>{reviewerReason}</bdi></p>}
  </>;
  const preview = <pre>{JSON.stringify({ action: approval.action, ...(approval.ref === null ? {} : { tool: approval.ref }), ...approval.preview,
    ...(approval.review_http_status === undefined ? {} : { http_status: approval.review_http_status }),
    ...(approval.review_provider_code === undefined ? {} : { provider_code: approval.review_provider_code }),
  }, null, 2)}</pre>;
  return <section className="interactive-approval" lang={language} aria-label={approvalLabel}
    data-interactive-record={row.key} data-settled={settled} data-consumed={consumed || undefined} tabIndex={-1}>
    {consumed ? null : <>
      <div className="interactive-approval__heading">
        <ShieldAlert size={15} aria-hidden="true" />
        <strong>{approvalLabel}</strong><span role="status">{status}</span>
      </div>
      {showSummary ? operationText : null}
      {showPickerHint ? <p id={pickerHintId}>{t("执行这次目录申请时会打开系统目录选择框，并定位到此文件夹。请确认同一文件夹；取消不会授予本次权限。",
        "Carrying out this request opens the system folder picker at this folder. Confirm the same folder; canceling does not grant this access.")}</p> : null}
      {settled || notices.length === 0 ? null : <small>{notices.join(" · ")}</small>}
      {reviewDetail !== null ? <p>{reviewDetail}</p> : null}
      {!settled ? <small>{deadlineNotice}</small> : null}
    </>}
    <details key={consumed ? "consumed" : settlement === "approved" ? "approved" : "request"} className="interactive-approval__details">
      <summary>{consumed ? <span role="status">{byBeichen ? approved + " · " : ""}{directoryRequest
        ? t("目录审批已使用（不代表目录已授权）", "Folder approval used; this does not confirm folder access")
        : byBeichen ? t("审批已使用", "Approval used") : webScope ? t("已批准搜索与公开阅读", "Search and public reading approved")
          : t("已允许这次操作", "Allowed this operation")}</span> : t("操作详情", "Operation details")}</summary>
      {hasPreview && settled && !showSummary ? operationText : !hasPreview && reviewerReason !== undefined
        ? <p><strong>{t("审批模型意见：", "Reviewer's reason: ")}</strong><bdi>{reviewerReason}</bdi></p> : null}
      {operation === "beichen.data_chart.design" && typeof approval.preview.chart_session === "string"
        ? <p>{t("制图会话：", "Chart session: ")}<code>{approval.preview.chart_session}</code></p> : null}
      {preview}
    </details>
    {showActions ? <ApprovalDecisionControls disabled={disabled} t={t} onDecision={(choice) => onDecision(approval, choice)}
      approvalDescription={webScope ? `${pickerHintId}-web-scope` : publicMediaDownload
        ? `${summary.target ? `${pickerTargetId} ` : ""}${pickerHintId}-media-download` : showPickerHint
        ? `${pickerRequestId} ${summary.target ? `${pickerTargetId} ` : ""}${pickerHintId}` : undefined}
      approvalButton={webScope ? t("批准搜索与公开阅读", "Approve search and public reading")
        : publicMediaDownload ? t("允许下载这一个素材", "Allow this one download") : t("批准", "Approve")} /> : null}
  </section>;
}

function ApprovalDecisionControls({ disabled, t, onDecision, approvalDescription, approvalButton }: Readonly<{
  disabled: boolean;
  t: Translate;
  onDecision: (choice: InteractiveApprovalChoice) => void;
  approvalDescription: string | undefined;
  approvalButton: string;
}>) {
  const [instruction, setInstruction] = useState("");
  const [reason, setReason] = useState("");
  const disclosure = useId();
  const instructionLabel = t("执行指示（可选）", "Execution instructions (optional)");
  const reasonLabel = t("拒绝理由（可选）", "Reason for denying (optional)");
  return <>
    <div className="interactive-approval__actions">
      <div className="interactive-approval__choice">
        <button type="button" className="interactive-session__control interactive-approval__accept" disabled={disabled}
          aria-describedby={approvalDescription} onClick={() => {
            const feedback = instruction.trim();
            onDecision(feedback ? { decision: "approve", approval_feedback: feedback } : { decision: "approve" });
          }}>
          <Check size={14} aria-hidden="true" />{approvalButton}
        </button>
        <input type="text" className="interactive-approval__reason" aria-label={instructionLabel} aria-describedby={disclosure}
          placeholder={instructionLabel} maxLength={interactiveApprovalTextLimit} disabled={disabled} value={instruction}
          onChange={(event) => setInstruction(event.currentTarget.value)} />
      </div>
      <div className="interactive-approval__choice">
        <button type="button" className="interactive-session__control" disabled={disabled} onClick={() => {
          const feedback = reason.trim();
          onDecision(feedback ? { decision: "deny", denial_feedback: feedback } : { decision: "deny" });
        }}>
          <X size={14} aria-hidden="true" />{t("拒绝", "Deny")}
        </button>
        <input type="text" className="interactive-approval__reason" aria-label={reasonLabel} aria-describedby={disclosure}
          placeholder={reasonLabel} maxLength={interactiveApprovalTextLimit} disabled={disabled} value={reason}
          onChange={(event) => setReason(event.currentTarget.value)} />
      </div>
    </div>
    <small id={disclosure}>{t("批准后，执行指示会先发给本轮模型，授权范围不变。拒绝只发送拒绝理由。请勿填写密码或密钥。",
      "Approval sends any instructions to the model before it acts, without widening permission. Denial sends only its reason. Do not include passwords or keys.")}</small>
  </>;
}

function shortText(value: unknown, maxLength = interactiveApprovalTextLimit): string | undefined {
  return typeof value === "string" && [...value].length <= maxLength ? value.trim() || undefined : undefined;
}

function targetName(value: unknown): string | undefined {
  return typeof value === "string" ? value.split(/[\\/]/u).filter(Boolean).at(-1) : undefined;
}

function serviceName(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  try { return new URL(value).host || undefined; }
  catch { return undefined; }
}

function describeDirectoryRequest(preview: InteractiveApproval["preview"], t: Translate): OperationSummary {
  return {
    action: preview.access === "read" ? t("此会话请求文件夹的只读权限。", "This conversation requests read-only folder access.")
      : preview.access === "write" ? t("此会话请求文件夹的读写权限。", "This conversation requests read and write access to this folder.")
        : t("此会话请求访问文件夹。", "This conversation requests folder access."),
    target: targetName(preview.target),
    effect: t("本请求不读取或修改文件内容。授权仅限此会话，可撤销。",
      "This request does not read or change file contents. Access is limited to this conversation and can be revoked."),
  };
}

function describePublicMediaDownload(preview: InteractiveApproval["preview"], t: Translate): OperationSummary {
  const design = preview.destination === "design_project";
  return { action: t("匿名下载此公开图片或视频。", "Download this public image or video anonymously."),
    target: typeof preview.url === "string" ? preview.url : undefined,
    effect: design ? t("只取这一个地址，并将副本加入本课件素材。不会自动插入页面，也不使用登录凭据。站点限制仍生效。",
      "Fetches only this address and adds a copy to this design's materials. It does not place it on a page or use sign-in credentials. Site restrictions still apply.")
      : t("只取这一个地址，并将副本附在本对话的当前回复中。不使用登录凭据，不授权其他下载。站点限制仍生效。",
        "Fetches only this address and attaches a copy to the current reply. It does not use sign-in credentials or allow other downloads. Site restrictions still apply.") };
}

function describePublicWebRequest(preview: InteractiveApproval["preview"], scope: "conversation" | "design_project",
    t: Translate): OperationSummary {
  return {
    action: scope === "design_project" ? t("允许本课件的对话联网搜索与读取公开网页。", "Allow web search and public webpage reading in this design project.")
      : t("允许本对话联网搜索与读取公开网页。", "Allow web search and public webpage reading in this conversation."),
    target: shortText(preview.operation === "public_search" ? preview.query : preview.host),
    effect: t("搜索词会发给外部搜索服务，网页只做匿名读取。仅限本机当前账号的这次登录，不含登录网页、下载或其他工具权限。现有权限和站点限制仍生效；退出、切换账号或撤销权限后须重新批准。",
      "Search terms go to an external search service; webpages are read anonymously. This is limited to your current local login and does not allow website sign-in, downloads, or other tools. Existing permissions and site restrictions still apply. Sign-out, account changes, or revocation require renewed approval."),
  };
}

function describeAgentOperation(preview: InteractiveApproval["preview"], t: Translate): AgentOperationSummary | undefined {
  if (preview.operation !== undefined) {
    if (preview.action !== undefined) return undefined;
    switch (preview.operation) {
      case "view_agents":
        return { action: t("查看智能体的状态。", "View agent status."),
          effect: t("会读取有权查看的状态，可能包含直属子智能体的回复摘录；不会改变智能体状态。",
            "This reads authorized status and may include a direct child's reply excerpt. It does not change agent state.") };
      case "validate_agent_request":
        return { action: t("校验智能体请求。", "Check the agent request."),
          effect: t("只返回参数错误，不执行智能体操作。", "This only returns a validation error; it does not perform an agent operation.") };
      default: return undefined;
    }
  }
  const agent = shortText(preview.agent_uid);
  const target = agent ? t(`智能体 ${agent}`, `Agent ${agent}`) : t("预览未列目标智能体", "Target agent not shown");
  const excerpt = shortText(preview.text_excerpt, 256);
  switch (preview.action) {
    case "spawn": case "continue": {
      const spawn = preview.action === "spawn";
      const skill = spawn && typeof preview.skill === "object" && preview.skill !== null && "name" in preview.skill
        ? shortText(preview.skill.name, 64) : undefined;
      const role = newChildAgentLabel(preview.role, t);
      return {
        action: spawn ? t("新建子智能体并交办任务。", "Create a child agent and delegate a task.")
          : t("给已有子智能体交办新任务。", "Give a new task to an existing child agent."),
        target: spawn ? (skill ? t(`${role}，使用技能「${skill}」`, `${role} using the skill "${skill}"`) : role) : target,
        effect: t("会尝试启动一轮子智能体工作。所用模型或获准工具可能联网；批准不代表已执行或完成。",
          "This attempts to start a child agent turn. The model or authorized tools may use the network; approval does not confirm execution or completion."),
        modelText: { label: t("任务摘录（模型提供）：", "Task excerpt (from the model): "), excerpt },
        permissions: agentLaunchPermissions(preview.tool_refs, skill !== undefined, t),
      };
    }
    case "send":
      return { action: t("向智能体发送消息。", "Send a message to an agent."), target,
        effect: t("消息会排入目标智能体的当前轮次，不另开一轮。", "This queues the message for the target agent's current turn without starting a new one."),
        modelText: { label: t("消息摘录（模型提供）：", "Message excerpt (from the model): "), excerpt } };
    case "close":
      return { action: t("关闭子智能体及其下属。", "Close a child agent and its descendants."), target,
        effect: t("它们须无活动轮次；关闭会清理它们的历史记录和自有附件。",
          "They must have no active turns. Closing them clears their histories and attachments they own.") };
    case "offer_transfer": {
      const receiver = shortText(preview.receiver_uid);
      return { action: t("邀请另一个智能体接管子智能体。", "Invite another agent to take over a child agent."),
        target: receiver ? t(`${target}；接收方：智能体 ${receiver}`, `${target}; recipient: agent ${receiver}`) : target,
        effect: t("只发送接管邀请；接收方接受前，管理关系不变。", "This sends an offer only. Management stays unchanged unless the recipient accepts.") };
    }
    case "accept_transfer":
      return { action: t("接受邀请并接管子智能体。", "Accept the offer and take over a child agent."), target,
        effect: t("接收邀请的智能体将成为其管理者；不会因此启动新一轮模型工作。",
          "The agent receiving the offer becomes its manager. This does not start a new model turn.") };
    default: return undefined;
  }
}

function newChildAgentLabel(role: unknown, t: Translate): string {
  switch (role) {
    case "general": return t("新建的通用子智能体", "New general-purpose child agent");
    case "research": return t("新建的研究子智能体", "New research child agent");
    case "execution": return t("新建的执行子智能体", "New execution child agent");
    case "vision": return t("新建的视觉子智能体", "New vision child agent");
    default: return t("本对话的新子智能体", "New child agent in this conversation");
  }
}

function agentLaunchPermissions(refs: unknown, usesSkill: boolean, t: Translate): string {
  const tools = refs === undefined ? t("预览未列工具，使用现有授权内的默认范围。",
    "No tool list is shown; the default scope stays within existing permissions. ")
    : Array.isArray(refs) && refs.every((ref) => shortText(ref) !== undefined) ? (refs.length === 0
      ? t("未请求委派工具。", "No tools were requested for delegation. ")
      : t(`请求委派 ${refs.length} 项工具（见详情），仍以现有授权为准。`, `${refs.length} tools requested for delegation (see details), subject to existing permissions. `))
      : t("无法从预览确认工具范围。", "The tool scope cannot be confirmed from this preview. ");
  const attachments = t("预览不列附件；只有明确指定且已有权限的附件才可随任务提供。",
    "This preview does not list attachments; only explicitly selected, already authorized attachments can be passed with the task.");
  return tools + attachments + (usesSkill ? t("技能本身不授予权限。", " The skill itself does not grant permissions.") : "");
}

function unknownOperation(t: Translate, target?: string): OperationSummary {
  return { action: t("执行一次工具操作。", "Run a tool operation."), target,
    effect: t("工作台无法确认此操作是否会修改文件或联网。", "File changes and network use are unconfirmed.") };
}

function describeBrowserAction(preview: InteractiveApproval["preview"], t: Translate): OperationSummary {
  const target = preview.browser_scope === "conversation_sidebar"
    ? t("本对话的浏览器侧栏", "This conversation’s browser sidebar")
    : t("受管浏览器中的网页", "A managed browser page");
  const action = (() => {
    switch (preview.action) {
      case "click": return t("点击一次网页元素。", "Click an element on the page once.");
      case "click_point": return t("点击一次网页上的指定位置。", "Click a location on the page once.");
      case "type": case "type_at_point": return t("在网页中输入文字。", "Type text into the page.");
      case "select": return t("选择网页上的选项。", "Select an option on the page.");
      case "press": return t("向网页发送一次按键。", "Send a keystroke to the page.");
      case "scroll": return t("滚动网页。", "Scroll the page.");
      case "set_viewport": case "set_zoom": return t("调整网页显示。", "Adjust the page view.");
      default: return t("在网页上执行一次操作。", "Perform an action on the page.");
    }
  })();
  return { action, target, effect: t(
    "网页可能联网、跳转、提交数据或改变页面状态。批准只允许这次操作，不代表执行成功。",
    "The page may contact a site, navigate, submit data or change state. Approval permits only this action; it does not confirm success.") };
}

function describeOperation(preview: InteractiveApproval["preview"], t: Translate): OperationSummary {
  const { operation, access, network } = preview;
  const conversation = describeConversationOperation(preview, t);
  if (conversation !== undefined) return conversation;
  const target = targetName(preview.attachment_name) ?? targetName(preview.target);
  const folder = targetName(preview.working_directory) ?? targetName(preview.project_root);
  const noNetwork = t("不会联网。", "It will not use the network.");
  const readOnly = t("不会修改文件；读到的内容会交给本轮模型。", "No files are changed; the contents read are passed to this turn's model.");
  const listOnly = t("不会修改文件；列表会交给本轮模型。", "No files are changed; the list is passed to this turn's model.");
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
    case "present_html":
      return { action: t("准备本地网页预览。", "Prepare a local webpage preview."), target,
        effect: t("会读取网页和所列资源。是否打开预览仍由你决定。", "This reads the webpage and listed resources. You decide whether to open the preview.") };
    case "offer_browser_page":
      return { action: t("提供一个已打开的网页。", "Offer an already-open webpage."), target: t("当前对话的浏览器页面", "This conversation's browser page"),
        effect: t("这一步不会修改文件或发起新的网络访问。打开网页仍由你决定。", "This does not change files or make a new network request. You decide whether to open the page.") };
    case "external_mcp_call": {
      const networkTool = preview.transport === "streamable_http";
      const endpoint = networkTool ? serviceName(preview.target) : undefined;
      const toolName = shortText(preview.tool) ?? shortText(preview.tool_name) ?? target;
      return { action: t("将本次请求交给外部工具处理。", "Send this request to an external tool."), target: endpoint && toolName ? `${endpoint} / ${toolName}` : endpoint ?? toolName,
        effect: networkTool ? t("会将这次请求发到外部服务，能否修改数据取决于该服务。", "The request will be sent to an external service, which may change data.")
          : t("外部工具可能修改数据、读写文件或联网；具体影响取决于该工具。", "The external tool may change data, access files, or use the network; the exact impact depends on the tool.") };
    }
    case "public_search":
      return { action: t("在网上搜索此查询。", "Search the web for this query."), target: shortText(preview.query),
        effect: t("搜索词会发送给外部搜索服务。", "The query will be sent to an external search service.") };
    case "browser_service.act": return describeBrowserAction(preview, t);
    case "public_read": case "browser_service.open": case "browser_service.navigate":
      return { action: t("联网打开网页。", "Open a webpage over the network."), target: shortText(preview.host) ?? shortText(preview.destination_host),
        effect: t("会向外部网站发出请求。", "This will make a request to an external website.") };
    case "computer_use.capture_read_only":
      return { action: t("截取你确认的窗口或显示器。", "Capture the window or display you confirm."),
        effect: t("截图可能包含屏幕上的内容，并供本轮模型处理；不会操作键鼠。", "The screenshot may contain visible information for the model to process; this does not control the keyboard or pointer.") };
    case "beichen.data_chart.design":
      return { action: t("执行制图操作。", "Run a chart design operation."), target: chartStageLabel(preview.chart_stage, t),
        effect: t("工作台无法确认此步骤是否会修改文件或联网。", "This step's file changes and network use are unconfirmed.") };
    case "list_directory": case "search_paths":
      return { action: t("查看文件夹中的文件列表。", "Look up files in a folder."), target, effect: listOnly };
    case "list_zip":
      return { action: t("查看压缩包里的文件列表，不解压。", "List files in an archive without extracting them."), target, effect: listOnly };
    case "read_zip_text":
      return { action: t("阅读压缩包里的文本，不解压到磁盘。", "Read text in an archive without extracting it to disk."), target, effect: readOnly };
    case "list_backups":
      return { action: t("列出已有备份，不恢复文件。", "List existing backups without restoring them."), target, effect: listOnly };
    case "read_text": case "search_text":
      return { action: t("只读查看本机文件。", "Inspect local files without editing them."), target, effect: readOnly };
    case "write_text": case "replace_text": case "append_text":
      return { action: preview.backs_up_existing_file === true ? t("修改现有文件。", "Change an existing file.")
        : t("写入文件。", "Write a file."), target, effect: noNetwork };
    case "restore_backup":
      return { action: t("用备份恢复文件。", "Restore a file from its backup."), target,
        effect: t("会替换当前文件内容，不会联网。", "It will replace the file's current contents without using the network.") };
    case "notes_convert": case "notes_export":
      return { action: operation === "notes_convert" ? t("转换笔记格式。", "Convert the note format.") : t("导出整理后的笔记。", "Export the organized notes."), target,
        effect: t("会另存为新文件，不覆盖原文件。", "This saves a new file without overwriting the original.") };
    case "notes_set_default":
      return { action: t("更改笔记默认导出格式。", "Change the default export format for notes."), target: shortText(preview.new_format),
        effect: t("影响此工作区中当前用户以后的笔记导出，不会改已有文件。", "This affects future note exports for the current user in this workspace, not existing files.") };
    default: return unknownOperation(t, target);
  }
}

function describeConversationOperation(preview: InteractiveApproval["preview"], t: Translate): OperationSummary | undefined {
  const target = shortText(preview.conversation_id);
  const read = t("不会改动该对话；读到的内容会交给本轮模型。", "The conversation is not changed. What is read goes to this turn's model.");
  switch (preview.operation) {
    case "conversation_history_read": case "conversation_message_read":
      return { action: t("读取指定对话的消息。", "Read messages from the specified conversation."), target, effect: read };
    case "conversation_attachment_read":
      return { action: t("读取指定对话中的附件。", "Read an attachment in the specified conversation."), target, effect: read };
    case "conversation_attachment_index_read":
      return { action: t("查看指定对话的附件列表。", "List attachments from the specified conversation."), target, effect: read };
  }
  if (typeof preview.source_project_id !== "string") return undefined;
  switch (preview.operation) {
    case "create":
      return { action: t("在当前项目中新建对话。", "Create a conversation in this project."), target: shortText(preview.title),
        effect: t("只新建对话，不会发送消息。", "No message will be sent.") };
    case "history":
      return { action: t("读取指定对话的消息。", "Read messages from the specified conversation."), target, effect: read };
    case "targets": case "projects": case "status": case "agents": case "receipt": case "presentation_receipt":
      return { action: t("查看指定工作台项目或对话的信息。", "Read information about the specified Workbench project or conversation."),
        target: target ?? shortText(preview.project_id), effect: read };
    case "draft_read":
      return { action: t("读取指定对话中尚未发送的草稿。", "Read the unsent draft in the specified conversation."), target, effect: read };
    case "draft_edit": case "draft_patch": case "draft_clear":
      return { action: preview.operation === "draft_clear" ? t("清空指定对话的草稿。", "Clear the draft in the specified conversation.")
        : t("编辑指定对话的草稿。", "Edit the draft in the specified conversation."), target,
        effect: t("只会变更草稿，不会发送消息。", "Changes the draft without sending a message.") };
    case "send": case "draft_send":
      return { action: t("向指定对话发送消息。", "Send a message to the specified conversation."), target,
        effect: t("会在目标对话发起一轮新的模型调用。", "Starts a new model turn in the target conversation.") };
    default: return undefined;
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
    case "provider_failed": return t("审批模型服务商返回错误。", "The approval model provider returned an error.");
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
