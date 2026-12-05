#!/usr/bin/env python3
"""Real OpenCode/Pi/Gemini tool round trips using the shipped wrap profiles.

Run from the repository: python3 tests/harnesses.py target/debug/p2mcp
All model replies come from this test's local MCP client. The only requested
tool action is printf of a unique marker in an empty temporary workspace.
No installed harness or user configuration is changed. Python 3.11+.

CLI/source references for the tested isolation mechanisms:
https://opencode.ai/docs/cli/  (--standalone; run)
https://github.com/anomalyco/opencode/blob/dev/packages/cli/src/commands/commands.ts
https://github.com/anomalyco/opencode/blob/dev/packages/util/src/global-roots.ts
https://github.com/earendil-works/pi/tree/main/packages/coding-agent
https://github.com/google-gemini/gemini-cli/blob/v0.71.1/packages/cli/src/config/config.ts
https://github.com/google-gemini/gemini-cli/blob/v0.71.1/packages/cli/src/config/settings.ts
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
        short_name = name.rsplit(".", 1)[-1].lower()
        if short_name not in {"bash", "shell", "exec_command", "run_shell_command", "execute_command"}:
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
        }
        required = schema.get("required", [])
        if any(key not in args and key not in known_values for key in required):
            continue
        # A description improves OpenCode/Gemini tool events; optional timeout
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
        if key.startswith(("OPENCODE_", "GEMINI_", "GOOGLE_GENAI_", "GOOGLE_VERTEX_", "P2MCP_WRAP_", "PI_")):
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
                "P2MCP_NATIVE_TEST_TOKEN": "local-harness-test"})
    return env


def cli_arguments(harness, directory, prompt, env):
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
    if harness == "gemini":
        home = directory / "gemini-home"
        (home / ".gemini").mkdir(parents=True)
        env.update({
            "GEMINI_CLI_HOME": str(home),
            "GEMINI_CLI_TRUST_WORKSPACE": "true",
        })
        return ["--prompt", prompt, "--output-format", "stream-json", "--debug",
                "--allowed-tools", "run_shell_command", "--skip-trust"]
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


def run_harness(binary, template, harness, timeout):
    require(shutil.which(harness) is not None, f"{harness} executable is not installed")
    with tempfile.TemporaryDirectory(prefix=f"p2mcp-{harness}-") as temporary:
        directory = Path(temporary)
        workspace = directory / "workspace"
        workspace.mkdir()
        port = free_port()
        # Keep the actual shipped profiles and API/model mappings. Change only
        # local listener ports, test timeout, and process-local credentials.
        config_text = re.sub(r"(?m)^port\s*=\s*\d+\s*$", f"port = {port}", template.read_text())
        config_text = re.sub(r"(?m)^response_timeout_secs\s*=\s*\d+", f"response_timeout_secs = {int(timeout) + 10}", config_text)
        config_data = tomllib.loads(config_text)
        require(config_data.get("listen", {}).get("port") == port, "example config must have [listen].port")
        require(config_data.get("mcp", {}).get("port") == port, "example config must have [mcp].port")
        profile = config_data["harnesses"][harness]
        api_name = profile.get("default_api", config_data.get("default_api"))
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
        native_args = cli_arguments(harness, directory, prompt, env)
        command = [binary, "--config", str(config), "wrap", harness, *native_args]
        stdout_path, stderr_path = directory / "harness.stdout", directory / "harness.stderr"
        server_path = directory / "bridge.log"
        server = child = None
        trace = []
        tool_name = None
        executed = finished = False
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
                                      "shell_tool": candidate[0] if candidate else None, "tool_results": len(results)})
                        reply = {"session_hash": received["session_hash"]}
                        if results and contains_prompt and candidate:
                            require(execution_marker in json.dumps(results), f"tool output lacks execution marker: {results}")
                            require(not failed_tool_output(results), f"tool failed: {results}")
                            executed = True
                            finished = True
                            reply["text"] = final_marker
                        elif contains_prompt and candidate and tool_name is None:
                            tool_name, arguments = candidate
                            reply["tool_calls"] = [{"id": call_id, "name": tool_name, "arguments": arguments}]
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
                        break
                    require(server.poll() is None, "p2mcp exited while the native harness was running")
                    time.sleep(0.05)
                require(child.poll() is not None, f"{harness} timed out after {timeout:g}s")
                require(child.returncode == 0, f"{harness} exited {child.returncode}")
                require(executed and finished, "native tool result and final reply were not both observed")
                require(final_marker in log_tail(stdout_path, 2000000), "final reply missing from harness stdout")
            result = {"harness": harness, "protocol": protocol, "tool": tool_name,
                      "tool_executed": executed, "final_displayed": True,
                      "exit_code": child.returncode, "auxiliary_requests": side_count}
            print(json.dumps(result), flush=True)
            return result
        except Exception as error:
            print(f"\n{harness} FAILED: {error}\nrequest trace: {json.dumps(trace)}", file=sys.stderr)
            for label, path in (("harness stdout", stdout_path), ("harness stderr", stderr_path), ("bridge", server_path)):
                text = log_tail(path)
                if text:
                    print(f"{label}:\n{text}", file=sys.stderr)
            raise
        finally:
            terminate_owned(child)
            terminate_owned(server)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default="target/debug/p2mcp")
    parser.add_argument("--template", type=Path, default=Path(__file__).resolve().parent.parent / "p2mcp.example.toml")
    parser.add_argument("--harnesses", nargs="+", choices=("opencode", "pi", "gemini"), default=["opencode", "pi", "gemini"])
    parser.add_argument("--timeout", type=float, default=90)
    args = parser.parse_args()
    binary = str(Path(args.binary).resolve())
    require(Path(binary).is_file(), f"p2mcp binary not found: {binary}")
    require(args.template.is_file(), f"example template not found: {args.template}; use --template")
    failures = []
    for harness in args.harnesses:
        try:
            run_harness(binary, args.template, harness, args.timeout)
        except Exception as error:
            failures.append(f"{harness}: {error}")
    if failures:
        raise SystemExit("Native harness failures:\n" + "\n".join(failures))
    print(f"{len(args.harnesses)} native harnesses passed", flush=True)


if __name__ == "__main__":
    main()
