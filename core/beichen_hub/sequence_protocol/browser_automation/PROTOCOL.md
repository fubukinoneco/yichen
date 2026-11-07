---
protocol_id: browser_automation.execute
protocol_name: 浏览器自动化
version: 0.1.0
description: >
  Try lightweight HTTP text fetch first. Launch a browser only when static text
  fetch is insufficient, then navigate to URLs and read page text.
  Screenshots are available only as a last resort for JavaScript-rendered pages.
  Always try text extraction first before considering screenshots.
disclosure: core
entry_node: start_policy
allow_normal_users: true
group_id: browser
tags:
  - browser
  - automation
  - web
  - scraping
nodes:
  - node_id: start_policy
    node_type: policy
    title: 入口策略
    description: Determine browser automation task from user request.
    instruction: Determine browser automation task from user request.
  - node_id: http_text_fetch
    node_type: script
    title: 轻量 HTTP 文本抓取
    description: Fetch readable page text without launching a browser. If enough text is available, skip Playwright.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/browser_automation/http_text_fetch.py
    instruction: Try direct HTTP text extraction before launching a browser.
  - node_id: fetch_quality
    node_type: condition
    title: 检查轻量抓取
    description: Use direct text if available; otherwise continue to Playwright browser automation.
    instruction: Route to final output when route=text_ok, otherwise launch the browser.
  - node_id: browser_launch
    node_type: script
    title: 启动浏览器
    description: Initialize a browser instance (Chrome, Firefox, etc.).
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/browser_automation/browser_launch.py
    instruction: Initialize a browser instance (Chrome, Firefox, etc.).
  - node_id: browser_navigate
    node_type: script
    title: 打开 URL
    description: Navigate the browser to a specific URL.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/browser_automation/browser_navigate.py
    instruction: Navigate the browser to a specific URL.
  - node_id: browser_get_text
    node_type: script
    title: 读取页面文本
    description: >
      Read the text content of the page. This is the primary method for viewing web pages.
      Try this first before considering screenshots.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/browser_automation/browser_get_text.py
    instruction: >
      Read the text content of the page. This is the primary method for viewing web pages.
      Try this first before considering screenshots.
  - node_id: interaction_branch
    node_type: condition
    title: 检查内容质量
    description: >
      Decide whether to take a screenshot or just close the browser.
      Choose 'close' by default: use this for non-critical pages, or if the text is readable.
      Choose 'screenshot' ONLY as a last resort: if the page text is empty or unreadable,
      AND the page is important enough to justify the token cost of a screenshot.
      For unimportant pages, prefer to just close and skip the screenshot.
    instruction: >
      Decide whether to take a screenshot or just close the browser.
      Choose 'close' by default: use this for non-critical pages, or if the text is readable.
      Choose 'screenshot' ONLY as a last resort: if the page text is empty or unreadable,
      AND the page is important enough to justify the token cost of a screenshot.
      For unimportant pages, prefer to just close and skip the screenshot.
  - node_id: browser_screenshot
    node_type: script
    title: 截图兜底
    description: >
      Capture a screenshot of the page. Only use this if text extraction failed OR
      the page requires JavaScript rendering AND the page is critical.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/browser_automation/browser_screenshot.py
    instruction: >
      Capture a screenshot of the page. Only use this if text extraction failed OR
      the page requires JavaScript rendering AND the page is critical.
  - node_id: browser_close
    node_type: script
    title: 关闭浏览器
    description: Clean up and close the browser instance.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/browser_automation/browser_close.py
    instruction: Clean up and close the browser instance.
  - node_id: final_output
    node_type: output
    title: 最终输出
    description: Return the results of the browser automation task.
    instruction: Return the results of the browser automation task.
bindings:
  - from_node: start_policy
    to_node: http_text_fetch
  - from_node: http_text_fetch
    to_node: fetch_quality
  - from_node: fetch_quality
    to_node: final_output
    label: text_ok
    condition: Lightweight HTTP fetch returned enough readable text.
    is_default: false
  - from_node: fetch_quality
    to_node: browser_launch
    label: browser
    condition: Lightweight HTTP fetch failed or returned too little text.
    is_default: true
  - from_node: browser_launch
    to_node: browser_navigate
  - from_node: browser_navigate
    to_node: browser_get_text
  - from_node: browser_get_text
    to_node: interaction_branch
  - from_node: interaction_branch
    to_node: browser_screenshot
    label: screenshot
    condition: >
      Page text is empty or unreadable. Use only as last resort for critical pages.
      Do NOT use for trivial or unimportant pages.
    is_default: false
  - from_node: interaction_branch
    to_node: browser_close
    label: close
    condition: Page text is readable, or page is not important enough for screenshot. This is the default choice.
    is_default: true
  - from_node: browser_screenshot
    to_node: browser_close
  - from_node: browser_close
    to_node: final_output
when_to_use: >
  Use when user asks to browse the web, interact with web pages,
  extract data from websites, or verify page content.
when_not_to_use: Do not use for simple search queries or when direct API access is available.
output_contract: Returns page text content, screenshots (if needed), or error messages.
repair_notes: |
  If browser fails to launch, check Playwright installation and browser binaries.
---

# 浏览器自动化能力协议

## 协议概述

本协议用于启动浏览器、导航到 URL、读取网页文字内容，并在必要时截图。遵循"文字优先"原则：优先读取网页文字，仅在失败或必要时才使用截图作为最后手段。

## 使用场景

### 何时使用
- 用户请求浏览网页、访问特定 URL
- 需要从网页中提取数据或信息
- 需要验证网页内容

### 何时不使用
- 简单的搜索查询（使用通用搜索协议）
- 已有直接 API 可访问的数据
- 不需要浏览器渲染的静态内容

## 操作流程

```
入口策略 → 轻量 HTTP 文本抓取 → 检查轻量抓取
  ├─ text_ok → 最终输出
  └─ browser → 启动浏览器 → 打开 URL → 读取页面文本 → 检查内容质量
      ├─ close (default) → 关闭浏览器 → 最终输出
      └─ screenshot (last resort) → 截图兜底 → 关闭浏览器 → 最终输出
```

1. **入口策略** 节点确定浏览器自动化任务
2. **Launch Browser** 初始化浏览器实例
3. **Navigate to URL** 导航到目标 URL
4. **Get Page Text** 读取网页文字内容（首选方式）
5. **Check Content Quality** 判断文字是否可读
   - 默认选择 **close**：文字可读或页面不重要
   - 最后手段选择 **screenshot**：文字为空且页面关键
6. **Close Browser** 清理并关闭浏览器
7. **最终输出** 返回结果

## 节点详细说明

### start_policy
- **类型**：POLICY
- **功能**：确定浏览器自动化任务
- **输入**：用户请求文本
- **输出**：目标 URL、操作类型

### browser_launch
- **类型**：SCRIPT
- **脚本**：`browser_launch.py`
- **功能**：初始化浏览器实例（Chrome、Firefox 等）
- **依赖**：Playwright

### browser_navigate
- **类型**：SCRIPT
- **脚本**：`browser_navigate.py`
- **功能**：导航到指定 URL

### browser_get_text
- **类型**：SCRIPT
- **脚本**：`browser_get_text.py`
- **功能**：读取网页文字内容（首选方式）
- **说明**：这是查看网页的主要方法，优先使用

### interaction_branch
- **类型**：CONDITION
- **功能**：判断文字内容质量
- **默认分支**：close（文字可读或页面不重要）
- **截图分支**：screenshot（文字为空且页面关键，仅作为最后手段）

### browser_screenshot
- **类型**：SCRIPT
- **脚本**：`browser_screenshot.py`
- **功能**：截取网页截图（仅作为最后手段）
- **注意**：截图消耗大量 token，仅在必要时使用

### browser_close
- **类型**：SCRIPT
- **脚本**：`browser_close.py`
- **功能**：清理并关闭浏览器实例

### final_output
- **类型**：OUTPUT
- **功能**：返回浏览器自动化任务结果

## 输入输出规范

### 输入
- `url`：目标 URL（必填）
- `action`：操作类型（navigate/read/screenshot）

### 输出
- 成功：网页文字内容或截图
- 失败：错误信息描述

## 注意事项

- **文字优先原则**：始终先尝试读取文字，截图仅作为最后手段
- 截图消耗大量 token，对不重要的页面应跳过截图
- 需要 Playwright 和对应浏览器二进制文件
- 浏览器实例在任务完成后自动关闭
