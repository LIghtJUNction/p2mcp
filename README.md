# p2mcp

p2mcp 把外部 AI 和 Codex、Claude Code 等 harness 连起来。harness 将它视为模型 API，外部 AI 则通过 MCP 接收请求并返回模型响应。

```text
外部 AI  ↔  MCP  ↔  p2mcp  ↔  AI API  ↔  harness
```

## Arch Linux

```bash
yay -S p2mcp
install -Dm644 /usr/share/doc/p2mcp/p2mcp.example.toml ~/.config/p2mcp/p2mcp.toml
systemctl --user enable --now p2mcp.service
```

服务读取 `~/.config/p2mcp/p2mcp.toml`，保存配置后会自动热重载。用 `journalctl --user -u p2mcp.service -f` 查看日志。需要令牌时，可在 `~/.config/p2mcp/environment` 设置对应的环境变量。

前台运行用 `p2mcp -c ~/.config/p2mcp/p2mcp.toml`。从源码运行用 `cargo run --locked -- -c p2mcp.example.toml`，需要 Rust 1.99.1 或更新版本。分发或安装二进制时，一并提供 `contrib/codex/LICENSE` 和 `contrib/codex/NOTICE`；本机安装位置为 `/usr/share/licenses/p2mcp/codex-LICENSE` 和 `/usr/share/licenses/p2mcp/codex-NOTICE`。

## TOML 配置

[配置示例](p2mcp.example.toml) 默认共用本地端口 `7330`，按路径区分入口。

| 端口 | 用途 | URL |
| --- | --- | --- |
| 7330 | MCP Streamable HTTP | `http://127.0.0.1:7330/mcp` |
| 7330 | Codex 模型 `GPT-6.2-Astra-Pro` | `http://127.0.0.1:7330/v1` |
| 7330 | Claude Code 模型 `p2mcp-cc` | `http://127.0.0.1:7330` |

顶层 `models` 登记唯一的模型 ID。`[apis.NAME]` 选择协议、默认模型和可选的模型列表。同一个模型 ID 可以在不同协议上使用。默认使用协议原生路径 `/v1/responses`、`/v1/chat/completions`、`/v1/messages`。旧版 `[[models]]` 配置及其自定义前缀仍可读取。迁移时可在 API 上加 `compatibility_prefixes` 让旧地址继续接受请求，包装命令会使用原生路径。

两类客户端共用 `/v1/models` 时，Anthropic 请求通过 `anthropic-version` 选择 Anthropic 目录，其他请求使用 `catalog_api` 或 `default_api` 的目录协议。Responses API 可以用 `catalog_path` 配置额外的 Codex 目录。目录的编码助手指令及许可证见 [contrib/codex](contrib/codex/README.md)。

Codex 目录默认在估算上下文达到 244800 tokens 时整理历史，沿用 Codex 0.174.0 通用回退模型的压缩策略。这个阈值是客户端的整理预算，不代表外部模型容量；用户已有的 `model_auto_compact_token_limit` 配置或 CLI 覆盖仍生效。OpenAI 简单回复把未知 `usage` 保留为 `null`，避免虚报零用量影响客户端估算。原生 JSON/SSE 回复保留调用方提供的计数。

MCP 客户端可以添加 Streamable HTTP URL，也可以用 stdio 启动 p2mcp。

```json
{
  "mcpServers": {
    "p2mcp": {
      "command": "p2mcp",
      "args": ["--config", "/absolute/path/p2mcp.toml", "--stdio"]
    }
  }
}
```

`--stdio` 加上 `[mcp]` 会同时开启两种 MCP 传输，两个客户端共享同一进程的缓冲区。只用 stdio 时可去掉 `[mcp]`。同一用户的前台、后台和 stdio 共用一个服务实例。服务已运行时，用 HTTP 接入它。stdio 客户端断开后，它启动的 p2mcp 进程会退出。

监听器可用 `token_env` 引用环境变量。配置后客户端发送 `Authorization: Bearer <token>` 或 `x-api-key`。若要从其他机器访问，给监听器设定可访问的网络地址和令牌，通过 HTTPS 反向代理访问。

配置文件保存后，p2mcp 会重新读取模型、协议、超时和监听地址。配置有语法错误或新端口暂时无法绑定时，现有配置会继续服务。已经接收的请求保留接收时的协议和超时，即使修改了模型 ID 或端口，仍可用原来的 `request_id` 或已取得的 `session_hash` 回复。被移除的模型在队列和活跃请求清空前仍会出现在 `list_models`，其中 `configured` 为 `false`。

## 接入 harness

包装命令按 `--api`、harness 的 `default_api`、全局 `default_api` 的顺序选择 API。模型默认取 API 的 `default_model`，也可以用 `--model-id` 指定。如果保存的默认模型已改名且该 API 只有一个模型，包装命令会提示并使用那个模型。

```bash
p2mcp wrap codex
p2mcp wrap codex --api responses --model-id GPT-6.2-Astra-Pro exec "检查当前目录"
p2mcp wrap claude
p2mcp wrap codex import <旧会话-ID>
```

`import` 是示例 Codex 配置里的 `fork` 别名。Codex 会用旧会话的历史创建一个以 p2mcp 为 provider 的新会话；同一 provider 下继续使用 `resume`。

新增 harness 时，在 `[harnesses.NAME]` 配置 `program`、可选 `default_api`，并在 `[harnesses.NAME.adapters.PROTOCOL]` 配置 `args`、`env`、`unset_env` 和可选 `cwd`。包装命令直接启动程序，附加用户传入的参数。占位符包括 `{base_url}`、`{origin}`、`{catalog_url}`、`{model_id}`。加 `.toml` 后缀会输出带转义的 TOML 字符串。`{api_token}` 只用于子进程环境变量。

默认读取 `~/.config/p2mcp/p2mcp.toml`，也支持 `XDG_CONFIG_HOME` 和 `p2mcp --config FILE wrap NAME`。完整的 Codex 启动参数、Claude 环境变量清理和模型目录配置见 [配置示例](p2mcp.example.toml)。

## MCP 工具

| 工具 | 入参 | 行为 |
| --- | --- | --- |
| `list_models` | 无 | 返回模型 ID、协议、积压数和活跃请求数 |
| `list_sessions` | 可选 `model_id`、`conversation_id` | 枚举活跃或仍有缓冲的请求，可按模型和会话筛选，含 `model_id`、`request_id`、`conversation_id`、`active` 和 `buffered` |
| `receive` | `request_id` 或 `session_hash`；可选 `cursor`、`include_tools` | 读取完整请求或经校验的增量，活跃期间可以重读 |
| `respond` | `request_id` 或 `session_hash`，再加下列一种响应 | 把响应交给该活跃请求，返回短哈希 |

`respond` 接受以下四种响应形式，每次只提供一种。

- `text` 发送助手文本。zconv 根据协议和请求的 streaming 模式编码响应。
- `tool_calls` 发送包含 `id`、`name`、`arguments` 的数组，由 p2mcp 编码为当前协议的工具调用。
- `response_json` 发送原生完整 JSON 对象，用于非流式请求。
- `response_sse` 发送原生完整 SSE 帧串，用于流式请求。包含协议的终止事件，每帧以空行结束。

例如，Claude Code 的 Bash 调用可以直接发送下面的参数。工具名和参数来自当前 harness 提供的定义；p2mcp 自动生成对应的 JSON 或 SSE，包括调用 ID 和结束事件。

```json
{"session_hash":"QkUjpfUTjLg","tool_calls":[{"id":"call_check","name":"Bash","arguments":{"command":"printf P2MCP_OK","description":"Check the bridge"}}]}
```

`request_id` 标识单次模型请求，`session_id` 是兼容名称。首次调用 `receive` 或 `respond` 时，传入 `list_sessions` 枚举出的请求 ID。

```json
{"request_id":"89b13d6e-a71f-4e58-a1ba-bda7268d35de"}
```

成功后返回 11 字符的 `session_hash`。同一个请求的后续调用只需传短哈希和工具需要的其他参数，例如给 `respond` 传 `{"session_hash":"QkUjpfUTjLg","text":"收到"}`。请求结束且缓冲已取走后，短哈希失效。超时、断开或已回复的请求不能再次回复。

首次接收请求时保留默认的完整输出。如果调用方已经掌握当前工具定义，可给后续 `receive` 传入 `"include_tools": false`，只省略原生请求的 `tools` 字段，完整保留输入历史和其他字段。此时每条请求外层增加 `tools_count`，表示原生工具数组项数；命名空间按一项计数。请求活跃期间可以重新完整读取。更换插件、MCP 配置或恢复到新会话时应重新完整接收；工具数量相同也可能包含不同定义。

`include_tools` 省略时跟随 cursor 自动去重，设为 `true` 时强制返回工具定义，设为 `false` 时省略工具定义并从新 cursor 的已知字段中移除。没有可识别的会话 ID 时始终返回完整视图，`cursor` 为 `null`。

如果调用方保留了上一轮完整上下文，可在下次 `receive` 传回返回的 `cursor`。p2mcp 校验会话、协议及整段历史前缀后，返回 `view: "delta"`、`history_offset` 和新增消息。只有 `omitted_fields` 列出的字段沿用旧值；其他字段以本次请求为准。工具或指令发生变化时会重新发送；历史被压缩、改写、换会话或 cursor 无效时回退到 `view: "full"` 并给出 `reset_reason`。调用方自身丢失上下文后应省略 cursor，重新读取完整请求。活跃期间也可用同一 `session_hash`、省略 cursor 并传 `include_tools: true` 补读完整工具定义。

`conversation_id` 用来关联同一会话的多次请求。p2mcp 优先读取 `X-P2MCP-Conversation-Id`，然后读取 Codex 的 `thread-id`、`session-id`，并兼容旧的 `session_id` 和 Claude Code 会话头。缺少有效请求头时，再读取 `client_metadata` 中的 `thread_id`、`session_id` 或字符串化的 `x-codex-turn-metadata`。无效或超过 256 字节的标识会被跳过。同一会话的不同模型请求仍有独立的 `request_id`。

原生 Responses SSE 的完成事件需要包含字符串 `response.id`。格式错误的回复会返回 MCP 错误并保留活跃请求，调用方可修正后再次回复。等待超时会向 Codex 返回包含具体原因的 `response.failed` 事件。

缓冲区在进程内维护。harness 断开或超时后，未取走的请求仍可由 `receive` 读到，并标记 `active: false`。超时由 `response_timeout_secs` 控制，默认 300 秒。每个模型最多积压 64 条请求，未完成请求与未读缓冲共享 16 MiB 原始正文预算，最多 32 个请求同时等待。单个请求体上限为 4 MiB。满额时新请求收到 HTTP 429；应完成活跃请求，或取走已结束请求的缓冲。读取活跃请求后仍保留其正文，方便重读，因此单纯读取不会提前释放这部分预算。

## 本地验证

```bash
cargo build --locked
python tests/smoke.py "$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/debug/p2mcp"
```

测试脚本覆盖三种协议、HTTP 和 stdio、会话关联、增量与完整重读、并行工具调用、大参数及转义文本、错误回复修正、超时和配置热重载。它会打印重复上下文样例的 UTF-8 正文字节数和增量响应字节数；该数值用于比较传输体积。追加 `--harnesses` 会启动独立的测试服务及已安装的 Codex、Claude Code，验证工具执行、结果回传和最终文本显示。

`cargo test --locked` 检查请求重读与正文预算的生命周期。`python tests/interactive.py PATH_TO_P2MCP` 使用临时配置和本地测试插件，启动 Claude Code 原生交互终端，验证插件斜杠命令、ToolSearch、MCP 工具、`/compact` 后继续调用 Bash，以及模型、插件和 MCP 菜单。测试结束会清理临时实例和配置。

`python tests/compaction.py PATH_TO_P2MCP` 启动独立的 Codex 会话，用较低的测试阈值和大量真实命令输出触发自动压缩，验证同一轮任务携带摘要继续执行，保留原始任务并移除大段旧输出。
