[返回首页](../../README.md)

# Windows 源码构建

这里说明如何在 Windows 11 x64 上构建桌面端。先核对所选源码的 [工作区版本](../../Cargo.toml) 和 [桌面版本](../../apps/yichen-desktop/src-tauri/tauri.conf.json)。构建 Windows 0.2.6 时，请选择 [v0.2.6](https://github.com/fubukinoneco/yichen/tree/v0.2.6)，不要直接使用可能已向前更新的主分支。源码快照不包含安装包、完整 Windows 运行库、模型权重或个人数据。可以先编译前端、检查 Rust 维护器；完整桌面运行另有配套输入，不能由一次前端构建或 `cargo check` 推断成功。

## 1. 安装开发工具

| 工具 | 安装说明 |
| --- | --- |
| Git | 安装 [Git for Windows](https://gitforwindows.org/)，用于检出源码仓库。 |
| PowerShell 7 | 按 [Microsoft 指南](https://learn.microsoft.com/en-us/powershell/scripting/install/install-powershell-on-windows)安装 Windows x64 版。打开终端的 **PowerShell 7**，不是旧版 **Windows PowerShell**。 |
| C++ 构建工具 | 在 [Visual Studio Build Tools](https://learn.microsoft.com/en-us/cpp/overview/acquire-msvc?view=msvc-140) 安装器选择“使用 C++ 的桌面开发”，保留 MSVC x64/x86 工具和 Windows SDK。 |
| Rust | 使用 [rustup](https://rustup.rs/) 安装 `stable-x86_64-pc-windows-msvc` 工具链；[项目工具链配置](../../rust-toolchain.toml)选择 `stable`，依赖版本由 [Cargo.lock](../../Cargo.lock) 锁定。 |
| Python | 构建两个 Python 后台进程时，从 [Python 3.13.9](https://www.python.org/downloads/release/python-3139/) 选择 **Windows installer (64-bit)**，使本次构建终端中的 `python` 指向它。只编译前端时不需要 Python。 |
| Node.js | 在 [Node.js 24.22.1 下载档案](https://nodejs.org/en/download/archive/v24.22.1)下载 **`node-v24.22.1-win-x64.zip`** 到“下载”目录，不选 ARM64 版。使用下面的步骤在项目内解压。 |

## 2. 获取源码并做第一次构建

要构建 0.2.6，可从 [YiChen-0.2.6-Notices-and-Sources.zip](https://github.com/fubukinoneco/yichen/releases/download/v0.2.6/YiChen-0.2.6-Notices-and-Sources.zip) 取得 `yichen-source/`。解包到独立目录后，从该源码根开始配置 Node，跳过下面的 Git 检出。不要从旧版标签或主分支补文件。

使用 Git 时，在 PowerShell 7 中先切到你希望存放代码的目录。从本仓库的 **Code** 菜单取得 HTTPS 地址。下面检出 0.2.6；如需开发中的主分支，将 `v0.2.6` 改为 `main`。

```powershell
$sourceUrl = Read-Host 'Source repository HTTPS URL'
git clone --config core.autocrlf=false --branch v0.2.6 -- $sourceUrl yichen-source
if ($LASTEXITCODE -ne 0) { throw 'Source checkout failed' }
Set-Location .\yichen-source
```

保留检出文件的原始换行，避免固定摘要的告知文件被改写。不要把个人令牌写进仓库地址或命令。

接着在仓库根目录（能看到 `package.json` 的目录）配置 Node。若浏览器的下载目录不同，先改第一行路径。

```powershell
$nodeZip = Join-Path $HOME 'Downloads\node-v24.22.1-win-x64.zip'
$nodePin = Get-Content -Raw .\third_party\node\windows-x86_64.json | ConvertFrom-Json
if ((Get-FileHash -LiteralPath $nodeZip -Algorithm SHA256).Hash -ine $nodePin.archive_sha256) {
    throw 'Node.js ZIP SHA-256 mismatch'
}
New-Item -ItemType Directory -Path .\var\build-tools -Force | Out-Null
Expand-Archive -LiteralPath $nodeZip -DestinationPath .\var\build-tools
$nodeHome = (Resolve-Path .\var\build-tools\node-v24.22.1-win-x64).Path
$env:Path = "$nodeHome;$env:Path"
node --version
npm.cmd --version
```

这是当前终端的 `PATH`，不修改 Windows 的全局设置。打开新终端后需要重新执行最后四行。确认 `node --version` 显示 `v24.22.1` 后，在同一终端中执行：

```powershell
npm.cmd ci
npm.cmd run frontend:build
cargo check --locked -p yichen-maintenance
```

前端产物在 `build/yichen-desktop-ui`。`cargo check` 需要 Rust/MSVC 工具链，只检查维护器，不生成桌面安装包。前端开发也可用 `npm.cmd run frontend:dev` 启动本机开发服务，默认地址 `http://127.0.0.1:1420`；浏览器里的页面不能代替 Tauri 原生功能。继续做桌面候选构建前，先用 `Ctrl+C` 停止前端开发服务。

## 3. 准备桌面所需的运行库和模型

以下输入只在需要对应本地功能或构建配置时准备。安装版用户不应把这些文件复制进正式安装目录。上游下载与本机使用不等于可对外再分发，详见 [NOTICE](../../NOTICE)。

### Live2D 可选模型

源码和安装包不随附 Hiyori 模型。Hiyori 是 [Live2D 官方样例](https://www.live2d.com/en/learn/sample/momose-hiyori/)，在依赖管理中由用户另行按需取得，不属于易辰的 Apache-2.0 许可。下载或使用前请核对[无偿提供素材使用许可协议](https://www.live2d.com/eula/live2d-free-material-license-agreement_en.html)和[样例数据使用条件](https://www.live2d.com/learn/sample/model-terms/)，包括协议第 4.1.7 条对与竞争中间件结合使用有关输出文件的限制；能下载不等于任意用途或再分发获准。也可使用你有权使用的自备模型。

### 默认语音与两个 Python 后台进程

1. 先运行 `python --version`，确保为 `3.13.9`。浏览器打开 PyPI 的 [pip 26.2.2](https://pypi.org/project/pip/26.2.2/#files) 和 [certifi 2026.10.19](https://pypi.org/project/certifi/2026.10.19/#files) 发布页，下载 `pip-26.2.2-py3-none-any.whl` 和 `certifi-2026.10.19-py3-none-any.whl`，放入仓库的 `var/build-tools/security-wheels/`（如没有这个目录，先创建）。脚本从这里离线装入固定 SHA-256 的 wheel，再访问网络安装其余构建依赖。不要用旧 `pip` 联网自举或关闭证书校验。[Python 安全公告](https://discuss.python.org/t/information-for-python-users-regarding-emudhra-emsign-ca-certificate-security-incident/109576) · [项目 bootstrap 锁](../../tools/sidecar/requirements-build-bootstrap.lock)
2. 运行下面的语音下载脚本。它核对仓库自带的第三方告知，并按[语音模型清单](../../core/llm_core/local_deploy/speech_models.json)下载 SenseVoice Small INT8、VITS AISHELL-3 INT8 及上游许可，核对字节数和 SHA-256 后写入 `core/llm_core/local_deploy/models/`。这是默认语音，不是 SoVITS 依赖助手。若中断，重跑原命令；摘要不符时停下检查，不改清单。
3. 准备北辰笔记转换的 [Windows x64 固定 wheel](../../tools/sidecar/note-conversion-wheels.lock.json)。下面的 Python 命令仅在准备时从锁定公开源取缺少的文件，核对长度和 SHA-256 后写入 `var/build-tools/note-conversion-wheels/`。构建时离线使用，仅北辰装入，不需要安装版用户另下。
4. 需要单独构建北辰与 LLM 工作台的后台进程时，再运行 `npm.cmd run sidecar:build`。产物位于 `build/runtime/`，还不是一个完整桌面程序。

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\tools\sidecar\prepare-speech-models.ps1
python -I -B tools/sidecar/note_conversion_wheels.py prepare --fetch
```

工作台的[本地 LLM 清单](../../core/yichen_llm_workbench/local_deploy/local_llm_assets.json)当前没有默认对话权重。[可选准备脚本](../../tools/sidecar/prepare-local-llm-assets.ps1)只会按本版清单补齐固定的 llama.cpp 运行器，不能借此启用一个对话模型。

### 北辰组合程序

Windows 0.2.6 和 0.2.5 的 `beichen-sidecar.exe` 直接集成 PyMuPDF 1.26.7 和 MuPDF 1.26.12。易辰项目将这个组合程序整体按 [GNU AGPL 第 3 版](https://www.gnu.org/licenses/agpl-3.0.html) 提供，在适用法律允许的范围内不提供担保。易辰自有源码仍以 [Apache-2.0](../../LICENSE) 提供；独立程序和第三方组件保留各自的许可、例外和告知。

**Windows 0.2.6**：使用[同版许可告知与源码资料包](https://github.com/fubukinoneco/yichen/releases/download/v0.2.6/YiChen-0.2.6-Notices-and-Sources.zip)。易辰源码与构建脚本在 `yichen-source/`，组合程序的许可与 PDF 库原件在 `pdf/`。请同时核对资料包附带的来源和适用范围。独立媒体工具、部分编译工具和第三方库的传递依赖仍需另备，资料包不是整套安装器的离线重建环境。

以下两份材料共同提供原 Windows 0.2.5 对应源码。桌面 0.2.5 发行附件已撤下，源码标签保留。需要原资料包时，请在项目 Issues 中联系维护方，说明版本与资料包名称即可，无需上传安装、日志或个人文件。

- [v0.2.5 源码归档](https://github.com/fubukinoneco/yichen/archive/refs/tags/v0.2.5.zip)：包括[北辰代码](../../core/beichen_hub)、[笔记转换](../../core/shared/note_conversion)、接口定义、[构建依赖锁](../../tools/sidecar/requirements-sidecar-build.lock)、[打包配方](../../tools/sidecar/beichen-sidecar.spec)及[转换器装配规则](../../tools/sidecar/pyinstaller_note_conversion.py)。
- `YiChen-0.2.5-Notices-and-Sources.zip`（原发行附件）：包含许可全文 `pdf/AGPL-3.0.txt`、`pdf/pymupdf-1.26.7.tar.gz` 和 `pdf/mupdf-1.26.12-source.tar.gz`。解包到独立目录，从其中的 `README.md` 和 `SHA256SUMS` 开始。

查阅旧版 0.2.4 时，从 [0.2.4 发布记录](https://github.com/fubukinoneco/yichen/releases/tag/v0.2.4)取得它自己的标签源码及许可资料，不与其他版本混用。旧版安装器和分卷已撤下。

按上一节准备 CPython 3.13.9、引导依赖、语音和固定 wheel 后，可以在仓库根单独[构建北辰](../../tools/sidecar/build-beichen-sidecar.ps1)：

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\tools\sidecar\build-beichen-sidecar.ps1
```

输出位于 `build/runtime/`。这一命令使用锁定的上游二进制依赖，不会从源代码重新编译 PDF 库。若要修改这些库，另请参考资料包内 PyMuPDF 的 `setup.py`、MuPDF 的构建说明和源文件；自制 wheel 需要使用自己的构建记录和摘要。再分发时请保留项目与上游的许可和告知。

### OCR 模型与软件运行时

需要本地准备 PP-OCR 模型时，打开 PaddlePaddle 的 [PP-OCRv5_mobile_det](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det/tree/0d63e78e2b680928f6b1747d76a08db6e645efb7) 和 [PP-OCRv5_mobile_rec](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_rec/tree/682f20538d8c086cb2128e5cfac775e6c4904e85) 文件页。从每页下载 `inference.json`、`inference.pdiparams`、`inference.yml`、`config.json`，保留各自模型卡：

| 模型 | 仓库下的存放目录 |
| --- | --- |
| `PP-OCRv5_mobile_det` | `build/model-assets/models/ocr/pp-ocrv5/det/` |
| `PP-OCRv5_mobile_rec` | `build/model-assets/models/ocr/pp-ocrv5/rec/` |

[模型装配脚本](../../tools/release/stage-windows-model-assets.ps1)在 `internal` 配方中只选 PP-OCRv5。不要下载训练用 checkpoint 来代替推理模型，也不需要为本配方下载 DeepSeek OCR。权重之外还需要独立的 `build/ocr-runtime-source/`，它包含匹配的 `python-runtime` 和带许可及清单的 `assets/fonts/`；[OCR 运行库装配脚本](../../tools/release/stage-windows-ocr-runtime.ps1)只检查并装配已有输入，不会下载或生成它。请取得与本版匹配的输入，不用全局 Python 环境或从旧安装中复制运行库代替。

### SoVITS 可选模型

已用安装包的用户不需要再下模型。本地开发需准备模型源时，按 [GPT-SoVITS 官方预训练说明](https://github.com/RVC-Boss/GPT-SoVITS#pretrained-models)从[官方权重库](https://huggingface.co/lj1995/GPT-SoVITS/tree/main)取 `gsv-v2final-pretrained/s1bert25hz-5kh-longer-epoch=12-step=369668.ckpt` 与 `v2Pro/s2Gv2ProPlus.pth`，并保留对应告知。共享部分另用该库的 `chinese-hubert-base/`、`chinese-roberta-wwm-ext-large/` 和 `sv/pretrained_eres2netv2w24s4ep4.ckpt`，以及上游指向的 [G2PWModel.zip](https://huggingface.co/XXXXRT/GPT-SoVITS-Pretrained/blob/main/G2PWModel.zip) 与 fastText 的 [`lid.176.bin`](https://fasttext.cc/docs/en/language-identification.html)。不同模型分别遵循其许可。

这些原始权重不等于易辰装配输入。发布构建还需要按[原生 SoVITS 装配合同](../../tools/release/stage-windows-sovits-native-files.ps1)核准的文件树与清单；不要把下载物直接投进 `runtime/`。完整发行版通过易辰设置的“依赖”页准备独立的 CPU/GPU 共用环境；未封存的开发运行目录只检查关键文件。单独下载权重不会安装或激活推理环境，也不能代替许可确认及实际合成验证。

### 其他完整桌面输入

```powershell
npm.cmd run runtime:postgresql:prepare
cargo fetch --locked --target x86_64-pc-windows-msvc
```

第一条按 [PostgreSQL 来源清单](../../third_party/postgresql/windows-x86_64.json)下载、验证并准备应用私用的运行库，不需要自己先创建数据库。第二条为离线 Rust 构建填充固定依赖。还需要：

- [WebView2 固定输入](../../third_party/webview2/windows-x86_64.json)：当前[运行时选择](../../third_party/webview2/runtime-selection.json)为 Microsoft Edge WebView2 **Fixed Version 157.0.4341.60 x64**。从清单 `source_url` 取得微软官方 CAB，核对 `archive_sha256` 后放到清单 `archive_source` 指定的 `var/build-tools/webview2/`。不使用 Edge Beta MSI、系统 Evergreen WebView2 或任何浏览器个人资料代替。此 CAB 不随源码发布；使用和再分发须遵守[微软条款告知](../../third_party/webview2/notices/NOTICE.txt)。
- [媒体运行时清单](../../runtime/media/manifest.json)：按清单取得相符的 FFmpeg、FFprobe、yt-dlp 与共享 DLL。清单中的 `latest` 地址会变化，摘要不符时应取得原固定输入，不用新版本替换或改摘要。

## 4. 启动开发副本，或了解封装流程

外部输入齐全且没有前端开发服务运行时，现有入口 `npm.cmd run desktop:local:build` 用于构建、验证并启动 `build/yichen-local-test` 下的开发副本；只准备不启动可用 `npm.cmd run desktop:local:prepare`。这是默认不装配 PP-OCR 模型的测试配方，不是正式安装器，也不应接入已有正式安装的数据目录。缺少固定运行库或兼容输入时停在对应检查，不绕过验证。

正式安装器和签名升级包另行构建、验收并审核分发，不属于本源码快照。缺少与当前版本匹配的外部输入时，可以完成第 2 节的检查，不必运行安装、更新或签名流程。

## 源码位置

| 位置 | 内容 |
| --- | --- |
| [`apps/yichen-desktop-ui`](../../apps/yichen-desktop-ui) · [`apps/yichen-desktop/src-tauri`](../../apps/yichen-desktop/src-tauri) | React 界面与 Windows Tauri 外壳 |
| [`crates`](../../crates) · [`architecture`](../../architecture) | Rust 核心、业务模块和机器可检查的边界 |
| [`core/beichen_hub`](../../core/beichen_hub) · [`core/llm_core`](../../core/llm_core) | 北辰中枢与星核熔炉的 Python 执行核心 |
| [`core/yichen_llm_workbench`](../../core/yichen_llm_workbench) | 独立 LLM 工作台 |
| [`apps/yichen-remote-client`](../../apps/yichen-remote-client) | 远程客户端源码；macOS 原生构建、真机与发行尚未验收，不含本地北辰 |
