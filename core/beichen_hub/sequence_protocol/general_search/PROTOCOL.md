---
protocol_id: general_search.search
protocol_name: 通用搜索
version: 0.1.0
description: >
  Provide a JSON routing table for real search MCP tools and guide the LLM to
  call the correct MCP next. The registered xsy.network.search tool is an
  explicit fallback only and never returns mock search evidence.
disclosure: core
entry_node: start_policy
allow_normal_users: true
group_id: search
tags:
  - search
  - web
  - information
  - lookup
nodes:
  - node_id: start_policy
    node_type: policy
    title: 入口策略
    description: Extract the search intent, query, source constraints, and whether specialized current-data tools are better than general search.
    instruction: >
      Determine the search query and whether the request needs general web search,
      image search, finance, weather, sports, direct source opening, or browser automation.
  - node_id: search_mcp_router
    node_type: script
    title: 搜索 MCP 分流
    description: Return a JSON table of available search MCP choices and an LLM handoff prompt.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/general_search/search_mcp_router.py
    instruction: >
      Build the search_mcp_table prompt material. The next LLM step should call a
      real MCP tool from the table unless explicit fallback is allowed.
  - node_id: route_decision
    node_type: condition
    title: 路由判断
    description: Use real MCP handoff by default; use fixed fallback only when explicitly requested.
    instruction: Route to final_output when route=mcp_prompt; route to fixed_search_script only when route=fixed_fallback.
  - node_id: fixed_search_script
    node_type: tool
    title: 固定网页搜索降级
    description: Explicit fallback through the existing Beichen-owned xsy.network.search capability and its configured search channel.
    interface_ref:
      kind: tool
      ref_id: xsy.network.search
    metadata:
      tool_argument_bindings:
        query:
          node_output:
            node_id: search_mcp_router
            path:
              - fixed_fallback_arguments
              - query
        limit:
          node_output:
            node_id: search_mcp_router
            path:
              - fixed_fallback_arguments
              - limit
    instruction: >
      Use only when allow_fixed_fallback=true. The registered tool must be present
      in the trusted owner's catalog and execute through the installed TOOL owner
      port with its real parent operation. Do not supply credentials or authority
      through protocol input.
  - node_id: semantic_rank_script
    node_type: script
    title: 语义权重排序
    description: Deduplicate and rank fallback results when fallback search was used.
    interface_ref:
      kind: script
      ref_id: core/beichen_hub/sequence_protocol/general_search/semantic_weight_sort.py
    instruction: Deduplicate, sort, and summarize fallback search results.
  - node_id: final_output
    node_type: output
    title: 最终输出
    description: Return MCP routing prompt material, or fallback search output if fallback was explicitly selected.
    instruction: >
      If search_mcp_table is present, continue by calling the appropriate real MCP
      tool; do not treat the protocol output itself as final factual evidence.
bindings:
  - from_node: start_policy
    to_node: search_mcp_router
  - from_node: search_mcp_router
    to_node: route_decision
  - from_node: route_decision
    to_node: final_output
    label: mcp_prompt
    condition: The router produced MCP handoff prompt material.
    is_default: true
  - from_node: route_decision
    to_node: fixed_search_script
    label: fixed_fallback
    condition: The caller explicitly allowed fixed fallback search.
    is_default: false
  - from_node: fixed_search_script
    to_node: semantic_rank_script
  - from_node: semantic_rank_script
    to_node: final_output
when_to_use: >
  Use when a user asks to search the web, verify current information, find
  recent news, locate official sources, or decide which search/current-data MCP
  should be called next.
when_not_to_use: >
  Do not use when the answer is already available in the conversation context.
  Do not use for interactive pages that already require browser automation.
output_contract: >
  Default output contains route=mcp_prompt, recommended_tool_ids, search_mcp_table,
  and llm_next_step_prompt. Fallback output may contain sorted search summaries
  only when allow_fixed_fallback=true.
repair_notes: |
  If no external MCP is available, report that real search is unavailable instead of inventing results.
  Explicit fallback requires the registered xsy.network.search capability and trusted owner/parent context. Missing authority blocks execution.
  The standard search tool uses only Beichen's selected 360 or DeepSeek channel. Protocol input cannot select a provider, supply a Key, or enable mock results.
---

# 通用搜索能力协议

## 注册与渐进披露

注册摘要只暴露：本协议用于把搜索请求分流到真实 MCP 工具，并提供一个 JSON 表给 LLM 继续调用。协议正文被读取后，LLM 应知道：搜索协议本身不是搜索结果来源，它只是搜索工具选择器和提示材料生成器。

## 默认流程

```text
入口策略 -> 搜索 MCP 分流 -> 路由判断 -> 最终输出
```

默认路线返回 `search_mcp_table` 和 `llm_next_step_prompt`。LLM 读取后应继续调用真实 MCP，例如 `web.search_query`、`web.open`、`web.find`、`web.image_query`、`web.finance`、`web.weather` 或 `web.sports`。

## 降级路线

只有调用方明确传入 `allow_fixed_fallback=true` 时，协议才会走：

```text
搜索 MCP 分流 -> 路由判断 -> 固定网页搜索降级 -> 语义权重排序 -> 最终输出
```

固定搜索只是显式降级，不应替代默认真实 MCP 分流。原 `fixed_search_script` 节点 ID 为兼容既有协议保留，但节点现在是正式 `TOOL`，引用 `xsy.network.search`，不再执行独立搜索脚本。北辰的搜索渠道设置决定使用 360 或 DeepSeek，协议不读取 Key、不经过 LLM 工作台，也不在渠道失败时切换到另一渠道。

本历史协议声明 `xsy.network.search` 依赖及参数绑定。该工具现作为常规网络搜索工具独立披露，可单独通过 `beichen_describe_capability(name="xsy.network.search")` 精读后按当前授权调用，不要求先运行本协议；本协议不进入生产默认注册表。选择运行本协议时，调用方仍应先通过正式入口披露并读取 `general_search.search` 的当前协议定义。协议内执行工具时，它必须存在于可信宿主提供的能力目录中，并由已安装的 `CapabilityExecutorNodePort` 继承真实 `owner_context`、父操作 ID、模式和权限；缺少目录项、owner 或父操作时明确阻断。`initial_context` 中的同名字段、Key 或授权标记均不能替代这些宿主绑定。

降级只把路由输出中的 `query` 和结果数绑定到工具的 `query`、`limit`。`num_results` 沿用旧降级参数，默认 10，取值须满足标准工具的 1 至 10 条约束；这是显式降级流程自身的数量参数，并不修改北辰保存的默认结果数。直接调用标准工具而不传 `limit` 时才采用渠道保存的默认值。`allow_mock_results` 仅为兼容输入保留，不会启用模拟结果；搜索失败或空结果不会被后续排序标为搜索成功。

## DeepSeek 查询语法

下列语法仅在已确认 DeepSeek 渠道时适用。先通过可信渠道信息或真实工具回执的 `backend`/`provider`（含 `search_source`）确认，不从协议输入推定渠道。渠道未确认时先用普通关键词；不向 360 或外部 MCP 承诺这些操作符有效。[官方语法说明](https://api-docs.deepseek.com/zh-cn/guides/search/)：

- `site:` 限定站点，多站点写 `site:a OR site:b`，以空格分隔并用 `OR` 连接。
- `-site:` 排除站点；`-词` 排除关键词；`-"短语"` 排除短语；`"精确短语"` 匹配原短语。
- `lang:zh,en` 限制语言，多语言用逗号分隔。
- `after:YYYY` 或 `after:YYYY-MM-DD` 限制发布日期下界；`before:YYYY` 或 `before:YYYY-MM-DD` 限制发布日期上界。

多个操作符可组合，整个 `query`（含操作符、引号和空格）最多 128 个 Unicode 字符。通过 `query` 原样传递，不拆除操作符或短语内空格。自拟组合示例：

```text
"异步任务" site:python.org OR site:docs.python.org -site:example.com -广告 -"过期草稿" lang:zh,en after:2025 before:2026-10-01
```

标准搜索工具仍只传既有 `query/limit`，不传 API 的 `count`、Key、`endpoint`；不得添加原始用户问题 `ori_question` 或 `localization` 字段。此说明不扩展工具输入，也不改变默认 MCP 路由、TOOL 依赖、权限或父操作绑定。

## 读取规则

- 用户要求搜索、验证最新消息、查官方来源时，可以使用本协议。
- 输出里的 `search_mcp_table` 是给 LLM 的工具选择提示，不是事实证据。
- 对需要准确引用的任务，搜索后必须打开原始来源阅读。
- 对金融、天气、体育类当前数据，应优先选择专用 MCP，而不是泛搜索。
- 对需要登录、交互、JavaScript 渲染或页面结构检查的任务，应转入浏览器协议。
