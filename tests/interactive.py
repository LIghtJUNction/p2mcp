#!/usr/bin/env python3
"""Check Claude Code's interactive terminal, local plugin, MCP tool and compaction."""
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

from smoke import ports, request, rpc, start_mcp, wait_for


class Terminal:
    def __init__(self, command, directory, env):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(directory)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
            os.execvpe(command[0], command, env)
        self.raw = bytearray()
        self.status = None

    def pump(self, seconds=0.1):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            ready, _, _ = select.select([self.fd], [], [], min(0.1, max(0, deadline - time.monotonic())))
            if ready:
                try:
                    data = os.read(self.fd, 65536)
                except OSError:
                    break
                if not data:
                    break
                self.raw.extend(data)
                if b"\x1b[6n" in data:
                    os.write(self.fd, b"\x1b[1;1R")
        if self.status is None:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.status = os.waitstatus_to_exitcode(status)

    def text(self, start=0):
        text = bytes(self.raw[start:]).decode(errors="replace")
        text = re.sub(r"\x1b\].*?(?:\x07|\x1b\\)", "", text, flags=re.S)
        return re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)

    def line(self, text):
        self.pump(0.3)
        os.write(self.fd, b"\x15" + text.encode())
        self.pump(0.2)
        os.write(self.fd, b"\r")

    def expect(self, text, start=0, timeout=15):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.pump()
            if text.lower() in self.text(start).lower():
                return self.text(start)
            assert self.status is None, (self.status, self.text()[-5000:])
        raise AssertionError((text, self.text(start)[-5000:]))

    def close(self):
        if self.status is None:
            try:
                os.killpg(self.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + 2
            while time.monotonic() < deadline:
                pid, status = os.waitpid(self.pid, os.WNOHANG)
                if pid:
                    self.status = os.waitstatus_to_exitcode(status)
                    break
                time.sleep(0.05)
            if self.status is None:
                try:
                    os.killpg(self.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                _, status = os.waitpid(self.pid, 0)
                self.status = os.waitstatus_to_exitcode(status)
        os.close(self.fd)


FIXTURE_SERVER = r"""
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message["method"]
    if method == "initialize":
        result = {"protocolVersion": message["params"]["protocolVersion"],
                  "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "echo", "description": "Echo a test value",
                  "inputSchema": {"type": "object", "properties": {"value": {"type": "string"}},
                                  "required": ["value"], "additionalProperties": False}}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": message["params"]["arguments"]["value"]}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"""


def interactive(binary):
    with tempfile.TemporaryDirectory(prefix="p2mcp-interactive-", dir="/var/tmp") as directory:
        root = Path(directory)
        port = ports(1)[0]
        config = root / "p2mcp.toml"
        config.write_text(f'''claude_model = "p2mcp-interactive"
response_timeout_secs = 90
[mcp]
port = {port}
[[models]]
id = "p2mcp-interactive"
port = {port}
base_path = "/claude"
protocol = "anthropic_messages"
''')
        claude_config = root / "claude"
        claude_config.mkdir()
        (claude_config / ".claude.json").write_text(json.dumps({
            "hasCompletedOnboarding": True,
            "projects": {directory: {"hasTrustDialogAccepted": True}},
        }))
        (claude_config / "settings.json").write_text(json.dumps({"theme": "dark"}))
        fixture = root / "fixture.py"
        fixture.write_text(FIXTURE_SERVER)
        plugin = root / "plugin"
        (plugin / ".claude-plugin").mkdir(parents=True)
        (plugin / ".claude-plugin" / "plugin.json").write_text(json.dumps({
            "name": "p2mcp-test", "version": "1.0.0", "description": "Local p2mcp acceptance fixture",
        }))
        skill = plugin / "skills" / "check"
        skill.mkdir(parents=True)
        (skill / "SKILL.md").write_text(
            "---\nname: check\ndescription: Check the local MCP fixture\n---\n"
            "Call the fixture echo tool with value P2MCP_PLUGIN_OK and report its result.\n"
            "P2MCP_PLUGIN_ARGUMENT=$ARGUMENTS\n"
        )
        mcp_config = root / "mcp.json"
        mcp_config.write_text(json.dumps({"mcpServers": {
            "fixture": {"command": sys.executable, "args": [str(fixture)]},
        }}))
        env = {**os.environ, "XDG_STATE_HOME": str(root / "state"),
               "CLAUDE_CONFIG_DIR": str(claude_config), "TERM": "xterm-256color",
               "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
               "CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL": "1",
               "CLAUDE_CODE_GATEWAY_HINT_HEADERS": "1"}
        server = subprocess.Popen(
            [binary, "--config", str(config), "--stdio"], stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env,
        )
        terminal = None
        try:
            def send(message):
                status, body = request(port, "/mcp", message)
                assert status in (200, 202), (status, body)
                return json.loads(body) if body else None

            def tool(name, args=None):
                result = send(rpc("tools/call", {"name": name, "arguments": args or {}}))["result"]
                assert not result.get("isError"), result
                return result["structuredContent"]

            wait_for(lambda: request(port, "/v1/models")[0] in (200, 404))
            start_mcp(send)
            command = [
                binary, "--config", str(config), "wrap", "claude",
                "--strict-mcp-config", "--mcp-config", str(mcp_config),
                "--plugin-dir", str(plugin), "--ax-screen-reader",
                "--permission-mode", "default", "--allowedTools", "Bash,mcp__fixture__echo",
                "--", "Remember P2MCP_FACT_42 and say ready.",
            ]
            terminal = Terminal(command, directory, env)

            def receive(cursor=None, timeout=20):
                deadline = time.monotonic() + timeout
                while time.monotonic() < deadline:
                    terminal.pump()
                    active = [session for session in tool("list_sessions")["sessions"]
                              if session["active"] and session["buffered"]]
                    if active:
                        session = active[0]
                        args = {"model_id": session["model_id"], "session_id": session["session_id"]}
                        if cursor:
                            args["cursor"] = cursor
                        return tool("receive", args)
                    assert terminal.status is None, (terminal.status, terminal.text()[-5000:])
                raise AssertionError(("no model request", terminal.text()[-6000:]))

            def reply(received, **response):
                tool("respond", {"session_hash": received["session_hash"], **response})

            first = receive()
            conversation = first["requests"][0]["conversation_id"]
            assert conversation
            reply(first, text="P2MCP_INTERACTIVE_READY P2MCP_FACT_42")
            terminal.expect("P2MCP_INTERACTIVE_READY")
            print("Claude interactive: initial MCP reply displayed", flush=True)

            terminal.line("/p2mcp-test:check nonce-7f2")
            plugin_request = receive(first["cursor"])
            native = plugin_request["requests"][0]["request"]
            assert "P2MCP_PLUGIN_OK" in json.dumps(native), native.get("messages")
            assert "P2MCP_PLUGIN_ARGUMENT=nonce-7f2" in json.dumps(native)
            available = native.get("tools", first["requests"][0]["request"].get("tools", []))
            fixture_tool = next((item["name"] for item in available if item.get("name") == "mcp__fixture__echo"), None)
            if fixture_tool is None:
                assert any(item.get("name") == "ToolSearch" for item in available), available
                reply(plugin_request, tool_calls=[{
                    "id": "call_search", "name": "ToolSearch",
                    "arguments": {"query": "select:mcp__fixture__echo", "max_results": 1},
                }])
                plugin_request = receive(plugin_request["cursor"])
                discovered = plugin_request["requests"][0]["request"]
                assert "mcp__fixture__echo" in json.dumps(discovered), discovered
                fixture_tool = "mcp__fixture__echo"
                print("Claude ToolSearch: deferred MCP schema discovered", flush=True)
            reply(plugin_request, tool_calls=[{
                "id": "call_plugin", "name": fixture_tool, "arguments": {"value": "P2MCP_PLUGIN_OK"},
            }])
            plugin_result = receive(plugin_request["cursor"])
            plugin_blocks = [block for message in plugin_result["requests"][0]["request"]["messages"]
                             for block in message.get("content", []) if isinstance(block, dict)
                             and block.get("type") == "tool_result" and block.get("tool_use_id") == "call_plugin"]
            assert plugin_blocks and not plugin_blocks[-1].get("is_error") and "P2MCP_PLUGIN_OK" in json.dumps(plugin_blocks[-1]), plugin_blocks
            reply(plugin_result, text="P2MCP_PLUGIN_DONE")
            terminal.expect("P2MCP_PLUGIN_DONE")
            print("Claude plugin: slash skill loaded and MCP tool result returned", flush=True)

            compact_start = len(terminal.raw)
            terminal.line("/compact")
            for attempt in range(4):
                compaction = receive(timeout=25)
                reply(compaction, text=(
                    "<summary>\n"
                    "Summary: The user asked us to remember P2MCP_FACT_42. "
                    "The p2mcp-test check skill invoked fixture echo and received P2MCP_PLUGIN_OK. "
                    "Continue verifying Bash execution after compaction.\n"
                    "</summary>"
                ))
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    terminal.pump()
                    if "compacted" in terminal.text(compact_start).lower():
                        break
                    if any(item["active"] and item["buffered"]
                           for item in tool("list_sessions")["sessions"]):
                        break
                if "compacted" in terminal.text(compact_start).lower():
                    break
            else:
                raise AssertionError("Claude did not finish compaction")
            terminal.line("Use Bash to print P2MCP_AFTER_COMPACT and recall the saved fact.")
            after = receive(plugin_result["cursor"])
            assert after["view"] == "full" and after["reset_reason"] == "history_changed", after["view"]
            native = after["requests"][0]["request"]
            assert "Summary: The user asked us to remember P2MCP_FACT_42." in json.dumps(native["messages"]), (len(native["messages"]), json.dumps(native["messages"])[-1500:])
            assert after["requests"][0]["conversation_id"] == conversation
            reply(after, tool_calls=[{
                "id": "call_after_compact", "name": "Bash",
                "arguments": {"command": "printf P2MCP_AFTER_COMPACT", "description": "Verify execution after compaction"},
            }])
            result = receive(after["cursor"])
            blocks = [block for message in result["requests"][0]["request"]["messages"]
                      for block in message.get("content", []) if isinstance(block, dict)
                      and block.get("type") == "tool_result" and block.get("tool_use_id") == "call_after_compact"]
            assert blocks and not blocks[-1].get("is_error") and "P2MCP_AFTER_COMPACT" in json.dumps(blocks[-1]), blocks
            reply(result, text="P2MCP_AFTER_COMPACT_OK P2MCP_FACT_42")
            terminal.expect("P2MCP_AFTER_COMPACT_OK")
            print("Claude /compact: summary retained, delta reset, Bash result returned", flush=True)

            for command, expected in [("/status", f"http://127.0.0.1:{port}/claude"), ("/mcp", "fixture"), ("/plugin", "Installed"), ("/help", "Commands"), ("/model", "Set by ANTHROPIC_DEFAULT_MODEL")]:
                start = len(terminal.raw)
                terminal.line(command)
                terminal.expect(expected, start)
                os.write(terminal.fd, b"\x1b")
                terminal.pump(0.5)
                print(f"Claude {command}: interactive menu displayed", flush=True)

            terminal.line("/model default")
            terminal.pump(0.5)
            terminal.line("P2MCP_DEFAULT_MODEL_PROBE")
            default_request = receive()
            assert default_request["requests"][0]["request"]["model"] == "p2mcp-interactive"
            reply(default_request, text="P2MCP_DEFAULT_MODEL_OK")
            terminal.expect("P2MCP_DEFAULT_MODEL_OK")
            print("Claude /model default: configured model received and reply displayed", flush=True)

            terminal.line("/exit")
            wait_for(lambda: (terminal.pump() or terminal.status is not None), timeout=10)
            assert terminal.status == 0, (terminal.status, terminal.text()[-4000:])
            print("Claude interactive: exited with status 0", flush=True)
        except BaseException:
            if terminal:
                print(terminal.text()[-9000:], file=sys.stderr)
            raise
        finally:
            if terminal:
                terminal.close()
            server.stdin.close()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.terminate()
                try:
                    server.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait(timeout=2)


if __name__ == "__main__":
    def deadline_expired(_signum, _frame):
        raise TimeoutError("interactive acceptance exceeded 120 seconds")
    signal.signal(signal.SIGALRM, deadline_expired)
    signal.alarm(120)
    try:
        interactive(str(Path(sys.argv[1]).resolve()))
    finally:
        signal.alarm(0)
