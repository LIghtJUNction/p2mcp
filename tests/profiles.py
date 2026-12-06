#!/usr/bin/env python3
"""Check every bundled launcher without invoking a model or changing user config."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib


def main(binary, example):
    original = example.read_text()
    profiles = tomllib.loads(original)
    names = ("codex", "claude", "opencode", "pi", "gemini", "aider", "qwen", "goose", "continue")
    assert set(names) <= profiles["harnesses"].keys()
    probe = (
        "import json,os,sys; "
        "print(json.dumps({'args':sys.argv[1:], 'env':{k:os.getenv(k) "
        "for k in json.loads(os.environ['P2MCP_PROBE_KEYS'])}}))"
    )
    with tempfile.TemporaryDirectory(prefix="p2mcp-profiles-") as directory:
        root = Path(directory)
        config = root / "p2mcp.toml"
        codex_config = root / "codex/config.toml"
        codex_config.parent.mkdir()
        codex_user_settings = 'model = "user-default" # keep this comment\n[model_providers.other]\nname = "other"\n'
        codex_config.write_text(codex_user_settings)
        source = original
        for name in names:
            program = profiles["harnesses"][name]["program"]
            source = source.replace(f'program = {json.dumps(program)}', f'program = {json.dumps(sys.executable)}')
        for name in names:
            for protocol, adapter in profiles["harnesses"][name]["adapters"].items():
                if "args" not in adapter:
                    section = f"[harnesses.{name}.adapters.{protocol}]\n"
                    source = source.replace(section, section + "args = []\n")
        source = re.sub(r"(?m)^(args\s*=\s*\[)",
                        lambda match: match[1] + json.dumps("-c") + ", " + json.dumps(probe.replace("{", "{{")) + ", ", source)
        # A profile with no arguments still needs the probe; default profiles all have args.
        config.write_text(source)
        for name in names:
            harness = profiles["harnesses"][name]
            api = profiles["apis"][harness["default_api"]]
            adapter = harness["adapters"][api["protocol"]]
            env_keys = list(adapter.get("env", {})) + adapter.get("unset_env", [])
            env = {**os.environ, "XDG_CACHE_HOME": str(root / "cache"),
                   "CODEX_HOME": str(codex_config.parent),
                   "P2MCP_PROBE_KEYS": json.dumps(env_keys)}
            for key in adapter.get("unset_env", []):
                env[key] = "must-be-removed"
            result = subprocess.run([binary, "--config", str(config), "wrap", name],
                                    text=True, capture_output=True, env=env, timeout=10)
            assert result.returncode == 0, (name, result.stdout, result.stderr)
            captured = json.loads(result.stdout)
            assert all(captured["env"][key] is None for key in adapter.get("unset_env", [])), name
            values = captured["env"]
            model = api.get("default_model", profiles.get("model_id"))
            if name == "opencode":
                settings = json.loads(values["OPENCODE_CONFIG_CONTENT"])
                provider = settings["providers"]["p2mcp"]
                assert provider["settings"]["baseURL"] == "http://127.0.0.1:7330/v1"
                assert model in provider["models"]
                assert settings["model"] == {"providerID": "p2mcp", "model": model}
                assert "--standalone" in captured["args"]
                for forwarded, expected in [
                    (["run", "hello world"], ["run", "hello world", "--standalone"]),
                    (["run", "--", "--literal"], ["run", "--standalone", "--", "--literal"]),
                ]:
                    checked = subprocess.run([binary, "--config", str(config), "wrap", name, *forwarded],
                                             capture_output=True, text=True, env=env, check=True, timeout=10)
                    assert json.loads(checked.stdout)["args"] == expected, checked.stdout
            elif name == "pi":
                extension = Path(captured["args"][captured["args"].index("--extension") + 1])
                assert extension.is_file() and extension.parent == root / "cache/p2mcp"
                assert "registerProvider" in extension.read_text()
                assert values["P2MCP_WRAP_PI_TOKEN"] == "local-p2mcp"
                modified = extension.stat().st_mtime_ns
                subprocess.run([binary, "--config", str(config), "wrap", name],
                               capture_output=True, env=env, check=True, timeout=10)
                assert extension.stat().st_mtime_ns == modified
            elif name == "continue":
                cached = Path(captured["args"][captured["args"].index("--config") + 1])
                assert cached.is_file() and cached.parent == root / "cache/p2mcp"
                content = cached.read_text()
                for key in ("TOKEN", "BASE_URL", "MODEL"):
                    assert "secrets.P2MCP_WRAP_CONTINUE_" + key in content
                assert values["P2MCP_WRAP_CONTINUE_BASE_URL"] == "http://127.0.0.1:7330/v1"
                assert values["P2MCP_WRAP_CONTINUE_MODEL"] == model
                assert values["P2MCP_WRAP_CONTINUE_TOKEN"] == "local-p2mcp"
                assert "local-p2mcp" not in content
                modified = cached.stat().st_mtime_ns
                subprocess.run([binary, "--config", str(config), "wrap", name],
                               capture_output=True, env=env, check=True, timeout=10)
                assert cached.stat().st_mtime_ns == modified
            elif name == "gemini":
                assert values["GOOGLE_GEMINI_BASE_URL"] == "http://127.0.0.1:7330"
                assert values["GOOGLE_GENAI_API_VERSION"] == "v1beta"
                assert values["GEMINI_CLI_AUTH_OVERRIDE"] == "gemini-api-key"
            elif name in ("aider", "qwen"):
                assert "http://127.0.0.1:7330/v1" in captured["args"]
                assert values["OPENAI_API_KEY"] == "local-p2mcp"
            elif name == "goose":
                assert values["GOOSE_PROVIDER"] == "openai"
                assert values["GOOSE_MODEL"] == model
            elif name == "codex":
                assert captured["args"][captured["args"].index("-m") + 1] == model
                assert any('base_url="http://127.0.0.1:7330/v1"' in arg for arg in captured["args"])
                contents = codex_config.read_text()
                settings = tomllib.loads(contents)
                provider = settings["model_providers"]["p2mcp"]
                assert provider["base_url"] == "http://127.0.0.1:7330/v1"
                assert provider["model_catalog_url"] == "http://127.0.0.1:7330/v1/codex/models"
                assert provider["wire_api"] == "responses"
                assert "env_key" not in provider
                assert codex_user_settings in contents
                modified = codex_config.stat().st_mtime_ns
                subprocess.run([binary, "--config", str(config), "wrap", name],
                               capture_output=True, env=env, check=True, timeout=10)
                assert codex_config.stat().st_mtime_ns == modified
                assert codex_config.read_text() == contents
            elif name == "claude":
                assert values["ANTHROPIC_BASE_URL"] == "http://127.0.0.1:7330"
            assert config.read_text() == source
            print(f"PASS: {name} launch arguments, environment and unchanged configuration")
    assert example.read_text() == original


if __name__ == "__main__":
    main(str(Path(sys.argv[1]).resolve()),
         Path(sys.argv[2]) if len(sys.argv) > 2 else Path(__file__).resolve().parents[1] / "p2mcp.example.toml")
