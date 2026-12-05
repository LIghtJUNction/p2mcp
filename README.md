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

前台运行用 `p2mcp -c ~/.config/p2mcp/p2mcp.toml`。从源码运行用 `cargo run --locked -- -c p2mcp.example.toml`，需要 Rust 1.99.1 或更新版本。

## TOML 配置

[配置示例](p2mcp.example.toml) 默认共用本地端口 `7330`，按路径区分入口。

| 端口 | 用途 | URL |
| --- | --- | --- |
| 7330 | MCP Streamable HTTP | `http://127.0.0.1:7330/mcp` |
| 7330 | Codex 模型 `GPT-6.2-Astra-Pro` | `http://127.0.0.1:7330/codex/v1` |
| 7330 | Claude Code 模型 `p2mcp-cc` | `http://127.0.0.1:7330/claude` |

每个 `[[models]]` 配置 `id`、`host`、`port` 和 `protocol`。协议可以是 `openai_responses`、`anthropic_messages` 或 `openai_chat`。模型 ID 全局唯一，重复时拒绝加载配置。`base_path` 可设置服务前缀，例如 `"/codex"` 或 `"/claude"`。省略时沿用根路径。多个模型、协议和 MCP 可以共用端口，同一地址和前缀下的模型共用 API 令牌。OpenAI 协议的 base URL 以 `/v1` 结尾，Anthropic 客户端会自行加上 `/v1/messages`。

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

配置文件保存后，p2mcp 会重新读取模型、协议、超时和监听地址。配置有语法错误或新端口暂时无法绑定时，现有配置会继续服务。已经接收的请求保留接收时的协议和超时，即使修改了模型 ID 或端口，仍可用原来的 `model_id` 和 `session_id`，或已取得的 `session_hash` 回复。被移除的模型在队列和活跃请求清空前仍会出现在 `list_models`，其中 `configured` 为 `false`。

## 接入 harness

Codex 可以通过包装命令直接接入。先运行 p2mcp 服务，再启动 Codex。

```bash
p2mcp wrap codex
p2mcp wrap codex --model-id GPT-6.2-Astra-Pro
p2mcp wrap codex exec "检查当前目录"
```

包装命令从 `$XDG_CONFIG_HOME/p2mcp/p2mcp.toml` 读取 `codex_model` 指定的模型和监听地址。示例使用 `GPT-6.2-Astra-Pro`，旧配置省略该字段时沿用 `p2mcp-codex`。未设置 `XDG_CONFIG_HOME` 时使用 `~/.config/p2mcp/p2mcp.toml`。使用其他配置时，把 `--config /path/to/p2mcp.toml` 放在 `wrap` 前。可在 Codex 参数之前加 `--model-id ID`，仅为本次启动选择模型。模型协议应为 `openai_responses`，ID 填错时会列出可用的 Responses 模型 ID。如果 API 设置了 `token_env`，启动包装命令的终端也需要导出对应变量。

p2mcp 把模型、服务地址和权限作为本次 Codex 启动参数传入。默认使用 Codex 的完整访问模式（`sandbox_mode = "danger-full-access"` 和 `approval_policy = "never"`）。可以在 `codex` 后继续传原有 CLI 参数，Codex 配置文件无需编辑。

Claude Code 可以在当前命令中指定 API 地址和模型。

```bash
ANTHROPIC_BASE_URL=http://127.0.0.1:7330/claude \
ANTHROPIC_AUTH_TOKEN=local-p2mcp \
ANTHROPIC_DEFAULT_SONNET_MODEL=p2mcp-cc \
ANTHROPIC_CUSTOM_MODEL_OPTION=p2mcp-cc \
CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
claude --model sonnet
```

`local-p2mcp` 是本地示例值。启用服务端认证时，把它换成对应监听器设置的令牌。

## MCP 工具

| 工具 | 入参 | 行为 |
| --- | --- | --- |
| `list_models` | 无 | 返回模型 ID、协议、积压数和活跃请求数 |
| `list_sessions` | 可选 `model_id` | 枚举活跃或仍有缓冲的请求，含 `model_id`、`session_id`、`active` 和 `buffered` |
| `receive` | `model_id` 和 `session_id`，或 `session_hash` | 取走该请求的原始 JSON，返回短哈希 |
| `respond` | `model_id` 和 `session_id`，或 `session_hash`，再加下列一种响应 | 把响应交给该活跃请求，返回短哈希 |

`respond` 接受以下三种响应形式。

- `text` 发送助手文本。zconv 根据协议和请求的 streaming 模式编码响应。
- `response_json` 发送原生完整 JSON 对象，用于非流式请求。
- `response_sse` 发送原生完整 SSE 帧串，用于流式请求。包含协议的终止事件，每帧以空行结束。

`session_id` 标识单次模型请求。首次调用 `receive` 或 `respond` 时，传入 `list_sessions` 枚举出的匹配 ID。例如：

```json
{"model_id":"GPT-6.2-Astra-Pro","session_id":"89b13d6e-a71f-4e58-a1ba-bda7268d35de"}
```

成功后返回 11 字符的 `session_hash`。同一个请求的后续调用只需传短哈希和工具需要的其他参数，例如给 `respond` 传 `{"session_hash":"QkUjpfUTjLg","text":"收到"}`。请求结束且缓冲已取走后，短哈希失效。超时、断开或已回复的请求不能再次回复。p2mcp 可从 harness 的会话请求头读取 `conversation_id`，自定义客户端也可传 `X-P2MCP-Conversation-Id`。MCP 可以用它关联跨轮次的请求。

缓冲区在进程内维护。harness 断开或超时后，未取走的请求仍可由 `receive` 读到，并标记 `active: false`。超时由 `response_timeout_secs` 控制，默认 300 秒。每个模型最多积压 64 条请求和 16 MiB 请求体，最多 32 个请求同时等待。单个请求体上限为 4 MiB。缓冲区满时，新请求收到 HTTP 429，已积压的请求仍可读取。

## 本地验证

```bash
cargo build --locked
python tests/smoke.py "$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/debug/p2mcp"
```

测试脚本追加 `--harnesses` 会用已安装的 Codex 和 Claude Code，验证两者能显示经 MCP 返回的响应。
