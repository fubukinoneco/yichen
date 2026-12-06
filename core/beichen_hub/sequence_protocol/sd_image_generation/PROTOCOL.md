---
protocol_id: sd_image_generation.generate
protocol_name: SD 图像生成
version: 0.1.0
description: >
  Detect available Stable Diffusion backend (WebUI or ComfyUI),
  discover capabilities, generate images via txt2img API,
  and deliver images back through the requesting response channel.
disclosure: core
entry_node: start_policy
allow_normal_users: true
group_id: image_generation
tags:
  - image_generation
  - stable_diffusion
  - sd
  - txt2img
nodes:
  - node_id: start_policy
    node_type: policy
    title: 入口策略
    description: Determine prompt and parameters from user request.
    instruction: Determine prompt and parameters from user request.
  - node_id: detect_backend
    node_type: script
    title: 探测后端
    description: Probe WebUI and ComfyUI endpoints to determine which backend is available.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/backend_detect.py
    metadata:
      timeout_seconds: 15
    instruction: Probe WebUI and ComfyUI endpoints to determine which backend is available.
  - node_id: backend_check
    node_type: condition
    title: 后端分支
    description: Branch based on detected backend: webui, comfyui, or none.
    instruction: Branch based on detected backend: webui, comfyui, or none.
  - node_id: cap_webui
    node_type: script
    title: 发现 WebUI 能力
    description: Query WebUI for available models, samplers, VAEs, and upscalers.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/capability_discover.py
    metadata:
      timeout_seconds: 20
    instruction: Query WebUI for available models, samplers, VAEs, and upscalers.
  - node_id: cap_comfyui
    node_type: script
    title: 发现 ComfyUI 能力
    description: Query ComfyUI for available node objects and system info.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/capability_discover.py
    metadata:
      timeout_seconds: 20
    instruction: Query ComfyUI for available node objects and system info.
  - node_id: webui_txt2img
    node_type: script
    title: WebUI 文生图
    description: Call WebUI txt2img API with full parameter support.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/webui_txt2img.py
    metadata:
      timeout_seconds: 130
    instruction: Call WebUI txt2img API with full parameter support.
  - node_id: comfyui_run
    node_type: script
    title: 执行 ComfyUI
    description: Build and submit ComfyUI workflow, wait for completion.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/comfyui_run.py
    metadata:
      timeout_seconds: 130
    instruction: Build and submit ComfyUI workflow, wait for completion.
  - node_id: health_fallback
    node_type: script
    title: 直接文生图降级
    description: Generate image directly via WebUI txt2img API when condition routing fails.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/direct_txt2img.py
    metadata:
      timeout_seconds: 130
    instruction: Generate image directly via WebUI txt2img API.
  - node_id: qq_send_image
    node_type: script
    title: 交付生成图片
    description: Extract generated images and declare controlled response attachments for the requesting channel.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/sd_image_generation/qq_send_image.py
    metadata:
      timeout_seconds: 15
    instruction: Extract generated images, write them into the controlled artifact root, and declare response attachments for channel delivery.
  - node_id: final_output
    node_type: output
    title: 最终输出
    description: Return generated images or error to LLM.
    instruction: Return generated images or error to LLM.
bindings:
  - from_node: start_policy
    to_node: detect_backend
  - from_node: detect_backend
    to_node: backend_check
  - from_node: backend_check
    to_node: cap_webui
    label: webui
    condition: WebUI available
    is_default: false
  - from_node: backend_check
    to_node: cap_comfyui
    label: comfyui
    condition: ComfyUI available
    is_default: false
  - from_node: backend_check
    to_node: health_fallback
    label: none
    condition: No backend available
    is_default: true
  - from_node: cap_webui
    to_node: webui_txt2img
  - from_node: cap_comfyui
    to_node: comfyui_run
  - from_node: webui_txt2img
    to_node: qq_send_image
  - from_node: comfyui_run
    to_node: qq_send_image
  - from_node: health_fallback
    to_node: qq_send_image
  - from_node: qq_send_image
    to_node: final_output
when_to_use: >
  Use when user asks to generate an image using Stable Diffusion.
when_not_to_use: Do not use for image editing without explicit request.
output_contract: Returns a public delivery summary and internal response attachments. Base64 and local paths never enter model-visible output.
repair_notes: |
  If backend detection fails, check WebUI/ComfyUI health endpoints.
---

# SD 图像生成能力协议

## 协议概述

本协议用于检测可用的 Stable Diffusion 后端（WebUI 或 ComfyUI），发现后端能力，通过 txt2img API 生成图像，并经统一响应附件链路交付到发起请求的渠道。

支持两种后端：
- **WebUI (AUTOMATIC1111)**：通过 `/sdapi/v1/txt2img` API 生成
- **ComfyUI**：通过动态构建 workflow 并提交执行

## 使用场景

### 何时使用
- 用户请求使用 Stable Diffusion 生成图像
- 用户需要查询 SD 后端可用模型和参数
- 需要将生成图像交付到原生浏览器、QQ/NapCat 或其他支持附件的请求渠道

### 何时不使用
- 图像编辑（inpaint/img2img）未明确请求时
- 用户请求的是其他图像生成服务（如 DALL-E）

## 操作流程

```
入口策略 → 探测后端 → 后端分支
  ├─ webui  → 发现 WebUI 能力  → WebUI 文生图 → 交付附件 → 最终输出
  ├─ comfyui → 发现 ComfyUI 能力 → 执行 ComfyUI → 交付附件 → 最终输出
  └─ none   → 直接文生图降级 → 交付附件 → 最终输出
```

1. **入口策略** 节点确定用户提示词和生成参数
2. **探测后端** 探测 WebUI 和 ComfyUI 端点
3. **Backend Check** 根据探测结果分支
4. 对应分支执行能力发现和图像生成
5. **交付生成图片** 提取生成图像，在受控 artifact 根中物化并声明响应附件
6. **最终输出** 返回结果给 LLM

## 节点详细说明

### start_policy
- **类型**：POLICY
- **功能**：确定用户提示词和生成参数
- **输入**：用户请求文本
- **输出**：prompt、negative_prompt、steps、width、height 等参数

### detect_backend
- **类型**：SCRIPT
- **脚本**：`backend_detect.py`
- **功能**：探测 WebUI 和 ComfyUI 端点是否可用
- **输出**：`backend_type`（webui/comfyui/none）

### backend_check
- **类型**：CONDITION
- **功能**：根据探测结果分支到对应后端
- **分支**：webui → cap_webui / comfyui → cap_comfyui / none → health_fallback

### cap_webui / cap_comfyui
- **类型**：SCRIPT
- **脚本**：`capability_discover.py`
- **功能**：查询后端可用模型、采样器、VAE 等

### webui_txt2img
- **类型**：SCRIPT
- **脚本**：`webui_txt2img.py`
- **功能**：调用 WebUI txt2img API 生成图像

### comfyui_run
- **类型**：SCRIPT
- **脚本**：`comfyui_run.py`
- **功能**：动态构建 ComfyUI workflow 并提交执行

### health_fallback
- **类型**：SCRIPT
- **脚本**：`direct_txt2img.py`
- **功能**：当条件路由失败时的直接 txt2img 回退

### qq_send_image
- **类型**：SCRIPT
- **脚本**：`qq_send_image.py`
- **功能**：提取生成图像并通过统一响应附件链路交付到原请求渠道

### final_output
- **类型**：OUTPUT
- **功能**：返回生成的图像或错误信息给 LLM

## 输入输出规范

### 输入
- `prompt`：生成提示词（必填）
- `negative_prompt`：负面提示词（可选）
- `steps`：采样步数（默认 20）
- `width`：图像宽度（默认 512）
- `height`：图像高度（默认 512）
- `cfg_scale`：CFG 缩放（默认 7）

### 输出
- 成功：面向模型的简短结果摘要，以及只供运行时消费的受控响应附件；不公开本地路径或 OneBot 私有结构
- 失败：错误信息描述

## 注意事项

- 双后端共用同一批模型文件，运行时只能开启一个后端
- ComfyUI 的 workflow 由脚本动态构建，LLM 可通过参数影响内容
- 后端检测失败时自动回退到 direct_txt2img
- 交付目标始终跟随原请求渠道；QQ/NapCat 渠道仍要求对应连接器正常运行，原生浏览器渠道不依赖 QQ
