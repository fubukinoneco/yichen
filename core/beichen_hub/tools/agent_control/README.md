# 易辰原生控制接口（yichen.agent_control）

> 对易辰框架的原生控制接口（非必要情况下不直接使用）。先查询工具包清单，再按需调用具体脚本工具。

这是北辰中枢可查询的脚本工具包。桌面端另有同名 Rust 工具包注册在 YiChen 工具网关中，通过北辰中枢已有的渐进披露能力（`yichen_search_tools` / `yichen_describe_tool` / `yichen_invoke_tool`）发现与调用；本目录中的脚本是同一接口的独立客户端，供人工或脚本化排查使用。

## 端点文件

桌面应用启动后写入：

```text
<data>/system/agent-bridge/endpoint.json
```

内容：`port`（随机端口，仅绑定 127.0.0.1）、`token`（每次进程启动随机）、`pid`。

## 脚本清单

见 `manifest.json`。每个脚本对应一个 bridge HTTP 端点：

| 名称 | 方法/路径 | 用途 |
| --- | --- | --- |
| status | GET /api/agent/v1/status | 运行状态与数据根目录 |
| diagnostics | GET /api/agent/v1/diagnostics?limit=&cursor=&code=&severity= | 有界、可分页过滤的组件运行时诊断账本 |
| component-instances | GET /api/agent/v1/components/instances?instance_id= | 当前身份和工作区的组件生命周期、状态投影可用性及命令队列计数 |
| page-capture | POST /api/agent/v1/page/capture | 捕获当前已认证且可见的易辰主页面，并形成一次性受管图像附件 |
| tasks | GET /api/agent/v1/workbench/tasks?limit=&cursor= | 当前身份的 V2 工作台任务脱敏列表，每页最多 50 项 |
| task | GET /api/agent/v1/workbench/task?execution_ref= | 当前身份的 V2 任务终态及接收方交付状态 |
| workbench-task-cancel | POST /api/agent/v1/workbench/task-cancel | 仅接受 execution_ref 与 1..2048 字符的有界理由；由桌面注入当前认证身份并调用正式 `llm.control.task.cancel` |
| beichen-workbench-delivery | GET /api/agent/v1/beichen/workbench-delivery?execution_ref= | 当前身份的北辰工作台交付闭环诊断；只接受 task:<64位小写十六进制>，不接受 caller/person/workspace 选择器 |
| workbench-thread-release | GET /api/agent/v1/workbench/thread-release?execution_ref= | 当前身份和工作区的一次实时最终线程回收只读投影；不触发 maintenance、release 或 retry |
| capability-registry-diagnostics | GET /api/agent/v1/capability-registry/diagnostics | 当前身份和工作区在真实 tool gateway 中的 visible catalog binding 与有界计数；不返回权限上下文、定义或 prompt |
| cognition-diagnostics | GET /api/agent/v1/cognition/diagnostics | 当前身份和工作区已绑定认知运行的健康快照、心跳新鲜度及恢复暂存计数；不启动或恢复运行 |
| cognition-chain-capture | POST /api/agent/v1/cognition/chain-capture | 精确计划request_id的显式五分钟内存捕获；可选target为conversation（默认）、formal_commit、recovery_cache；忙碌不覆盖，不执行请求 |
| cognition-chain | GET /api/agent/v1/cognition/chain?request_id=&target= | 按原target只读会话、正式提交或恢复摘要；CLI通过可选--capture-target传入，不读正文、不启动捕获或恢复 |
| personal-link-diagnostics | GET /api/agent/v1/interconnect/personal-link-diagnostics?link_ref= | 精确link_id或已知peer工作区引用；当前owner接入阶段、本地治理映射实查、对端历史ACK、凭证状态与撤销状态 |
| beichen-conversation-diagnostics | GET /api/agent/v1/beichen/conversation-diagnostics?request_id=&flow=message\|interaction | 按一条原生会话 request_id 解析当前身份和工作区的持久 Run，并读取其有界安全工具失败；不接受身份、工作区或 Run 选择器 |
| workbench-diagnostics | GET /api/agent/v1/workbench/diagnostics | 工作台进程健康、脱敏退出诊断与最多八项失败或阻塞任务；保留 next_cursor |
| workbench-timing-capture | POST /api/agent/v1/workbench/timing-capture | 测试前显式开启一次捕获；timing window_ms 为 1..1800000，first-party-stacks 仍最多 300000。可用 execution_ref 绑定当前身份已知任务，否则捕获下一任务；忙碌不覆盖，默认关闭、仅内存，同时启用宿主投递时序 |
| workbench-timing | GET /api/agent/v1/workbench/timing?execution_ref=... | 只读已捕获任务的阶段时间线、累计次数、耗时和可选栈聚合；不触发新捕获、不读取原始账本 |
| network-timing-capture | POST /api/agent/v1/interconnect/network-timing-capture | 空 JSON 对象显式开启当前身份/工作区的下一次网络设置更新捕获；不执行更新或启动监听，忙碌不覆盖 |
| network-timing | GET /api/agent/v1/interconnect/network-timing?command_id=... | 按精确 command_id 读取已捕获的固定阶段、耗时与安全码，不返回端口、地址、身份、路径或防火墙规则 |
| workbench-transcript-diagnostics | GET /api/agent/v1/workbench/transcript-diagnostics?execution_ref=... | 检查单条任务历史可读性及安全字段级失败；不返回对话文本，只读取一页的计数和失败位置 |
| workbench-task-failures | GET /api/agent/v1/workbench/task-failures?execution_ref=... | 当前身份单条任务的运行期首个异常及收尾异常安全投影，内存容量与十分钟留存受限；不返回原始消息或路径 |
| workbench-request-failures | GET /api/agent/v1/workbench/request-failures?limit= | 只读内存中最近最多 8 项、10 分钟 TTL 的安全失败投影；覆盖任务提交校验及渠道、设置、搜索/OCR 管理失败，只返回固定错误码、字段位置/类型和安全调用坐标，无 prompt/业务值/原始 trace，不触发采样 |
| activity | GET /api/agent/v1/resource/index/activity | 资源索引活动、控制意图语义与终态 Stage1 工作台错误链关联。stage1_direct_v1 的 resource-index-run- 父号按当前身份、批次、父号读 stage1_direct，不是工作台公开 Run 号；仅 stage1_run_ 沿用原工作台错误链。旧安装缺失此投影不证明未提交。 |
| control | GET /api/agent/v1/control | 控制接口自述端点目录 |
| ready | GET /api/agent/v1/resource/index/ready | 结构判断输入（作用域、方案修订、资源清单）；workbench_managed 的绑定修订为 0，不探测旧模型渠道，也不保证标准 Task 已接纳 |
| file-import | POST /api/agent/v1/resource/file/import | 从私有收件箱导入一个带大小和 SHA-256 围栏的文本文件 |
| resource-use-status | GET /api/agent/v1/resource/use/{use_id} | 当前身份和工作区的 Resource Use Coordinator 脱敏状态 |
| resource-use-prepare | POST /api/agent/v1/resource/use/prepare | 通过统一 Coordinator 准备资源使用操作 |
| resource-use-commit | POST /api/agent/v1/resource/use/commit | 提交已准备的资源使用操作 |
| resource-use-cancel | POST /api/agent/v1/resource/use/cancel | 取消资源使用操作 |
| external-login-status | GET /api/agent/v1/resource/external/login/status | 外部渠道脱敏登录状态 |
| external-login-start | POST /api/agent/v1/resource/external/login/start | 启动仅支持二维码的身份绑定登录会话 |
| external-login-poll | POST /api/agent/v1/resource/external/login/poll | 轮询登录会话并在成功时安全保存凭据 |
| external-login-cancel | POST /api/agent/v1/resource/external/login/cancel | 取消扫码会话，不删除已有凭据 |
| start | POST /api/agent/v1/resource/index/start | 仅结构判断：`stage1_structure_only=true`、`execution_mode=facts_only`、`prompt=""`（使用冻结提示目录）。通过 ready 取范围、代次和修订；限定单包时 selections 传该包 entry_id、expected_revision 与空 target_item_ids，不传空 selections。成功接纳还须按批次核终态和正式项。 |
| force | POST /api/agent/v1/resource/index/force | 旧全量重索引已停用，不自动改投结构任务 |
| cancel | POST /api/agent/v1/resource/index/cancel | 取消资源索引批次 |
| resource-control-plane-list | POST /api/agent/v1/resource/control-plane/list | 按服务端筛选和游标读取资源三阶段摘要；无筛选也要传 `{"review_states":[],"review_slots":[],"task_states":[],"task_stages":[],"page_size":10}` |
| resource-control-plane-detail | GET /api/agent/v1/resource/control-plane/detail?resource_id= | 读取一个资源及其资源项的阶段详情 |
| resource-control-plane-task-list | POST /api/agent/v1/resource/control-plane/tasks | 读取跨资源的有界任务页 |
| stage1-review-load | POST /api/agent/v1/resource/stage1/review/load | 读取第一阶段审核队列与恢复草稿 |
| stage1-review-save | POST /api/agent/v1/resource/stage1/review/save | 使用逐项修订围栏保存第一阶段审核决定 |
| review-list/detail/events | POST/GET /api/agent/v1/resource/review/... | 读取统一审核队列、详情与脱敏事件 |
| review-batch-plan/execute | POST /api/agent/v1/resource/review/batch/... | 创建并按服务器摘要执行最多 64 项的批量领取/释放计划；身份与时间不接受客户端输入 |
| resource-mutation-plan/execute | POST /api/agent/v1/resource/mutation/... | 预览并按桌面签发摘要执行单资源 Split 或多资源 Merge；复用桌面计划缓存 |
| review-claim/release/draft-save | POST /api/agent/v1/resource/review/... | 领取、释放并保存有修订围栏的审核草稿 |
| review-return/reject/publish/reconcile | POST /api/agent/v1/resource/review/... | 通过完整审核头围栏执行阶段拥有的决定 |
| review-quarantine | POST /api/agent/v1/resource/review/quarantine | 按来源、记录标签、修订和指纹显式隔离异常行 |
| stage2-start/status/cancel/pause/resume/retry | GET/POST /api/agent/v1/resource/stage2/... | 信息索引停用，不受理新建、恢复或重试；可按原身份观察历史会话 |
| stage3-settings/start/status/cancel | GET/POST /api/agent/v1/resource/stage3/... | 数据库构建停用；历史配置和结果的读取不是构建准入 |
| stage3-review-detail/test-query | GET/POST /api/agent/v1/resource/stage3/... | 读取第三阶段候选并显式查询 TEST corpus |
| stage3-ocr-capabilities | GET /api/agent/v1/resource/stage3/ocr-capabilities | 只读经过 LLM 工作台投影的星核熔炉 OCR 渠道能力快照 |

## 使用

认知链捕获必须在测试前用计划会话的精确request_id显式开启，再正常提交同一会话；不能在测试后arm来推断之前发生过什么。两端均由桌面注入当前owner/workspace，只接受request_id，不接受trusted context或身份选择器。内存最多五分钟采集，原采集窗口结束后最多保留十分钟，无后台轮询；未观察、未知和真实零结果分开。M01字段只反映已有typed追赶调用，context字段只反映真实经过可信绑定验证的查询；hash/计数/状态不包含正文。该工具不证明组织提交、CAS readback或repair/offline恢复完整链已通过。

个人设备诊断只接受1..128字节的安全引用，不接收person/device选择器或整段邀请。`local_binding_ready=null` 表示本地治理读取未知，`false` 才表示确认未就绪；对端ACK是已接纳回执，不冒充对端当前数据库实时核验。owner、link generation、凭证或撤销状态在读取中变化时返回不可用，不重试或修复。它不创建关系、不重新登记、不认证重连、不读消息正文。仅在对应测试窗口按具体引用读取。

```powershell
python core/beichen_hub/tools/agent_control/bridge_client.py `
  --endpoint-file <data>\system\agent-bridge\endpoint.json status
```

所有请求必须携带 `Authorization: Bearer <token>`；桥接仅监听 127.0.0.1，不对外网开放。工作台读取复用当前身份的 V2 observation API；不扫描 sidecar 原始账本，不把 V1 run 映射成 V2 task。旧 `runs/run` 路径及工具已移除，模型工具名为 `yichen.agent_control.workbench_tasks/workbench_task`，详情只接受 `task:<64位小写十六进制>` 的 `execution_ref`。显式取消工具 `yichen.agent_control.workbench_task_cancel` 只接受同一 `execution_ref` 与有界 `reason`，由桌面读取当前认证 person、生成幂等键，并复用 sidecar 已注册的 owner Control grant 调用 `llm.control.task.cancel`；不接受 caller/person/workspace、组件身份或控制 grant，响应中的 `cancelling` 也不冒充任务已经终态。`beichen-workbench-delivery`（模型工具 `yichen.agent_control.beichen_workbench_delivery`）同样只接受该 `execution_ref`，通过桌面认证身份读取 owner sweep 与 task 两个相关域，并在读取前后重新确认当前 person；客户端不能提交 caller/person/workspace 或任何身份选择器。返回 schema `1.0` 的记录只包含 scope、state、阶段、闭集错误分类/错误码和有界计数，owner sweep 不会被推断为 task。目标、产物内容、模型输出、上下文、stderr 原文、内部身份和密钥材料都不进入桥接响应；完整对话仍由桌面工作台终端专用的只读入口提供。

`workbench-timing` 的 worker 汇总区分四个毫秒字段：`worker_wall_ms` 是任务观察区间的墙钟耗时，`worker_thread_cpu_ms` 是该 worker 线程自身的 CPU 时间，`provider_submit_and_wait_wall_ms` 是模型请求等待区间的并集，`unattributed_worker_wall_ms` 是 worker 墙钟时间扣除上述并集后的未归因时间。最后一项仍可能包含本地 I/O、锁等待和其他调度，不能称为 CPU 时间。worker 区间未结束时四项为 null；CPU 时钟不可用时该项也为 null，不冒充零。细分区间使用已有 `started_offset_ms` 与 `duration_ms`，不能把嵌套 span 当作互斥时间相加。

可选 profile 的 `grouping=role-state-function-stack` 按角色、状态和函数栈聚合；行号是该组最近观察的代表位置，不是独立分组键。`sample_count` 是采样 ticks；`represented_sample_count` 是仍保留在 worker/waiter 分组中的 ticks，不包含额外持锁者观察。`dropped_sample_count` 是丢失观察/采集记录的兼容汇总，`evicted_observation_count` 单列容量淘汰的历史观察，不能拿它们与 ticks 直接相除作为丢样率。`first_sample_offset_ms`、`last_sample_offset_ms` 表示实际采样范围，无样本时为 null。最多保留 64 组，满额时按频次及最近观察时间替换，后续阶段不会因早期行号组合而永久无法进入快照。估算墙钟驻留仍不是 CPU 热点测量。

这些字段复用原有任务关联、限时、内存采集入口；读取不会启动采集，不增加空闲轮询或原始正文扫描。

`network-timing-capture` 是显式内存采集写操作，模型工具 `yichen.agent_control.network_timing_capture` 沿用工作台采集的 Write / Consequential / NotRequired 分类；读取工具 `yichen.agent_control.network_timing` 是 Read / Routine / NotRequired。采集仅限同 person/workspace 的下一次正式网络设置更新，最多 64 个固定阶段、当前进程十分钟留存，未开启时不记录。边界从 update 认证后开始，不包含进入阻塞工作线程前的排队。阶段可嵌套，不能把内外层耗时直接相加。读取只接受 command_id；跨身份、跨工作区或没有该命令记录返回 not_observed，不暴露其他作用域存在性。诊断不改变原锁、回滚、超时或重试逻辑。

beichen-conversation-diagnostics（模型工具 yichen.agent_control.beichen_conversation_diagnostics）只接受 1..128 字节的规范 request_id 和 message 或 interaction。Desktop 注入并在读取前后复核当前 person/workspace；sidecar 以既有 native.interaction.main:<request_id> 或 native.interaction.main:interaction:<request_id> 去重键解析持久 Run，再核对已存的原生 adapter、稳定 native-default connector instance、owner 与 workspace。worker generation 只作为 stored/current 诊断字段，不是历史读取授权条件，因此同一临时身份和数据根在程序更新后仍可查看旧请求。精确 Run trace 一次最多读取 129 项以判定 128 项截断，最多投影 32 项工具记录；结果只含 Run 状态、工具名、yichen_invoke_tool 的 arguments.call.tool_id 中的完整工具 ID、顶层 ToolExecutionResult 状态和固定 error_code，以及正式 schema hint 中的安全字段路径。提示词、调用参数值、错误消息、trace 正文、物理路径、密钥和内部调用 ID 均不返回；读取不会启动 capture、采样或轮询。

该接口输出 schema_version 现为 2，输入和作用域授权不变。新增 `browser_lifecycle` 复用同一有界结果页，按 `attempt_ordinal` 关联浏览器 acquire/release：只返回 JSON 类型、与已观察申请的同引用比较、正式业务 disposition、清理 disposition 及清理是否匹配本次请求。不会返回 lease 值或 hash、owner、参数正文，不额外读取原始存储。确认暂停与实际执行仍按不同 execution attempt 区分；窗口中没有原申请、结构不符合正式合同或结果缺失时返回 null，而不是推断没有申请或已经释放。该诊断不触发释放、重试或采样，不把主工具 succeeded 等同于内层浏览器业务成功。

显式 `workbench-timing-capture` 可选 `--execution-ref` 绑定当前身份的活跃任务，省略则捕获下一任务。普通 timing 最长 30 分钟，栈采样仍最长 5 分钟；正在捕获时不覆盖。模型工具为 `yichen.agent_control.workbench_timing_capture` 和 `yichen.agent_control.workbench_timing`。新增 `timing_capture.timeline` 按同一任务保留最多 128 条阶段事件、32 项累计计数，覆盖循环/唤醒/重试、实际结果、候选验证、物理释放及真正的终态发布。事件包含 UTC 毫秒、单调相对时间、调用阶段与稳定原因码；超过容量提供截断标记及累计次数。一次 worker 返回不表示任务捕获结束，应区分真实 FinalLedger 发布和窗口到期。

同一次显式开启还启用宿主投递时间线，`beichen-workbench-delivery` 增加 `task.timeline` 和独立 `owner_timeline`，记录维护触发/跳过/锁忙及 pull、publish、ACK。未绑定具体任务的 owner 事件不得算作任务重试。新增时间线默认关闭，窗口到期后额外保留 10 分钟供尾部读取，不追加轮询；它保留有界原因码而非错误正文。

先 arm-next 的测试在正式提交拿到 execution_ref 后，应立即再 arm-task 显式绑定。宿主在未绑定时只记 owner 事件，不从旧报告猜目标；绑定复用原窗口。工作台即使提前完成，记录也保留到原窗口截止后10分钟，便于在晚交付时读取同任务尾部；新显式捕获可取代旧记录。

`beichen-workbench-delivery` 的相关记录另带 `post_ack_release`，将反馈接纳/ACK 与后续线程清理分开。清理状态为 `not_required`、`pending`、`released`、`failed` 或兼容缺失数据的 `unavailable`；附带已观察到的线程状态、释放标记、闭集清理错误码，以及实际反馈对应的 `local_task_id` 和 `observed_at_unix_ms`。这是反馈响应时的最近观察，不是实时线程查询；后台恢复的当前汇总应看已有 maintenance health。没有 execution ref 的 submission-rejected 观察只进入 owner sweep，不能推断为查询任务的结果。清理异常或诊断缺失不会把已接纳反馈改成投递失败。观察沿用当前身份、最多八项任务和十分钟留存边界，owner sweep 刷新不会延长旧清理观察的寿命，不新增轮询或正文读取。

`workbench-thread-release` 与上述反馈时快照分离。桌面先用当前 person/workspace 在 typed delivery store 中精确解析 `execution_ref`，再对匹配的 sidecar task/thread 做一次即时读取，并在返回前复核当前 person/workspace。响应白名单仅含 `schema_version`、`execution_ref`、`status`、`thread_status`、`release_requested`、闭集 `error_code`、`observed_at_unix_ms` 和闭集 `source`；`not_found`、`unavailable` 不会折叠为 `released`。读取使用 typed delivery store 的 SQLite read-only 连接，不向调用方暴露原始表，不缓存、无 TTL/容量淘汰，也不调用 `run_once`、release 或 retry。profile、状态或 sidecar manager 锁忙时不等待业务请求，返回 `unavailable`；manager 最多等待 250ms。取得空闲 manager 后复用 managed-sidecar 既有的 180 秒协议请求上限及其健康失败监督语义，不为诊断另设更短的进程终止阈值。

`capability-registry-diagnostics` 直接以当前认证 person/workspace 构造真实 `YichenToolVisibilityContext`，并从当前 tool gateway 的 `visible_catalog` 读取 catalog generation/hash。它不是 capability prompt snapshot，也不调用 refresh/reload/disclose。响应仅含 availability、generation、catalog_hash、workspace_scope、identity_kind、visibility_mode、visible provider/package/tool 计数、闭集 error_code、观测时间和固定 source；不返回 person/workspace ID、permission、provider 名单、package/tool 定义或 prompt/content。profile、权限/可见性或 gateway 锁忙时立即返回 `unavailable`，各目录字段为 null；结果即取即返，不持久化、不缓存、无 TTL。

`cognition-diagnostics` 不复用会启动 supervisor 的页面 health 命令。只观察已绑定当前身份及数据库工作区的运行快照，锁忙、身份切换或未绑定为 `unavailable`；过期心跳为 `stale`，当前就绪状态与任务计数为 null，而非零。恢复部分复用当前 owner 的 sidecar cache status，数据库连接为 read-only，且不执行 arm、drain、confirm、回放或维护。两部分分别标明观测时间与来源，返回前复核身份和工作区。只返回健康、固定错误码格式及有界计数，不返回原始任务/身份/激活 ID、路径或正文。cache active 仅表示恢复状态，不构成实际上下文隔离已通过的证据；上下文行为仍需正式链路测试。sidecar manager 等待与协议监督上限同上述线程诊断，未增加更短的进程终止策略。

`page-capture` 只由 YiChen 工具网关调用：调用方不能提交路径、窗口、坐标、身份、generation 或时间。Desktop 按当前身份、工作区和北辰 worker generation 捕获可见且未最小化的 `main` WebView2，把逻辑摘要返回工具文本，并把受管临时 PNG 作为同一 agent loop 下一次模型输入的一次性图像；物理路径不会进入模型可见的工具文本。未认证、跨工作区、隐藏/最小化、过期、摘要不符或 replay 都会被拒绝。独立脚本客户端不暴露该命令，避免绕过模型附件消费边界。

框架页面截图使用 Desktop 侧的受管临时缓存，单进程最多保留 10 个仍在租期内的产物。`consume` 后不会立即删除物理文件，以免与下一次模型读取竞态；当前桥接没有读取完成回调，因此由 5 分钟租期和下一次 capture 的过期清理回收。10 个租期都仍有效时，新 capture 明确返回 `page_capture.cache_full`；桌面启动时会清理上一进程遗留的不可重放文件。

原通用 `yichen.agent_control.screen_capture` 与手动视觉工具入口已退役。手动视觉会话由用户选择目标并持续观察，不是可发现工具，也不提供输入授权。外部目标的截图和单步控制属于独立的 `yichen.computer_use` 工具组；指定窗口或显示器的只读截图不签发动作帧。现行工具与截图上提合同见[标准工具与渐进披露](../../../../00_project_guidance/modules/yichen_tool_registry.md#61-视觉授权与工具组)。

`file-import` 只接受 `<data>\system\agent-bridge\import-inbox` 下的单段文件名，以及调用方预先计算的文件大小和小写 SHA-256。绝对路径、父级跳转、链接/重解析点、空文件、超限文件和非文本扩展名都会被拒绝；成功响应只包含 disposition、entry_id、resource_id 与 boundary_kind。

`component-instances` 返回组件/实例标识、observed/desired/lifecycle、修订号、状态投影是否存在、pending/delivered 计数及已注册的类型化状态。灵感组件的 `workbench_delivery` 复用现有状态发布链，提供最后一项 execution_ref 的首次终态观察、poll/pull/retry、业务验证、结果状态提交/发出及 ACK 时间与结果；不是额外轮询，也不把控制器发出状态当作用户已看到页面。它不返回命令 payload、媒体引用、本地路径、person/workspace 标识、prompt 或 token；可用 `--instance-id` 缩小到单个实例。

审核与索引 mutation 的 `owner_id`、`actor_id` 和时间均由桌面认证上下文注入。客户端只能提交合同允许的目标与 CAS 围栏；`review-quarantine` 是显式、精确且可审计的异常隔离，不是自动清库或跳过发布完整性检查。

`review-batch-plan` 只返回计划摘要、动作与逐项结果；含身份和创建时间的完整计划最多在当前 Bridge 进程内缓存 15 分钟、64 份。`review-batch-execute` 只接受该摘要；进程重启或缓存过期后必须重新 plan。

`resource-mutation-plan` 只接受目录修订、资源修订与 Split/Merge 意图，不接受 owner/actor、时间、源围栏、身份分配、凭据名、绝对路径或完整计划。它直接调用桌面 mutation 命令，完整计划仅进入桌面共享的 15 分钟/64 份缓存；`resource-mutation-execute` 只接受 `plan_sha256`，因此 Native 与 UI 不形成两套执行权限或缓存。

Resource Use 端点直接调用桌面端统一 Coordinator 的 typed 命令和认证上下文，不调用旧的资源播放 API。Bridge 仅返回 pipeline/route/phase、组件与实例标识、能力和错误码等安全快照；不返回 target、文件引用 ID、本地路径、provider URL、网络 token 或组件命令 payload。组件实际投影仍由 UI 完成，应结合 `component-instances` 观察队列交付，不能把 prepare/commit 快照当作 UI 已完成播放的证明。
