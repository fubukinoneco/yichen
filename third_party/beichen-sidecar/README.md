# 北辰中枢 sidecar 打包说明

易辰 v0.1 的 Windows 北辰 sidecar 使用 PyInstaller `6.21.0` 以 `onedir` 模式构建。PyInstaller 只属于构建链，不作为用户可操作的包管理器；生成结果进入便携发行包的 `runtime/beichen-sidecar`。

构建依赖由 `tools/sidecar/requirements-sidecar-build.lock` 精确锁定。修改 Python 版本、PyInstaller 版本、打包模式或隐藏导入时，必须同步更新：

- `windows-x86_64.json`
- sidecar 构建与协议验证
- 健康检查
- 易辰发行清单与纯净度检查

PyInstaller 使用 `GPL-2.0-or-later WITH Bootloader-exception`。权威许可证文本由 PyInstaller 分发在 `pyinstaller-6.21.0.dist-info/licenses/COPYING.txt`，来源仓库和版本记录在本目录清单中。

sidecar 包不得包含个人身份、北辰记忆、API Key、数据库或开发机路径。用户运行数据由易辰在登录后通过独立数据根注入。
