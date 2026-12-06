# 小辰桌宠资源说明

- 展示名称：小辰
- 内部 ID：`xiaochen`
- 命名边界：“小辰”仅为模型名称，不包含人物设定或背景设定
- 包格式：Codex hatch-pet v2
- 图集布局：8 列 x 11 行，9 个标准动作行和 16 个观察方向
- 生成方式：在本项目中通过 Codex hatch-pet 工作流原创生成并完成独立视觉质检
- 第三方角色素材：无
- 清单：`default/pet.json`
- 清单大小：146 bytes
- 清单 SHA-256：`32FA8B37318E2A8509DB275BAFAA0F9F02AF67A238AE02B22F7CF5D021076BFD`
- 标准图集：`default/spritesheet.webp`
- 图集大小：2,225,636 bytes
- 图集 SHA-256：`229776C95771CD7E06FFB6207081BC83DFE75744DCBD239FD0CF741811C892DF`
- 固定张口帧：标准 `waving` 行（row 3）的 column 1；该帧已人工确认呈现张口表情

`default` 目录保持 Codex 标准双文件包，只包含 `pet.json` 和
`spritesheet.webp`。2026-07-29 使用当前 bundled hatch-pet v2 validator
重新验证通过：1536x2288 RGBA、零透明 RGB 残留、零错误、零警告。完整验证材料位于
同级 `qa` 目录，其中 `current-validation.json` 是本次机器可读结果。
`blind-review-resolution.json` 记录了对方向盲测和连续性提示的独立人工复核：
四个主方向与十六方向顺序均正确，少数斜向俯仰不够强烈被接受为轻微提示，不要求重画。

本项目把本地 bundled hatch-pet 技能定义和验证器作为已核验的 Codex v2 契约。
[OpenAI 公开 hatch-pet 技能页](https://github.com/openai/skills/blob/main/skills/.curated/hatch-pet/SKILL.md)
可作为制作工作流参考，但 2026-07-30 核对时仍描述旧的 8x9、1536x1872 包；它不能
替代本地 8x11 v2 导入契约。未核验到单独的 Codex 官方宠物导入/导出手册，因此不作
该项声明。
