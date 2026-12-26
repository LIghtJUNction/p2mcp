# p2mcp

<!-- readmeter:views -->
![README](https://github.com/LIghtJUNction/gh-readmeter/releases/download/portfolio-readmeters/repo-1484999208.gif)![README views (estimated)](https://img.shields.io/github/downloads/LIghtJUNction/gh-readmeter/portfolio-readmeters/repo-1484999208.gif.svg?label=README+%E6%9F%A5%E7%9C%8B%E6%AC%A1%E6%95%B0%EF%BC%88%E4%BC%B0%E7%AE%97%EF%BC%89&style=flat-square&labelColor=24292f&color=087f70&displayAssetName=false)
<!-- /readmeter:views -->

[English](README.md) · 简体中文

p2mcp 把外部 AI 和 Codex、Claude Code 等 harness 连起来。harness 将它视为模型 API，外部 AI 则通过 MCP 接收请求并返回模型响应。

```text
外部 AI  ↔  MCP  ↔  p2mcp  ↔  AI API  ↔  harness
```

## 安装

Linux 和 macOS 提供 x86_64、aarch64/Apple Silicon 二进制。Linux 使用静态 musl 构建。

```bash
curl -fsSL https://github.com/LIghtJUNction/p2mcp/releases/latest/download/install.sh | sh
```

默认安装到 `~/.local/bin`，同时安装配置示例和许可证。安装器校验发行包 SHA256、版本和二进制可执行性，再替换旧程序；重复安装保留现有配置和用户服务。它会提示 PATH 和服务启动命令。

固定版本或自定义目录：

```bash
curl -fsSL https://github.com/LIghtJUNction/p2mcp/releases/download/v0.1.9/install.sh |
  sh -s -- --version 0.1.9 --prefix "$HOME/.local"
```

Arch Linux 可通过 AUR 安装：

```bash
paru -S p2mcp
if [ ! -e ~/.config/p2mcp/p2mcp.toml ]; then
  install -Dm600 /usr/share/doc/p2mcp/p2mcp.example.toml ~/.config/p2mcp/p2mcp.toml
fi
systemctl --user enable --now p2mcp.service
```

一键脚本安装后，Linux 用户服务需要显式启动：

```bash
systemctl --user daemon-reload
systemctl --user enable --now p2mcp.service
```

保存配置后服务自动热重载。用 `journalctl --user -u p2mcp.service -f` 查看日志。需要令牌时，在配置目录的 `environment` 文件设置 `token_env` 引用的环境变量。

前台运行：

```bash
p2mcp
```

服务、`--stdio`、`wrap` 和 `config reset` 默认使用同一份用户配置：
`$XDG_CONFIG_HOME/p2mcp/p2mcp.toml`，未设置时为 `~/.config/p2mcp/p2mcp.toml`。
使用 `p2mcp --config /path/to/p2mcp.toml` 可显式选择其他文件。

从源码运行用 `cargo run --locked -- -c p2mcp.example.toml`，需要 Rust 1.99.1 或更新版本。分发或安装二进制时，一并提供 `contrib/codex/LICENSE` 和 `contrib/codex/NOTICE`；安装器和 AUR 包均包含这些文件。

## Magpie 插件

从 GitHub 安装 [p2mcp 插件](contrib/magpie)：

```bash
magpie plugin add github:LIghtJUNction/p2mcp#main
```

此命令跟随 `main` 上的当前插件。需要固定版本时，将 `main` 换成完整提交 SHA。更新这个插件时，重新运行带目标引用的 `magpie plugin add`；部分 Magpie 版本的 `plugin update` 即使带包名，也会更新所有插件。

使用 Git 附注标签时，Bun 可能记录标签对象的 SHA，而 Magpie 比较的是它指向的提交。如果成功更新后仍提示两个哈希不同，直接安装目标提交 SHA 或 `#main` 即可。例如，`v0.1.15` 的标签对象 `5160e80` 指向提交 `0df59c4`，两者对应同一个发布，无需清理包缓存。

1. 在 Magpie 的 **Providers → p2mcp** 选择「导入本机虚拟模型」。模型会出现在 Magpie 的模型选择器里。修改模型配置后，在提供商页面点击「获取模型」即可重新读取。
2. 在 **Usage → p2mcp** 卡片点击「打开配置文件」，用系统默认应用打开 TOML。此按钮需要支持插件卡片操作的 Magpie（如 v0.1.5840）。Linux 需要 `xdg-open`，macOS 使用 `open`。

Magpie 需要能运行 p2mcp 0.1.15 或更新版本。默认使用同一份用户配置。服务用了自定义配置时，在启动 Magpie 前设置 `P2MCP_CONFIG=/path/to/p2mcp.toml`。源码构建的二进制可以通过 `P2MCP_BIN` 指定。导入直接读取配置，发起请求时需要运行 p2mcp 并连接处理请求的 MCP 客户端。若模型监听器配置了 `token_env`，也要把相应变量传给 Magpie 进程。

## TOML 配置

[配置示例](p2mcp.example.toml) 默认共用本地端口 `7330`，按路径区分入口。

| 端口 | 用途 | URL |
| --- | --- | --- |
| 7330 | MCP Streamable HTTP | `http://127.0.0.1:7330/mcp` |
| 7330 | Codex | `http://127.0.0.1:7330/v1` |
| 7330 | Claude Code | `http://127.0.0.1:7330` |
| 7330 | Gemini 原生 API | `http://127.0.0.1:7330/v1beta` |

顶层 `models` 登记唯一的模型 ID。`[apis.NAME]` 选择协议、默认模型和可选的模型列表。同一个模型 ID 可以在不同协议上使用。默认使用协议原生路径 `/v1/responses`、`/v1/chat/completions`、`/v1/messages`。旧版 `[[models]]` 配置及其自定义前缀仍可读取。迁移时可在 API 上加 `compatibility_prefixes` 让旧地址继续接受请求，包装命令会使用原生路径。

顶层可以设置 `model_id`、`host` 和 `port`。每个字段单独继承，有局部值就使用局部值。

| 字段 | 从高到低的优先级 |
| --- | --- |
| MCP 地址和端口 | `[mcp]` → 顶层 `host` / `port` |
| API 地址和端口 | `[apis.NAME.listen]` 或 `[[models]]` → `[listen]` → 顶层 `host` / `port` |
| `[[models]]` 的 ID | 条目 `id` → 顶层 `model_id` |
| 包装命令默认模型 | `--model-id` → API 的 `default_model` 或旧格式的 `codex_model` / `claude_model` → 该 API 提供的顶层 `model_id` → API 的唯一模型 |

`host` 全部省略时使用 `127.0.0.1`，每个监听器都需要能解析出 `port`。声明空的 `[mcp]` 就能用顶层地址和端口启用 HTTP MCP。地址继承只涉及 `host` 和 `port`，认证仍由对应监听器的 `token_env` 控制。使用 `[apis.NAME]` 时，省略顶层 `models` 会用 `model_id` 作为唯一注册模型。

```toml
response_timeout_secs = 300
model_id = "p2mcp-codex"
host = "127.0.0.1"
port = 7330

[mcp]

[apis.responses]
protocol = "openai_responses"

[apis.messages]
protocol = "anthropic_messages"
```

示例里的 `p2mcp-codex` 是各协议共用的虚拟模型 ID，可以按需修改顶层 `model_id`。

运行 `p2mcp config reset` 会用当前二进制内置的完整示例覆盖 `$XDG_CONFIG_HOME/p2mcp/p2mcp.toml`（默认 `~/.config/p2mcp/p2mcp.toml`），也可以用 `p2mcp -c /path/to/p2mcp.toml config reset` 指定文件。目标不存在时会创建，内容相同时跳过写入。运行中的服务会按配置热重载机制应用新配置。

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

默认配置包含以下启动适配。命令参数和环境变量只用于被启动的 harness；原有的用户配置文件继续保留。

| Harness | 默认协议 | 启动命令 |
| --- | --- | --- |
| Codex | OpenAI Responses | `p2mcp wrap codex` |
| Claude Code | Anthropic Messages | `p2mcp wrap claude` |
| OpenCode 2.x | OpenAI Chat | `p2mcp wrap opencode` |
| pi | OpenAI Chat | `p2mcp wrap pi` |
| Aider | OpenAI Chat | `p2mcp wrap aider` |
| Qwen Code | OpenAI Chat | `p2mcp wrap qwen` |
| Goose | OpenAI Chat | `p2mcp wrap goose session` |
| Continue CLI | OpenAI Chat | `p2mcp wrap continue` |

OpenCode 使用独立 server，让本次 provider 配置直接生效。pi 通过附带的 provider 扩展接入，并传递真实会话 ID 和工作目录；扩展源码放在 p2mcp 缓存中，不写入 pi 的模型或认证配置。Continue 使用附带的配置模板，模型、地址和令牌从当前进程的环境变量读取；模板缓存不含真实令牌，原有 `~/.continue/config.yaml` 保留。各 harness 的程序需已安装并可从 PATH 找到，Continue 的可执行文件名为 `cn`。

Google GenerateContent 使用原生 `/v1beta/models/{model}:generateContent` 和 `:streamGenerateContent?alt=sse`。模型名称从 URL 读取，原始请求正文完整交给 MCP。模型目录、文本、工具调用、工具结果和流式回复均使用 Google 格式。SSE 保活使用空 `candidates` 数据帧，`:countTokens` 返回未实现错误。

Google 的终端客户端迁移到 Antigravity CLI（`agy`）。[迁移指南](https://antigravity.google/docs/cli/gcli-migration/)

包装命令按 `--api`、harness 的 `default_api`、全局 `default_api` 的顺序选择 API。模型默认取 API 的 `default_model`，也可以用 `--model-id` 指定。如果保存的默认模型已改名且该 API 只有一个模型，包装命令会提示并使用那个模型。

```bash
p2mcp wrap codex
p2mcp wrap codex --api responses exec "检查当前目录"
p2mcp wrap claude
p2mcp wrap codex import <旧会话-ID>
```

`import` 是示例 Codex 配置里的 `fork` 别名。Codex 会用旧会话的历史创建一个以 p2mcp 为 provider 的新会话；同一 provider 下继续使用 `resume`。

`p2mcp wrap codex` 启动前会把当前 Responses 入口登记到 Codex 的 `[model_providers.p2mcp]`，让 `codex resume` 能识别这类会话。配置位于 `$CODEX_HOME/config.toml`，默认使用 `~/.codex/config.toml`。入口和认证设置相同时，重复启动不会写入文件。需要认证的入口只保存令牌环境变量名，直接运行 `codex resume` 时也需要提供该环境变量。默认模型和其他 provider 由原配置保留。

如果已运行的 Codex daemon 仍报告找不到 provider，可在支持该选项的 Codex 版本使用 `codex resume <会话-ID> --no-daemon`，以便本次恢复读取磁盘上的配置。

新增 harness 时，在 `[harnesses.NAME]` 配置 `program`、可选 `default_api`，并在 `[harnesses.NAME.adapters.PROTOCOL]` 配置 `args`、`env`、`unset_env` 和可选 `cwd`。包装命令直接启动程序，附加用户传入的参数。配置的 `args` 中可放一个独立的 `{args}` 项，在指定位置插入原生命令参数；后面的默认选项会放在用户的 `--` 终止标记之前，保留其后的字面参数。占位符包括 `{base_url}`、`{origin}`、`{catalog_url}`、`{model_id}`。加 `.toml` 或 `.json` 后缀会分别输出带转义的 TOML 或 JSON 字符串。`{pi_extension}` 指向附带的 pi provider 扩展，`{continue_config}` 指向附带的 Continue 配置模板。`{api_token}` 只用于子进程环境变量。

默认读取 `~/.config/p2mcp/p2mcp.toml`，也支持 `XDG_CONFIG_HOME` 和 `p2mcp --config FILE wrap NAME`。完整的 Codex 启动参数、Claude 环境变量清理和模型目录配置见 [配置示例](p2mcp.example.toml)。

## 接入 SSMCP

### 使用 SSMCP 官方插件预设

如果发布端使用包含[插件管理器](https://github.com/LIghtJUNction/ssmcp/blob/main/docs/plugins.zh-CN.md)的 SSMCP 构建，官方 `p2mcp` 预设适用于已经单独运行、无需认证、监听 `http://127.0.0.1:7330/mcp` 的本地 MCP 服务。它在 SSMCP 主配置同级的 `.d` 目录中生成受管理片段，以全局挂载的方式发布 `/p2mcp`。

```bash
ssmcp plugin search p2mcp
ssmcp plugin inspect p2mcp
ssmcp plugin install p2mcp
ssmcp plugin enable p2mcp --yes
ssmcp shell 'ls /p2mcp'
```

发布进程使用显式配置文件时，以上 SSMCP 命令应使用相同的 `-F FILE` 前缀。预设不代替 p2mcp 或编码智能体的启动，不安装软件，不登录，也不增加中继权限。已有认证、非默认监听端口或仅向某个接收端发布的用户，继续使用下方按主机配置的安装器。不要同时安装已有的 `/p2mcp` 挂载和预设；插件管理器会拒绝冲突，保留原端口、token 环境变量引用及其他主机配置。迁移前先备份、审核现有配置，需要按主机和认证配置的继续使用原安装方式。

### 按主机安装（自定义端点与认证）

`install ssmcp` 将 p2mcp 的本地 HTTP MCP 入口登记为 SSMCP 资源，并挂到指定主机的 `/p2mcp`。命令读取 p2mcp 配置中的 `[mcp]` 地址和端口，合并 SSMCP 配置；服务启动、登录授权和进程管理继续由各自的命令或服务负责。

```bash
p2mcp -c ~/.config/p2mcp/p2mcp.toml install ssmcp \
  --host user@ssmcp.example.com
```

将示例中的 `user@ssmcp.example.com` 替换为正在发布的完整 SSMCP 目标。`--host` 对应配置中的 `[hosts."user@server"]`，需要与该发布进程的目标一致。向另一个接收端发布时，对那个 `user@server` 再运行一次安装命令；两个目标可以引用同一个本地资源。

SSMCP 配置默认使用 `$XDG_CONFIG_HOME/ssmcp/config.toml`，未设置绝对路径的 `XDG_CONFIG_HOME` 时使用 `~/.config/ssmcp/config.toml`。发布进程通过 `ssmcp -F FILE` 使用其他配置时，将同一文件传给 `--ssmcp-config`。

```bash
p2mcp -c /path/to/p2mcp.toml install ssmcp \
  --host user@ssmcp.example.com \
  --ssmcp-config /path/to/ssmcp/config.toml
```

例如，p2mcp 的 MCP 监听器为 `127.0.0.1:7330` 时，新安装会生成以下配置。已有文件中的其他资源、主机、挂载和注释保留。

```toml
[resources."/local/p2mcp"]
url = "http://127.0.0.1:7330/mcp"

[hosts."user@ssmcp.example.com".mounts]
"/p2mcp" = "resource:/local/p2mcp"
```

已有相同资源和有效挂载时，再次执行不改写文件。已有 `/local/p2mcp` 资源使用其他 URL 或传输方式，或 `/p2mcp` 已挂到其他目标时，命令会报告冲突并保留原文件。已经通过共享 `[mounts]` 挂载到相同资源的配置可以直接复用，避免重复登记同一路径。

如果 p2mcp 的 `[mcp]` 设置了 `token_env = "P2MCP_MCP_TOKEN"`，安装命令会在资源中保存同名的环境变量引用。SSMCP 从自己的进程环境或 `ssmcp.env` 读取这个变量，并在连接 p2mcp 时发送 Bearer 认证。

```toml
[resources."/local/p2mcp"]
url = "http://127.0.0.1:7330/mcp"
bearer_token_env_var = "P2MCP_MCP_TOKEN"

[hosts."user@ssmcp.example.com".mounts]
"/p2mcp" = "resource:/local/p2mcp"
```

运行 p2mcp 服务，并用 `ssmcp user@ssmcp.example.com` 发布后，SSMCP 直接转发到本地 `/mcp`。外部客户端可以连接 `https://ssmcp.example.com/mcp/p2mcp`；这个地址使用账号根入口对应的发布端。需要选择同一账号的特定设备时，使用 `https://ssmcp.example.com/mcp/_users/<owner>/DEVICE/p2mcp`。

通过 SSMCP 根目录的 `shell` 接入时，先选择挂载，再复用返回的 `context`：

```text
exec /p2mcp
resume CONTEXT call list_sessions {"workspace":"/absolute/workspace","active":true}
resume CONTEXT call receive {"request_id":"REQUEST_ID"}
```

把 `CONTEXT` 替换为 `exec` 返回的上下文，把 `REQUEST_ID` 替换为目标会话当前请求的 ID。随后仍通过 `resume CONTEXT call respond {...}` 回复；响应格式见下节。SSMCP 的 `context` 保存选中的挂载，p2mcp 的 `session_hash` 标识单次模型请求，两者用途不同。首次 `receive` 获取工具定义，后续沿用返回的 `cursor` 读取增量，工具定义有变化时会随增量返回。

同一账号连接多台设备时，按 [SSMCP 的设备接入说明](https://github.com/LIghtJUNction/ssmcp/blob/main/README.zh-CN.md)运行 `ls /_users` 找到设备，再用 `exec /_users/<owner>/DEVICE/p2mcp` 选择它；后续命令原样使用返回的 `DEVICE:context`。SSMCP 0.30.7 及后续版本支持 `publisher_name = "${HOSTNAME}"`，在发布进程启动时解析本机主机名。若希望设备路径不随主机名改变，可显式设置唯一的 `publisher_name`。设备列表与命名需要支持这些功能的 SSMCP 版本；`publisher_name` 从 0.12.18 开始支持。

前台和普通 `ssmcp --background` 发布端会重新读取配置中的挂载，连续两次轮询读到相同内容后应用。使用 systemd credentials 的 `--system-background` 发布端需要重启对应服务。连接目标、端口、CA、设备名或 `tunnel_connect` 有变化时也需要重启发布端。挂载没有出现时，先核对实际发布进程的配置路径、目标和版本，再检查日志中的 `reloaded mounts` 或 `reload rejected`；旧二进制不能读取新版本增加的配置字段。

重启 SSMCP 发布进程后，原来的 `context` 会失效。重新 `exec` 挂载，再用 `list_sessions` 按工作区或 `conversation_id` 找回仍在运行的 harness 请求。p2mcp 和 harness 由独立服务或终端运行时，可以保留它们的进程；p2mcp 的请求超时仍按其配置计时。

## MCP 工具

HTTP 和 stdio 提供同样的五个工具。MCP 的 `tools/list` 返回每个工具的说明和 JSON 输入结构。

| 工具 | 参数 | 返回 |
| --- | --- | --- |
| `list_models` | 无，传 `{}` 即可 | `models`，包含模型 ID、配置状态、协议、缓冲数和活跃请求数 |
| `list_sessions` | 下表的五个筛选字段，均可省略 | `sessions`，包含请求 ID、协议、流式状态、接收时间及会话与工作区信息 |
| `receive` | 请求定位参数或 `conversation_id`，可加 `cursor` 和 `include_tools` | `requests` 中的完整或增量请求、`view`、`cursor` 和 `session_hash` |
| `inspect_request` | 固定请求定位参数，可加 `path`、`offset` 和 `limit` | 分页 JSON 文本、`next_offset`、`total_bytes` 和 `session_hash`，保留未读缓冲 |
| `respond` | 请求定位参数，再选一种响应形式 | 将响应交给活跃请求，返回 `delivered: true` 和 `session_hash` |

| 工具 | 参数 | 类型 | 用途 |
| --- | --- | --- | --- |
| `list_sessions` | `model_id` | 字符串 | 按模型 ID 筛选 |
| `list_sessions` | `conversation_id` | 字符串 | 按 harness 会话 ID 筛选 |
| `list_sessions` | `workspace` | 字符串 | 精确匹配工作目录或工作区根目录 |
| `list_sessions` | `active` | 布尔值 | `true` 选仍在等回复的请求，`false` 选已结束但仍有缓冲的请求 |
| `list_sessions` | `buffered` | 布尔值 | `true` 选未读缓冲，`false` 选已读取且仍活跃的请求 |
| `receive`、`inspect_request`、`respond` | `request_id` | UUID 字符串 | `list_sessions` 返回的单次请求 ID |
| `receive`、`inspect_request`、`respond` | `session_id` | UUID 字符串 | `request_id` 的兼容名称 |
| `receive`、`inspect_request`、`respond` | `session_hash` | 字符串 | 此前返回的 11 字符请求短哈希 |
| `receive`、`inspect_request`、`respond` | `model_id` | 字符串 | 可与 UUID 一起传入，用来核对请求所属的模型 |
| `inspect_request` | `path` | 字符串 | 原生请求内的 JSON Pointer，默认 `""` 选择整个正文 |
| `inspect_request` | `offset` | 整数 | 选中值的紧凑 JSON 文本中的 UTF-8 字节偏移，默认 `0` |
| `inspect_request` | `limit` | 整数 | 每页文本字节上限，默认 `16384`，范围为 `1` 至 `65536` |
| `receive` | `conversation_id` | 字符串 | 精确选择该会话唯一的活跃请求；可与 `model_id` 筛选或请求 UUID 断言组合，不与 `session_hash` 混用 |
| `receive` | `cursor` | 字符串 | 可选，沿用前一次响应返回的 cursor 请求增量 |
| `receive` | `wait_ms` | 整数 | 等待指定会话出现活跃请求，最多 20,000 毫秒 |
| `receive` | `include_tools` | 布尔值 | 可选，`true` 强制返回工具定义，`false` 省略，缺省跟随 cursor 去重 |
| `respond` | `text` | 字符串 | 助手文本，由服务按请求的协议和流式模式编码 |
| `respond` | `tool_calls` | 对象数组 | 工具调用，包含非空 `id`、`name`；默认函数调用传对象 `arguments`。OpenAI Responses 还支持 `namespace`，以及 `type: "custom"` 配合原始字符串 `input`。调用 ID 必须唯一 |
| `respond` | `response_json` | 对象 | 非流式请求的原生完整 JSON 响应 |
| `respond` | `response_sse` | 字符串 | 流式请求的原生完整 SSE 帧。包含协议的终止事件，每帧以空行结束 |

按单次请求定位时，`receive` 和 `respond` 在 `request_id`、`session_id`、`session_hash` 中选一个。使用短哈希时省略 `model_id` 和 `conversation_id`。`receive` 也可以只传 `conversation_id`，选择该会话唯一的活跃请求；`respond` 仍要求单次请求的 UUID 或短哈希。`respond` 选择快捷文本、快捷工具调用或一种完整原生响应。Anthropic Messages 和 OpenAI Responses 的 `text` 可以和 `tool_calls` 一起发送；前者生成工具调用前的 `text` block，后者生成 `commentary`。完整的 `response_json`、`response_sse` 各自独立使用。

### 分页检查大请求

`inspect_request` 可以按路径读取活跃请求，同时保留未读状态。先从 `list_sessions` 取得 `request_id`，再用 JSON Pointer 选择 `/input`、`/messages` 或 `/tools/0` 等路径。省略路径或传空字符串会选择整个原生请求正文。

```json
{"request_id":"REQUEST_ID","path":"/input","limit":16384}
```

每页包含 `text`、`offset`、`next_offset`、`total_bytes`、请求标识和可复用的 `session_hash`。后续页沿用同一个请求和路径，将 `next_offset` 作为 `offset`，直到它为 `null`；拼接各页文本后再解析 JSON。默认每页最多 16 KiB 的 UTF-8 文本，最大 64 KiB；外层响应还包含元数据和 JSON 转义。

偏移必须位于 UTF-8 字符边界。路径不存在、偏移超出文本或限额容不下下一个字符时会报错；偏移等于 `total_bytes` 时返回空的最后一页。检查结果使用 `view: "partial"` 和 `cursor: null`，保留未读缓冲，随后仍可 `receive` 或 `respond`。已结束的未读请求仍通过 `receive` 获取。

回复前应读完当前任务需要的指令和对话上下文。工具位于命名空间内时，按具体路径读取定义，沿用其中的工具名称和命名空间。

### 沿用同一会话读取下一轮

首次用 `list_sessions` 确认目标 harness 的 `conversation_id` 后，可在每轮直接调用 `receive`，省去再次列出请求的步骤。保留上下文时传入上轮返回的 `cursor`；已知工具定义时可加 `include_tools: false`。例如，通过支持绝对挂载调用的 SSMCP 读取：

```text
call /p2mcp receive {"conversation_id":"CONVERSATION_ID","cursor":"PREVIOUS_CURSOR","include_tools":false}
```

`conversation_id` 精确匹配稳定会话标识，只自动选择仍在等回复的请求，并允许重读已经读取的活跃请求。没有活跃请求时返回错误，不会读取旧的已结束缓冲；多个活跃请求匹配时也返回错误，可加 `model_id` 缩小范围，或用 `list_sessions` 确认具体 `request_id`。同一模型在同一会话内有多个活跃请求时必须提供请求 UUID。

同时提供 `conversation_id`、`model_id` 和请求 UUID 时，所有条件必须匹配，错误的断言不会消费请求。明确指定 UUID 仍可读取已结束的未读缓冲。收到请求后，用本次返回的 `request_id` 或 `session_hash` 回复；`respond` 不接受 `conversation_id`。

例如，Claude Code 的 Bash 调用可以直接发送下面的参数。工具名和参数来自当前 harness 提供的定义，调用方为每次调用提供新的独立 ID；p2mcp 保留传入的调用 ID，生成对应的 JSON 或 SSE 及结束事件。

```json
{"session_hash":"QkUjpfUTjLg","tool_calls":[{"id":"call_0f58f5945b844b6c9bffb4ce2aaf41c5","name":"Bash","arguments":{"command":"printf P2MCP_OK","description":"Check the bridge"}}]}
```

### 控制 Codex 的工具循环

先用完整工作目录筛选活跃请求，再调用 `receive` 并保留工具定义。Codex 的 `tools` 可以同时包含顶层函数、命名空间和自定义工具。调用命名空间内的工具时，将外层 `name` 放入 `namespace`，内层工具名放入 `name`；按原值传递两个字段。

快捷 `tool_calls` 支持以下形式：

| 类型 | 字段 | 编码 |
| --- | --- | --- |
| 函数 | `id`、`name`、`arguments`；`type` 可省略或为 `"function"` | `function_call`，参数编码为 JSON 字符串 |
| 自定义工具 | `id`、`name`、`type: "custom"`、`input` | `custom_tool_call`，`input` 保留换行、引号和 Unicode 原文 |
| 命名空间 | 在上述调用中增加 `namespace` | 保留原生命名空间字段 |

函数调用使用 `arguments`，自定义工具使用 `input`，两者互斥。命名空间和自定义工具用于 OpenAI Responses；其他协议遇到这些扩展会返回明确错误，并保留活跃请求供修正。文本与工具混合响应同时支持 Anthropic Messages 和 OpenAI Responses。

例如，在一次回复中说明进度并让 Codex 运行它当前提供的 `exec_command`：

```json
{
  "session_hash": "QkUjpfUTjLg",
  "text": "先检查当前工作目录。",
  "tool_calls": [
    {
      "id": "call_pwd",
      "name": "exec_command",
      "arguments": {"cmd": "pwd"}
    }
  ]
}
```

命名空间工具项可以写为 `{"id":"call_inspect","namespace":"mcp__example","name":"inspect","arguments":{"path":"."}}`。`mcp__example` 和 `inspect` 是示例名，实际值取自本次 `receive` 返回的定义。对于 Codex 提供的 `apply_patch` 自定义工具，直接发送补丁文本：

```json
{
  "session_hash": "QkUjpfUTjLg",
  "tool_calls": [
    {
      "id": "call_patch",
      "type": "custom",
      "name": "apply_patch",
      "input": "*** Begin Patch\n*** Add File: note.txt\n+hello\n*** End Patch\n"
    }
  ]
}
```

Codex 执行后会发出下一次模型请求。再次筛选同一会话的活跃请求，调用 `receive`，按 `call_id` 检查历史中的 `function_call_output` 或 `custom_tool_call_output`；根据真实结果继续调用工具，完成后发送仅含 `text` 的回复。每轮使用新请求返回的 `request_id` 或 `session_hash`。工具权限和审批仍由原 Codex 会话处理。

这些字段对齐 [Codex 0.174.0 的原生响应类型](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/protocol/src/models.rs)与[工具声明](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/tools/src/responses_api.rs)。快捷回复自动生成 JSON 或带完整终止事件的 SSE；需要其他原生事件时仍可使用 `response_sse`。

### 控制 Claude Code 的工具循环

`p2mcp wrap claude` 使用 Anthropic Messages 原生接口。会话标识优先采用显式请求头；也兼容实测 Claude Code 2.1.334 的 `metadata.user_id` JSON 封装，只提取有效的 `session_id` UUID，不将普通 user/account 标识当作会话。缺少可靠会话标识时仍返回完整视图，不创建 cursor。首次 `receive` 保留工具定义和 `cursor`；工具名称、参数及权限以当前 Claude Code 请求为准。

为 Claude Code 的每个工具调用独立生成 UUID ID，并在整个会话中保持唯一，例如 `call_p2mcp_` 加上新生成的 `uuid.uuid4().hex`。不要在先前的 ID 后追加后缀来派生新 ID。下面的 ID 仅作示例，实际调用时应重新生成。一次 `respond` 可以先提供进度文本，再给出多个互相独立的工具调用：

```json
{
  "session_hash": "QkUjpfUTjLg",
  "text": "先检查当前目录和仓库状态。",
  "tool_calls": [
    {"id":"call_p2mcp_9e26850020fb40899a21fbee64789900","name":"Bash","arguments":{"command":"pwd","description":"Read the working directory"}},
    {"id":"call_p2mcp_a3cd6bdff149405892cb4d2d7c4f0afc","name":"Bash","arguments":{"command":"git status --short","description":"Read repository status"}}
  ]
}
```

p2mcp 保留每个调用的 `id`、`name` 和对象参数，生成按顺序排列的 `text`/`tool_use` 内容，并以 `stop_reason: "tool_use"` 交回工具执行。流式回复包含完整的 `message_start`、内容块事件、`input_json_delta`、`message_delta` 和 `message_stop`。这些字段遵循 [Anthropic 工具循环](https://platform.claude.com/docs/en/agents-and-tools/tool-use/how-tool-use-works)和[流式协议](https://platform.claude.com/docs/en/build-with-claude/streaming)。

Claude Code 执行后，再次读取同一会话的新请求，用 `tool_use_id` 逐项核对用户消息中的 `tool_result`，包括 `is_error`。每轮使用新的请求标识，沿用 `cursor` 省略未变的历史、系统提示和工具定义；完整重读仍可省略 `cursor` 并传 `include_tools: true`。任务完成后发送仅含 `text` 的回复，结束原生一轮。快捷回复不生成计费统计，Anthropic 必需的 usage 字段保持零值；要携带真实 usage 或其他原生块，可使用完整原生响应。

只验证 Claude Code 的实际工具闭环：

```sh
python3 tests/harnesses.py target/debug/p2mcp --harnesses claude
```

若命令管理器的 shim 在临时 XDG 目录中尝试重新安装程序，先在原环境中定位已经安装的 Claude 可执行文件，再给测试增加 `--claude-bin /absolute/path/to/claude`。此选项只修改临时测试配置中的 `program`，版本检查和实际启动使用同一文件。

该测试通过已安装的 Claude CLI 运行两个独立 Bash 命令，检查进度文本、工具结果 ID、partial stream 事件、cursor 增量体积和退出码；所有回复由本地 MCP 测试端提供。CLI 使用临时配置，测试同时检查配置文件没有被包装器改写。

默认 `--claude-tool-mode parallel` 在同一原生回复中发出两个工具，严格要求下一次 API 请求包含两个成功结果。串行模式将两个工具分成两次完整的原生往返：

```sh
python3 tests/harnesses.py target/debug/p2mcp --harnesses claude --claude-tool-mode serial
```

Claude Code 2.1.334 已通过这两种实际 CLI 测试：并行模式在一轮中完成两个 Bash 工具，串行模式在两轮中完成同样的两个工具；每次都检查原生 API 的匹配结果、`is_error`、进度文本和流事件，最终回复显示且进程退出码为 0。并行模式观察到 18 个 partial events，串行模式为 24 个。使用独立 UUID ID 的一次测试中，完整与增量 `receive` 的 JSON UTF-8 字节数如下；这些数值描述该请求的传输体积，不是模型 token、耗时或计费统计。

| 测试模式 | `history_offset` | 完整 `receive` 字节数 | 增量 `receive` 字节数 |
| --- | ---: | ---: | ---: |
| 并行，两工具一轮 | 2 | 15,502 | 2,229 |
| 串行，第一轮 | 2 | 15,087 | 1,814 |
| 串行，第二轮 | 4 | 15,650 | 1,822 |

工具 ID 的独立性是这次客户端测试中的兼容性边界。此前将第二个 ID 写成第一个 ID 加 `_2` 时，两个 Bash 都实际完成，但 Claude Code 2.1.334 在下一次 API 请求中把第二个结果换成 `[Tool result missing due to internal error]`，并行和串行都出现过；只将第二个 ID 改为独立、等长的 UUID 后，两种模式均通过。p2mcp 保留调用方提供的完整 ID，不做改写；测试也始终要求真实 API 工具反馈成功。

排查客户端聚合问题时可加 `--claude-debug-log`，日志只写入临时隔离目录，失败时仅打印固定诊断标签、消息角色及测试工具 ID，不输出原始调试日志。

`request_id` 标识单次模型请求，`session_id` 是兼容名称。按单次请求调用 `receive` 或 `respond` 时，传入 `list_sessions` 枚举出的请求 ID；沿用已确认的稳定会话时，`receive` 也可直接使用 `conversation_id`。

```json
{"request_id":"89b13d6e-a71f-4e58-a1ba-bda7268d35de"}
```

成功后返回 11 字符的 `session_hash`。同一个请求的后续调用只需传短哈希和工具需要的其他参数，例如给 `respond` 传 `{"session_hash":"QkUjpfUTjLg","text":"收到"}`。请求结束且缓冲已取走后，短哈希失效。超时、断开或已回复的请求不能再次回复。

首次接收请求时保留默认的完整输出。如果调用方已经掌握当前工具定义，可给后续 `receive` 传入 `"include_tools": false`，只省略原生请求的 `tools` 字段，完整保留输入历史和其他字段。此时每条请求外层增加 `tools_count`，表示原生工具数组项数；命名空间按一项计数。请求活跃期间可以重新完整读取。更换插件、MCP 配置或恢复到新会话时应重新完整接收；工具数量相同也可能包含不同定义。

`include_tools` 省略时跟随 cursor 自动去重，设为 `true` 时强制返回工具定义，设为 `false` 时省略工具定义并从新 cursor 的已知字段中移除。没有可识别的会话 ID 时始终返回完整视图，`cursor` 为 `null`。

如果调用方保留了上一轮完整上下文，可在下次 `receive` 传回返回的 `cursor`。p2mcp 校验会话、协议及整段历史前缀后，返回 `view: "delta"`、`history_offset` 和新增消息。只有 `omitted_fields` 列出的字段沿用旧值；其他字段以本次请求为准。工具或指令发生变化时会重新发送；历史被压缩、改写、换会话或 cursor 无效时回退到 `view: "full"` 并给出 `reset_reason`。调用方自身丢失上下文后应省略 cursor，重新读取完整请求。活跃期间也可用同一 `session_hash`、省略 cursor 并传 `include_tools: true` 补读完整工具定义。

Anthropic 历史指纹只忽略 `messages[].content[]` 内容块自身的 `cache_control` 缓存提示，因此 Claude Code 将缓存断点移至新消息时仍可继续增量读取。文本、工具 ID、参数、结果和错误状态仍参与校验，工具参数及嵌套数据内的同名字段也保留。完整读取返回原始请求；需要当前缓存断点的精确位置时，应省略 `cursor` 重读。缓存提示用途见 [Anthropic prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)。

`conversation_id` 用来关联同一会话的多次请求。p2mcp 优先读取 `X-P2MCP-Conversation-Id`，然后读取 Codex 的 `thread-id`、`session-id`，并兼容旧的 `session_id` 和 Claude Code 会话头。缺少有效请求头时，再读取 `client_metadata` 中的 `thread_id`、`session_id` 或字符串化的 `x-codex-turn-metadata`。无效或超过 256 字节的标识会被跳过。同一会话的不同模型请求仍有独立的 `request_id`。

原生 Responses SSE 的完成事件需要包含字符串 `response.id`。格式错误的回复会返回 MCP 错误并保留活跃请求，调用方可修正后再次回复。等待超时会向 Codex 返回包含具体原因的 `response.failed` 事件。

流式 Responses 在断线或超时后 60 秒内收到完全相同的重试时，会用原请求 ID 和短哈希重新接续。接手方可用 `receive` 的 `conversation_id` 和 `wait_ms` 等待重试或下一轮。经 SSMCP 接入时使用设备路径 `/_users/<owner>/DEVICE/p2mcp`，让重连回到同一个队列。活跃请求仍需要接手方回复。

缓冲区在进程内维护。harness 断开或超时后，未取走的请求仍可由 `receive` 读到，并标记 `active: false`。超时由 `response_timeout_secs` 控制，默认 300 秒。每个模型最多积压 64 条请求，未完成请求与未读缓冲共享 16 MiB 原始正文预算，最多 32 个请求同时等待。单个请求体上限为 4 MiB。新请求需要空间时，按入队顺序移除最早的已结束缓冲，直到有足够空间。活跃请求触及限制而无法腾出足够空间时，新请求收到 HTTP 429。读取活跃请求后仍保留其正文，方便重读，因此单纯读取不会提前释放这部分预算。

## 多项目和多会话

`list_sessions` 为每个待处理请求返回工作目录、工作区根目录和用户文本摘录，便于从同一模型的多个会话中找到当前项目。`request_id` 仍标识单次模型请求，`conversation_id` 用来关联同一 harness 会话的多轮请求。

| 字段 | 含义 |
| --- | --- |
| `cwd` | 请求提供的当前工作目录；缺少有效信息时为 `null` |
| `cwd_source` | 工作目录来源：`header`、`client_metadata`、`codex_turn_metadata` 或 `environment_context` |
| `workspace_roots` | 排序、去重后的工作区根目录路径，最多列出 32 项 |
| `preview` | 最近用户文本的简短摘录，折叠空白并限制长度；跳过工具结果、图片和环境说明 |
| `active` | 原请求仍在等待回复 |
| `buffered` | 原请求正文仍在未读队列中 |

工作目录优先读取 `X-P2MCP-Cwd` 请求头，再读取 `client_metadata.cwd`、Codex turn metadata 的 `cwd`，最后读取独立环境块中的 `<cwd>`。Codex 的 `client_metadata.x-codex-turn-metadata` 可以是 JSON 字符串；其中 `workspaces` 的键会成为工作区根目录，值中的仓库地址和提交信息不会加入会话列表。多个根目录分别列出，不会选取第一项充当工作目录。

`workspace` 按完整路径精确匹配 `cwd` 或任意一个 `workspace_roots` 条目。下面的调用只列出 p2mcp 项目仍在等待回复的请求。

```json
{"workspace":"/work/p2mcp","active":true}
```

筛选条件可以组合使用。`model_id`、`conversation_id`、`workspace`、`active` 和 `buffered` 都必须同时匹配；没有匹配项时返回空列表。使用完整路径可区分不同位置的同名目录，例如 `/work/customer-a/app` 与 `/work/customer-b/app`。

读取一个活跃请求后，它会变为 `active: true, buffered: false`，可以继续用该请求的 `session_hash` 重读或回复。断开、超时或已回复的未读请求则可能为 `active: false, buffered: true`，适合用来检查遗留缓冲。列表里的目录和摘录用于识别请求；`receive` 和 `respond` 始终使用明确的 `request_id` 或 `session_hash`。

跨轮次使用 `cursor` 时，p2mcp 同时校验模型、协议、会话和项目上下文。同一项目、同一会话的历史前缀保持不变时，可以继续接收增量；模型、工作目录、工作区根目录或会话改变时，会重新返回完整视图。缺少会话标识时保持完整视图，`cursor` 为 `null`。调用方应分别保留各个会话的上下文和 cursor，自身上下文丢失后省略 cursor 重新接收。

## 本地验证

```bash
cargo build --locked
P2MCP_TEST_BIN="$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/debug/p2mcp"
cargo test --locked
python tests/smoke.py "$P2MCP_TEST_BIN"
python tests/gemini.py "$P2MCP_TEST_BIN"
python tests/profiles.py "$P2MCP_TEST_BIN"
python tests/install.py "$P2MCP_TEST_BIN"
```

`tests/smoke.py` 覆盖 OpenAI Responses、OpenAI Chat、Anthropic Messages、HTTP 和 stdio、会话与项目筛选、跨项目 cursor 隔离、增量与完整重读、并行工具调用、大参数及转义文本、错误回复修正、超时和配置热重载。它会打印重复上下文样例的 UTF-8 正文字节数和增量响应字节数；该数值用于比较传输体积。

`tests/gemini.py` 检查 Google 原生模型目录、认证、文本和并行工具、JSON/SSE 回复修正、保活帧及超时。`tests/profiles.py` 检查八个启动配置的参数、环境变量、JSON 转义、`--` 后的字面参数和 pi 扩展缓存，无需安装对应 CLI。`tests/install.py` 使用真实命令检查配置重置、首次安装、重复执行后的内容和修改时间、冲突与无效配置。`cargo test --locked` 进一步检查请求重读、正文预算、项目元数据提取和安装文件的权限、符号链接等边界。

安装对应 harness 后，可运行原生工具闭环测试：

```bash
python tests/harnesses.py "$P2MCP_TEST_BIN" --harnesses \
  codex claude opencode pi pi:responses pi:messages qwen goose continue aider
```

测试使用独立服务、临时配置和本地 MCP 确定性回复。Codex、Claude Code、OpenCode、Pi、Qwen Code、Goose、Continue 会实际执行工具、回传结果、显示最终文本并正常退出。Pi 分别检查 Chat、Responses 和 Anthropic。Aider 使用原生文本编辑格式修改临时文件，再通过下一轮请求读回文件内容。测试不会调用真实上游模型。

[0.1.9 实测记录](docs/validation-0.1.9.json) 保存了 Linux x86_64 上九种 harness、十一条协议用例的版本和结果。每项输出实际 CLI 版本、协议、工具执行或文件编辑结果和退出码；缺少 CLI 或任一闭环失败时，测试返回非零。可用 `--harnesses` 只检查本次改动影响的程序。如果通过 mise 等工具管理器安装，先让对应版本就绪，并使用能在临时配置目录下正常启动的可执行路径。

分发与安装验收：

```bash
python tests/distribution.py
python tests/distribution.py --release-archive /path/to/p2mcp-x86_64-unknown-linux-musl.tar.gz
```

第一条使用离线制品检查四个平台映射、重复安装、配置保留、校验失败和 AUR 元数据；第二条安装真实发行包并运行其中的二进制。

`python tests/interactive.py PATH_TO_P2MCP` 使用临时配置和本地测试插件，启动 Claude Code 原生交互终端，验证插件斜杠命令、ToolSearch、MCP 工具、`/compact` 后继续调用 Bash，以及模型、插件和 MCP 菜单。测试结束会清理临时实例和配置。

`python tests/compaction.py PATH_TO_P2MCP` 启动独立的 Codex 会话，用较低的测试阈值和大量真实命令输出触发自动压缩，验证同一轮任务携带摘要继续执行，保留原始任务并移除大段旧输出。

## 发布与 AUR

[Release 工作流](.github/workflows/release.yml) 在推送 `v*` 标签时启动，也可以手动选择已有标签。普通源码推送不触发发布。标签必须与 `Cargo.toml` 的版本一致；提交前完成上面的本地验证。

工作流在 Linux x86_64、Linux aarch64、macOS Intel 和 macOS Apple Silicon 原生 runner 上构建，逐个平台安装并运行生成的发行包。四个目标全部通过后，才发布包含二进制包、安装脚本和 `SHA256SUMS` 的 GitHub Release。上传阶段使用 draft，上传完整后公开；已经公开的版本不覆盖制品。

AUR 自动更新需要仓库 secrets `AUR_SSH_PRIVATE_KEY` 和 `AUR_KNOWN_HOSTS`。配置后，发布成功会同步 `p2mcp` 包的版本、源码 SHA256、PKGBUILD 和 .SRCINFO。未配置时，工作流给出手动更新命令：

```bash
python3 scripts/release.py aur \
  --version 0.1.9 \
  --checkout /path/to/p2mcp-aur
```

更新脚本要求已有、干净的 AUR checkout，验证仓库地址和下载源码内的版本，再生成包信息。检查差异后，在这个 AUR 仓库提交并推送。已有标签源码包可通过 `--source-archive FILE` 复用，避免重复下载。
