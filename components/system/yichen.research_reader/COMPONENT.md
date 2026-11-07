# 研读剧场

组件 ID 为 `yichen.research_reader`，正式作者入口由标准宿主承载。窗口和全页复用同一 renderer、同一 deferred instance service 和唯一 `ResearchReaderController`。八个页面为总览、视觉小说、课堂课件、原文、深入研究、参考文献、随读提问和设置。关闭视窗只停止显示，不停止仍由原实例持有的正常工作。

## 使用与保存

- 阅读三类自编示例或严格校验的 `reading-package-v1` JSON；示例不冒充真实论文、书目或模型生成。
- 原有分支、汇合、证据回查、课件、讲稿、练习、跳过记录和阅读设置保持。跳过为 `skipped`，不是答对。
- 来源预读复用标准文档 reader，包括 XLSX 单元格文本，不内置第二套 parser。PDF 只提取已有文本：扫描 PDF 拒绝，混合页如实登记缺口，不执行 OCR。
- 实例现场暂存复用标准 `component_user_data` document-store，包含阅读包、进度、设置、来源预览、草稿、Q01/Q02 和本组件任务账。它仍属于该实例的现场，不是用户显式保存的独立文件；清除实例时可以丢弃，不增加跨实例恢复、自动迁移或旧 Task 收养。host content CAS 也只是视窗缓存，不是永久数据库。
- 显式阅读包/候选导出均调用 `saveReadingPackage -> saveResourceFile`，默认由标准工具保存到本组件所属的 `resource-data` 目录。实际确认保存后才显示相对位置；不自行挑选私有文件路径。
- 工具栏阅读存档导出只含当前完整包与进度，不含未采纳候选、任务目录或悬空候选引用。纠错区和历史页的候选导出会实际读回原 target/base，导出独立完整包；导入仍走原完整包/会话校验。缺文件、错摘要或错绑定明确拒绝，不用当前材料补齐旧候选。
- “导出阅读包与进度 JSON”与“保存阅读包 JSON”保存的是独立 `reading-session-v1` 文件：完整 `package`（来源、研究、证据、对白、课件等）、完整 `session`（阅读进度、书签、练习结果、设置等）及 `page`。任意新实例可通过“导入阅读包”显式重新打开；不要求原实例、任务 target/base 或现场目录仍然存在。不同内容沿原标准工具按摘要定位，不覆盖另一实例保存的文件。
- 页脚“实例现场已暂存”及“重试现场暂存”只表示当前实例 writer 的现场状态，不宣称草稿、随读提问或任务历史已导出。任务历史归档只是本实例任务索引的内部分页，未新增独立历史文件保存入口；需要保留的纠错候选沿其明确导出按钮保存为完整阅读包，不自动采纳或恢复旧 Task。

## AI 与工具

只调用原标准 LLM 工作台。组件不创建 provider、聊天客户端、独立 AI 调度或北辰入口，不修改工作台的业务流程及公开 Task/Control/OCR。

唯一伴随声明是 `frontend/tool-workers.json`，module_ref 为 `yichen.research_reader.private_tools`，export 为 `invokeResearchReaderTool`。当前有 11 个研读工具、20 个问答/纠错工具；共用两个来源工具，合计 **29 个唯一 binding**。普通组件注册由主线统一生成，不在包根留旧 companion。

- 研读复用八张共有表、一张对应模式表和五张呈现表，合计 14 表，不是旧 SQLite 六表原型。
- 问答复用原 Q01/Q02 schema、七组行表和强制完整 seal。metadata/metadata_list/metadata_read 支持有界字段和长列表，不重建 Task。
- 纠错在同一 Task 内 begin、读取原表 schema/授权行、经原 form writer 写入、补 changed/updated/unchanged proofs、分页读取实际语义闭包，最后封存完整 Q02。提议不是候选，候选不是自动采纳。
- 工具只运行在通用隔离 Worker。Worker 只见原 fullcall 的非 secret 身份、JSON 参数和 opaque document IO，不获得 owner writer、文件路径、native token、ACK 或 GC。
- 原 target namespace 只注册一次。所有 IO 经标准代理进入原 runtime/namespace 的同一 store/tail，不按工具调用新建 writer。
- 每次调用保存原身份/参数摘要及 pending/committed 业务事实。同 attempt reconcile 只读，不重做未知效果；完整 HostResult、effect、计量和 native receipt 由通用真实生产器负责。journal 已写后的业务拒绝用外层 `failed/rejected`，原校验结论保留在 result 中，不冒称零写或退款。
- 旧回答仅在原 Q01 包版本、世界、路线、来源白名单与披露上限均满足新请求时进入任务。完整纠错包不随 prior answer 再复制，也不向模型返回。

`READER_PRIVATE_AI_VERIFIED` 当前仍为 `false`：组件接线与隔离验证已实现，真实当前 native/profile/Worker 联合放行由主线完成，不能用测试 IO、浏览器或 fixture 代替。详见[专项报告第 16 节](../../../artifacts/reports/MAINLINE_INTEGRATION_20261026/EDUCATION_MAINLINE_INTEGRATION_20261026.md)。

## 正常交付与异常

正常同运行由原 controller persistenceTail 串行完成：真实 target/base 读回和领域接纳或隔离，主 state 保存并 exact readback，native consume，原共享 collector；runner 退出后才发送原固定 ACK；保存真实 ACK response/delivery，再实际读回与 consume，最终 finish。不能重入原 store tail 自等待，不能自行遍历删除 chunks。

业务交付与技术释放分账。`businessDelivery` 引用实际先前保存读回；完整 native consumption receipt、原 ACK request/response、业务 finalization 与真正 finish 分别保存。execution Released、工作台排队结束、notfound 都不是 FullyReleased；不自行签发回执或把 historical locator 当权限。

原 fresh Submit 明确返回 `agent_name_pool_exhausted/admitted=false/execution_ref=null` 时，也必须等原 native `releaseUnused` 成功、原 handle 确认 released 且 root=null 后，才能记录该 loan 的 unused 事实并退出活动槽。释放未知或非 null 旧执行引用继续保留责任，不把未受理、借用释放或本地建档混成全场 NoEffect。视窗暂停时只保留已拿到的原证明，到正常 Active writer 才持久补记。

生成与提问表单在 UI 边界捕获原提交 Promise 的拒绝，用既有 `rr-alert` 显示未受理、容量限制或保守的未确认结果，不再产生未处理的 Promise rejection。controller/owner 仍保留原异常与保存、释放次序；未知错误不暗示回滚或释放，不自动重试或恢复，草稿不清空。

用户 U47/U50 覆盖早期 cold 恢复方案：

- 新进程/新 service 读取旧未结任务，只保留并标记 `interrupted/unconfirmed`。不恢复 prepare/grant，不 get/ACK/Submit 旧 Task，不用旧目标继续新任务。
- 同一存活 service 的投影关闭/重挂不算崩溃；可继续观察自己实际持有的原 handle，正常同运行丢回复仍沿原 receipt 查询，不更换提交键。
- 工作台单独异常而应用仍活时，只消费原 native `DesktopRuntimeError.code === llm.workbench.task_interrupted_by_restart` 的确证。message、超时、unavailable、忙和 task_not_found 均不能推断异常换代或释放。
- 中断只是释放逻辑业务槽，不代表 NoEffect、ACK 或技术释放。旧 Unknown 与 target/base 字节保留，新工作使用原 host 新 UUID、新 request/target/base namespace。

## 数据基线

本轮为这些组件的首次正式基线，不迁入未发布旧主 state v1/v2 或 owner v1/v2。旧/未知格式拒绝且不覆盖原非空字节，不能以清空目录解决错误；共享 store 和公开业务 JSON 的既定版本不受影响。

| 内容 | 实际格式/版本与位置 |
| --- | --- |
| 主状态 | `research-reader-state` v3，原 `reading-session-v1` namespace，16MiB document 上限 |
| 任务账 | `reading-task-owner` v3，嵌入主状态 `taskOwner`；2MiB、有界 entries、compact `nativeHandoffs`、有限 history head |
| 任务目标 | `reading-task-target` v1，`reading-task-<host UUID>`；包含 Q01/input、baseline 引用、answer、prior 与 attempt/journal 的完整实际 wire 总量不超过 16MiB |
| 冻结基线 | `reading-task-baseline` v1，`reading-base-<同 UUID>`；immutable、精确 SHA，不是另一个可编辑活动包 |
| 纠错来源投影 | `reading-correction-source-projection` v1；question wire 显式 `correctionSources`。有候选时只引用该原 baseline namespace/SHA，候选 wire 不存第二份 sources；无候选时明确 null |
| 已保存候选引用 | `reading-correction-reference` v1，位于 QuestionRecord.correctionReference；原 request/target/namespace/binding、sealedRevision、answer 身份、package 身份/语义 SHA 与有界变化元数据 |
| 历史页 | `reading-task-history` v1，`reading-history-<host UUID>`；至多 64 条且实际不超过 8MiB，immutable previous 链绑定 owner/page ID/sequence/SHA/实际长度 |
| 标准容器 | 原 `yichen-user-data-document` v1，192KiB content-addressed chunks、双 head/checksum；无第二 DB、新持久化根或跨进程 CAS |

Q02 可变 wire 仍受原 8MiB 限额，单次参数 192KiB、业务结果有界，不提高预算来容纳重复原文。完整 candidate 读回时从精确 baseline 恢复原 sources，再运行原完整 schema/范围/依赖/图校验和真实语义 SHA。模型不能从引用选择其他目录，不能在缺 baseline 时借当前包替代。

主账只保存小 Q02、候选元数据和精确引用，不把完整候选 sources 再存一遍。原 sealed target 是候选内容唯一持有者；引用不授予 IO，也不授权恢复 Task。采纳须真实用户确认，按当前包 ID/revision 与已核实 candidate SHA 进行原 writer CAS。保存/读回未知时仍显示原包，只保留同字节待协调正文；确认后才发布新修订。新修订从其原起点建立阅读会话，不擅自迁移旧进度。

主账的公共 `handoffBinding/deliveryRecord` 使用 requestRef 稳定 JSON Pointer 投影，读者必须逐项核对与 entries 相同，拒重复/原型/错 key。完整 receipt/ACK 不再复制进投影。历史缩索引不会移动其他 live handoff 的 native pointer。

8 个槽只计算当前业务责任，不被已确认交付或明确中断的旧记录占死。已业务闭合且无在途/实际选中/上下文引用的历史，或明确中断的未确认历史，按原 registry 保存并读回 immutable 页后才缩主索引。失败保留原索引、原页和同字节候选，不清 Unknown，不扫描库猜恢复，不删除仍引用的 target/base。历史页可按需翻页、只读查看并导出原纠错候选，不自动采纳。

正式发布以后，任何上述结构、语义 SHA、引用/reader 版本或 namespace 改动，必须先在正式打包与升级目录标明影响、提供旧非空数据转换和验证，再升级；本次未发布旧原型不构成未来免做迁移的先例。

## 已验证范围

本组件定向领域/原 store/owner 合批 67/67；U47/U50 受影响小批 20/20；归档候选导出与作者门 3/3；never-admitted 原证明释放与当前 caller/作者门 11/11，均无 skip，重复案例不累加作全量。最终教育 strict 通过。实际 Chrome 155 的正式 renderer 在 1280/390 检查历史分页、重开候选引用、只读核实、标准导出和显式 CAS 采纳，无横向溢出、外部请求或 Task 调用。

提交错误呈现另有 3/3 小批：实际 React DOM 两个表单的未受理/未知拒绝、保留草稿、成功清错、无自动重试及无未处理拒绝；不可用 AI gate 不绕过。原 author AST 两项及完整 discovery/CSS parser 通过，教育 strict 通过。只修历史列表违规 sibling selector 为同义的局部 `:not(:first-child)`，未改变 29-binding Worker 图或共享规则；此批未启动 App。

测试 backend/原生回执为明确替身，Worker 函数和标准 store/queue 为实码；不等于真实 native App、provider、原生计量、完整教育产品或部署验收。成熟 Ink/音频/外部人物素材、完整多题型和 `.pptx` 导出等原设计差距仍按专项报告登记，不以本轮 AI/纠错接线消除它们。
