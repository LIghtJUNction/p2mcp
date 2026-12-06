# Changelog

## 0.1.16

- Reattach identical streaming Responses retries to the same request ID and session hash after a disconnect or timeout.
- Let MCP controllers wait for an active request in a known conversation with `receive.wait_ms`.

## 0.1.15

- Add the Magpie plugin to import local p2mcp virtual models and open their TOML configuration.
- Add `p2mcp config models` to list configured routes for integrations.

## 0.1.14

- Use generic SSMCP accounts and paths in documentation and tests.

## 0.1.13

- Remove the bundled Gemini CLI launcher. The native Google GenerateContent API remains available.

## 0.1.12

- Use the shared virtual model `p2mcp-codex` across the bundled configuration without per-API model lists or defaults.
- Add `p2mcp config reset` to replace a configuration file with the example embedded in the installed binary.

## 0.1.11

- Add global `model_id`, `host`, and `port` defaults with field-by-field listener and model overrides.
- Document every MCP tool and its arguments in the README.
- Keep accepting new requests when ended, unread requests fill the inbox. Reclaim the oldest inactive entries as needed and retain active requests.

## 0.1.10

- Register the p2mcp model provider in Codex before launching a wrapped session so Codex can resume it later. Keep existing user settings and skip writes when the provider is already up to date.
- Use `CODEX_HOME` when set and persist only the token environment variable name for authenticated endpoints.

## 0.1.9

- Add Continue CLI to the configurable `p2mcp wrap` launchers. Its cached provider template reads the model, API URL and token from process-local environment variables.
- Exercise nine native harnesses through the shipped wrapper profiles: Codex, Claude Code, OpenCode, Pi, Gemini CLI, Aider, Qwen Code, Goose and Continue. Cover Pi's Chat, Responses and Anthropic adapters, native tool-result round trips and Aider file editing.
- Publish native Linux x86_64/aarch64 musl and macOS Intel/Apple Silicon release archives, checksums and an installation script from version tags.
- Add an installer that verifies the archive and binary version before replacing the executable, while preserving existing user configuration and services.
- Add validated AUR templates and a source-checksum update command, with an optional release workflow step for AUR publishing.
- Keep routine verification local, including protocol, wrapper, SSMCP configuration and distribution checks.
