#!/usr/bin/env python3
"""Native harness tool round trips using the shipped wrap profiles.

Run from the repository: python3 tests/harnesses.py target/debug/p2mcp
All model replies come from this test's local MCP client. Tool-based harnesses
print a unique marker; Aider edits and reads back a temporary file. Each case
uses an empty temporary workspace and isolated configuration. Python 3.11+.
Put installed CLI executables on PATH; installer shims may try to fetch tools
again when the test supplies an empty XDG configuration and data directory.

CLI/source references for the tested isolation mechanisms:
https://opencode.ai/docs/cli/  (--standalone; run)
https://github.com/anomalyco/opencode/blob/dev/packages/cli/src/commands/commands.ts
https://github.com/anomalyco/opencode/blob/dev/packages/util/src/global-roots.ts
https://github.com/earendil-works/pi/tree/main/packages/coding-agent
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
import uuid

from smoke import accumulate_anthropic

CASES = (
    "codex", "claude", "opencode", "pi", "pi:responses", "pi:messages",
    "aider", "qwen", "goose", "continue",
)


class HarnessFailure(RuntimeError):
    pass


def require(condition, message):
    if not condition:
        raise HarnessFailure(message)


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


class MCP:
    def __init__(self, port, token=None):
        self.url = f"http://127.0.0.1:{port}/mcp"
        self.headers = {
            "Accept": "application/json, text/event-stream",
            "Content-Type": "application/json",
            "MCP-Protocol-Version": "2025-11-25",
        }
        if token:
            self.headers["Authorization"] = f"Bearer {token}"
        self.sequence = 0
        # Bypass inherited HTTP proxies for these loopback-only test requests.
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def rpc(self, method, params=None, notification=False):
        self.sequence += 1
        body = {"jsonrpc": "2.0", "method": method}
        if not notification:
            body["id"] = self.sequence
        if params is not None:
            body["params"] = params
        req = urllib.request.Request(self.url, json.dumps(body).encode(), self.headers)
        try:
            response = self.opener.open(req, timeout=5)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            raw = response.read().decode()
            require(response.status in (200, 202), f"MCP HTTP {response.status}: {raw[:1500]}")
        if not raw:
            return None
        reply = json.loads(raw)
        require("error" not in reply, f"MCP error: {reply}")
        return reply.get("result")

    def initialize(self):
        result = self.rpc("initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "p2mcp-native-harness-test", "version": "1"},
        })
        require("tools" in result.get("capabilities", {}), f"Missing MCP tools: {result}")
        self.rpc("notifications/initialized", notification=True)

    def tool(self, name, arguments=None):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments or {}})
        require(not result.get("isError"), f"{name}: {result}")
        return result["structuredContent"]


def tool_definitions(native):
    """Read the real request schema; never guess a function name or argument."""
    for item in native.get("tools", []):
        if not isinstance(item, dict):
            continue
        declarations = item.get("functionDeclarations", item.get("function_declarations"))
        if declarations is not None:
            for declaration in declarations:
                yield declaration.get("name", ""), declaration.get(
                    "parameters", declaration.get("parametersJsonSchema", {})
                )
        elif item.get("type") == "namespace":
            # Responses namespace members still carry their own native function name.
            for member in item.get("tools", []):
                yield member.get("name", ""), member.get("parameters", {})
        else:
            function = item.get("function", item)
            yield function.get("name", ""), function.get(
                "parameters", function.get("input_schema", {})
            )


def shell_call(native, marker, directory):
    candidates = []
    for name, schema in tool_definitions(native):
        if not isinstance(schema, dict):
            continue
        short_name = name.rsplit(".", 1)[-1].rsplit("__", 1)[-1].lower()
        if short_name not in {"bash", "shell", "exec_command", "run_shell_command", "execute_command", "run_terminal_command"}:
            continue
        props = schema.get("properties", {})
        command_key = next((key for key in ("command", "cmd") if key in props), None)
        if command_key is None:
            continue
        args = {command_key: f"printf '%s\\n' '{marker}'"}
        known_values = {
            "description": "Print the p2mcp local harness test marker",
            "workdir": str(directory), "working_directory": str(directory),
            "directory": str(directory), "dir": str(directory), "dir_path": str(directory),
            "timeout": 10000, "timeout_ms": 10000,
            "max_output_tokens": 100, "yield_time_ms": 1000,
            "is_background": False, "background": False, "restart": False,
        }
        required = schema.get("required", [])
        if any(key not in args and key not in known_values for key in required):
            continue
        # A description improves OpenCode tool events; optional timeout
        # units differ by harness, so let each harness keep its own default.
        for key in required:
            if key not in args:
                args[key] = known_values[key]
        if "description" in props:
            args["description"] = known_values["description"]
        candidates.append((name, args))
    return candidates[0] if candidates else None


def tool_results(native, call_id, tool_name):
    """Only inspect actual tool outputs, never echoed tool-call arguments."""
    outputs = []
    for message in native.get("messages", []):
        if not isinstance(message, dict):
            continue
        if message.get("role") == "tool" and message.get("tool_call_id") == call_id:
            outputs.append(message)
        content = message.get("content", [])
        if isinstance(content, list):
            outputs.extend(block for block in content if isinstance(block, dict)
                           and block.get("type") == "tool_result"
                           and block.get("tool_use_id") == call_id)
    for item in native.get("input", []):
        if isinstance(item, dict) and item.get("type") == "function_call_output" and item.get("call_id") == call_id:
            outputs.append(item)
    for content in native.get("contents", []):
        if not isinstance(content, dict):
            continue
        for part in content.get("parts", []):
            if not isinstance(part, dict):
                continue
            result = part.get("functionResponse", part.get("function_response"))
            if not isinstance(result, dict):
                continue
            # Google SDK versions differ in preserving function-call IDs.
            if result.get("name") == tool_name and result.get("id", call_id) in {call_id, f"{tool_name}__{call_id}"}:
                outputs.append(result)
    return outputs


def failed_tool_output(outputs):
    def flagged(value):
        if isinstance(value, dict):
            if value.get("is_error") is True or value.get("isError") is True:
                return True
            for key in ("exitCode", "exit_code", "returncode"):
                if isinstance(value.get(key), int) and value[key] != 0:
                    return True
            return any(flagged(item) for item in value.values())
        if isinstance(value, list):
            return any(flagged(item) for item in value)
        return False
    text = json.dumps(outputs).lower()
    return flagged(outputs) or any(word in text for word in (
        "permission denied", "permission rejected", "tool execution denied", "auto-rejecting"
    ))


def isolated_environment(directory):
    env = os.environ.copy()
    # Do not change HOME: every harness has its own documented isolation knob.
    for key in list(env):
        if key.startswith((
            "OPENCODE_", "GEMINI_", "GOOGLE_GENAI_", "GOOGLE_VERTEX_", "P2MCP_WRAP_",
            "PI_", "ANTHROPIC_", "CLAUDE_", "CODEX_", "GOOSE_", "CONTINUE_", "QWEN_", "AIDER_",
        )):
            env.pop(key)
        elif "API_KEY" in key or key.endswith(("_AUTH_TOKEN", "_ACCESS_TOKEN", "_API_TOKEN")):
            # No inherited paid-provider credential may select an accidental
            # fallback. Each wrapper supplies its own disposable local token.
            env.pop(key)
        elif key in {"GOOGLE_APPLICATION_CREDENTIALS", "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN"}:
            env.pop(key)
    for kind in ("CONFIG", "CACHE", "DATA", "STATE"):
        location = directory / f"xdg-{kind.lower()}"
        location.mkdir()
        env[f"XDG_{kind}_HOME"] = str(location)
    env.update({"NO_COLOR": "1", "CI": "1", "NO_PROXY": "127.0.0.1,localhost,::1",
                "no_proxy": "127.0.0.1,localhost,::1",
                "CODEX_HOME": str(directory / "codex"),
                "P2MCP_NATIVE_TEST_TOKEN": "local-harness-test"})
    return env


def cli_arguments(harness, directory, prompt, env):
    if harness == "codex":
        return ["exec", "--ignore-user-config", "--ignore-rules", "--ephemeral",
                "--skip-git-repo-check", "--color", "never", "--json", prompt]
    if harness == "claude":
        config_dir = directory / "claude-config"
        config_dir.mkdir()
        (config_dir / "settings.json").write_text(json.dumps({"env": {
            "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/wrong",
            "ANTHROPIC_AUTH_TOKEN": "wrong-token", "CLAUDE_CODE_USE_BEDROCK": "1",
        }}))
        env.update({"CLAUDE_CONFIG_DIR": str(config_dir),
                    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                    "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS": "1"})
        return ["--strict-mcp-config", "--no-session-persistence", "--setting-sources", "user",
                "--tools", "Bash", "--allowedTools", "Bash", "--output-format", "stream-json",
                "--verbose", "--include-partial-messages", "--session-id", str(uuid.uuid4()), "-p", prompt]
    if harness == "opencode":
        # --standalone is supplied by p2mcp.example.toml, not duplicated here.
        env.update({"OPENCODE_DISABLE_MODELS_FETCH": "1", "OPENCODE_DISABLE_AUTOUPDATE": "1"})
        return ["run", "--format", "json", "--auto", "--title", "p2mcp local test", prompt]
    if harness == "pi":
        agent_dir = directory / "pi-agent"
        agent_dir.mkdir()
        return ["--agent-dir", str(agent_dir), "--no-session", "--no-extensions",
                "--no-mcp", "--no-skills", "--no-context-files", "--offline",
                "--mode", "json", "-p", prompt]
    if harness == "aider":
        config = directory / "aider.yaml"
        config.write_text("{}\n")
        environment = directory / "aider.env"
        environment.write_text("")
        env["LITELLM_LOCAL_MODEL_COST_MAP"] = "True"
        return ["--config", str(config), "--env-file", str(environment),
                "--no-git", "--no-gitignore", "--no-auto-commits",
                "--no-analytics", "--no-check-update", "--no-show-release-notes",
                "--no-show-model-warnings", "--no-check-model-accepts-settings",
                "--no-pretty", "--no-stream", "--no-fancy-input", "--no-detect-urls",
                "--no-suggest-shell-commands", "--no-auto-lint", "--no-auto-test",
                "--map-tokens", "0", "--yes-always", "--edit-format", "whole",
                "--message", prompt, "--file", str(directory / "workspace/marker.txt")]
    if harness == "qwen":
        env["QWEN_HOME"] = str(directory / "qwen-home")
        Path(env["QWEN_HOME"]).mkdir()
        return ["--bare", "--no-chat-recording", "--approval-mode", "yolo",
                "--output-format", "stream-json", "--prompt", prompt]
    if harness == "goose":
        env.update({"GOOSE_PATH_ROOT": str(directory / "goose-home"),
                    "GOOSE_DISABLE_KEYRING": "1", "GOOSE_MODE": "auto"})
        return ["run", "--no-session", "--no-profile", "--with-builtin", "developer",
                "--max-turns", "4", "--output-format", "stream-json", "--text", prompt]
    if harness == "continue":
        env["CONTINUE_GLOBAL_DIR"] = str(directory / "continue-home")
        Path(env["CONTINUE_GLOBAL_DIR"]).mkdir()
        return ["--auto", "-p", "--format", "json", prompt]
    raise HarnessFailure(f"unsupported harness {harness}")


def log_tail(path, count=10000):
    return path.read_text(errors="replace")[-count:] if path.exists() else ""


def terminate_owned(process):
    if process is None:
        return
    # Each test process starts a fresh session. Terminate only that process group,
    # including OpenCode's private server; never use pkill or global service APIs.
    if os.name == "posix":
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    elif process.poll() is None:
        process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        if os.name == "posix":
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        else:
            process.kill()
        process.wait(timeout=5)


def read_version(program, env):
    process = subprocess.Popen([program, "--version"], env=env, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               text=True, start_new_session=True)
    try:
        stdout, stderr = process.communicate(timeout=15)
        require(process.returncode == 0, f"{program} --version failed: {stderr[-1000:]}")
        lines = stdout.strip().splitlines()
        require(lines, f"{program} --version returned no version")
        return lines[0]
    finally:
        terminate_owned(process)


def override_claude_program(config, executable):
    """Only change the temporary profile's executable; preserve its adapter."""
    selected = False
    changed = 0
    lines = []
    for line in config.splitlines(keepends=True):
        if line.lstrip().startswith("["):
            selected = line.strip() == "[harnesses.claude]"
        if selected and re.match(r"\s*program\s*=", line):
            line = f"program = {json.dumps(str(executable))}\n"
            changed += 1
        lines.append(line)
    require(changed == 1, "expected one program field in [harnesses.claude]")
    return "".join(lines)


def run_harness(binary, template, case, timeout, capture_claude=False, claude_binary=None,
                claude_tool_mode="parallel", claude_debug_log=False):
    harness, _, api_override = case.partition(":")
    with tempfile.TemporaryDirectory(prefix=f"p2mcp-{harness}-") as temporary:
        directory = Path(temporary)
        workspace = directory / "workspace"
        workspace.mkdir()
        port = free_port()
        # Keep the actual shipped profiles and API/model mappings. Change only
        # local listener ports, test timeout, and process-local credentials.
        config_text = re.sub(r"(?m)^port\s*=\s*\d+\s*$", f"port = {port}", template.read_text())
        config_text = re.sub(r"(?m)^response_timeout_secs\s*=\s*\d+", f"response_timeout_secs = {int(timeout) + 10}", config_text)
        if harness == "claude" and claude_binary is not None:
            config_text = override_claude_program(config_text, claude_binary)
        config_data = tomllib.loads(config_text)
        require(config_data["port"] == port, "example config must have a global port")
        require("mcp" in config_data, "example config must enable HTTP MCP")
        profile = config_data["harnesses"][harness]
        api_name = api_override or profile.get("default_api", config_data.get("default_api"))
        program = profile["program"]
        require(shutil.which(program) is not None, f"{program} executable is not installed")
        api = config_data["apis"][api_name]
        protocol = api["protocol"]
        if harness == "opencode":
            require("--standalone" in profile["adapters"][protocol]["args"],
                    "OpenCode 2 profile must use --standalone to inherit wrapper configuration")
        config = directory / "p2mcp.toml"
        config.write_text(config_text)
        env = isolated_environment(directory)
        # Any token_env in the example points to a disposable process value.
        for key in re.findall(r'(?m)^\s*token_env\s*=\s*"([^"]+)"', config_text):
            env[key] = "local-harness-test"
        token_key = config_data.get("mcp", {}).get("token_env")
        mcp = MCP(port, env.get(token_key) if token_key else None)
        nonce = uuid.uuid4().hex
        request_marker = f"P2MCP_REQUEST_{nonce}"
        execution_marker = f"P2MCP_EXECUTED_{nonce}"
        final_marker = f"P2MCP_FINISHED_{nonce}"
        call_id = f"call_p2mcp_{nonce}"
        prompt = f"{request_marker}: This is a local integration test. Run the supplied shell tool once, then return the supplied final reply."
        if harness == "claude":
            prompt = f"{request_marker}: This is a local integration test. Run the two supplied independent shell calls, then return the supplied final reply."
        edit_file = workspace / "marker.txt"
        if harness == "aider":
            edit_file.write_text("P2MCP_ORIGINAL\n")
            prompt = f"{request_marker}: Replace marker.txt with the supplied content."
        native_args = cli_arguments(harness, directory, prompt, env)
        debug_path = directory / "claude.debug.log"
        if harness == "claude" and claude_debug_log:
            native_args.extend(["--debug-file", str(debug_path)])
        claude_session_id = native_args[native_args.index("--session-id") + 1] if harness == "claude" else None
        version_text = read_version(program, env)
        command = [binary, "--config", str(config), "wrap", harness]
        if api_override:
            command.extend(["--api", api_override])
        command.extend(native_args)
        claude_settings = directory / "claude-config/settings.json"
        preserved_settings = claude_settings.read_bytes() if claude_settings.exists() else None
        stdout_path, stderr_path = directory / "harness.stdout", directory / "harness.stderr"
        server_path = directory / "bridge.log"
        server = child = None
        trace = []
        tool_name = None
        claude_calls = []
        claude_previous = None
        claude_sent_count = 0
        claude_rounds = []
        claude_metrics = {}
        progress_marker = f"P2MCP_COMMENTARY_{nonce}"
        executed = finished = aider_edited = False
        side_count = 0
        handled = set()
        try:
            with server_path.open("w") as server_log, stdout_path.open("w") as out, stderr_path.open("w") as err:
                server = subprocess.Popen([binary, "--config", str(config)], cwd=workspace,
                                          stdin=subprocess.DEVNULL, stdout=server_log, stderr=server_log,
                                          env=env, start_new_session=True)
                startup_deadline = time.monotonic() + min(timeout, 15)
                while True:
                    require(server.poll() is None, "p2mcp exited before its MCP listener became ready")
                    try:
                        mcp.initialize()
                        break
                    except (urllib.error.URLError, ConnectionError):
                        require(time.monotonic() < startup_deadline, "p2mcp MCP startup timed out")
                        time.sleep(0.05)
                child = subprocess.Popen(command, cwd=workspace, stdin=subprocess.DEVNULL,
                                         stdout=out, stderr=err, env=env, start_new_session=True)
                deadline = time.monotonic() + timeout
                while time.monotonic() < deadline:
                    sessions = mcp.tool("list_sessions").get("sessions", [])
                    for session in sessions:
                        request_id = session.get("request_id", session.get("session_id"))
                        if not session.get("active") or request_id in handled:
                            continue
                        selector = {"request_id": request_id} if "request_id" in session else {
                            "model_id": session["model_id"], "session_id": request_id,
                        }
                        try:
                            received = mcp.tool("receive", {**selector, "include_tools": True})
                        except HarnessFailure:
                            # Auxiliary title requests can be cancelled between
                            # list and receive when the foreground run finishes.
                            current = mcp.tool("list_sessions").get("sessions", [])
                            if not any(item.get("active") and item.get("request_id", item.get("session_id")) == request_id
                                       for item in current):
                                continue
                            raise
                        active = [item for item in received.get("requests", []) if item.get("active", True)]
                        if not active:
                            continue
                        require(len(active) == 1, f"expected one selected active request, got {len(active)}")
                        native = active[0]["request"]
                        results = tool_results(native, call_id, tool_name) if tool_name else []
                        candidate = shell_call(native, execution_marker, workspace)
                        contains_prompt = request_marker in json.dumps(native, ensure_ascii=False)
                        trace.append({"request_id": request_id, "has_prompt": contains_prompt,
                                      "shell_tool": candidate[0] if candidate else None, "tool_results": len(results),
                                      **({"native_messages": claude_message_summary(native)} if harness == "claude" else {})})
                        reply = {"session_hash": received["session_hash"]}
                        if harness == "claude" and contains_prompt and candidate and tool_name is None:
                            print(json.dumps({"event": "claude_context",
                                              **claude_context_snapshot(active[0], claude_session_id)}), flush=True)
                        if capture_claude and harness == "claude" and contains_prompt and candidate:
                            reply["text"] = final_marker
                            executed = finished = True
                        elif harness == "aider" and contains_prompt:
                            if not aider_edited:
                                require("P2MCP_ORIGINAL" in json.dumps(native),
                                        "Aider did not send the original file content")
                                fence = chr(96) * 3
                                reply["text"] = f"marker.txt\n{fence}\n{execution_marker}\n{fence}\n"
                                aider_edited = True
                            else:
                                require(execution_marker in json.dumps(native),
                                        "Aider did not read back the edited file")
                                reply["text"] = final_marker
                                finished = True
                        elif results and contains_prompt:
                            require(execution_marker in json.dumps(results), f"tool output lacks execution marker: {results}")
                            require(not failed_tool_output(results), f"tool failed: {results}")
                            if harness == "claude":
                                blocks = [block for message in native.get("messages", [])
                                          if message.get("role") == "assistant"
                                          and isinstance(message.get("content"), list)
                                          for block in message["content"]]
                                require(any(block.get("text") == progress_marker for block in blocks),
                                        "Claude lost text accompanying the tool calls")
                                for index, call in enumerate(claude_calls[:claude_sent_count]):
                                    expected_marker = execution_marker + (f"_{index + 1}" if index else "")
                                    outputs = tool_results(native, call["id"], call["name"])
                                    require(outputs and expected_marker in json.dumps(outputs),
                                            f"Claude did not return the expected result for {call['id']}")
                                    require(not failed_tool_output(outputs), f"Claude tool failed: {outputs}")
                                    require(any(block.get("type") == "tool_use"
                                                and block.get("id") == call["id"]
                                                and block.get("name") == call["name"]
                                                and block.get("input") == call["arguments"]
                                                for block in blocks), "Claude changed a native tool_use block")
                                require(claude_previous and claude_previous.get("cursor"),
                                        "Claude request lacks native conversation identity for cursor reuse")
                                delta = mcp.tool("receive", {**selector, "cursor": claude_previous["cursor"]})
                                original = claude_previous["requests"][0]["request"]
                                offset = len(original["messages"])
                                require(delta["view"] == "delta" and delta["history_offset"] == offset,
                                        f"Claude follow-up did not preserve its cursor: {delta.get('reset_reason')}")
                                require(delta["requests"][0]["request"]["messages"] == native["messages"][offset:],
                                        "Claude cursor omitted or changed tool feedback")
                                if native.get("tools") == original.get("tools"):
                                    require("tools" in delta["omitted_fields"], "unchanged Claude tools were repeated")
                                full_bytes = len(json.dumps(received, ensure_ascii=False).encode())
                                delta_bytes = len(json.dumps(delta, ensure_ascii=False).encode())
                                require(delta_bytes < full_bytes, "Claude delta did not reduce response bytes")
                                metric = {"full_receive_bytes": full_bytes,
                                          "delta_receive_bytes": delta_bytes, "history_offset": offset}
                                claude_metrics.update(metric)
                                claude_metrics.setdefault("receive_rounds", []).append(metric)
                                claude_previous = received
                            if harness == "claude" and claude_tool_mode == "serial" and claude_sent_count == 1:
                                reply["text"] = progress_marker + "_2"
                                reply["tool_calls"] = [claude_calls[1]]
                                claude_sent_count = 2
                                claude_rounds.append((reply["text"], reply["tool_calls"]))
                            else:
                                executed = True
                                finished = True
                                reply["text"] = final_marker
                        elif contains_prompt and candidate and tool_name is None:
                            tool_name, arguments = candidate
                            reply["tool_calls"] = [{"id": call_id, "name": tool_name, "arguments": arguments}]
                            if harness == "claude":
                                second_name, second_arguments = shell_call(native, execution_marker + "_2", workspace)
                                reply["text"] = progress_marker
                                reply["tool_calls"].append({"id": f"call_p2mcp_{uuid.uuid4().hex}", "name": second_name,
                                                            "arguments": second_arguments})
                                claude_calls = reply["tool_calls"]
                                claude_sent_count = 1 if claude_tool_mode == "serial" else len(claude_calls)
                                reply["tool_calls"] = claude_calls[:claude_sent_count]
                                claude_rounds.append((reply["text"], reply["tool_calls"]))
                                claude_previous = received
                        elif contains_prompt and candidate and not finished:
                            raise HarnessFailure(f"main request continued without the expected {tool_name} tool result; history tail: {json.dumps(native.get('contents', native.get('messages', []))[-4:], ensure_ascii=False)[-6000:]}")
                        else:
                            # A title/summary request may quote the same user prompt.
                            # It cannot drive this test unless it carries a shell tool.
                            reply["text"] = "p2mcp local integration test"
                            side_count += 1
                            require(side_count <= 20, "too many auxiliary requests without completion")
                        mcp.tool("respond", reply)
                        handled.add(request_id)
                    if child.poll() is not None:
                        if harness == "aider" and aider_edited and not executed:
                            require(child.returncode == 0, f"Aider edit exited {child.returncode}")
                            require(edit_file.read_text() == execution_marker + "\n",
                                    "Aider did not apply the whole-file edit")
                            executed = True
                            followup = command.copy()
                            followup[followup.index("--message") + 1] = (
                                f"{request_marker}: Read the current marker.txt and confirm its content.")
                            child = subprocess.Popen(followup, cwd=workspace, stdin=subprocess.DEVNULL,
                                                     stdout=out, stderr=err, env=env, start_new_session=True)
                            continue
                        break
                    require(server.poll() is None, "p2mcp exited while the native harness was running")
                    time.sleep(0.05)
                require(child.poll() is not None, f"{harness} timed out after {timeout:g}s")
                require(child.returncode == 0, f"{harness} exited {child.returncode}")
                require(executed and finished, "native action, readback and final reply were not all observed")
                require(final_marker in log_tail(stdout_path, 2000000), "final reply missing from harness stdout")
            if harness == "claude" and not capture_claude:
                claude_metrics.update(verify_claude_events(stdout_path, claude_rounds))
                claude_metrics["tool_mode"] = claude_tool_mode
            if preserved_settings is not None:
                require(claude_settings.read_bytes() == preserved_settings, "Claude settings changed")
            result = {"harness": case, "version": version_text, "protocol": protocol, "tool": tool_name,
                      "tool_executed": executed and harness != "aider" and not capture_claude, "final_displayed": True,
                      "exit_code": child.returncode, "auxiliary_requests": side_count}
            if harness == "claude":
                result.update(claude_metrics)
                if capture_claude:
                    result["context_capture"] = True
            if harness == "aider":
                result.update({"file_edited": executed, "file_readback": finished})
            print(json.dumps(result), flush=True)
            return result
        except Exception as error:
            print(f"\n{harness} FAILED: {error}\nrequest trace: {json.dumps(trace)}", file=sys.stderr)
            if harness == "claude" and claude_debug_log:
                print("Claude debug summary: " + json.dumps(claude_debug_summary(debug_path, claude_calls)),
                      file=sys.stderr)
            for label, path in (("harness stdout", stdout_path), ("harness stderr", stderr_path), ("bridge", server_path)):
                text = log_tail(path)
                if text:
                    print(f"{label}:\n{text}", file=sys.stderr)
            raise
        finally:
            terminate_owned(child)
            terminate_owned(server)


def claude_message_summary(native):
    """Small failure trace: message shape and tool feedback, no system/tools/metadata."""
    output = []
    for index, message in enumerate(native.get("messages", [])):
        content = message.get("content")
        entry = {"index": index, "role": message.get("role"),
                 "content_type": type(content).__name__}
        if isinstance(content, list):
            entry["block_types"] = [block.get("type") for block in content if isinstance(block, dict)]
            entries = []
            cache = []
            for block_index, block in enumerate(content):
                if not isinstance(block, dict):
                    continue
                if "cache_control" in block:
                    cache.append({"index": block_index, "value": block["cache_control"]})
                kind = block.get("type")
                if kind not in ("tool_use", "tool_result"):
                    continue
                item = {key: block[key] for key in ("type", "id", "name", "tool_use_id", "is_error")
                        if key in block}
                if kind == "tool_result":
                    result = block.get("content")
                    if isinstance(result, str):
                        item["content"] = result[:2000]
                    elif isinstance(result, list):
                        item["content"] = [{"type": part.get("type"), "text": part.get("text", "")[:2000]}
                                           for part in result if isinstance(part, dict)]
                    else:
                        item["content_type"] = type(result).__name__
                entries.append(item)
            entry["tools"] = entries
            if cache:
                entry["cache_control"] = cache
        output.append(entry)
    return output


def claude_context_snapshot(received, expected_session):
    """Expose the disposable session envelope shape, never device/account IDs."""
    native = received["request"]
    raw = native.get("metadata", {}).get("user_id")
    result = {"requested_session_id": expected_session,
              "conversation_id": received.get("conversation_id"),
              "cwd_source": received.get("cwd_source"),
              "metadata_user_id_type": type(raw).__name__}
    envelope = None
    if isinstance(raw, str) and len(raw) <= 65536:
        try:
            envelope = json.loads(raw)
        except ValueError:
            pass
    if isinstance(envelope, dict):
        result["metadata_user_id_format"] = "json"
        result["metadata_user_id_keys"] = sorted(envelope)
        session = envelope.get("session_id")
    elif isinstance(raw, str):
        result["metadata_user_id_format"] = "legacy" if "_session_" in raw else "opaque"
        session = raw.rsplit("_session_", 1)[1] if "_session_" in raw else None
    else:
        result["metadata_user_id_format"] = "missing" if raw is None else "other"
        session = None
    if isinstance(session, str):
        try:
            result["metadata_session_id"] = str(uuid.UUID(session))
        except ValueError:
            result["metadata_session_id_type"] = "non-UUID string"
    elif session is not None:
        result["metadata_session_id_type"] = type(session).__name__
    return result


def claude_debug_summary(path, calls):
    """Return fixed diagnostic tags and fixture IDs, never raw debug log text."""
    tags = ("ensureToolResultPairing", "Message structure",
            "[Tool result missing due to internal error]",
            "[Orphaned tool result removed due to conversation resume]")
    summary = {"present": path.is_file(), "counts": {tag: 0 for tag in tags}, "matches": []}
    if not path.is_file():
        return summary
    expected_ids = {call["id"] for call in calls}
    with path.open(errors="replace") as log:
        for number, line in enumerate(log, 1):
            found = [tag for tag in tags if tag in line]
            if not found:
                continue
            for tag in found:
                summary["counts"][tag] += 1
            if len(summary["matches"]) < 30:
                summary["matches"].append({
                    "line": number, "tags": found,
                    "call_ids": sorted(call_id for call_id in expected_ids
                                       if re.search(r"(?<![\w-])" + re.escape(call_id) + r"(?![\w-])", line)),
                    "roles_and_blocks": re.findall(r"\b(?:assistant|user|system|tool_use|tool_result)\b", line)[:50],
                })
    return summary


def verify_claude_events(stdout_path, rounds):
    """Verify every sent tool round, including a separate handoff for serial mode."""
    records = [json.loads(line) for line in stdout_path.read_text().splitlines()
               if line.startswith("{")]
    events = [record["event"] for record in records if record.get("type") == "stream_event"]
    require(events, "Claude --include-partial-messages emitted no native events")
    current = []
    matched = set()
    for event in events:
        if event.get("type") == "message_start":
            require(not current, "Claude started a message before the previous one stopped")
        current.append(event)
        if event.get("type") != "message_stop":
            continue
        body = "".join(f"event: {frame['type']}\ndata: {json.dumps(frame)}\n\n" for frame in current)
        response = accumulate_anthropic(body)
        for index, (progress, calls) in enumerate(rounds):
            if not any(block.get("id") == calls[0]["id"] for block in response["content"]):
                continue
            expected = [{"type": "text", "text": progress}] + [
                {"type": "tool_use", "id": call["id"], "name": call["name"], "input": call["arguments"]}
                for call in calls
            ]
            require(index not in matched, "Claude duplicated a tool message")
            require(response["content"] == expected, "Claude partial-event content differs from the sent response")
            require(response["stop_reason"] == "tool_use", "Claude tool stream lost its handoff reason")
            matched.add(index)
        current = []
    require(not current and len(matched) == len(rounds), "Claude tool stream did not finish every round")
    return {"tool_calls": sum(len(calls) for _, calls in rounds), "tool_rounds": len(rounds),
            "parallel_tool_calls": max(len(calls) for _, calls in rounds),
            "partial_events": len(events), "commentary_displayed": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default="target/debug/p2mcp")
    parser.add_argument("--template", type=Path, default=Path(__file__).resolve().parent.parent / "p2mcp.example.toml")
    parser.add_argument("--harnesses", nargs="+", choices=CASES, default=list(CASES))
    parser.add_argument("--timeout", type=float, default=90)
    parser.add_argument("--capture-claude-context", action="store_true",
                        help="Run only Claude and print sanitized native session metadata before a local final reply")
    parser.add_argument("--claude-bin", type=Path,
                        help="Installed Claude executable to use in the temporary test profile, bypassing installer shims")
    parser.add_argument("--claude-tool-mode", choices=("parallel", "serial"), default="parallel",
                        help="Claude test only: send two tools together, or verify each in a separate API turn")
    parser.add_argument("--claude-debug-log", action="store_true",
                        help="Claude test only: enable a temporary debug file and print sanitized failure tags")
    args = parser.parse_args()
    if args.claude_bin is not None:
        args.claude_bin = args.claude_bin.resolve()
        require(args.claude_bin.is_file() and os.access(args.claude_bin, os.X_OK),
                f"Claude executable not found or not executable: {args.claude_bin}")
    require(not args.capture_claude_context or args.harnesses == ["claude"],
            "--capture-claude-context requires --harnesses claude")
    binary = str(Path(args.binary).resolve())
    require(Path(binary).is_file(), f"p2mcp binary not found: {binary}")
    require(args.template.is_file(), f"example template not found: {args.template}; use --template")
    failures = []
    for harness in args.harnesses:
        try:
            run_harness(binary, args.template, harness, args.timeout,
                        args.capture_claude_context, args.claude_bin,
                        args.claude_tool_mode, args.claude_debug_log)
        except Exception as error:
            failures.append(f"{harness}: {error}")
    if failures:
        raise SystemExit("Native harness failures:\n" + "\n".join(failures))
    print(f"{len(args.harnesses)} native harness cases passed", flush=True)


if __name__ == "__main__":
    main()
