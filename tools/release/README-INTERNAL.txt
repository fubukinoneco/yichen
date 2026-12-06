易辰 Windows x64 内部正式测试部署（版本以安装包内发布清单为准）

本版从全新安装目录与全新工作区开始，不接管 A04 或其他旧测试版 Data。
使用安装 EXE 安装到尚不存在的可写目录；不要只复制 yichen.exe，也不要手工合并程序目录。
本包使用正常身份认证，不含用户身份、密码、API Key、数据库或其他个人数据。
本包为 internal 渠道，不宣称发布者数字签名、公开分发或任意旧版本兼容。

自带浏览器
本轮候选锁定随包提供的微软 WebView2 Fixed Version Runtime x64 157.0.4341.60，不依赖预装、不启动系统浏览器更新器、不自动改用其他版本。授权和第三方告知见 docs/third-party/webview2/NOTICE.txt。
它不是微软官方Fixed Runtime发行物，也不代表公开production认证；SDK只报数值版本不等于stable渠道。独立私有目录装配及realm探针已验证，其余能力以本轮实际验收记录为准。

升级与数据保护
后续版本必须精确列出支持的来源 build。当前维护只允许完整程序、相同 owner/schema 的更新。
安装器由原安装描述符派生唯一 Data，正常冷停后完整备份程序与全部 Data，再原子切换程序。
程序包默认值不能覆盖已保存的对话渠道、人格/模型绑定或 voice/reference；用户修改优先，无格式升级时保留原数据。
涉及数据结构变化时，必须先明确提醒、提供旧版到新版转换和验证；没有受支持迁移时拒绝升级。
新版本开始写入数据后，不承诺可随时切回旧程序。保留备份、journal 与原失败现场，不重放 Unknown。
浏览器软件、profile与保存的业务Data分离，不拿旧profile强行降级；业务Data仍按typed owner规则迁移和验证。
运行库由易辰原软件更新器整体更换，不让系统EdgeUpdater漂移随包版本，不改任意系统浏览器、不保活进程；改版只集中复验Desktop、组件realm、图表中受影响入口的私有目录/无回退、浏览器控制、realm隔离、图表和自然退出，复用未变有效证据，不重复全部测试。

可选模型与设备依赖
框架必需软件随包交付；未安装可选大模型或 GPU 环境不会阻止普通框架。
本轮仅随包提供可用的基础 PP-OCR。DeepSeek OCR 尚未接线、不可用，其权重不随本内部安装包交付。
LLM 工作台不再内置聊天模型；未配置聊天渠道时，设置与基础 OCR 仍可使用，聊天任务会明确提示未配置。
随包 README-DEPENDENCIES.txt 与维护器 check-dependencies 显示实际缺项和官方指引。
不要把软件或权重文件在场解释成推理、许可或当前设备已通过验证。

完全退出请使用正常退出命令。仅关闭窗口可能仍保留托盘与后台任务。

CPU companion distribution
--------------------------
An internal CPU installer built with -CpuDataCompanion -SoVitsNativeAssetsLocalOnly
is TWO files: <installer>.exe and <installer>.exe.cpu-data.zip. Keep both in the
same directory. Do not unzip the data package over any installation. The EXE pins
its data SHA-256, u64 byte length and sealed build ID, assembles a private temporary
candidate, then uses the existing guarded fresh-install/update maintenance flow.
A missing, different or damaged companion stops before installation or updating.
When renaming the EXE, rename its data file with the same full EXE name and suffix.
The publication receipt binds both files; an EXE alone is not this CPU delivery.

CPU required-file readiness means the locked runtime/model files were checked.
It does not mean inference, a selected voice or a configured reference was tested.
Core transaction success and selected optional-dependency readiness are separate.
Missing optional modules remain explicit warnings; exit-code semantics are unchanged.
Internal user approval is local-only and is recorded separately. Original blocked
or unknown redistribution markings, including G2PW, are preserved. No public
redistribution permission, GPU environment, CUDA installation or GPU package is claimed.

