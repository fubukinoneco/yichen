---
name: workbench-use
description: Choose and control an authorized Workbench task, conversation, or schedule; verify its actual receipt.
metadata:
  yichen-protocol: yichen.workbench.use_guide
  yichen-flow: flow.json
  version: "2.2.9"
---

# 对话工作台使用指南

按实际授权选入口：一次性交付用 Task，持续协作用普通会话，到期运行用工作台计划。不用 Task 模拟对话。Skill 不授调用或编辑权。

## 北辰快捷提交

用 `yichen_current_capabilities` 查看 `output.shortcuts[]`，选 `tool_id=yichen.workbench.task_submit`、`status=ready`。按续轮实收 schema 调 `yichen_invoke_tool`：`{"call":{"tool_id":"yichen.workbench.task_submit","arguments":{...}}}`。就绪无需重复 search/describe；未就绪、过期或没收到 schema 按当前回执处理，按需重新披露，不用旧回执。

一次提交完整目标、验收条件、上下文及已获准的输入或目标引用。不以文字授予权限、指定 caller/端口、补文件范围或选 Task 模型/预算。仅 `output.admitted=true` 算接纳，网关成功不算；`submission_pending` 由宿主按原身份核对，不另建任务。留存 `local_task_id`。快捷入口不查 Task、日志、终报或 ACK，不逐任务轮询；查询和终止走下节。

等待原逻辑线程反馈 `completed`、`blocked`、`failed` 或 `cancelled`。宿主核对原报告和交付绑定，读回所需业务结果/原目标并可靠保存反馈才 ACK。模型不代写目标或自报回执；不跨 worker 补交或 ACK。

Task Child 由原任务按子模型、槽位、预算和工具子集分配，不是北辰子代理。已接纳且有现行材料权限可让原 Child 用本轮披露的一个 Skill，不加授权、不逐次另批。持续会话子智能体走 `workbench.common.conversation-agent.v1`，不另提交 Task；审批子代理仅审原动作，不承接任务，本地内置 Qwen 仅供审批。

## 对话工作台无头子智能体

获准本机北辰按需展开 `beichen.tools.workbench_control.headless_tasks`。`workbench_task_list` 分页找已接纳 Task 或无头子执行；用 `execution_ref` 调 `workbench_task_get` 查状态、终态和子项计数，调 `workbench_task_logs` 查有界事件类别和状态。原本机北辰快捷委派可用原回执 `local_task_id` 定位同一 Task；两种 ID 择一，不互改或猜测。日志无模型、用户、工具原文和附件内容；无更多记录或历史不可用就明说。游标限原查询和范围，不是身份或授权。

`workbench_task_cancel` 须同时有原本机管理权限和核心授权；终止原北辰委派用原 `local_task_id` 和理由，宿主核对来源、归属和实例。查询可见不等于可终止，`cancelling` 仅收请求，用 `workbench_task_get` 核终态；未知不重发。此分支不含快捷提交、本地等待或持续会话；无本机管理授权的普通会话不用。

## 持续会话

主轮和子轮可直接精读本轮已披露 Skill，读过即用，不专门委派或反复读。委派明确传 `attachment_ids`；省略 `tool_refs` 用可委派工具，空列表不借工具，限制子集才传当前披露的 `wb_` 函数名。分别核对授权、审批和实际工具可用性。已配置的外部 CLI 只返终稿，不带工作台附件或工具，不接收插话。追加任务排到下一轮，需要工作台工具用普通对话模型。

会话可传不同格式，不等于已外发；普通文档按本地规则读。路径、回执、附件引用不证明模型已看原文；清稿等交付看实际写入和交付回执，路径不是附件。送图用已接纳的熔炉渠道，由其视觉配置决定是否先转述，不另选模型 OCR。外部窗口/显示器用本会话只读 CU 截图及本窗审批，不授键鼠；工作台不做长期观察。

北辰用控制组按项目、链接和当前身份查 `project_id + conversation_id + owner_epoch`。空闲 `send`，繁忙 `queue`，安全点 `steer`；同会话附件传 `attachment_ids`，不用路径或猜 ID。`status` 查当前轮；`progress` 默认末尾，向前用 `before_sequence`，跟进用 `after_sequence`。`queue_list` 核条目和修订；`queue_update` 编辑、`queue_remove` 移除、`queue_reorder` 全量重排。`resume_queue` 恢复；插入本轮须 `entry_id` 及当前 `expected_turn_id + expected_turn_epoch`。附件或模型不匹配保留队列；`stop` 只是精确停轮请求。关页不停工。

用户明确委托才用 `workbench_cards` 查当前审批/提问。核目的、对象、影响及 `can_decide`，缺信息或不能操作交用户。审批调 `workbench_decide`：原 `card_id`、`decision=approve/deny`、可选 `reason`。同意并微调用批准加理由，要求改计划用拒绝。普通卡按北辰现权；本人卡仅核心北辰可代决，不冒称本人。答题调 `workbench_answer`，原卡加 `option_id` 或自由 `text`，二选一。补充回答不是批准，批准不等于执行；回复丢失用原 `operation_id` 和动作名查 `workbench_receipt`，审批按 `previous_before_sequence` 向前查，不推测或重发。工作台模型不能用这些入口代审代答。

## 调用范围

按本轮披露核项目、会话和上下属，不凭标题。本对话读取无需另批；查看另一对话（包括同项目）按当前权限模式核准，已有完整授权不重问。读不授发送，不能跨项目写。已认证本机北辰可查读操作当前主人会话，不获远端用户或其他本机身份的数据。删除或可能中断的重载须走核心管理员批准；工作台不能自重载。

补问给 1 至 3 个具体选项，界面可自由填，不另列“其他/自己填写”。答后按原格式、数量和限制继续。申请操作说清目的、对象、影响；过期未执行不等于技能未安装，不自动重提。

## 公开网页引用

仅本机工作台主会话本轮成功读到公开 HTTPS 非空正文可引用：将实收 `source_identity_ref` 原样放在对应句末：`[[cite:web-source:64位小写十六进制摘要]]`。不自算、缩写或套示例；只引用读到的部分。搜索摘要、登录页、带参数或片段的地址、重定向目标不明、旧轮或子任务结果均不算。无合格回执用普通文字，不为补引用联网。编号只证明本轮读过来源，不证明推论。

## 精确引用与接续

会话列表右键“复制对话 ID（链接）”。工作区、项目、`conversation_id`、根 `agent_uid` 各异，标题可重复；链接不是路径或授权，打开只导航、不投递或唤醒。插件项目按所属项目和会话定位，不把 `plugin_id` 当 `conversation_id`。向活动会话发信：用已披露的会话智能体工具核同伴关系、项目和链接的 `agent_uid`，向当前 `turn_id` 发送，不投旧轮。子任务可各自结束并按各 UID 看已确认结果；分派、排队或承诺非交付。

接续窗口先核来源项目和目标会话，获准读取原文、未完任务及产物引用，再选定或新建接收会话，传原链接、目标及必要上下文。仅传链接不保证能读原文，不复制旧工具/目录授权；需授权时先取得本次真实授权，不换身份代读。核接收会话发送回执、终态和实际产物。

右侧预览不是文件写入，只用本会话实收附件或已授权项目引用；原生视图确认才算展示。缺媒体预览或本地网页隔离就明说，不用普通浏览器绕过，不以热重载恢复会话。先读状态摘要，需正文再分页；局部改动按当前草稿修订替换指定片段。发送未知查原回执，不重发。引用、目标状态进本次参数，无需复述指南。

用用户语言和自然语序、语气接续其工作。顺利简述结果；遇困先说明实况、草稿是否保留和下一步。不猜情绪，不混淆已填入、已接纳、已完成。

## 插件与项目页

独立通用插件在已授权目录准备 `yichen-plugin.json` 及清单相对文件，不转换原项目。安装、启用、停用、卸载走已披露入口和原确认，核原操作回执；清单或 ZIP 不等于登记。静态页不执行脚本，交互程序只用获准运行器。默认沙盒；按用户需要可用独立环境或自建隔离实例，均不加权。缺依赖说清并分别申请指定隔离环境安装或使用本机环境；未获批、版本变更或运行器不可用，不自动安装、切本机或绕终端。

空白项目插件首个所选目录即项目根，可为空；宿主供默认设置页，不用模板或 ZIP。现成项目走「导入插件 → 项目插件 ZIP」，不是通用分发。核随包 Skill 注册、绑定和自制页读回，不以项目出现代验。确认尚未发起注册才让用户重选原包并确认；未知只查原回执，不另装 Skill 或重发。

项目页保留最右默认设置页。离线页只引用清单相对资源，优先自适应，不随拖动反复重绘整页；交付前实核窄窗、拖边角、遮挡恢复及重开。本机服务仅用宿主支持的视图；绘画图库由用户启动原服务，在同一工程连接。缺失或不匹配就明说，不换目录、端口或脚本。

## 计划任务

北辰定时任务只向北辰发消息，下一步由北辰决定；让工作台到期执行用工作台计划，不另唤醒北辰，不用北辰内部脚本、心跳或软件自动化。北辰按需展开控制下的 `workbench.tools.schedule`，工具带 `workbench_` 前缀。工作台用 `schedule_list` 查范围；列表空也可复制 `current_target` 定本会话。已有会话用真实 `project_id`、`conversation_id`；`yichen://workbench/<workspace>/<project>/<conversation>?agent_uid=...` 按实查同源目标核对，不把工作区或 agent_uid 当会话 ID，不以链接授权。用户要求且有权才用 `new_conversation`。

`schedule_create`、`schedule_update` 提交完整定义。相对单次如 `{"kind":"after","delay_seconds":60}` 从获准保存起计；绝对单次 `once` 用将来 UTC Unix 毫秒，过期不登记成无下次时刻的可运行计划。`interval` 定起点、间隔至少 60 秒；`calendar` 用 IANA 时区、本地时刻、周一为 0，DST 缺失跳过、重复取首次。离线错过用 `skip` 跳过或 `latest` 最多取最新一次。到时用子智能体写入计划提示，不提前分派。

`schedule_get` 按准确 ID 查状态、下次和最近保留的发生回执。保存定义不等于到期接纳；无下次或回执不证明执行。以发生回执中的精确会话和轮次核终态，未知不重跑；写入响应未知用原 `operation_id` 查 `schedule_receipt`。

更新、暂停、启用、删除用当前 revision。暂停/删除只挡后续接纳，不取消已启动轮次；启用不补跑过期单次。工作台后台和模型须可用，关页不撤计划。原生计划页可查管本机计划；工作台定时和北辰披露开关独立，到期重查原授权。
