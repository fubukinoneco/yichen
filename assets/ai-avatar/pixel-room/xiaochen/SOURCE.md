# 小辰像素房间标准形象

本次维修默认北辰形象，参考 `assets/ai-avatar/desktop-pet/xiaochen/qa/contact-sheet.png` 中的小辰：黑色高马尾、薄荷发圈、薄荷色上衣、黑裙和薄荷鞋。不是用户人物形象，也不改变用户原房间存档。

## 素材与生成

- `source-actions.png`：2026-10-04 使用内置 image generation 生成；其中站立、两帧行走、工作、运动入包。初始蹲坐和蜷卧未采用。
- `source-chair-bed.png`：依据用户校准重新生成椅子坐姿、坐着工作、床上四向仰卧。坐姿小腿垂下；卧姿双腿伸直，脚分别向下、左、上、右。无家具混入人物帧。
- `frames/`：32 张透明 128×128 PNG，7 动作、4 方向，行走每向两帧。使用 nearest 缩放和透明补边；不拼接身体、不修改生成姿势。
- `default-character.json`：既有 `yichen-pixel-character` v1 可移植包。内置默认选择使用此包，而非依赖生成服务目录。
- `frame-validation.json`：画布、完整素材边界、体积检查记录。结构检查与用户视觉认可分开。

打包入口为 `tools/verify/package-xiaochen-pixel-frames.mjs`。生成图实际布局并非严格等分，脚本在透明间隙切开，禁止截断人物或放宽边界断言。

## 接触与验收

人物脚底、坐面接触及床上身体接触点已经在真实像素房间 Scene 的椅子/四向床上校对；坐姿不能用蹲姿，卧姿不能用闭眼站立或坐姿代替。2026-10-04 用户确认最新家具截图视觉可接受，当前素材冻结，不再反复重画。家具预览入口为 `tools/verify/xiaochen-furniture-browser.mjs`，结果位于 `.tmp/xiaochen-furniture-browser/`。

本文件不宣称形象上传、跨端缓存、正式构建或两端联测已通过；这些由主线清单分别记录。
