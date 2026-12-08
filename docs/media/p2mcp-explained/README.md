# p2mcp：一次请求，完整往返

> **反面教材（已撤回，禁止作为宣传或正向参考发布）**
>
> 用户评价（2026-12-09）：配音垃圾，效果一般，比PPT稍微好点缺少表达张力，记录到反向例子去，这个不发布了。
>
> 现有成片、预览及制作源码仅供复盘；完整播放与听审未完成，技术校验通过不等于艺术质量合格。

113 秒中文原理解析，1920 × 1080，30 fps。视频沿一条模型请求的往返，解释 Codex、p2mcp 和外部 AI 的分工。

蓝色表示请求和工具结果，橙色表示回答及工具调用。`R1`、`R2`、`R3` 与 `/work/project` 都是示意值。画面为依据实现绘制的机制图；命令示例采用 `exec_command` 和 `pwd`。

## 解释内容与依据

源码依据固定到 [517fffc35ddb7fa96aa27d551f545288894433ef](https://github.com/LIghtJUNction/p2mcp/tree/517fffc35ddb7fa96aa27d551f545288894433ef)。

| 时间 | 画面解释 | 源码依据 |
| --- | --- | --- |
| 00:00–00:23 | Codex 提供上下文并执行工具，外部 AI 读取请求并作答 | [README：原理与 MCP 工具](../../../README.zh-CN.md) |
| 00:23–00:35 | `p2mcp wrap codex` 选择协议适配器，配置模型入口并启动 Codex | [src/wrap.rs](../../../src/wrap.rs) |
| 00:35–00:48 | Responses 请求中的 `instructions`、`input`、`tools` 进入请求队列，经 `receive` 读取 | [src/bridge.rs](../../../src/bridge.rs)、[src/mcp.rs](../../../src/mcp.rs) |
| 00:48–01:01 | `respond` 提交文本或工具调用，由 p2mcp 编码为原生模型响应 | [src/mcp.rs](../../../src/mcp.rs)、[src/http.rs](../../../src/http.rs) |
| 01:01–01:14 | Codex 执行工具，结果进入下一次模型请求 | [README：MCP 工具与完整循环](../../../README.zh-CN.md) |
| 01:14–01:29 | 单次请求使用 `request_id`，多次请求由 `conversation_id` 关联；保留前文并用 `cursor` 增量读取 | [README：会话和增量上下文](../../../README.zh-CN.md) |
| 01:29–01:42 | SSMCP 可选发布 MCP 入口；实际执行权限取决于 harness 启动配置 | [示例配置](../../../p2mcp.example.toml)、[SSMCP 接入](../../../README.zh-CN.md) |
| 01:42–01:53 | 完整请求与回答闭环 | 上述机制汇总 |

## 制作

本片通过 [motion-skills](https://github.com/LIghtJUNction/motion-skills) 的导演流程制作。使用语义关系构图、请求身份保持、因果动作和声音事件对齐，画面与分镜为 p2mcp 单独编写。`timeline.json` 是图形、字幕及声音共用的时钟；`plan.json` 用于导出检查。

`scene.mjs` 绘制各段画面及 README 预览。`render.mjs` 通过 Canvas 和 FFmpeg 输出 H.264。`audio/render_narration.py` 使用公开预设普通话音色 `zh-CN-YunxiNeural`，语速 `+4%`；`audio/refine_captions.py` 把语义短句映射到语音引擎实际返回的词边界。`assemble.py` 生成时间线、字幕、独立语音与少量合成动作音。

标题使用 Space Grotesk，中文使用 Noto Sans CJK SC，代码使用 DejaVu Sans Mono。Space Grotesk 按 SIL Open Font License 使用，许可证位于 `fonts/SpaceGrotesk-LICENSE.txt`。字体和渲染媒体通过忽略规则留在生成目录。

## 重新渲染

需要 Node.js 20+、Python 3.11+、FFmpeg，以及 Linux 系统字体 `fonts-noto-cjk`、`fonts-dejavu-core`。语音生成需要访问所选 TTS 服务。重新生成的语音可能改变时长，应重新运行组装及检查。

```bash
npm install
python3 -m pip install -r requirements.txt
python3 prepare_fonts.py
python3 audio/render_narration.py
python3 audio/refine_captions.py
python3 assemble.py
ffmpeg -y -i out/mix-raw.wav -af loudnorm=I=-18:TP=-1.5:LRA=7 -ar 48000 out/narration-mix.wav
npm run render
npm run teaser
ffmpeg -y -i out/teaser.mp4 -filter_complex 'fps=20,scale=1000:-1:flags=lanczos,split[v][p];[p]palettegen=max_colors=160:stats_mode=diff[pal];[v][pal]paletteuse=dither=bayer:bayer_scale=3:diff_mode=rectangle' -loop 0 out/p2mcp-roundtrip-preview.gif
```

`out/` 中已有的原始成片、预览与字幕仅在开发机本地保留为反面教材，不进入 Git，不再对外发布。原媒体 Release 已撤下；任何替代作品必须重新创作并完成完整播放与听审。软件发行不受影响。
