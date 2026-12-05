# Changelog

## 0.1.9

- Add Continue CLI to the configurable `p2mcp wrap` launchers. Its cached provider template reads the model, API URL and token from process-local environment variables.
- Exercise nine native harnesses through the shipped wrapper profiles: Codex, Claude Code, OpenCode, Pi, Gemini CLI, Aider, Qwen Code, Goose and Continue. Cover Pi's Chat, Responses and Anthropic adapters, native tool-result round trips and Aider file editing.
- Publish native Linux x86_64/aarch64 musl and macOS Intel/Apple Silicon release archives, checksums and an installation script from version tags.
- Add an installer that verifies the archive and binary version before replacing the executable, while preserving existing user configuration and services.
- Add validated AUR templates and a source-checksum update command, with an optional release workflow step for AUR publishing.
- Keep routine verification local, including protocol, wrapper, SSMCP configuration and distribution checks.
