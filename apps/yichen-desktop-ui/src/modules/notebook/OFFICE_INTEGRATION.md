# Notebook Office 模块接线

本文件描述生产模块的所有权与能力边界，不以隔离 demo 或浏览器夹具代替真实 App 验收。

## 1. 文档与唯一保存方

| 文档 | 模型/历史 | 保存方 | 草稿 |
| --- | --- | --- | --- |
| 库内分页、画布、模板 | 原 document-core / DocumentHistory | 原 NotebookRepository | 原检查点 |
| 库内工作簿、演示 | 共享 Office 原生模型 / 各自引擎历史 | NotebookOfficeRepository，仍是同一 Notebook SQLite owner | 真实 DB checkpoint + version1 recovery_intent |
| 资源 `.ycnote` | 原 envelope / 原历史 | 原 source writer，保留 envelope 的扩展内容 | 原有源会话规则 |
| 资源 `.ycoffice` | 严格 yichen.office v1 / 共享引擎 | 原 source writer + CAS / NativeJournal | 仅本会话热态，不支持未保存草稿跨重启恢复 |
| 资源 XLSX | 受限导入工作簿 / 同一 Univer 引擎 | 仅通过实际严格 prepare 的已知 scalar-cell profile 才可用原 writer | 同上 |
| 资源 PPTX | 受限对象式演示 / 同一演示历史 | 原处只读；可以明确保存独立库内/文件副本 | 独立库内副本才有 DB checkpoint |

Office 不进入旧 `validateDocument` 或 `DocumentHistory`。`repository.ts` 的 `legacyDocument` 先拒绝 Office/未知 kind；Office 有独立严格外层 record 和原生 codec，未知字段/版本不隐式剥离成旧文档。

原生扩展名为 `.ycoffice`，format 为 `yichen.office`。库内记录外层是 `recordVersion:1`，kind 只允许 workbook/deck。初版不迁入旧测试包；这不是未来结构变更的迁移豁免。之后修改外层/内层/恢复意图必须先提供转换、旧数据重开、失败恢复和未知版本拒写证据，再更新打包与升级登记。

## 2. 文件职责

- `office-record.ts`：外层严格校验、稳定写请求 metadata、摘要和完整内层比较。
- `office-repository.ts`：复用当前认证的 Notebook invoke、CAS commit、operation receipt、真实 checkpoint。单个绑定只保留一个未确认原请求，不保存 scope token。
- `office-sessions.ts`：模块 owner 保有编辑器和共享 session；视图只 mount/unmount。读/快/全屏切换不重建历史，不让过期投影清理新投影。
- `office-source.ts`：原文件独立 owner 适配。仅使用原 session/op/bytes/baseline；没有第二 DB、浏览器权威、假 checkpoint 或隐含文件选择权限。
- `office-workspace.tsx`：生产完整视图、库、属性、格式差异、显式副本、原生导出。工具通过标准 text_editor host facade 延迟装入，模块不重造编辑内核。
- `instance-service.ts`：资源原管道按实际检测的 native/native_office/xlsx/pptx 分流，后者的 codec/renderer 成功后才报告 nativeOfficeAvailable。

## 3. 保存与恢复不变量

1. 库内写请求外层 revision 使用 expectedRevision，updatedAt 固定空串。重试同一 operation 时不根据当前时间或更晚草稿重建请求。
2. `recovery_intent` 只记录原 operation、文档、base revision、draft ID 和代次；当前草稿可有更高代次。冷恢复先查询原 receipt，再判断后代草稿和当前库版本。
3. 只有完整 body、身份、revision、timestamp 都与原请求一致的真实 receipt 才确认保存。清理须带该已确认 operation；旧 ACK 不删除新草稿。
4. 旧 receipt 对应版本落后于已知当前库版本时，保留草稿并显示冲突，不把旧写入静默当作新的库状态。
5. 原文件先纯 prepare，再创建保存 operation。prepare 不支持的编辑直接拒绝原处保存，允许撤销或另存副本，不能把“尚未发出写入”伪装成已成功。
6. 真实写入或 commit ACK 不确定时冻结原 bytes/model/baseline/operation，只查询同 session/op。仅明确 staging / not_found 才按原请求恢复；Unknown/effect_uncertain 不重算候选或换 operation。
7. 新编辑可在旧保存期间继续保留为后代草稿。旧结果确认后才为后代执行新的 prepare/operation。关闭视图不停止业务 owner，也不隐式保存原文件。
8. 原文件使用 `durableCheckpoint:false`，checkpoint/load/clear 方法明确不支持，绝不返回成功 no-op。正常退出拒绝未保存/未确认源状态；未保存源草稿在新 source session 无法冷恢复，此限制在正文状态及属性中可见。

## 4. 外部格式与局部复用

DOCX/XLSX/PPTX 的受限交换复用共享工具；逐项损失确认后才创建独立副本。DOCX 正文转原分页模型使用共享正式桥，桥新增损失必须重新确认，不把 Lexical 或纯文本伪装成 `.ycnote`。导出取消不显示“已保存”。

XLSX 原处写回目前只允许 `yichen.xlsx.scalar-cell-writeback.v1`：原来源字节、实际编辑器 flush snapshot 和真实 prepare proof 三者绑定，只改既有 scalar 格值。布局/样式/新增格/公式/宏/外链/未知 part 等越界拒绝；不通过“inspect supported”或布尔字段授予原处写权。PPTX/DOCX 无已证明原处 profile，不暗中覆盖。

本模块不会改变 LLM 工作台，不使用上游 Office 云服务、第二 AI 入口或在线字体。旧 plain/局部编辑调用仍留在原 facade，不因 Notebook 组合重工具而强制所有消费者装入工作簿/演示。

## 5. 验证范围

本轮模块测试位于 `tests/notebook-office`；实际证据在根 `.validation/notebook-office-production-20261027-*`。浏览器夹具使用生产组件和生产工具，文件/DB 端口明确为测试夹具。它能证明 UI、真实引擎及适配器链，不单独证明 Windows WebView2、系统 IME、Tauri 实际文件权限、真实资源双击或安装包。后者由主线最终 App 门分别验收，不能用 Chrome 截图代签。
